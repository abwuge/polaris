//! User-visible immutable files. Only explicitly selected task/workspace files
//! become attachments; clients can never request arbitrary host paths.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use polaris_core::{ArtifactRef, FileSettings, TaskId};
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

impl Store {
    pub(crate) fn artifact_staging(&self, task: TaskId, round: Uuid) -> PathBuf {
        self.credentials_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("artifact-staging")
            .join(task.to_string())
            .join(round.to_string())
    }

    /// Return one bounded chunk for an authenticated client. The lookup is
    /// task-scoped and can access only files already committed to a message.
    pub async fn artifact_chunk(
        &self,
        task: TaskId,
        id: Uuid,
        offset: u32,
    ) -> Result<(String, bool)> {
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT length(b.content), substr(b.content, ?, ?)
             FROM chat_artifacts a
             JOIN artifact_blobs b ON b.sha256 = a.sha256
             WHERE a.task_id=? AND a.id=?",
        )
        .bind(i64::from(offset) + 1)
        .bind(i64::from(CHUNK_BYTES))
        .bind(task.to_string())
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let (length, chunk) = row.ok_or_else(|| StoreError::NotFound("artifact".into()))?;
        if i64::from(offset) >= length {
            return Err(invalid("Invalid artifact chunk offset"));
        }
        Ok((
            STANDARD.encode(&chunk),
            i64::from(offset) + chunk.len() as i64 == length,
        ))
    }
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
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|_| {
            invalid(format!(
                "Attachment {name} is not a decodable image or exceeds image bounds"
            ))
        })?;
        return Ok(format.to_mime_type().to_owned());
    }
    // Only decoded raster formats render inline in the core app. Active
    // formats (HTML/SVG) are isolated by preview plugins and downloaded as bytes.
    Ok(match ext.as_str() {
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
    .to_owned())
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
}
