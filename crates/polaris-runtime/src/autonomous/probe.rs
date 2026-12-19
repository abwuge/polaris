//! Read-only, bounded multi-workspace reconnaissance for the global autonomous patrol brain.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const DEFAULT_MAX_BYTES: usize = 8 * 1024;
const HARD_MAX_BYTES: usize = 16 * 1024;
const MAX_OVERVIEW_ENTRIES: usize = 40;
const MAX_STATUS_LINES: usize = 30;
const MAX_SEARCH_FILE_BYTES: u64 = 512 * 1024;
const GIT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceProbeMode {
    #[default]
    Overview,
    List,
    Search,
    Read,
}

#[derive(Debug, Clone)]
pub struct WorkspaceProbeRequest {
    pub workspace: String,
    pub mode: WorkspaceProbeMode,
    pub path: Option<String>,
    pub pattern: Option<String>,
    pub offset: usize,
    pub max_bytes: Option<usize>,
}

pub async fn probe_workspace(req: WorkspaceProbeRequest) -> std::result::Result<Value, String> {
    let raw_ws = req.workspace.trim();
    if raw_ws.is_empty() {
        return Err("workspace 路径不能为空".into());
    }
    let ws_path = Path::new(raw_ws);
    if !ws_path.is_absolute() {
        return Err("workspace 必须是绝对目录路径".into());
    }
    let canonical_ws = tokio::fs::canonicalize(ws_path)
        .await
        .map_err(|e| format!("无法访问工作区目录 `{raw_ws}`: {e}"))?;
    if !canonical_ws.is_dir() {
        return Err(format!("`{raw_ws}` 不是有效目录"));
    }

    let limit = req
        .max_bytes
        .unwrap_or(DEFAULT_MAX_BYTES)
        .clamp(256, HARD_MAX_BYTES);

    match req.mode {
        WorkspaceProbeMode::Overview => probe_overview(canonical_ws).await,
        WorkspaceProbeMode::List => {
            let target = resolve_inside(&canonical_ws, req.path.as_deref())?;
            let offset = req.offset;
            tokio::task::spawn_blocking(move || probe_list(&canonical_ws, &target, offset, limit))
                .await
                .map_err(|e| format!("目录列表任务失败: {e}"))?
        }
        WorkspaceProbeMode::Search => {
            let pattern = req
                .pattern
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .ok_or_else(|| "search 模式需要非空 pattern".to_owned())?
                .to_owned();
            let target = resolve_inside(&canonical_ws, req.path.as_deref())?;
            let offset = req.offset;
            tokio::task::spawn_blocking(move || {
                probe_search(&canonical_ws, &target, &pattern, offset, limit)
            })
            .await
            .map_err(|e| format!("搜索任务失败: {e}"))?
        }
        WorkspaceProbeMode::Read => {
            let rel = req
                .path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty() && *p != ".")
                .ok_or_else(|| "read 模式需要提供相对文件路径 path".to_owned())?;
            let target = resolve_inside(&canonical_ws, Some(rel))?;
            let offset = req.offset;
            tokio::task::spawn_blocking(move || probe_read(&canonical_ws, &target, offset, limit))
                .await
                .map_err(|e| format!("读取文件任务失败: {e}"))?
        }
    }
}

fn resolve_inside(canonical_root: &Path, relative: Option<&str>) -> std::result::Result<PathBuf, String> {
    let rel = relative.map(str::trim).filter(|s| !s.is_empty()).unwrap_or(".");
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err("path 必须为相对工作区的路径".into());
    }
    for comp in rel_path.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err("path 不能越出目标工作区".into());
        }
    }
    let joined = canonical_root.join(rel_path);
    let canonical = std::fs::canonicalize(&joined)
        .map_err(|e| format!("无法访问路径 `{rel}`: {e}"))?;
    if !canonical.starts_with(canonical_root) {
        return Err("符号链接目标越出工作区边界".into());
    }
    Ok(canonical)
}

async fn run_git(dir: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut cmd = tokio::process::Command::new("git");
    // A background status check must not refresh or lock a foreground index.
    cmd.kill_on_drop(true)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = tokio::time::timeout(GIT_PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim_end().to_owned();
    Some((output.status.success(), stdout))
}

async fn probe_overview(canonical_ws: PathBuf) -> std::result::Result<Value, String> {
    let ws_for_entries = canonical_ws.clone();
    let (entries, total_entries) = tokio::task::spawn_blocking(move || {
        list_dir_entries(&ws_for_entries)
    })
    .await
    .map_err(|e| format!("读取工作区根目录失败: {e}"))??;

    let truncated_entries = entries.len() > MAX_OVERVIEW_ENTRIES;
    let top_entries: Vec<String> = entries.into_iter().take(MAX_OVERVIEW_ENTRIES).collect();

    let git_toplevel = run_git(&canonical_ws, &["rev-parse", "--show-toplevel"])
        .await
        .and_then(|(ok, out)| (ok && !out.is_empty()).then_some(out));

    let git_info = if let Some(raw_top) = git_toplevel {
        let canonical_top = tokio::fs::canonicalize(&raw_top)
            .await
            .unwrap_or_else(|_| PathBuf::from(&raw_top));
        let is_repo_root = canonical_top == canonical_ws;
        let git_ignored = if is_repo_root {
            false
        } else {
            run_git(
                &canonical_top,
                &["check-ignore", "-q", &canonical_ws.to_string_lossy()],
            )
            .await
            .is_some_and(|(ok, _)| ok)
        };
        let branch = run_git(&canonical_ws, &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .and_then(|(ok, out)| (ok && !out.is_empty()).then_some(out));
        let status_raw = run_git(&canonical_ws, &["status", "-sb"])
            .await
            .and_then(|(ok, out)| ok.then_some(out))
            .unwrap_or_default();
        let status_lines: Vec<&str> = status_raw.lines().collect();
        let git_dirty = status_lines.len() > 1;
        let status_excerpt = status_lines
            .iter()
            .take(MAX_STATUS_LINES)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        let commits: Vec<String> = run_git(&canonical_ws, &["log", "-n", "8", "--oneline"])
            .await
            .and_then(|(ok, out)| ok.then_some(out))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        json!({
            "is_git_repo": true,
            "git_toplevel": canonical_top.to_string_lossy(),
            "is_repo_root": is_repo_root,
            "git_ignored": git_ignored,
            "branch": branch,
            "dirty": git_dirty,
            "status_excerpt": status_excerpt,
            "status_truncated": status_lines.len() > MAX_STATUS_LINES,
            "recent_commits": commits,
        })
    } else {
        json!({
            "is_git_repo": false,
            "is_repo_root": false,
            "git_ignored": false,
        })
    };

    Ok(json!({
        "mode": "overview",
        "workspace": canonical_ws.to_string_lossy(),
        "git": git_info,
        "top_entries": top_entries,
        "total_entries": total_entries,
        "entries_truncated": truncated_entries,
    }))
}

fn list_dir_entries(dir: &Path) -> std::result::Result<(Vec<String>, usize), String> {
    if !dir.is_dir() {
        return Err("目标路径不是目录".into());
    }
    let mut entries = Vec::new();
    let rd = std::fs::read_dir(dir).map_err(|e| format!("读取目录失败: {e}"))?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        entries.push(if is_dir { format!("{name}/") } else { name });
    }
    entries.sort();
    let total = entries.len();
    Ok((entries, total))
}

fn probe_list(
    canonical_ws: &Path,
    target: &Path,
    offset: usize,
    limit: usize,
) -> std::result::Result<Value, String> {
    let (all_entries, total) = list_dir_entries(target)?;
    let mut entries = Vec::new();
    let mut used = 0usize;
    let mut next_offset = offset;
    for entry in all_entries.iter().skip(offset) {
        let add_len = entry.len() + 2;
        if !entries.is_empty() && used + add_len > limit {
            break;
        }
        used += add_len;
        entries.push(entry.clone());
        next_offset += 1;
    }
    let rel = target
        .strip_prefix(canonical_ws)
        .ok()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".into());
    Ok(json!({
        "mode": "list",
        "workspace": canonical_ws.to_string_lossy(),
        "path": rel,
        "entries": entries,
        "total_entries": total,
        "next_offset": (next_offset < total).then_some(next_offset),
    }))
}

fn probe_search(
    canonical_ws: &Path,
    target: &Path,
    pattern: &str,
    offset: usize,
    limit: usize,
) -> std::result::Result<Value, String> {
    let mut matches = Vec::new();
    let mut matched_total = 0usize;
    let mut used = 0usize;
    let mut truncated = false;

    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|entry| entry.file_name() != ".git");

    for entry in builder.build().flatten() {
        let path = entry.path();
        if path == target {
            continue;
        }
        let rel = path
            .strip_prefix(canonical_ws)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");

        if rel.contains(pattern) {
            if matched_total >= offset {
                let line = format!("path:{rel}");
                if !matches.is_empty() && used + line.len() + 1 > limit {
                    truncated = true;
                    break;
                }
                used += line.len() + 1;
                matches.push(line);
            }
            matched_total += 1;
        }

        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if entry
            .metadata()
            .map(|m| m.len() > MAX_SEARCH_FILE_BYTES)
            .unwrap_or(true)
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        for (idx, raw_line) in text.lines().enumerate() {
            if !raw_line.contains(pattern) {
                continue;
            }
            if matched_total >= offset {
                let mut snippet: String = raw_line.chars().take(240).collect();
                if raw_line.chars().count() > 240 {
                    snippet.push('…');
                }
                let formatted = format!("{rel}:{}:{snippet}", idx + 1);
                if !matches.is_empty() && used + formatted.len() + 1 > limit {
                    truncated = true;
                    break;
                }
                used += formatted.len() + 1;
                matches.push(formatted);
            }
            matched_total += 1;
        }
        if truncated {
            break;
        }
    }

    let next_offset = truncated.then_some(offset + matches.len());
    Ok(json!({
        "mode": "search",
        "workspace": canonical_ws.to_string_lossy(),
        "pattern": pattern,
        "matches": matches,
        "next_offset": next_offset,
    }))
}

fn probe_read(
    canonical_ws: &Path,
    target: &Path,
    offset: usize,
    limit: usize,
) -> std::result::Result<Value, String> {
    let mut file = std::fs::File::open(target).map_err(|e| format!("打开文件失败: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("读取文件元信息失败: {e}"))?;
    if !meta.is_file() {
        return Err("目标路径不是普通文件".into());
    }
    let total = usize::try_from(meta.len()).map_err(|e| format!("文件过大: {e}"))?;
    if offset > total {
        return Err(format!("offset ({offset}) 超出文件大小 ({total})"));
    }
    let remaining = total - offset;
    let count = limit.min(remaining);
    file.seek(SeekFrom::Start(offset as u64))
        .map_err(|e| format!("定位文件失败: {e}"))?;
    let mut buf = Vec::with_capacity(count);
    (&mut file)
        .take(count as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取文件失败: {e}"))?;
    if offset > 0 && buf.first().is_some_and(|b| b & 0xc0 == 0x80) {
        return Err("offset 落在 UTF-8 多字节字符中间，请使用返回的 next_offset".into());
    }
    let text = match String::from_utf8(buf) {
        Ok(s) => s,
        Err(err) if count < remaining && err.utf8_error().error_len().is_none() => {
            let valid = err.utf8_error().valid_up_to();
            let mut bytes = err.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).expect("validated UTF-8 prefix")
        }
        Err(_) => return Err("文件不是有效的 UTF-8 文本".into()),
    };
    let next = offset + text.len();
    let rel = target
        .strip_prefix(canonical_ws)
        .unwrap_or(target)
        .to_string_lossy()
        .replace('\\', "/");
    Ok(json!({
        "mode": "read",
        "workspace": canonical_ws.to_string_lossy(),
        "path": rel,
        "offset": offset,
        "next_offset": (next < total).then_some(next),
        "total_bytes": total,
        "eof": next >= total,
        "text": text,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn overview_distinguishes_git_repo_root_and_ignored_nested_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
        };
        run(&["init"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.path().join("README.md"), "hello polaris\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "initial commit"]);
        // A stat-only change makes ordinary git status refresh the index.
        let readme = std::fs::File::options()
            .write(true)
            .open(dir.path().join("README.md"))
            .unwrap();
        readme
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            .unwrap();
        drop(readme);
        let index = dir.path().join(".git/index");
        let original_index = std::fs::read(&index).unwrap();

        let fixture = dir.path().join("target/audit/after-fixture-1");
        std::fs::create_dir_all(&fixture).unwrap();
        std::fs::write(fixture.join("sample.txt"), "fixture").unwrap();

        let root_view = probe_workspace(WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Overview,
            path: None,
            pattern: None,
            offset: 0,
            max_bytes: None,
        })
        .await
        .unwrap();
        assert_eq!(root_view["git"]["is_git_repo"], true);
        assert_eq!(root_view["git"]["is_repo_root"], true);
        assert_eq!(root_view["git"]["git_ignored"], false);
        assert_eq!(root_view["git"]["dirty"], false);
        assert!(root_view["git"]["recent_commits"][0]
            .as_str()
            .unwrap()
            .contains("initial commit"));

        let fixture_view = probe_workspace(WorkspaceProbeRequest {
            workspace: fixture.to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Overview,
            path: None,
            pattern: None,
            offset: 0,
            max_bytes: None,
        })
        .await
        .unwrap();
        assert_eq!(fixture_view["git"]["is_git_repo"], true);
        assert_eq!(fixture_view["git"]["is_repo_root"], false);
        assert_eq!(fixture_view["git"]["git_ignored"], true);
        assert_eq!(std::fs::read(index).unwrap(), original_index);
    }

    #[tokio::test]
    async fn list_search_read_and_traversal_guard_work() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn patrol_brain() -> u32 { 42 }\n")
            .unwrap();

        let listed = probe_workspace(WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::List,
            path: Some("src".into()),
            pattern: None,
            offset: 0,
            max_bytes: None,
        })
        .await
        .unwrap();
        assert_eq!(listed["entries"], json!(["lib.rs"]));

        let found = probe_workspace(WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Search,
            path: None,
            pattern: Some("patrol_brain".into()),
            offset: 0,
            max_bytes: None,
        })
        .await
        .unwrap();
        assert!(found["matches"][0]
            .as_str()
            .unwrap()
            .contains("src/lib.rs:1:pub fn patrol_brain()"));

        let read_out = probe_workspace(WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Read,
            path: Some("src/lib.rs".into()),
            pattern: None,
            offset: 0,
            max_bytes: Some(256),
        })
        .await
        .unwrap();
        assert_eq!(read_out["eof"], true);
        assert!(read_out["text"].as_str().unwrap().contains("patrol_brain"));

        let err = probe_workspace(WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Read,
            path: Some("../escape.txt".into()),
            pattern: None,
            offset: 0,
            max_bytes: None,
        })
        .await
        .unwrap_err();
        assert!(err.contains("越出"));
    }
}
