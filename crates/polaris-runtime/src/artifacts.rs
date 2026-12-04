//! User-visible immutable files. Only explicitly selected task/workspace files
//! become attachments; clients can never request arbitrary host paths.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use polaris_core::{ArtifactRef, TaskId};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, io::Read, path::{Path, PathBuf}};
use uuid::Uuid;

use crate::{Store, store::{Result, StoreError}};

const MAX_FILES: usize = 8;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;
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
        self.credentials_dir.parent().unwrap_or_else(|| Path::new("."))
            .join("artifact-staging").join(task.to_string()).join(round.to_string())
    }

    /// Return one bounded chunk for an authenticated client. The lookup is
    /// task-scoped and can access only files already committed to a message.
    pub async fn artifact_chunk(&self, task: TaskId, id: Uuid, offset: u32) -> Result<(String, bool)> {
        let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT length(content), substr(content, ?, ?) FROM chat_artifacts WHERE task_id=? AND id=?"
        ).bind(i64::from(offset) + 1).bind(i64::from(CHUNK_BYTES))
            .bind(task.to_string()).bind(id.to_string()).fetch_optional(&self.pool).await?;
        let (length, chunk) = row.ok_or_else(|| StoreError::NotFound("artifact".into()))?;
        if i64::from(offset) >= length {
            return Err(invalid("附件读取位置无效"));
        }
        Ok((STANDARD.encode(&chunk), i64::from(offset) + chunk.len() as i64 == length))
    }
}

fn mime(name: &str, bytes: &[u8]) -> Result<String> {
    let ext = Path::new(name).extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase();
    let expected = match ext.as_str() {
        "png" => Some(image::ImageFormat::Png),
        "jpg" | "jpeg" => Some(image::ImageFormat::Jpeg),
        "webp" => Some(image::ImageFormat::WebP),
        _ => None,
    };
    if let Some(format) = expected {
        if image::guess_format(bytes).ok() != Some(format) {
            return Err(invalid(format!("附件 {name} 的图片格式与扩展名不符")));
        }
        let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().map_err(|_| invalid(format!("附件 {name} 不是可解码的图片或图片过大")))?;
        return Ok(format.to_mime_type().to_owned());
    }
    // Only decoded raster formats are displayed inline. SVG/HTML and
    // arbitrary files are downloadable bytes, not active browser content.
    Ok(match ext.as_str() {
        "pdf" => "application/pdf",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }.to_owned())
}

fn prepare(workspace: &Path, staging: &Path, files: &[String]) -> Result<Vec<PreparedArtifact>> {
    if files.is_empty() || files.len() > MAX_FILES {
        return Err(invalid("每次交付需要选择 1 至 8 个附件"));
    }
    let workspace = workspace.canonicalize().map_err(|e| invalid(format!("工作区不可用：{e}")))?;
    let staging = staging.canonicalize().ok();
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut result = Vec::new();
    for file in files {
        let requested = Path::new(file);
        let requested = if requested.is_absolute() { requested.to_owned() } else { workspace.join(requested) };
        let path = requested.canonicalize().map_err(|_| invalid(format!("附件不存在：{file}")))?;
        if !path.starts_with(&workspace) && !staging.as_ref().is_some_and(|dir| path.starts_with(dir)) {
            return Err(invalid("附件必须位于当前工作区或本轮交付目录"));
        }
        if !seen.insert(path.clone()) {
            return Err(invalid("附件不能重复"));
        }
        let name = requested.file_name().and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && name.len() <= 255 && !name.chars().any(char::is_control))
            .ok_or_else(|| invalid("附件文件名无效"))?.to_owned();
        let metadata = std::fs::metadata(&path).map_err(|_| invalid("无法读取附件属性"))?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_FILE_BYTES as u64 {
            return Err(invalid(format!("附件 {name} 必须为非空常规文件且不超过 16 MiB")));
        }
        let mut input = std::fs::File::open(&path).map_err(|_| invalid(format!("无法读取附件 {name}")))?;
        if !input.metadata().map_err(|_| invalid("无法读取附件属性"))?.is_file() {
            return Err(invalid("附件必须为常规文件"));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        (&mut input).take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes)
            .map_err(|_| invalid(format!("读取附件 {name} 失败")))?;
        total += bytes.len();
        if bytes.is_empty() || bytes.len() > MAX_FILE_BYTES || total > MAX_TOTAL_BYTES {
            return Err(invalid("附件大小超限：单文件 16 MiB，合计 32 MiB"));
        }
        let reference = ArtifactRef {
            id: Uuid::new_v4(), mime: mime(&name, &bytes)?, name,
            size_bytes: bytes.len() as u32, sha256: format!("{:x}", Sha256::digest(&bytes)),
        };
        result.push(PreparedArtifact { reference, bytes });
    }
    Ok(result)
}

pub(crate) async fn prepare_artifacts(workspace: PathBuf, staging: PathBuf, files: Vec<String>) -> Result<Vec<PreparedArtifact>> {
    tokio::task::spawn_blocking(move || prepare(&workspace, &staging, &files)).await
        .map_err(|e| invalid(e.to_string()))?
}

/// Materialize the provider result only in the current round's output area.
pub(crate) async fn save_generated_png(staging: PathBuf, filename: String, data: String) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        if data.len() > MAX_FILE_BYTES.div_ceil(3) * 4 {
            return Err(invalid("图像生成结果超过 16 MiB"));
        }
        let bytes = STANDARD.decode(data).map_err(|_| invalid("图像生成结果的 Base64 无效"))?;
        if bytes.is_empty() || bytes.len() > MAX_FILE_BYTES || mime(&filename, &bytes)? != "image/png" {
            return Err(invalid("图像生成未返回有效 PNG"));
        }
        std::fs::create_dir_all(&staging).map_err(|e| invalid(e.to_string()))?;
        let path = staging.join(&filename);
        // Publish complete bytes atomically, with no overwrite of prior results.
        let temporary = staging.join(format!(".{}.tmp", Uuid::new_v4()));
        let result = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::hard_link(&temporary, &path)?;
            Ok(())
        })();
        let _ = std::fs::remove_file(temporary);
        result.map_err(|e| invalid(e.to_string()))?;
        Ok(path)
    }).await.map_err(|error| invalid(error.to_string()))?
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
        let bytes = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC").unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let result = prepare(work.path(), stage.path(), &[path.to_string_lossy().into()]).unwrap();
        assert_eq!(result[0].reference.mime, "image/png");
        assert_eq!(result[0].bytes, bytes);
        let outside = other.path().join("private.txt");
        std::fs::write(&outside, "private").unwrap();
        assert!(prepare(work.path(), stage.path(), &[outside.to_string_lossy().into()]).is_err());
        std::fs::write(&path, "not a png").unwrap();
        assert!(prepare(work.path(), stage.path(), &[path.to_string_lossy().into()]).is_err());
        #[cfg(unix)] {
            let alias = stage.path().join("alias.txt");
            std::os::unix::fs::symlink(&outside, &alias).unwrap();
            assert!(prepare(work.path(), stage.path(), &[alias.to_string_lossy().into()]).is_err());
        }
    }
}
