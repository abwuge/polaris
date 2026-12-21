//! Read-only, bounded multi-workspace reconnaissance for the global autonomous patrol brain.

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

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn push_with_canonical(out: &mut Vec<PathBuf>, path: PathBuf) {
    if let Ok(canon) = std::fs::canonicalize(&path) {
        if !out.contains(&canon) {
            out.push(canon);
        }
    }
    if !out.contains(&path) {
        out.push(path);
    }
}

fn polaris_home_roots(extra_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(raw) = std::env::var_os("POLARIS_HOME").filter(|v| !v.is_empty()) {
        push_with_canonical(&mut roots, PathBuf::from(raw));
    }
    if let Some(home) = user_home_dir() {
        push_with_canonical(&mut roots, home.join(".polaris"));
    }
    for extra in extra_roots {
        if !extra.as_os_str().is_empty() {
            push_with_canonical(&mut roots, extra.clone());
        }
    }
    roots
}

fn sensitive_host_roots_for_home(home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = home {
        for rel in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".kube",
            ".docker",
            ".azure",
            ".config/gcloud",
            "Library/Keychains",
        ] {
            push_with_canonical(&mut roots, home.join(rel));
        }
    }
    for sys in ["/etc", "/private/etc", "/root/.ssh", "/proc", "/sys"] {
        push_with_canonical(&mut roots, PathBuf::from(sys));
    }
    roots
}

fn sensitive_host_roots() -> Vec<PathBuf> {
    let home = user_home_dir();
    sensitive_host_roots_for_home(home.as_deref())
}

pub(crate) fn is_inside_polaris_home(path: &Path, extra_roots: &[PathBuf]) -> bool {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    polaris_home_roots(extra_roots)
        .iter()
        .any(|root| canonical == *root || canonical.starts_with(root) || path == *root || path.starts_with(root))
}

fn reject_sensitive_path(canonical: &Path, extra_blocked: &[PathBuf]) -> std::result::Result<(), String> {
    if is_inside_polaris_home(canonical, extra_blocked) {
        return Err("拒绝探测 Polaris 数据或凭据目录".into());
    }
    if sensitive_host_roots()
        .iter()
        .any(|root| canonical == *root || canonical.starts_with(root))
    {
        return Err("拒绝探测宿主机敏感或凭据目录".into());
    }
    Ok(())
}

pub async fn probe_workspace(req: WorkspaceProbeRequest) -> std::result::Result<Value, String> {
    probe_workspace_inner(req, &[], None, &[]).await
}

pub(crate) async fn probe_workspace_for_store(
    store: &crate::Store,
    req: WorkspaceProbeRequest,
) -> std::result::Result<Value, String> {
    let extra_blocked = vec![store.credentials_dir.clone(), store.autonomous_hub_dir()];
    let policies = store
        .list_autonomous_workspace_policies()
        .await
        .map_err(|e| format!("读取工作区巡检策略失败: {e}"))?;
    let mut ignored_roots = Vec::new();
    let mut allowed_roots = Vec::new();
    for policy in &policies {
        let p = PathBuf::from(&policy.workspace);
        if policy.status == crate::autonomous::AutonomousWorkspaceStatus::Ignored {
            push_with_canonical(&mut ignored_roots, p);
        } else if let Ok(canon) = tokio::fs::canonicalize(&p).await {
            if canon.is_dir()
                && reject_sensitive_path(&canon, &extra_blocked).is_ok()
                && !allowed_roots.contains(&canon)
            {
                allowed_roots.push(canon);
            }
        }
    }
    let known = store
        .list_known_workspaces()
        .await
        .map_err(|e| format!("读取已登记工作区列表失败: {e}"))?;
    for ws in known {
        let p = PathBuf::from(&ws.workspace);
        if let Ok(canon) = tokio::fs::canonicalize(&p).await {
            if canon.is_dir()
                && reject_sensitive_path(&canon, &extra_blocked).is_ok()
                && !ignored_roots
                    .iter()
                    .any(|ign| canon == *ign || canon.starts_with(ign))
                && !allowed_roots.contains(&canon)
            {
                allowed_roots.push(canon);
            }
        }
    }
    // Remove any active policy entry that itself falls inside an ignored root.
    allowed_roots.retain(|root| {
        !ignored_roots
            .iter()
            .any(|ign| root == ign || root.starts_with(ign))
    });
    probe_workspace_inner(req, &extra_blocked, Some(&allowed_roots), &ignored_roots).await
}

async fn probe_workspace_inner(
    req: WorkspaceProbeRequest,
    extra_blocked: &[PathBuf],
    allowed_roots: Option<&[PathBuf]>,
    ignored_roots: &[PathBuf],
) -> std::result::Result<Value, String> {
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
    if canonical_ws.parent().is_none() {
        return Err("拒绝将文件系统根目录作为探测工作区".into());
    }
    reject_sensitive_path(&canonical_ws, extra_blocked)?;
    if ignored_roots
        .iter()
        .any(|ign| canonical_ws == *ign || canonical_ws.starts_with(ign))
    {
        return Err("目标目录已标记为 ignored，禁止探测".into());
    }
    if let Some(allowed) = allowed_roots {
        if !allowed
            .iter()
            .any(|root| canonical_ws == *root || canonical_ws.starts_with(root))
        {
            return Err("目标目录不在已登记活跃工作区范围内，禁止探测".into());
        }
    }

    let limit = req
        .max_bytes
        .unwrap_or(DEFAULT_MAX_BYTES)
        .min(HARD_MAX_BYTES);
    if matches!(req.mode, WorkspaceProbeMode::List | WorkspaceProbeMode::Search) && limit < 2 {
        return Err("max_bytes 至少需要 2 字节才能返回列表".into());
    }

    match req.mode {
        WorkspaceProbeMode::Overview => probe_overview(canonical_ws).await,
        WorkspaceProbeMode::List => {
            let target = resolve_inside(&canonical_ws, req.path.as_deref(), extra_blocked, ignored_roots)?;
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
            let target = resolve_inside(&canonical_ws, req.path.as_deref(), extra_blocked, ignored_roots)?;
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
            let target = resolve_inside(&canonical_ws, Some(rel), extra_blocked, ignored_roots)?;
            let offset = req.offset;
            tokio::task::spawn_blocking(move || probe_read(&canonical_ws, &target, offset, limit))
                .await
                .map_err(|e| format!("读取文件任务失败: {e}"))?
        }
    }
}

fn resolve_inside(
    canonical_root: &Path,
    relative: Option<&str>,
    extra_blocked: &[PathBuf],
    ignored_roots: &[PathBuf],
) -> std::result::Result<PathBuf, String> {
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
    reject_sensitive_path(&canonical, extra_blocked)?;
    if ignored_roots
        .iter()
        .any(|ign| canonical == *ign || canonical.starts_with(ign))
    {
        return Err("目标路径落入已标记为 ignored 的目录，禁止探测".into());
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

// Page budgets apply to the encoded entries/matches array. Include UTF-8,
// JSON escaping, both quotes and the separators, even for the first row.
fn string_bytes(text: &str) -> usize {
    serde_json::to_string(text).expect("serialize string").len()
}

fn push_row(
    rows: &mut Vec<String>,
    used: &mut usize,
    limit: usize,
    row: String,
) -> Result<bool, String> {
    let next = *used + usize::from(!rows.is_empty()) + string_bytes(&row);
    if next > limit {
        if !rows.is_empty() {
            return Ok(false);
        }
        // A retry must start at the same hit. Never echo the path or the query.
        return Err(if next > HARD_MAX_BYTES {
            format!("单条结果超过 {HARD_MAX_BYTES} 字节上限，请缩短搜索词或缩小搜索范围")
        } else {
            format!("单条结果至少需要 {next} 字节，请增大 max_bytes 并使用原 offset 重试")
        });
    }
    *used = next;
    rows.push(row);
    Ok(true)
}

fn probe_list(
    canonical_ws: &Path,
    target: &Path,
    offset: usize,
    limit: usize,
) -> std::result::Result<Value, String> {
    let (all_entries, total) = list_dir_entries(target)?;
    let mut entries = Vec::new();
    let mut used = "[]".len();
    let mut next_offset = offset;
    for entry in all_entries.into_iter().skip(offset) {
        if !push_row(&mut entries, &mut used, limit, entry)? {
            break;
        }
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

// Long lines often contain a useful match beyond the leading snippet.
fn search_snippet(line: &str, hit: usize, pattern: &str, budget: usize) -> String {
    let mut limit = budget.min(480);
    loop {
        // Clip context, never the literal match. If even the match cannot
        // fit, push_row reports the actual minimum for this locator.
        let room = if line.len() <= limit {
            limit
        } else {
            limit.saturating_sub("……".len())
        };
        if room < pattern.len() {
            return pattern.to_owned();
        }
        let mut from = if hit + pattern.len() <= room {
            0
        } else {
            hit.saturating_sub((room - pattern.len()) / 3)
        };
        while !line.is_char_boundary(from) {
            from += 1;
        }
        let part = crate::executor::truncate(&line[from..], room);
        let prefix = if from > 0 { "…" } else { "" };
        let suffix = if from + part.len() < line.len() { "…" } else { "" };
        let snippet = format!("{prefix}{part}{suffix}");
        if string_bytes(&snippet) - 2 <= budget {
            return snippet;
        }
        // Quotes, backslashes and controls can expand on the wire.
        limit /= 2;
    }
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
    let mut used = "[]".len();
    let mut truncated = false;

    let mut builder = WalkBuilder::new(target);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|entry| entry.file_name() != ".git");

    for entry in builder.build().flatten() {
        let path = entry.path();
        let explicit = path == target;
        if explicit && !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let rel = path
            .strip_prefix(canonical_ws)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");

        if !explicit && rel.contains(pattern) {
            if matched_total >= offset
                && !push_row(&mut matches, &mut used, limit, format!("path:{rel}"))?
            {
                truncated = true;
                break;
            }
            matched_total += 1;
        }

        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if entry.metadata().map_or(true, |m| m.len() > MAX_SEARCH_FILE_BYTES) {
            if explicit {
                return Err("文件超过 512 KiB 搜索上限或无法读取元信息，请使用 read 分段读取".into());
            }
            continue;
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if explicit => return Err(format!("读取文件失败: {err}")),
            Err(_) => continue,
        };
        let Some(text) = std::str::from_utf8(&bytes).ok().filter(|_| !bytes.contains(&0)) else {
            if explicit {
                return Err("目标文件不是有效的 UTF-8 文本".into());
            }
            continue;
        };
        if !text.contains(pattern) {
            continue;
        }
        let mut byte = 0;
        let mut label = rel.as_str();
        for (idx, raw) in text.split_inclusive('\n').enumerate() {
            let start = byte;
            byte += raw.len();
            let line = raw.trim_end_matches(['\r', '\n']);
            let Some(hit) = line.find(pattern) else { continue };
            if matched_total >= offset {
                // Match inspect's line-start byte addresses. A new page always
                // names the file even when it starts in the middle of a file.
                let locator = format!("@{start} {label}:{}:", idx + 1);
                let room = limit.saturating_sub("[]".len() + string_bytes(&locator));
                let snippet = search_snippet(line, hit, pattern, room);
                if !push_row(&mut matches, &mut used, limit, format!("{locator}{snippet}"))? {
                    truncated = true;
                    break;
                }
                label = "";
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
    let crate::text_page::TextPage { text, total, .. } = crate::text_page::read(target, offset, limit)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::InvalidData => "文件不是有效的 UTF-8 文本".to_owned(),
            _ => format!("读取文件失败: {error}"),
        })?;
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
    async fn targeted_search_reports_exact_read_offsets_on_every_page() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_string_lossy().into_owned();
        let path = "原文.txt";
        let head = "汉字🙂\r\n".repeat(1000);
        let first = format!("{}needle in a long line\r\n", "xx".repeat(220));
        let second = format!("needle {}\n", "x".repeat(230));
        std::fs::write(dir.path().join(path), format!("{head}{first}{second}needle last")).unwrap();
        let mut request = WorkspaceProbeRequest {
            workspace, mode: WorkspaceProbeMode::Search, path: Some(path.into()),
            pattern: Some("needle".into()), offset: 0, max_bytes: Some(256),
        };
        let mut hits = Vec::new();
        loop {
            let page = probe_workspace(request.clone()).await.unwrap();
            let lines = page["matches"].as_array().unwrap();
            assert!(!lines.is_empty());
            assert!(lines[0].as_str().unwrap().contains("原文.txt:"));
            for line in lines {
                let value = line.as_str().unwrap();
                assert!(value.contains("needle"));
                let offset = value.split_once(' ').unwrap().0.strip_prefix('@').unwrap().parse::<usize>().unwrap();
                hits.push(offset);
            }
            let Some(next) = page["next_offset"].as_u64() else { break };
            assert_eq!(next as usize, hits.len());
            request.offset = hits.len();
        }
        assert!(request.offset > 0);
        assert_eq!(hits, [head.len(), head.len() + first.len(), head.len() + first.len() + second.len()]);
        request.mode = WorkspaceProbeMode::Read;
        request.offset = hits[1];
        let range = probe_workspace(request).await.unwrap();
        assert!(range["text"].as_str().unwrap().starts_with(&second));
    }

    #[tokio::test]
    async fn directory_search_retries_the_same_long_path_and_content_hits_across_files() {
        let dir = tempfile::tempdir().unwrap();
        // Keep individual components short enough for Windows, but the
        // complete UTF-8 path exceeds the first page.
        let nested = format!("m{}/{}", "文".repeat(45), "件".repeat(45));
        let path = format!("{nested}/needle.txt");
        std::fs::create_dir_all(dir.path().join(&nested)).unwrap();
        for name in ["a.txt", &path, "z.txt"] {
            std::fs::write(dir.path().join(name), "needle").unwrap();
        }
        let mut request = WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Search,
            path: None,
            pattern: Some("needle".into()),
            offset: 0,
            max_bytes: Some(256),
        };
        let first = probe_workspace(request.clone()).await.unwrap();
        assert_eq!(first["matches"], json!(["@0 a.txt:1:needle"]));
        assert_eq!(first["next_offset"], 1);
        for expected in [format!("path:{path}"), format!("@0 {path}:1:needle")] {
            request.offset += 1;
            let bytes = json!([expected]).to_string().len();
            assert!(bytes > 256);
            request.max_bytes = Some(bytes - 1);
            let error = probe_workspace(request.clone()).await.unwrap_err();
            assert!(error.contains("max_bytes") && error.contains(&bytes.to_string()));
            assert!(!error.contains("needle") && !error.contains(&nested));
            request.max_bytes = Some(bytes);
            let page = probe_workspace(request.clone()).await.unwrap();
            assert_eq!(page["matches"], json!([expected]));
            assert_eq!(page["next_offset"], request.offset + 1);
        }
        request.offset += 1;
        let last = probe_workspace(request).await.unwrap();
        assert_eq!(last["matches"], json!(["@0 z.txt:1:needle"]));
        assert!(last["next_offset"].is_null());
    }

    #[tokio::test]
    async fn file_search_counts_escaped_utf8_and_preserves_the_literal_and_read_address() {
        let dir = tempfile::tempdir().unwrap();
        let name = "样本.txt";
        let head = "字🙂\r\n";
        let term = "查\t\"\\\u{0001}🙂找";
        let line = format!("{}{}{}", "\u{0001}".repeat(180), term, "字\t".repeat(90));
        let long_term = "匹配".repeat(90);
        std::fs::write(dir.path().join(name), format!("{head}{line}\n{long_term}")).unwrap();
        let mut request = WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Search,
            path: Some(name.into()),
            pattern: Some(term.into()),
            offset: 0,
            max_bytes: None,
        };
        let locator = format!("@{} {name}:2:", head.len());
        let minimal = json!([format!("{locator}{term}")]);
        let needed = minimal.to_string().len();
        request.max_bytes = Some(needed - 1);
        let error = probe_workspace(request.clone()).await.unwrap_err();
        assert!(error.contains(&needed.to_string()) && !error.contains(name) && !error.contains(term));
        for budget in [needed, 100, 256, 480] {
            request.max_bytes = Some(budget);
            let page = probe_workspace(request.clone()).await.unwrap();
            assert!(page["matches"].to_string().len() <= budget);
            let hit = page["matches"][0].as_str().unwrap();
            assert!(hit.starts_with(&locator) && hit.contains(term));
            assert!(page["next_offset"].is_null());
        }
        request.pattern = Some(long_term.clone());
        request.max_bytes = Some(1024);
        let page = probe_workspace(request.clone()).await.unwrap();
        assert!(page["matches"][0].as_str().unwrap().ends_with(&long_term));

        request.mode = WorkspaceProbeMode::Read;
        request.max_bytes = Some(1);
        assert!(probe_workspace(request.clone()).await.unwrap_err().contains("max_bytes"));
        request.max_bytes = Some(3);
        let page = probe_workspace(request).await.unwrap();
        assert_eq!(page["text"], "字");
        assert_eq!(page["next_offset"], 3);
    }

    #[tokio::test]
    async fn listing_rejects_an_oversize_first_name_without_skipping_it() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "字"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let mut request = WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::List,
            path: None,
            pattern: None,
            offset: 0,
            max_bytes: Some(5),
        };
        let first = probe_workspace(request.clone()).await.unwrap();
        assert_eq!(first["entries"], json!(["a"]));
        assert_eq!(first["next_offset"], 1);
        request.offset = 1;
        assert!(probe_workspace(request.clone()).await.unwrap_err().contains("max_bytes"));
        request.max_bytes = Some(7);
        let last = probe_workspace(request).await.unwrap();
        assert_eq!(last["entries"], json!(["字"]));
        assert!(last["next_offset"].is_null());
    }

    #[tokio::test]
    async fn explicit_search_reports_unsupported_files_instead_of_false_no_matches() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(), mode: WorkspaceProbeMode::Search,
            path: Some("file".into()), pattern: Some("needle".into()), offset: 0, max_bytes: None,
        };
        std::fs::write(dir.path().join("file"), b"needle\0data").unwrap();
        assert!(probe_workspace(request.clone()).await.unwrap_err().contains("UTF-8"));
        std::fs::write(dir.path().join("file"), vec![b'x'; MAX_SEARCH_FILE_BYTES as usize + 1]).unwrap();
        assert!(probe_workspace(request.clone()).await.unwrap_err().contains("read"));
        request.path = None;
        let directory = probe_workspace(request).await.unwrap();
        assert_eq!(directory["matches"], json!([]));
    }

    #[tokio::test]
    async fn read_recovers_a_split_byte_with_the_exact_retry_offset() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("source"), "x\r\n界🙂end").unwrap();
        let mut request = WorkspaceProbeRequest {
            workspace: dir.path().to_string_lossy().into_owned(),
            mode: WorkspaceProbeMode::Read,
            path: Some("source".into()),
            pattern: None,
            offset: 0,
            max_bytes: Some(8),
        };
        for (inside, start) in [(4, 3), (5, 3), (7, 6), (8, 6), (9, 6)] {
            request.offset = inside;
            let message = probe_workspace(request.clone()).await.unwrap_err();
            assert!(message.contains(&format!("offset={start}")), "{message}");
            assert!(!message.contains("界"));
            request.offset = start;
            let page = probe_workspace(request.clone()).await.unwrap();
            assert_eq!(page["offset"], start);
            assert!(page["text"].as_str().unwrap().starts_with(if start == 3 { "界" } else { "🙂" }));
        }
        std::fs::write(dir.path().join("source"), [0xff, 0x80, b'a']).unwrap();
        request.offset = 1;
        let invalid = probe_workspace(request).await.unwrap_err();
        assert!(!invalid.contains("offset="));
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

    #[tokio::test]
    async fn probe_workspace_rejects_etc_and_sensitive_credential_dirs() {
        #[cfg(unix)]
        {
            let err = probe_workspace(WorkspaceProbeRequest {
                workspace: "/etc".into(),
                mode: WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            })
            .await
            .unwrap_err();
            assert!(err.contains("敏感"), "unexpected /etc error: {err}");
        }

        let fake_home = tempfile::tempdir().unwrap();
        for rel in [".ssh", ".aws", ".gnupg", ".kube"] {
            let sub = fake_home.path().join(rel);
            std::fs::create_dir_all(&sub).unwrap();
            let canon = sub.canonicalize().unwrap();
            let roots = sensitive_host_roots_for_home(Some(fake_home.path()));
            assert!(
                roots.iter().any(|r| canon == *r || canon.starts_with(r)),
                "expected {rel} to be blocked"
            );
        }

        let fake_polaris_home = fake_home.path().join(".polaris");
        let fake_creds = fake_polaris_home.join("credentials");
        std::fs::create_dir_all(&fake_creds).unwrap();
        assert!(is_inside_polaris_home(&fake_creds, std::slice::from_ref(&fake_polaris_home)));
    }

    #[tokio::test]
    async fn probe_workspace_for_store_enforces_registered_active_and_blocks_ignored_and_polaris_dirs() {
        use crate::autonomous::AutonomousWorkspaceStatus;

        let root = tempfile::tempdir().unwrap();
        let store_dir = root.path().join("polaris-home");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store = crate::Store::open(store_dir.join("state.db")).await.unwrap();
        let creds_dir = store.credentials_dir.clone();
        std::fs::create_dir_all(&creds_dir).unwrap();
        let hub_dir = store.ensure_autonomous_hub_dir().await.unwrap();

        let active_ws = root.path().join("active-project");
        let active_sub = active_ws.join("crates/core");
        let ignored_sub = active_ws.join("ignored-fixtures");
        let unregistered_ws = root.path().join("unregistered");
        std::fs::create_dir_all(&active_sub).unwrap();
        std::fs::create_dir_all(&ignored_sub).unwrap();
        std::fs::create_dir_all(&unregistered_ws).unwrap();
        std::fs::write(active_sub.join("lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(ignored_sub.join("secret.txt"), "skip me\n").unwrap();
        std::fs::write(unregistered_ws.join("data.txt"), "outside\n").unwrap();

        store
            .set_autonomous_workspace_policy(
                &active_ws.to_string_lossy(),
                AutonomousWorkspaceStatus::Active,
                "active repo",
                "user",
            )
            .await
            .unwrap();
        store
            .set_autonomous_workspace_policy(
                &ignored_sub.to_string_lossy(),
                AutonomousWorkspaceStatus::Ignored,
                "fixtures",
                "user",
            )
            .await
            .unwrap();

        // Registered active workspace and its subdirectory are allowed.
        let ok_root = probe_workspace_for_store(
            &store,
            WorkspaceProbeRequest {
                workspace: active_ws.to_string_lossy().into_owned(),
                mode: WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(ok_root["mode"], "overview");

        let ok_sub = probe_workspace_for_store(
            &store,
            WorkspaceProbeRequest {
                workspace: active_sub.to_string_lossy().into_owned(),
                mode: WorkspaceProbeMode::Read,
                path: Some("lib.rs".into()),
                pattern: None,
                offset: 0,
                max_bytes: Some(256),
            },
        )
        .await
        .unwrap();
        assert!(ok_sub["text"].as_str().unwrap().contains("pub fn ok"));

        // Unregistered directory is rejected.
        let unreg_err = probe_workspace_for_store(
            &store,
            WorkspaceProbeRequest {
                workspace: unregistered_ws.to_string_lossy().into_owned(),
                mode: WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            },
        )
        .await
        .unwrap_err();
        assert!(unreg_err.contains("已登记活跃工作区"));

        // Ignored subdirectory is rejected both directly and via relative path from parent.
        let ign_err = probe_workspace_for_store(
            &store,
            WorkspaceProbeRequest {
                workspace: ignored_sub.to_string_lossy().into_owned(),
                mode: WorkspaceProbeMode::Overview,
                path: None,
                pattern: None,
                offset: 0,
                max_bytes: None,
            },
        )
        .await
        .unwrap_err();
        assert!(ign_err.contains("ignored"));

        let ign_rel_err = probe_workspace_for_store(
            &store,
            WorkspaceProbeRequest {
                workspace: active_ws.to_string_lossy().into_owned(),
                mode: WorkspaceProbeMode::Read,
                path: Some("ignored-fixtures/secret.txt".into()),
                pattern: None,
                offset: 0,
                max_bytes: Some(256),
            },
        )
        .await
        .unwrap_err();
        assert!(ign_rel_err.contains("ignored"));

        // Store credentials_dir and autonomous_hub_dir are always rejected.
        for blocked in [&creds_dir, &hub_dir] {
            let err = probe_workspace_for_store(
                &store,
                WorkspaceProbeRequest {
                    workspace: blocked.to_string_lossy().into_owned(),
                    mode: WorkspaceProbeMode::Overview,
                    path: None,
                    pattern: None,
                    offset: 0,
                    max_bytes: None,
                },
            )
            .await
            .unwrap_err();
            assert!(err.contains("Polaris"), "unexpected error for {}: {err}", blocked.display());
        }
    }
}
