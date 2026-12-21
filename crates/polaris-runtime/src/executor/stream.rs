//! A completed function item may start an operation while the provider is still
//! reporting usage. Both futures belong to the caller, so cancellation drops
//! the model stream and the operation together.
use super::*;
use crate::command::ProgressCallback;
use crate::llm::{FunctionCall, LlmResponse, StreamEvent, StreamSink, STREAM_SINK};
use futures_util::future::BoxFuture;
use polaris_core::RuntimeTuning;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

type Completion = (std::result::Result<LlmResponse, LlmError>, TokenUsage, bool);
type Inference = BoxFuture<'static, Completion>;
type Target = (
    Arc<crate::Store>,
    polaris_core::TaskId,
    polaris_core::AgentId,
);

pub(super) struct Pending {
    // Polled exclusively by execute_step. The mutex keeps Executor Sync
    // without spawning a detached request that could outlive its caller.
    future: Mutex<Inference>,
    call: FunctionCall,
    context: crate::llm::capacity::ObservedContext,
}

pub(super) struct PreviewGuard {
    target: Option<Target>,
}

impl PreviewGuard {
    pub(super) fn disarm(&mut self) {
        self.target = None;
    }
}

impl Drop for PreviewGuard {
    fn drop(&mut self) {
        if let Some((store, task, agent)) = self.target.take() {
            store.generation_progress(task, agent, String::new(), String::new(), None);
        }
    }
}

pub(super) fn retains_preview(tool_calls: &[FunctionCall]) -> bool {
    tool_calls.is_empty()
        || matches!(
            tool_calls,
            [call] if matches!(call.name.as_str(), "done" | "deliver")
        )
}

pub(super) struct Preview {
    tuning: RuntimeTuning,
    show_draft: bool,
    args_full: bool,
    target: Option<Target>,
    secrets: Option<Arc<[String]>>,
    text: String,
    tool_name: Option<String>,
    tool_args: String,
    tool_text: Option<String>,
    last: Option<Instant>,
    active: bool,
}

pub(super) struct LiveStepGuard {
    text_limit: usize,
    target: Target,
    secrets: Option<Arc<[String]>>,
    status: String,
}

impl LiveStepGuard {
    pub(super) async fn start(
        durable: Option<&Target>,
        step: &ExecutorStep,
    ) -> Option<Self> {
        let target = durable?.clone();
        let tuning = target.0.tuning();
        let text_limit = tuning.preview_text_kib as usize * 1024;
        let (status, detail) = format_live_step(step, &tuning)?;
        let secrets = target.0.cached_secrets().await;
        let detail = detail
            .map(|d| preview_text(&d, secrets.as_deref(), text_limit))
            .filter(|d| !d.is_empty());
        let status = preview_text(&status, secrets.as_deref(), text_limit);
        target
            .0
            .generation_progress(target.1, target.2, status.clone(), String::new(), detail);
        Some(Self {
            text_limit,
            target,
            secrets,
            status,
        })
    }

    pub(super) fn run_progress(&self, command: String) -> ProgressCallback {
        let target = self.target.clone();
        let secrets = self.secrets.clone();
        let status = self.status.clone();
        let text_limit = self.text_limit;
        Arc::new(move |stdout: &str, stderr: &str| {
            let mut detail = format!("$ {command}");
            if !stdout.is_empty() {
                detail.push_str("\n\n");
                detail.push_str(stdout);
            }
            if !stderr.is_empty() {
                detail.push_str("\n\n[stderr]\n");
                detail.push_str(stderr);
            }
            let detail = preview_text(&detail, secrets.as_deref(), text_limit);
            target.0.generation_progress(
                target.1,
                target.2,
                status.clone(),
                String::new(),
                (!detail.is_empty()).then_some(detail),
            );
        })
    }
}

impl Drop for LiveStepGuard {
    fn drop(&mut self) {
        self.target.0.generation_progress(
            self.target.1,
            self.target.2,
            String::new(),
            String::new(),
            None,
        );
    }
}

fn preview_text(text: &str, _secrets: Option<&[String]>, limit: usize) -> String {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn tool_action_label(name: &str) -> &'static str {
    match name {
        "read" => "读取文件",
        "inspect" => "检查工作区",
        "edit" => "写入文件",
        "replace" => "修改文件",
        "run" => "运行命令",
        "delegate" => "委派子任务",
        "recall" => "查阅记忆",
        "list_models" => "查询模型",
        "generate_image" => "生成图像",
        "deliver" => "交付文件",
        "done" => "整理结果",
        "report" => "汇报进度",
        "send_update" => "回复用户",
        "blocked" => "说明阻塞",
        "handoff" => "回复与交接",
        n if n.starts_with("conversation_") => "处理对话与待办",
        _ => "调用工具",
    }
}

fn short_name(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
}

fn single_line_excerpt(text: &str, max_chars: usize) -> String {
    let mut chars = text
        .split_whitespace()
        .flat_map(|word| std::iter::once(' ').chain(word.chars()))
        .skip(1);
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn tail_excerpt(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) && start < text.len() {
        start += 1;
    }
    &text[start..]
}

fn format_replace_preview(file: Option<&str>, old: Option<&str>, new: Option<&str>) -> Option<String> {
    let mut out = String::new();
    if let Some(file) = file.filter(|f| !f.trim().is_empty()) {
        out.push_str(file.trim());
    }
    let has_diff = old.is_some_and(|s| !s.is_empty()) || new.is_some_and(|s| !s.is_empty());
    if has_diff {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if let Some(old) = old.filter(|s| !s.is_empty()) {
            for line in old.lines() {
                out.push('-');
                out.push_str(line);
                out.push('\n');
            }
        }
        if let Some(new) = new.filter(|s| !s.is_empty()) {
            for line in new.lines() {
                out.push('+');
                out.push_str(line);
                out.push('\n');
            }
        }
        if out.ends_with('\n') {
            out.pop();
        }
    }
    (!out.is_empty()).then_some(out)
}

fn format_live_step(step: &ExecutorStep, tuning: &RuntimeTuning) -> Option<(String, Option<String>)> {
    let status_with_intent = |verb: &str, target: Option<&str>, intent: &str| {
        let mut s = String::from(verb);
        if let Some(t) = target.filter(|t| !t.trim().is_empty()) {
            s.push(' ');
            s.push_str(short_name(t));
        }
        let intent = intent.trim();
        if !intent.is_empty() {
            s.push_str(" · ");
            s.push_str(&single_line_excerpt(intent, tuning.intent_chars as usize));
        }
        s
    };
    match step {
        ExecutorStep::Run { command, intent, .. } => Some((
            status_with_intent("正在运行", None, intent),
            Some(format!("$ {command}")),
        )),
        ExecutorStep::Replace { file, old, new, intent } => Some((
            status_with_intent("正在修改", Some(file), intent),
            format_replace_preview(Some(file), Some(old), Some(new)),
        )),
        ExecutorStep::Edit { file, contents, intent } => {
            let preview = if contents.is_empty() {
                file.clone()
            } else {
                format!("{file}\n\n{}", tail_excerpt(contents, tuning.edit_preview_kib as usize * 1024))
            };
            Some((
                status_with_intent("正在写入", Some(file), intent),
                Some(preview),
            ))
        }
        ExecutorStep::Read { file, intent, .. } => Some((
            status_with_intent("正在读取", Some(file), intent),
            Some(file.clone()),
        )),
        ExecutorStep::Inspect { path, pattern, intent, .. } => {
            let detail = match pattern.as_deref().filter(|p| !p.is_empty()) {
                Some(pattern) => format!("{path} ({pattern})"),
                None => path.clone(),
            };
            Some((
                status_with_intent("正在检查", Some(path), intent),
                Some(detail),
            ))
        }
        ExecutorStep::GenerateImage { filename, intent, prompt, .. } => Some((
            status_with_intent("正在生成图像", Some(filename), intent),
            Some(format!("{filename}\n\n{}", single_line_excerpt(prompt, 240))),
        )),
        ExecutorStep::PluginTool { exposed_name, intent, .. } => Some((
            status_with_intent("正在调用插件工具", Some(exposed_name), intent),
            Some(exposed_name.clone()),
        )),
        ExecutorStep::ListModels { intent } => {
            Some((status_with_intent("正在查询模型", None, intent), None))
        }
        ExecutorStep::Conversation { intent, .. } => {
            Some((status_with_intent("正在处理对话与待办", None, intent), None))
        }
        _ => None,
    }
}

/// Decode each visible top-level string once, even if the last chunk ends
/// inside an escaped string. Nested objects never contribute preview fields.
fn preview_fields(raw: &str) -> std::collections::BTreeMap<String, String> {
    let mut fields = std::collections::BTreeMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    let skip_ws = |i: &mut usize| {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip_ws(&mut i);
    if bytes.get(i) != Some(&b'{') {
        return fields;
    }
    i += 1;
    loop {
        skip_ws(&mut i);
        let Some((key, true)) = parse_json_string(raw, &mut i) else { break };
        skip_ws(&mut i);
        if bytes.get(i) != Some(&b':') { break; }
        i += 1;
        skip_ws(&mut i);
        if bytes.get(i) == Some(&b'"') {
            let Some((value, closed)) = parse_json_string(raw, &mut i) else { break };
            fields.entry(key).or_insert(value);
            if !closed { break; }
        } else if skip_json_value(raw, &mut i).is_none() {
            break;
        }
        skip_ws(&mut i);
        if bytes.get(i) != Some(&b',') { break; }
        i += 1;
    }
    fields
}

fn parse_json_string(raw: &str, i: &mut usize) -> Option<(String, bool)> {
    let bytes = raw.as_bytes();
    if bytes.get(*i) != Some(&b'"') {
        return None;
    }
    *i += 1;
    let mut out = String::new();
    while *i < bytes.len() {
        let ch = raw[*i..].chars().next()?;
        *i += ch.len_utf8();
        match ch {
            '"' => return Some((out, true)),
            '\\' => {
                if *i >= bytes.len() {
                    return Some((out, false));
                }
                let esc = raw[*i..].chars().next()?;
                *i += esc.len_utf8();
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000c}'),
                    'u' => {
                        if *i + 4 > bytes.len() {
                            return Some((out, false));
                        }
                        let Some(hex) = raw.get(*i..*i + 4) else { return Some((out, false)); };
                        let Ok(code) = u16::from_str_radix(hex, 16) else {
                            return Some((out, false));
                        };
                        *i += 4;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if *i + 6 <= bytes.len() && raw[*i..].starts_with("\\u") {
                                if let Some(low) = raw.get(*i + 2..*i + 6)
                                    .and_then(|s| u16::from_str_radix(s, 16).ok())
                                {
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        *i += 6;
                                        let combined = 0x10000
                                            + (((u32::from(code) - 0xD800) << 10)
                                                | (u32::from(low) - 0xDC00));
                                        if let Some(c) = char::from_u32(combined) {
                                            out.push(c);
                                        }
                                        continue;
                                    }
                                }
                            } else if *i + 6 > bytes.len() {
                                return Some((out, false));
                            }
                        } else if let Some(c) = char::from_u32(u32::from(code)) {
                            out.push(c);
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    Some((out, false))
}

fn skip_json_value(raw: &str, i: &mut usize) -> Option<()> {
    let bytes = raw.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while *i < bytes.len() {
        let b = bytes[*i];
        if in_string {
            *i += 1;
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => {
                in_string = true;
                *i += 1;
            }
            b'{' | b'[' => {
                depth += 1;
                *i += 1;
            }
            b'}' | b']' => {
                if depth == 0 {
                    return Some(());
                }
                depth -= 1;
                *i += 1;
                if depth == 0 {
                    return Some(());
                }
            }
            b',' if depth == 0 => return Some(()),
            _ => *i += 1,
        }
    }
    None
}

fn render_tool_preview(
    name: &str, args: &str, done: bool, tuning: &RuntimeTuning, show_draft: bool,
) -> (String, Option<String>, Option<String>) {
    let mut fields = preview_fields(args);
    let prefix = if done { "正在处理" } else { "正在准备" };
    let intent = fields.remove("intent")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let file = fields.remove("file")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let path = fields.remove("path")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let mut status = format!("{prefix}{}", tool_action_label(name));
    if let Some(target) = file.as_deref().or(path.as_deref()) {
        status.push(' ');
        status.push_str(short_name(target));
    }
    if let Some(intent) = &intent {
        status.push_str(" · ");
        status.push_str(&single_line_excerpt(intent, tuning.intent_chars as usize));
    }

    let detail = match name {
        "run" => fields.remove("command")
            .filter(|c| !c.trim().is_empty())
            .map(|cmd| format!("$ {cmd}")),
        "replace" => {
            let old = fields.remove("old");
            let new = fields.remove("new");
            format_replace_preview(file.as_deref(), old.as_deref(), new.as_deref())
        }
        "edit" => {
            let contents = fields.remove("contents");
            match (file.as_deref(), contents.as_deref().filter(|c| !c.is_empty())) {
                (Some(f), Some(c)) => Some(format!("{f}\n\n{}", tail_excerpt(c, tuning.edit_preview_kib as usize * 1024))),
                (Some(f), None) => Some(f.to_owned()),
                (None, Some(c)) => Some(tail_excerpt(c, tuning.edit_preview_kib as usize * 1024).to_owned()),
                (None, None) => None,
            }
        }
        "read" => file,
        "inspect" => {
            let pattern = fields.remove("pattern")
                .filter(|p| !p.trim().is_empty());
            match (path, pattern) {
                (Some(p), Some(pat)) => Some(format!("{p} ({pat})")),
                (Some(p), None) => Some(p),
                (None, Some(pat)) => Some(pat),
                (None, None) => None,
            }
        }
        "done" | "deliver" | "blocked" | "handoff" | "send_update" => None,
        // A draft peer message is prose, not evidence that the tool ran.
        "conversation_send" if !show_draft => None,
        _ => fields.remove("query")
            .or_else(|| fields.remove("content"))
            .or_else(|| fields.remove("prompt"))
            .or_else(|| fields.remove("goal"))
            .filter(|s| !s.trim().is_empty())
            .map(|s| tail_excerpt(&s, 2048).to_owned()),
    };

    let text = match name {
        "done" | "deliver" => fields.remove("summary")
            .filter(|s| !s.trim().is_empty()),
        "send_update" => fields.remove("message")
            .filter(|s| !s.trim().is_empty()),
        "blocked" => fields.remove("reason")
            .filter(|s| !s.trim().is_empty()),
        "handoff" => fields.remove("reply")
            .filter(|s| !s.trim().is_empty()),
        _ => None,
    };

    (status, text, detail)
}

impl Preview {
    fn send(&mut self, status: String, detail: Option<String>, partial: bool) {
        if !self.active {
            return;
        }
        let Some((store, task, agent)) = &self.target else {
            return;
        };
        let text_limit = self.tuning.preview_text_kib as usize * 1024;
        let combined = match (self.text.trim().is_empty(), self.tool_text.as_deref()) {
            _ if !self.show_draft => None,
            (true, None) => None,
            (false, None) => Some(std::borrow::Cow::Borrowed(self.text.as_str())),
            (true, Some(t)) => Some(std::borrow::Cow::Borrowed(t)),
            (false, Some(t)) => {
                let existing = self.text.trim();
                if t.trim_start().starts_with(existing) {
                    Some(std::borrow::Cow::Borrowed(t))
                } else {
                    Some(std::borrow::Cow::Owned(format!(
                        "{}\n\n{t}",
                        self.text.trim_end()
                    )))
                }
            }
        };
        let visible = combined
            .map(|text| preview_text(&text, self.secrets.as_deref(), text_limit))
            .unwrap_or_default();
        let status = preview_text(&status, self.secrets.as_deref(), text_limit);
        let detail = detail
            .map(|d| preview_text(&d, self.secrets.as_deref(), text_limit))
            .filter(|d| !d.is_empty());
        store.generation_progress(*task, *agent, status, visible, detail);
        self.last = partial.then(Instant::now);
    }

    pub(super) fn take_guard(&mut self) -> Option<PreviewGuard> {
        if !self.active {
            return None;
        }
        self.active = false;
        self.target.take().map(|target| PreviewGuard {
            target: Some(target),
        })
    }

    fn deactivate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Some((store, task, agent)) = &self.target {
            store.generation_progress(*task, *agent, String::new(), String::new(), None);
        }
    }

    fn partial_ready(&self) -> bool {
        self.target.is_some() && self.last.is_none_or(|last| {
            last.elapsed() >= Duration::from_millis(self.tuning.preview_interval_ms.into())
        })
    }

    pub(super) fn event(&mut self, event: StreamEvent) {
        if !self.active {
            return;
        }
        match event {
            StreamEvent::Reasoning => self.send("正在思考".into(), None, false),
            StreamEvent::Text(delta) => {
                self.text.push_str(&delta);
                if self.partial_ready() {
                    self.send("正在生成回复".into(), None, true);
                }
            }
            StreamEvent::ToolStarted(name) => {
                let status = format!("正在准备{}", tool_action_label(&name));
                self.tool_name = Some(name);
                self.args_full = false;
                self.tool_args.clear();
                self.tool_text = None;
                self.send(status, None, false);
            }
            StreamEvent::ToolDelta(delta) => {
                let Some(name) = self.tool_name.as_deref() else { return };
                if self.target.is_none() { return; }
                if !self.args_full {
                    let limit = self.tuning.tool_args_preview_kib as usize * 1024;
                    let take = truncate(&delta, limit - self.tool_args.len());
                    self.tool_args.push_str(take);
                    self.args_full = take.len() < delta.len() || self.tool_args.len() == limit;
                }
                // Buffer the original prefix, but parse and redact only a frame
                // that can actually be sent. ToolDone below is never throttled.
                if !self.partial_ready() { return; }
                let (status, text, detail) =
                    render_tool_preview(name, &self.tool_args, false, &self.tuning, self.show_draft);
                if self.args_full { self.tool_name = None; }
                self.tool_text = text;
                self.send(status, detail, true);
            }
            StreamEvent::ToolDone(call) => {
                if self.target.is_none() { return; }
                self.tool_name = None;
                self.tool_args.clear();
                let (status, text, detail) =
                    render_tool_preview(&call.name, &call.arguments, true, &self.tuning, self.show_draft);
                self.tool_text = text;
                self.send(status, detail, false);
            }
            StreamEvent::Retry(status) => {
                self.text.clear();
                self.tool_name = None;
                self.tool_args.clear();
                self.tool_text = None;
                self.send(status, None, false);
            }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.deactivate();
    }
}

impl Executor {
    pub(super) async fn start_preview(&mut self, request: Option<WaitingRequest>) -> Preview {
        self.disarm_preview();
        let secrets = match &self.durable {
            Some((store, ..)) => store.cached_secrets().await,
            None => None,
        };
        let mut preview = Preview {
            tuning: self.tuning(),
            show_draft: self.show_draft(request),
            args_full: false,
            target: self.durable.clone(),
            secrets,
            text: String::new(),
            tool_name: None,
            tool_args: String::new(),
            tool_text: None,
            last: None,
            active: true,
        };
        preview.send("等待模型响应".into(), None, false);
        preview
    }

    pub(super) async fn infer(
        &mut self,
        frame: crate::acquisition::Frame,
        lookup: Option<MemoryLookup>,
        id: uuid::Uuid,
        request: LlmRequest,
        tools: &[serde_json::Value],
        waiting_request: Option<WaitingRequest>,
    ) -> std::result::Result<LlmResponse, LlmError> {
        let waiting = waiting_request.is_some();
        let context = crate::llm::capacity::ObservedContext {
            model: self.model.id.clone(),
            system_hash: crate::util::hash(request.system.as_deref().unwrap_or_default()),
            base_bytes: crate::llm::capacity::ObservedContext::base_bytes(&request),
            ..Default::default()
        };
        let turn = crate::llm::durable::Turn::new(id, self.context.clone(), self.model_limits);
        let generation = turn.clone();
        let client = self.client.clone();
        let infer = async move {
            crate::acquisition::FRAME
                .scope(
                    frame,
                    REQUESTED_MEMORY.scope(lookup, generation.complete(client.complete(request))),
                )
                .await
        };
        if tools.is_empty() {
            return self.finish_inference(infer.await, context);
        }

        let preview = self.start_preview(waiting_request).await;
        let preview = Arc::new(Mutex::new(preview));
        let sink_preview = preview.clone();
        let (tx, mut rx) = mpsc::channel(1);
        let sink: StreamSink = Arc::new(move |event| {
            if let StreamEvent::ToolDone(call) = &event {
                let _ = tx.try_send(call.clone());
            }
            if let Ok(mut view) = sink_preview.lock() {
                view.event(event);
            }
        });
        let mut future: Inference = Box::pin(STREAM_SINK.scope(sink, infer));
        let result = tokio::select! {
            biased;
            finished = &mut future => finished,
            Some(call) = rx.recv() => {
                // Linked replies are consumed directly by the waiting parent.
                // Invalid arguments also need the final receipt before repair.
                let linked = matches!(call.name.as_str(), "handoff" | "conversation_await_task")
                    || (waiting && matches!(call.name.as_str(), "done" | "deliver" | "blocked"));
                // ToolDone and the provider's final result may arrive in the
                // same poll. In that case drain the local commit first.
                let plugin_tools = self.tools.specs_for_role(self.role);
                let dispatch = !linked && !turn.settling() && native::decision(&call, tools, &plugin_tools)
                        .and_then(|value| self.decode(&value.to_string(), waiting)).is_ok();
                if dispatch {
                    let retain = retains_preview(std::slice::from_ref(&call));
                    let (commentary, guard) = preview
                        .lock()
                        .ok()
                        .map(|mut view| {
                            let text = std::mem::take(&mut view.text);
                            let guard = if retain {
                                view.take_guard()
                            } else {
                                view.deactivate();
                                None
                            };
                            (text, guard)
                        })
                        .unwrap_or_default();
                    self.preview_guard = guard;
                    self.pending_stream = Some(Pending {future: Mutex::new(future), call:call.clone(), context});
                    return Ok(LlmResponse{tool_calls:vec![call], text:commentary, usage:TokenUsage::default(),replay:None});
                }
                future.await
            }
        };
        let retain = result
            .0
            .as_ref()
            .is_ok_and(|response| retains_preview(&response.tool_calls));
        if let Ok(mut view) = preview.lock() {
            if retain {
                self.preview_guard = view.take_guard();
            } else {
                view.deactivate();
            }
        }
        self.finish_inference(result, context)
    }

    fn finish_inference(
        &mut self,
        (response, extra_usage, compacted): Completion,
        context: crate::llm::capacity::ObservedContext,
    ) -> std::result::Result<LlmResponse, LlmError> {
        self.pending_usage.add(extra_usage);
        self.context_changed |= compacted;
        let response = response?;
        self.observe_response(&response, context);
        Ok(response)
    }

    fn observe_response(&mut self, response: &LlmResponse, mut context: crate::llm::capacity::ObservedContext) {
        context.input_tokens = response.usage.input_tokens;
        context.output_tokens = response.usage.output_tokens;
        self.state.observed_context = Some(context);
    }

    pub(super) fn collect_stream_charge(&mut self) {
        if let Some(charge) = self.stream_charge.take() {
            if let Some(usage) = charge.get() {
                self.pending_usage.add(*usage);
            }
        }
    }

    /// Only early dispatch can leave both the previous input and a new call
    /// pending. After interruption the provider's durable receipt determines
    /// which ID (if any) actually needs a function_call_output.
    pub(super) async fn reconcile_streamed_call(&mut self) -> Result<()> {
        let Some(batch) = self.state.inflight.as_ref().filter(|_| self.state.pending_call.is_some()) else {
            return Ok(());
        };
        let receipt = match &self.durable {
            Some((store, task, agent)) => crate::llm::durable::receipt(
                store, *task, *agent, &self.prompt_cache_key, batch.id,
            ).await?,
            None => None,
        };
        const NOTICE: &str = "An operation may have started before its response was confirmed. Check its actual effect before continuing. Do not repeat an action already applied.";
        self.state.pending_call = None;
        if let Some(receipt) = receipt {
            self.state.inflight = None;
            if let Some(call) = receipt.tool_calls.into_iter().next() {
                self.state.pending_call = Some(PendingCall {
                    id: call.call_id, observation: self.history.len(), feedback: Some(NOTICE.into()),
                });
                return Ok(());
            }
        }
        // No call was committed. Preserve the preceding tool's output and
        // any original messages without manufacturing a new callback.
        self.append_context(NOTICE.into());
        Ok(())
    }

    pub(crate) async fn settle_pending_stream(&mut self) -> Result<()> {
        let Some(pending) = self.pending_stream.take() else {
            return Ok(());
        };
        let future = pending.future.into_inner().expect("unshared stream");
        let charge = Arc::new(std::sync::OnceLock::new());
        self.stream_charge = Some(charge.clone());
        let (response, mut usage, compacted) = future.await;
        let billed = match &response {
            Ok(response) => Some(response.usage),
            Err(error) => error.reported_usage(),
        };
        if let Some(billed) = billed {
            usage.add(billed);
        }
        let _ = charge.set(usage);
        self.collect_stream_charge();
        self.context_changed |= compacted;
        let response = response?;
        self.observe_response(&response, pending.context);
        if response.tool_calls.as_slice() != [pending.call] {
            self.state.pending_call = response.tool_calls.first().map(|call| PendingCall {
                id: call.call_id.clone(),
                observation: self.history.len(),
                feedback: None,
            });
        }
        self.state.inflight = None;
        Ok(())
    }

    pub(super) async fn run_operation(
        &mut self,
        step: &ExecutorStep,
        conversations: Option<&ConversationAccess<'_>>,
    ) -> Result<(String, StepEvent, bool)> {
        let Some(pending) = self.pending_stream.take() else {
            return self.apply_step(step, conversations).await;
        };
        let future = pending.future.into_inner().expect("unshared stream");
        // The model may settle while the tool is still running. Publish the
        // charge immediately so cancelling the join cannot throw it away.
        let charge = Arc::new(std::sync::OnceLock::new());
        self.stream_charge = Some(charge.clone());
        let settle = async move {
            let (response, mut usage, compacted) = future.await;
            let billed = match &response {
                Ok(response) => Some(response.usage),
                Err(error) => error.reported_usage(),
            };
            if let Some(billed) = billed { usage.add(billed); }
            let _ = charge.set(usage);
            (response, compacted)
        };
        let (result, (response, compacted)) = tokio::join!(self.apply_step(step, conversations), settle);
        self.collect_stream_charge();
        self.context_changed |= compacted;
        let response = response?;
        self.observe_response(&response, pending.context);
        if response.tool_calls.as_slice() != [pending.call] {
            return Err(LlmError::Provider(
                "工具调用在执行后发生变化，已停止，未重新执行。".into(),
            )
            .into());
        }
        self.state.inflight = None;
        result
    }
}

#[cfg(test)]
mod tests;
