//! User-visible immutable files. Only explicitly selected task/workspace files
//! become attachments; clients can never request arbitrary host paths.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use polaris_core::{
    validate_user_attachments, ArtifactRef, FileSettings, ImageAttachment, TaskId,
    UserFileAttachment,
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use crate::{
    store::{Result, StoreError},
    Store,
};

const GENERATED_IMAGE_MAX_BYTES: usize = 16 * 1024 * 1024;
const CHUNK_BYTES: u32 = 256 * 1024;

pub(crate) struct PreparedArtifact {
    pub reference: ArtifactRef,
    pub bytes: Vec<u8>,
}

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::Invalid(message.into())
}

fn deterministic_attachment_id(owner_id: Uuid, index: usize, sha256: &str) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"polaris-user-attachment-v1:");
    hash.update(owner_id.as_bytes());
    hash.update((index as u64).to_be_bytes());
    hash.update(sha256.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn sanitize_disk_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "attachment".to_owned()
    } else {
        cleaned
    }
}

impl Store {
    pub(crate) fn artifact_staging(&self, task: TaskId, round: Uuid) -> PathBuf {
        self.credentials_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("artifact-staging")
            .join(task.to_string())
            .join(round.to_string())
    }

    pub(crate) fn user_attachments_dir(&self, task: TaskId) -> PathBuf {
        self.credentials_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("user-attachments")
            .join(task.to_string())
    }

    /// Return one bounded chunk for an authenticated client. The lookup is
    /// task-scoped and can access only files already committed to a message or task.
    pub async fn artifact_chunk(
        &self,
        task: TaskId,
        id: Uuid,
        offset: u32,
    ) -> Result<(String, bool)> {
        let task_str = task.to_string();
        let id_str = id.to_string();
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT length(b.content), substr(b.content, ?, ?)
             FROM (
                 SELECT sha256 FROM chat_artifacts WHERE task_id=? AND id=?
                 UNION ALL
                 SELECT sha256 FROM task_initial_artifacts WHERE task_id=? AND id=?
             ) a
             JOIN artifact_blobs b ON b.sha256 = a.sha256
             LIMIT 1",
        )
        .bind(i64::from(offset) + 1)
        .bind(i64::from(CHUNK_BYTES))
        .bind(&task_str)
        .bind(&id_str)
        .bind(&task_str)
        .bind(&id_str)
        .fetch_optional(&self.pool)
        .await?;
        let (length, chunk) = row.ok_or_else(|| StoreError::NotFound("artifact".into()))?;
        if length == 0 && offset == 0 {
            return Ok((String::new(), true));
        }
        if i64::from(offset) >= length {
            return Err(invalid("Invalid artifact chunk offset"));
        }
        Ok((
            STANDARD.encode(&chunk),
            i64::from(offset) + chunk.len() as i64 == length,
        ))
    }

    /// Materialize user-attached files into a task-scoped read-only directory on disk
    /// so both native and external agents can inspect them without touching the Git workspace.
    pub(crate) async fn materialize_user_artifacts(
        &self,
        task: TaskId,
        artifacts: &[ArtifactRef],
    ) -> Result<Vec<(ArtifactRef, PathBuf)>> {
        if artifacts.is_empty() {
            return Ok(Vec::new());
        }
        let base_dir = self.user_attachments_dir(task);
        let mut materialized = Vec::with_capacity(artifacts.len());
        for artifact in artifacts {
            let safe_name = sanitize_disk_filename(&artifact.name);
            let dir = base_dir.join(artifact.id.to_string());
            let path = dir.join(&safe_name);
            if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
                let bytes: Option<Vec<u8>> =
                    sqlx::query_scalar("SELECT content FROM artifact_blobs WHERE sha256=?")
                        .bind(&artifact.sha256)
                        .fetch_optional(&self.pool)
                        .await?;
                let Some(bytes) = bytes else {
                    tracing::warn!(
                        task_id = %task,
                        artifact_id = %artifact.id,
                        sha256 = %artifact.sha256,
                        name = %artifact.name,
                        "Skipping user artifact with missing blob"
                    );
                    continue;
                };
                let write_dir = dir.clone();
                let write_path = path.clone();
                tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                    use std::io::Write;
                    std::fs::create_dir_all(&write_dir)?;
                    if write_path.exists() {
                        return Ok(());
                    }
                    let tmp = write_dir.join(format!(".{}.tmp", Uuid::new_v4()));
                    let res = (|| -> std::io::Result<()> {
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&tmp)?;
                        file.write_all(&bytes)?;
                        file.sync_all()?;
                        match std::fs::hard_link(&tmp, &write_path) {
                            Ok(()) => Ok(()),
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                            Err(_) => std::fs::rename(&tmp, &write_path),
                        }
                    })();
                    let _ = std::fs::remove_file(&tmp);
                    res
                })
                .await
                .map_err(|e| invalid(e.to_string()))?
                .map_err(|e| invalid(format!("Could not materialize attachment: {e}")))?;
            }
            materialized.push((artifact.clone(), path));
        }
        Ok(materialized)
    }
}

fn extension_mime(ext: &str) -> &'static str {
    match ext {
        "html" | "htm" => "text/html",
        "svg" => "image/svg+xml",
        "md" | "markdown" => "text/markdown",
        "pdf" => "application/pdf",
        "css" => "text/css",
        "js" | "mjs" | "cjs" => "text/javascript",
        "json" => "application/json",
        "csv" => "text/csv",
        "xml" => "application/xml",
        "yaml" | "yml" => "text/yaml",
        "txt" | "log" | "ts" | "tsx" | "jsx" | "rs" | "py" | "sh" | "bash" | "zsh" | "toml"
        | "sql" | "svelte" | "go" | "java" | "c" | "cpp" | "h" | "hpp" | "diff" | "patch" => {
            "text/plain"
        }
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn decode_bounded_raster_image(bytes: &[u8], format: image::ImageFormat) -> bool {
    if image::guess_format(bytes).ok() != Some(format) {
        return false;
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().is_ok()
}

fn infer_user_file_mime(name: &str, bytes: &[u8]) -> String {
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let expected = match ext.as_str() {
        "png" => Some(image::ImageFormat::Png),
        "jpg" | "jpeg" => Some(image::ImageFormat::Jpeg),
        "webp" => Some(image::ImageFormat::WebP),
        _ => None,
    };
    if let Some(format) = expected {
        if decode_bounded_raster_image(bytes, format) {
            return format.to_mime_type().to_owned();
        }
        return "application/octet-stream".to_owned();
    }
    extension_mime(&ext).to_owned()
}

pub(crate) fn prepare_user_files(
    owner_id: Uuid,
    images: &[ImageAttachment],
    files: &[UserFileAttachment],
) -> Result<Vec<PreparedArtifact>> {
    let decoded = validate_user_attachments(images, files).map_err(invalid)?;
    let mut prepared = Vec::with_capacity(decoded.len());
    for (idx, (name, bytes)) in decoded.into_iter().enumerate() {
        let size_bytes = u32::try_from(bytes.len())
            .map_err(|_| invalid("Attachment size exceeds maximum supported limit"))?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        let reference = ArtifactRef {
            id: deterministic_attachment_id(owner_id, idx, &sha256),
            mime: infer_user_file_mime(&name, &bytes),
            name,
            size_bytes,
            sha256,
        };
        prepared.push(PreparedArtifact { reference, bytes });
    }
    Ok(prepared)
}

fn mime(name: &str, bytes: &[u8]) -> Result<String> {
    let ext = Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let expected = match ext.as_str() {
        "png" => Some(image::ImageFormat::Png),
        "jpg" | "jpeg" => Some(image::ImageFormat::Jpeg),
        "webp" => Some(image::ImageFormat::WebP),
        _ => None,
    };
    if let Some(format) = expected {
        if image::guess_format(bytes).ok() != Some(format) {
            return Err(invalid(format!(
                "Attachment {name} image format does not match its extension"
            )));
        }
        if !decode_bounded_raster_image(bytes, format) {
            return Err(invalid(format!(
                "Attachment {name} is not a decodable image or exceeds image bounds"
            )));
        }
        return Ok(format.to_mime_type().to_owned());
    }
    // Only decoded raster formats render inline in the core app. Active
    // formats (HTML/SVG) are isolated by preview plugins and downloaded as bytes.
    Ok(extension_mime(&ext).to_owned())
}

fn prepare(
    workspace: &Path,
    staging: &Path,
    files: &[String],
    limits: FileSettings,
) -> Result<Vec<PreparedArtifact>> {
    let max_files = limits.max_files as usize;
    let max_file_bytes = limits.max_file_bytes();
    let max_total_bytes = limits.max_total_bytes();
    if files.is_empty() || files.len() > max_files {
        return Err(invalid(format!(
            "Each delivery must include between 1 and {max_files} files"
        )));
    }
    let workspace = workspace
        .canonicalize()
        .map_err(|e| invalid(format!("Workspace unavailable: {e}")))?;
    let staging = staging.canonicalize().ok();
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut result = Vec::new();
    for file in files {
        let requested = Path::new(file);
        let requested = if requested.is_absolute() {
            requested.to_owned()
        } else {
            workspace.join(requested)
        };
        let path = requested
            .canonicalize()
            .map_err(|_| invalid(format!("Attachment does not exist: {file}")))?;
        if !path.starts_with(&workspace)
            && !staging.as_ref().is_some_and(|dir| path.starts_with(dir))
        {
            return Err(invalid(
                "Attachments must reside in the workspace or current turn output directory",
            ));
        }
        if !seen.insert(path.clone()) {
            return Err(invalid("Duplicate attachments are not allowed"));
        }
        let name = requested
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| {
                !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control)
            })
            .ok_or_else(|| invalid("Invalid attachment filename"))?
            .to_owned();
        let metadata =
            std::fs::metadata(&path).map_err(|_| invalid("Could not read attachment metadata"))?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > max_file_bytes as u64 {
            return Err(invalid(format!(
                "Attachment {name} must be a non-empty regular file up to {} MiB",
                limits.max_file_mib
            )));
        }
        let mut input = std::fs::File::open(&path)
            .map_err(|_| invalid(format!("Could not read attachment {name}")))?;
        if !input
            .metadata()
            .map_err(|_| invalid("Could not read attachment metadata"))?
            .is_file()
        {
            return Err(invalid("Attachment must be a regular file"));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        (&mut input)
            .take(max_file_bytes as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid(format!("Failed to read attachment {name}")))?;
        total += bytes.len();
        if bytes.is_empty() || bytes.len() > max_file_bytes || total > max_total_bytes {
            return Err(invalid(format!(
                "Attachment size limit exceeded: {} MiB per file, {} MiB total",
                limits.max_file_mib, limits.max_total_mib
            )));
        }
        let reference = ArtifactRef {
            id: Uuid::new_v4(),
            mime: mime(&name, &bytes)?,
            name,
            size_bytes: bytes.len() as u32,
            sha256: format!("{:x}", Sha256::digest(&bytes)),
        };
        result.push(PreparedArtifact { reference, bytes });
    }
    Ok(result)
}

pub(crate) async fn prepare_artifacts(
    workspace: PathBuf,
    staging: PathBuf,
    files: Vec<String>,
    limits: FileSettings,
) -> Result<Vec<PreparedArtifact>> {
    tokio::task::spawn_blocking(move || prepare(&workspace, &staging, &files, limits))
        .await
        .map_err(|e| invalid(e.to_string()))?
}

/// Materialize the provider result only in the current round's output area.
pub(crate) async fn save_generated_png(
    staging: PathBuf,
    filename: String,
    data: String,
) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        if data.len() > GENERATED_IMAGE_MAX_BYTES.div_ceil(3) * 4 {
            return Err(invalid("Generated image exceeds 16 MiB"));
        }
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| invalid("Generated image Base64 is invalid"))?;
        if bytes.is_empty()
            || bytes.len() > GENERATED_IMAGE_MAX_BYTES
            || mime(&filename, &bytes)? != "image/png"
        {
            return Err(invalid("Image generation did not return a valid PNG"));
        }
        std::fs::create_dir_all(&staging).map_err(|e| invalid(e.to_string()))?;
        let path = staging.join(&filename);
        // Publish complete bytes atomically, with no overwrite of prior results.
        let temporary = staging.join(format!(".{}.tmp", Uuid::new_v4()));
        let result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::hard_link(&temporary, &path)?;
            Ok(())
        })();
        let _ = std::fs::remove_file(temporary);
        result.map_err(|e| invalid(e.to_string()))?;
        Ok(path)
    })
    .await
    .map_err(|error| invalid(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_content_and_rejects_paths_outside_authorized_roots() {
        let work = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let path = stage.path().join("concept.png");
        let bytes = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
            .unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let limits = FileSettings::default();
        let result = prepare(
            work.path(),
            stage.path(),
            &[path.to_string_lossy().into()],
            limits,
        )
        .unwrap();
        assert_eq!(result[0].reference.mime, "image/png");
        assert_eq!(result[0].bytes, bytes);
        let outside = other.path().join("private.txt");
        std::fs::write(&outside, "private").unwrap();
        assert!(prepare(
            work.path(),
            stage.path(),
            &[outside.to_string_lossy().into()],
            limits
        )
        .is_err());
        std::fs::write(&path, "not a png").unwrap();
        assert!(prepare(
            work.path(),
            stage.path(),
            &[path.to_string_lossy().into()],
            limits
        )
        .is_err());
        #[cfg(unix)]
        {
            let alias = stage.path().join("alias.txt");
            std::os::unix::fs::symlink(&outside, &alias).unwrap();
            assert!(prepare(
                work.path(),
                stage.path(),
                &[alias.to_string_lossy().into()],
                limits
            )
            .is_err());
        }
    }

    #[test]
    fn maps_rich_preview_mime_types_and_enforces_configured_limits() {
        let work = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir().unwrap();
        let cases = [
            ("preview.html", "text/html"),
            ("diagram.svg", "image/svg+xml"),
            ("notes.md", "text/markdown"),
            ("styles.css", "text/css"),
            ("app.js", "text/javascript"),
            ("data.json", "application/json"),
            ("table.csv", "text/csv"),
            ("doc.pdf", "application/pdf"),
            ("config.yaml", "text/yaml"),
            ("manifest.xml", "application/xml"),
        ];
        let mut paths = Vec::new();
        for (name, _) in cases {
            let p = stage.path().join(name);
            std::fs::write(&p, "content").unwrap();
            paths.push(p.to_string_lossy().into_owned());
        }
        let prepared = prepare(work.path(), stage.path(), &paths, FileSettings::default()).unwrap();
        for (artifact, (_, expected_mime)) in prepared.iter().zip(cases) {
            assert_eq!(artifact.reference.mime, expected_mime);
        }

        let tighter = FileSettings {
            max_files: 2,
            ..FileSettings::default()
        };
        assert!(prepare(work.path(), stage.path(), &paths[..3], tighter).is_err());
    }

    #[tokio::test]
    async fn user_file_attachments_persist_materialize_surface_in_guidance_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("state.db")).await.unwrap();
        let request_id = TaskId::new();
        let pdf = UserFileAttachment {
            name: "spec.pdf".into(),
            data: STANDARD.encode(b"%PDF-1.7 hello"),
        };
        let empty = UserFileAttachment {
            name: ".gitkeep".into(),
            data: String::new(),
        };
        let digest = crate::store::InitialImages::Pasted(&[])
            .digest_with_files("start-with-files", &[pdf.clone(), empty.clone()]);
        let task_id = store
            .create_submitted_task_with_attachments(
                request_id,
                &digest,
                String::new(),
                &workspace.path().display().to_string(),
                false,
                false,
                polaris_core::TaskStatus::Pending,
                crate::store::InitialImages::Pasted(&[]),
                &[pdf.clone(), empty.clone()],
                None,
            )
            .await
            .unwrap();

        let initial = store.initial_artifacts(task_id).await.unwrap();
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].name, "spec.pdf");
        assert_eq!(initial[0].mime, "application/pdf");
        assert_eq!(initial[1].name, ".gitkeep");
        assert_eq!(initial[1].size_bytes, 0);

        let (chunk, eof) = store.artifact_chunk(task_id, initial[0].id, 0).await.unwrap();
        assert!(eof);
        assert_eq!(STANDARD.decode(chunk).unwrap(), b"%PDF-1.7 hello");

        let (empty_chunk, empty_eof) = store.artifact_chunk(task_id, initial[1].id, 0).await.unwrap();
        assert!(empty_eof);
        assert!(empty_chunk.is_empty());

        // Materialization + read-only path boundary check
        let materialized = store.materialize_user_artifacts(task_id, &initial).await.unwrap();
        assert_eq!(materialized.len(), 2);
        let pdf_path = &materialized[0].1;
        assert_eq!(std::fs::read(pdf_path).unwrap(), b"%PDF-1.7 hello");
        let root = store.user_attachments_dir(task_id);
        assert!(crate::executor::resolve_user_attachment_path(&root, &pdf_path.display().to_string()).is_ok());
        assert!(crate::executor::resolve_user_attachment_path(&root, "/etc/hosts").is_err());

        // Follow-up file-only message + idempotency + conflict detection + prepare_guidance
        let root_agent = store.agents(task_id).await.unwrap()[0].id;
        let msg_id = Uuid::new_v4();
        let csv = UserFileAttachment {
            name: "metrics.csv".into(),
            data: STANDARD.encode(b"a,b\n1,2\n"),
        };
        let sent = store
            .submit_user_message(crate::chat::UserMessage {
                task: task_id,
                id: msg_id,
                content: String::new(),
                recipients: vec![],
                broadcast: false,
                confirmation: None,
                private: false,
                quote: None,
                images: vec![],
                files: vec![csv.clone()],
            })
            .await
            .unwrap();
        assert_eq!(sent.artifacts.len(), 1);
        assert_eq!(sent.artifacts[0].name, "metrics.csv");
        assert_eq!(sent.artifacts[0].mime, "text/csv");

        // Idempotent replay succeeds
        let replayed = store
            .submit_user_message(crate::chat::UserMessage {
                task: task_id,
                id: msg_id,
                content: String::new(),
                recipients: vec![],
                broadcast: false,
                confirmation: None,
                private: false,
                quote: None,
                images: vec![],
                files: vec![csv],
            })
            .await
            .unwrap();
        assert_eq!(replayed.artifacts, sent.artifacts);

        // Conflicting files for the same message_id fail
        let other = UserFileAttachment {
            name: "other.txt".into(),
            data: STANDARD.encode(b"different"),
        };
        assert!(store
            .submit_user_message(crate::chat::UserMessage {
                task: task_id,
                id: msg_id,
                content: String::new(),
                recipients: vec![],
                broadcast: false,
                confirmation: None,
                private: false,
                quote: None,
                images: vec![],
                files: vec![other],
            })
            .await
            .is_err());

        // prepare_guidance surfaces both initial and follow-up attached files with disk paths
        let mut req = crate::llm::LlmRequest {
            model: crate::llm::ModelId::from("test"),
            system: None,
            messages: vec![crate::llm::Message {
                role: crate::llm::Role::User,
                content: "Check these files".into(),
                images: vec![],
            }],
            max_tokens: None,
            temperature: None,
            prompt_cache_key: None,
            tools: Vec::new(),
            replay: None,
            context_items: Vec::new(),
        };
        let mut staged = std::collections::BTreeMap::new();
        crate::chat::prepare_guidance(&store, task_id, root_agent, &mut req, None, &mut staged)
            .await
            .unwrap();
        assert!(req.messages[0].content.contains("spec.pdf"));
        let pdf_path_json = serde_json::to_string(&pdf_path.display().to_string()).unwrap();
        assert!(req.messages[0].content.contains(&pdf_path_json));
        assert!(req.messages.iter().skip(1).any(|m| {
            m.content.contains("attached_files") && m.content.contains("metrics.csv")
        }));

        // Deleting task removes user-attachments directory and unreferenced blobs
        store
            .set_task_status(task_id, polaris_core::TaskStatus::Succeeded)
            .await
            .unwrap();
        store.delete_task(task_id).await.unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn infer_user_file_mime_validates_raster_images_with_limits() {
        let valid_png = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
            .unwrap();
        assert_eq!(infer_user_file_mime("ok.png", &valid_png), "image/png");

        // Corrupt PNG with valid magic bytes must fall back to application/octet-stream.
        let mut truncated_png = valid_png[..16].to_vec();
        assert_eq!(
            infer_user_file_mime("truncated.png", &truncated_png),
            "application/octet-stream"
        );

        // PNG header declaring 16384x16384 (exceeding 8192x8192 limit) must fall back.
        let mut bomb_png = valid_png.clone();
        bomb_png[16..20].copy_from_slice(&16384u32.to_be_bytes());
        bomb_png[20..24].copy_from_slice(&16384u32.to_be_bytes());
        assert_eq!(
            infer_user_file_mime("bomb.png", &bomb_png),
            "application/octet-stream"
        );
        // Keep truncated_png mutable borrow warning-free
        truncated_png.clear();
    }

    #[tokio::test]
    async fn materialize_user_artifacts_skips_missing_blob_without_dangling_path() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("polaris.db")).await.unwrap();

        let existing_file = UserFileAttachment {
            name: "keep.txt".into(),
            data: STANDARD.encode(b"present"),
        };
        let missing_file = UserFileAttachment {
            name: "gone.txt".into(),
            data: STANDARD.encode(b"will-be-deleted"),
        };
        let files = [existing_file, missing_file];
        let digest = crate::store::InitialImages::Pasted(&[])
            .digest_with_files("Check missing blob handling", &files);
        let task_id = store
            .create_submitted_task_with_attachments(
                TaskId::new(),
                &digest,
                "Check missing blob handling".into(),
                &workspace.path().display().to_string(),
                false,
                false,
                polaris_core::TaskStatus::Pending,
                crate::store::InitialImages::Pasted(&[]),
                &files,
                None,
            )
            .await
            .unwrap();
        let mut artifacts = store.initial_artifacts(task_id).await.unwrap();
        assert_eq!(artifacts.len(), 2);

        // Simulate a missing blob row for the second artifact (e.g. corrupt/pruned storage).
        let gone = artifacts.iter_mut().find(|a| a.name == "gone.txt").unwrap();
        gone.sha256 = "0".repeat(64);

        let materialized = store
            .materialize_user_artifacts(task_id, &artifacts)
            .await
            .unwrap();
        assert_eq!(materialized.len(), 1);
        assert_eq!(materialized[0].0.name, "keep.txt");
        assert!(materialized[0].1.exists());
    }
}
