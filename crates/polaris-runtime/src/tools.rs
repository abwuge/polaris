//! Generic out-of-process tool plugin registry, invocation router, and host safety helpers.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, RwLock};

use polaris_core::AgentRole;
pub use polaris_plugin_sdk::tool::{
    exposed_tool_name, is_valid_tool_ident, ToolConfirmationRequest, ToolImageOutput,
    ToolInvokeRequest, ToolInvokeResponse, ToolProvider, ToolRiskLevel, ToolSpec,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Maximum number of recent multimodal screenshot frames kept verbatim in model context.
pub const MAX_RECENT_SCREENSHOT_FRAMES: usize = 2;

/// A validated, model-facing tool registered from an active `PluginKind::Tool` plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct RegisteredTool {
    pub plugin_id: String,
    pub namespace: String,
    pub raw_name: String,
    pub exposed_name: String,
    pub spec: ToolSpec,
}

/// Host classification of a real user message while a tool confirmation is pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserConfirmationDecision {
    Approve,
    Deny,
    None,
}

/// Built-in native tool names and reserved prefixes that plugin tools may never shadow.
pub fn is_reserved_tool_name(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "inspect"
            | "edit"
            | "replace"
            | "run"
            | "delegate"
            | "agent_send"
            | "agent_cancel"
            | "agent_status"
            | "agent_merge"
            | "idle"
            | "critique"
            | "recall"
            | "list_models"
            | "generate_image"
            | "report"
            | "send_update"
            | "done"
            | "reply"
            | "blocked"
            | "deliver"
    ) || name.starts_with("conversation_")
        || name.starts_with("autonomous_")
}

/// Validates a tool plugin namespace (`^[a-z][a-z0-9_]{0,23}$`, excluding reserved prefixes).
pub fn is_valid_tool_namespace(namespace: &str) -> bool {
    is_valid_tool_ident(namespace, 24)
        && namespace != "conversation"
        && namespace != "autonomous"
}

/// Validates all tool specs published by one plugin and computes their canonical exposed names.
pub fn validate_plugin_specs(
    plugin_id: &str,
    namespace: &str,
    specs: &[ToolSpec],
) -> Result<Vec<RegisteredTool>, String> {
    if plugin_id.trim().is_empty() {
        return Err("Plugin ID must be nonempty".into());
    }
    if !is_valid_tool_namespace(namespace) {
        return Err(format!("Invalid or reserved tool namespace `{namespace}`"));
    }

    let mut seen_raw = HashSet::new();
    let mut seen_exposed = HashSet::new();
    let mut registered = Vec::with_capacity(specs.len());

    for spec in specs {
        if !is_valid_tool_ident(&spec.name, 38) {
            return Err(format!(
                "Invalid tool identifier `{}` in plugin `{plugin_id}`",
                spec.name
            ));
        }
        if is_reserved_tool_name(&spec.name) {
            return Err(format!(
                "Tool name `{}` in plugin `{plugin_id}` conflicts with a built-in tool",
                spec.name
            ));
        }
        if !spec.parameters.is_object()
            || spec.parameters.get("type").and_then(Value::as_str) != Some("object")
        {
            return Err(format!(
                "Tool `{}` in plugin `{plugin_id}` must declare an object JSON Schema",
                spec.name
            ));
        }
        if !seen_raw.insert(spec.name.clone()) {
            return Err(format!(
                "Duplicate tool name `{}` in plugin `{plugin_id}`",
                spec.name
            ));
        }
        let exposed_name = exposed_tool_name(namespace, &spec.name);
        if is_reserved_tool_name(&exposed_name) {
            return Err(format!(
                "Exposed tool name `{exposed_name}` in plugin `{plugin_id}` conflicts with a built-in tool"
            ));
        }
        if !seen_exposed.insert(exposed_name.clone()) {
            return Err(format!(
                "Duplicate exposed tool name `{exposed_name}` in plugin `{plugin_id}`"
            ));
        }
        registered.push(RegisteredTool {
            plugin_id: plugin_id.to_owned(),
            namespace: namespace.to_owned(),
            raw_name: spec.name.clone(),
            exposed_name,
            spec: spec.clone(),
        });
    }

    Ok(registered)
}

#[derive(Default)]
struct RegistryState {
    plugins: BTreeMap<String, (Arc<dyn ToolProvider>, Vec<ToolSpec>)>,
    exposed: BTreeMap<String, (Arc<dyn ToolProvider>, RegisteredTool)>,
}

/// Thread-safe runtime registry of active tool plugins.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    inner: Arc<RwLock<RegistryState>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.inner.read().map(|s| s.exposed.len()).unwrap_or(0);
        f.debug_struct("ToolRegistry")
            .field("registered_tools", &count)
            .finish()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the entire set of active tool providers atomically.
    /// Invalid or colliding entries are skipped with warnings rather than failing startup.
    pub fn set_providers(
        &self,
        providers: BTreeMap<String, (Arc<dyn ToolProvider>, Vec<ToolSpec>)>,
    ) {
        let mut next = RegistryState::default();
        for (plugin_id, (provider, specs)) in providers {
            let registered = match validate_plugin_specs(&plugin_id, provider.namespace(), &specs) {
                Ok(items) => items,
                Err(error) => {
                    tracing::warn!(plugin = %plugin_id, %error, "skipping invalid tool plugin");
                    continue;
                }
            };
            if let Some(conflict) = registered
                .iter()
                .find(|item| next.exposed.contains_key(&item.exposed_name))
            {
                tracing::warn!(
                    plugin = %plugin_id,
                    tool = %conflict.exposed_name,
                    "skipping tool plugin due to exposed tool name collision"
                );
                continue;
            }
            for item in registered {
                next.exposed
                    .insert(item.exposed_name.clone(), (provider.clone(), item));
            }
            next.plugins.insert(plugin_id, (provider, specs));
        }
        *self.inner.write().unwrap() = next;
    }

    /// Registers or updates one tool plugin, rejecting invalid specs or cross-plugin collisions.
    pub fn register(
        &self,
        provider: Arc<dyn ToolProvider>,
        specs: Vec<ToolSpec>,
    ) -> Result<(), String> {
        let plugin_id = provider.plugin_id().to_owned();
        let registered = validate_plugin_specs(&plugin_id, provider.namespace(), &specs)?;
        let mut guard = self.inner.write().unwrap();
        for item in &registered {
            if let Some((_, existing)) = guard.exposed.get(&item.exposed_name) {
                if existing.plugin_id != plugin_id {
                    return Err(format!(
                        "Exposed tool name `{}` conflicts with plugin `{}`",
                        item.exposed_name, existing.plugin_id
                    ));
                }
            }
        }
        guard
            .exposed
            .retain(|_, (_, item)| item.plugin_id != plugin_id);
        for item in registered {
            guard
                .exposed
                .insert(item.exposed_name.clone(), (provider.clone(), item));
        }
        guard.plugins.insert(plugin_id, (provider, specs));
        Ok(())
    }

    /// Removes a plugin and all of its exposed tools from the registry.
    pub fn unregister(&self, plugin_id: &str) {
        let mut guard = self.inner.write().unwrap();
        guard.plugins.remove(plugin_id);
        guard
            .exposed
            .retain(|_, (_, item)| item.plugin_id != plugin_id);
    }

    /// Checks whether a candidate plugin's tool specs conflict with any other registered plugin.
    pub fn check_conflicts(
        &self,
        plugin_id: &str,
        namespace: &str,
        specs: &[ToolSpec],
    ) -> Result<Vec<RegisteredTool>, String> {
        let registered = validate_plugin_specs(plugin_id, namespace, specs)?;
        let guard = self.inner.read().unwrap();
        for item in &registered {
            if let Some((_, existing)) = guard.exposed.get(&item.exposed_name) {
                if existing.plugin_id != plugin_id {
                    return Err(format!(
                        "Exposed tool name `{}` conflicts with plugin `{}`",
                        item.exposed_name, existing.plugin_id
                    ));
                }
            }
        }
        Ok(registered)
    }

    /// Returns all available tools permitted for `role`.
    /// Never exposes plugin tools to `AgentRole::QualityGate`.
    pub fn specs_for_role(&self, role: AgentRole) -> Vec<RegisteredTool> {
        let role_name = match role {
            AgentRole::Assistant => "assistant",
            AgentRole::TechDirector => "tech_director",
            AgentRole::Executor => "executor",
            AgentRole::QualityGate => return Vec::new(),
        };
        let guard = self.inner.read().unwrap();
        guard
            .exposed
            .values()
            .filter(|(provider, item)| {
                provider.available()
                    && (item.spec.allowed_roles.is_empty()
                        || item.spec.allowed_roles.iter().any(|r| r == role_name))
            })
            .map(|(_, item)| item.clone())
            .collect()
    }

    /// Resolves an exposed tool name to its active provider and registration metadata.
    pub fn resolve(&self, exposed_name: &str) -> Option<(Arc<dyn ToolProvider>, RegisteredTool)> {
        let guard = self.inner.read().unwrap();
        let (provider, item) = guard.exposed.get(exposed_name)?;
        if !provider.available() {
            return None;
        }
        Some((provider.clone(), item.clone()))
    }

    /// Invokes a registered tool by its exposed name, normalizing `request.tool` to the plugin-local name.
    pub async fn invoke(
        &self,
        exposed_name: &str,
        mut request: ToolInvokeRequest,
    ) -> Result<ToolInvokeResponse, String> {
        let (provider, item) = self
            .resolve(exposed_name)
            .ok_or_else(|| format!("Plugin tool `{exposed_name}` is not available"))?;
        request.tool = item.raw_name;
        provider.invoke(request).await
    }

    /// Resets emergency stops across all currently available tool providers.
    pub async fn reset_all_emergency_stops(&self) -> Vec<(String, Result<(), String>)> {
        let providers: Vec<(String, Arc<dyn ToolProvider>)> = {
            let guard = self.inner.read().unwrap();
            guard
                .plugins
                .iter()
                .filter(|(_, (provider, _))| provider.available())
                .map(|(id, (provider, _))| (id.clone(), provider.clone()))
                .collect()
        };
        let mut results = Vec::with_capacity(providers.len());
        for (plugin_id, provider) in providers {
            let res = provider.reset_emergency_stop().await;
            if let Err(error) = &res {
                tracing::warn!(plugin = %plugin_id, %error, "failed to reset tool plugin emergency stop");
            }
            results.push((plugin_id, res));
        }
        results
    }
}

/// Recursively canonicalizes a JSON value with lexicographically sorted object keys.
pub fn canonical_json(value: &Value) -> String {
    fn normalize(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let sorted: BTreeMap<&String, Value> =
                    map.iter().map(|(k, v)| (k, normalize(v))).collect();
                let mut out = serde_json::Map::with_capacity(sorted.len());
                for (k, v) in sorted {
                    out.insert(k.clone(), v);
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(normalize).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&normalize(value)).unwrap_or_default()
}

/// Computes a deterministic SHA-256 hex action fingerprint for pre-execution confirmation binding.
pub fn action_fingerprint(plugin_id: &str, tool_name: &str, arguments: &Value) -> String {
    let mut clean_args = arguments.clone();
    if let Some(obj) = clean_args.as_object_mut() {
        obj.remove("confirmed");
    }
    let payload = canonical_json(&json!({
        "plugin_id": plugin_id,
        "tool_name": tool_name,
        "arguments": clean_args,
    }));
    format!("{:x}", Sha256::digest(payload.as_bytes()))
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.is_empty() || bytes.len() < needle_bytes.len() {
        return false;
    }
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'\'';
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_word(bytes[abs - 1]);
        let after = abs + needle_bytes.len();
        let after_ok = after == bytes.len() || !is_word(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Classifies a real user message as explicit confirmation, explicit denial, or neither.
/// Denial checks always take precedence over pause/question/approval keywords, and pauses or
/// questions never resolve to approval.
pub fn classify_user_confirmation(text: &str) -> UserConfirmationDecision {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return UserConfirmationDecision::None;
    }
    let lower = trimmed.to_ascii_lowercase().replace('’', "'");
    let stripped = lower.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '。' | '!' | '！' | '.' | ',' | '，' | '~' | '～' | '?' | '？')
    });

    const ZH_DENY: &[&str] = &[
        "取消", "拒绝", "不要", "停止", "不同意", "不允许", "不确认", "不继续", "不执行",
        "不行", "别执行", "别继续", "算了", "不需要", "不必", "不用", "禁止", "暂不",
        "请勿", "切勿", "勿执行", "勿继续", "别再", "先别", "不批准", "不放行", "不准",
        "不许", "放弃", "终止", "中止", "撤销", "撤回", "驳回", "不能继续", "不能执行",
        "不能确认", "不能同意", "不能允许", "不可继续", "不可执行", "别确认", "别动",
        "别点", "别按", "别发",
    ];
    if ZH_DENY.iter().any(|kw| lower.contains(kw))
        || (lower.contains("不可以") && !lower.contains("可不可以"))
    {
        return UserConfirmationDecision::Deny;
    }
    const EN_DENY: &[&str] = &[
        "cancel", "deny", "no", "reject", "stop", "abort", "decline", "don't", "do not",
        "never", "not yet", "not now", "nope", "nah", "refuse", "forbid", "disallow",
        "cannot", "can't", "won't", "shouldn't", "should not", "mustn't", "must not",
        "not ok", "not okay", "not allowed", "not approved", "not confirmed",
        "rather not", "better not",
    ];
    if EN_DENY.iter().any(|kw| contains_ascii_word(&lower, kw)) {
        return UserConfirmationDecision::Deny;
    }

    const ZH_PAUSE: &[&str] = &[
        "等一下", "等一等", "等等", "等会儿", "等会", "稍等", "先等等", "先等",
        "暂停", "慢着", "不确定", "不太确定", "确认一下", "核对一下", "核实一下",
        "检查一下", "先看看", "让我看看", "我想想",
    ];
    if ZH_PAUSE.iter().any(|kw| lower.contains(kw)) {
        return UserConfirmationDecision::None;
    }
    const EN_PAUSE: &[&str] = &[
        "wait", "hold on", "hang on", "pause", "one sec", "one second", "one moment",
        "just a sec", "just a moment", "give me a sec", "give me a moment",
        "let me check", "not sure", "unsure", "maybe later",
    ];
    if EN_PAUSE.iter().any(|kw| contains_ascii_word(&lower, kw)) {
        return UserConfirmationDecision::None;
    }

    if lower.contains('?') || lower.contains('？') {
        return UserConfirmationDecision::None;
    }
    const ZH_QUESTION: &[&str] = &[
        "为什么", "为何", "怎么", "哪", "什么", "啥", "是否", "是不是", "能否", "能不能",
        "可否", "可不可以", "要不要", "好不好", "行不行", "吗", "呢", "请问", "问一下",
    ];
    if ZH_QUESTION.iter().any(|kw| lower.contains(kw)) {
        return UserConfirmationDecision::None;
    }
    const EN_QUESTION: &[&str] = &[
        "why", "which", "what", "where", "who", "whom", "whose", "when", "how",
        "should we", "should i", "shall we", "could you", "can you", "can we",
        "would you", "do we", "do you", "are you", "is it", "is this", "is that",
        "whether",
    ];
    if EN_QUESTION.iter().any(|kw| contains_ascii_word(&lower, kw)) {
        return UserConfirmationDecision::None;
    }

    const ZH_APPROVE: &[&str] = &["确认", "同意", "允许", "继续", "执行", "可以", "批准", "放行"];
    if ZH_APPROVE.iter().any(|kw| lower.contains(kw)) {
        return UserConfirmationDecision::Approve;
    }
    if matches!(stripped, "好" | "好的" | "好吧" | "行" | "没问题")
        || stripped.starts_with("好的")
        || stripped.starts_with("好，")
        || stripped.starts_with("好,")
    {
        return UserConfirmationDecision::Approve;
    }
    const EN_APPROVE: &[&str] = &[
        "yes", "confirm", "confirmed", "approve", "approved", "allow", "proceed", "ok", "okay",
        "go ahead",
    ];
    if EN_APPROVE.iter().any(|kw| contains_ascii_word(&lower, kw)) {
        return UserConfirmationDecision::Approve;
    }

    UserConfirmationDecision::None
}

/// Detects whether a real user message asks to reset desktop/tool emergency stop.
pub fn is_emergency_stop_reset_intent(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "解除急停",
        "解除紧急停止",
        "恢复桌面控制",
        "复位急停",
        "reset emergency stop",
        "clear emergency stop",
        "resume desktop control",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct MockProvider {
        plugin_id: String,
        namespace: String,
        available: AtomicBool,
        specs: Vec<ToolSpec>,
        reset_count: AtomicUsize,
        last_tool: RwLock<Option<String>>,
    }

    impl MockProvider {
        fn new(plugin_id: &str, namespace: &str, specs: Vec<ToolSpec>) -> Arc<Self> {
            Arc::new(Self {
                plugin_id: plugin_id.into(),
                namespace: namespace.into(),
                available: AtomicBool::new(true),
                specs,
                reset_count: AtomicUsize::new(0),
                last_tool: RwLock::new(None),
            })
        }
    }

    #[async_trait]
    impl ToolProvider for MockProvider {
        fn plugin_id(&self) -> &str {
            &self.plugin_id
        }

        fn namespace(&self) -> &str {
            &self.namespace
        }

        fn available(&self) -> bool {
            self.available.load(Ordering::Relaxed)
        }

        async fn list_tools(&self) -> Result<Vec<ToolSpec>, String> {
            Ok(self.specs.clone())
        }

        async fn invoke(&self, request: ToolInvokeRequest) -> Result<ToolInvokeResponse, String> {
            *self.last_tool.write().unwrap() = Some(request.tool.clone());
            Ok(ToolInvokeResponse::ok(format!(
                "ran {} confirmed={}",
                request.tool, request.confirmed
            )))
        }

        async fn reset_emergency_stop(&self) -> Result<(), String> {
            self.reset_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }

    fn spec(name: &str, allowed_roles: &[&str]) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("Tool {name}"),
            parameters: json!({
                "type": "object",
                "properties": { "target": { "type": "string" } },
                "required": ["target"]
            }),
            risk: ToolRiskLevel::Standard,
            supports_multimodal: false,
            allowed_roles: allowed_roles.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[tokio::test]
    async fn registers_resolves_invokes_and_filters_by_role() {
        let registry = ToolRegistry::new();
        let specs = vec![
            spec("screenshot", &[]),
            spec("click", &["assistant", "executor"]),
            spec("admin_only", &["tech_director"]),
        ];
        let provider = MockProvider::new("computer-use", "computer_use", specs.clone());
        registry.register(provider.clone(), specs).unwrap();

        let assistant_names: Vec<_> = registry
            .specs_for_role(AgentRole::Assistant)
            .into_iter()
            .map(|t| t.exposed_name)
            .collect();
        assert_eq!(
            assistant_names,
            vec!["computer_use_click", "computer_use_screenshot"]
        );

        let td_names: Vec<_> = registry
            .specs_for_role(AgentRole::TechDirector)
            .into_iter()
            .map(|t| t.exposed_name)
            .collect();
        assert_eq!(
            td_names,
            vec!["computer_use_admin_only", "computer_use_screenshot"]
        );

        let exec_names: Vec<_> = registry
            .specs_for_role(AgentRole::Executor)
            .into_iter()
            .map(|t| t.exposed_name)
            .collect();
        assert_eq!(
            exec_names,
            vec!["computer_use_click", "computer_use_screenshot"]
        );

        // QualityGate never receives plugin tools.
        assert!(registry.specs_for_role(AgentRole::QualityGate).is_empty());

        let (_, resolved) = registry.resolve("computer_use_click").unwrap();
        assert_eq!(resolved.plugin_id, "computer-use");
        assert_eq!(resolved.raw_name, "click");

        let response = registry
            .invoke(
                "computer_use_click",
                ToolInvokeRequest {
                    tool: "ignored".into(),
                    arguments: json!({"target": "ok"}),
                    intent: "click button".into(),
                    task_id: None,
                    workspace: None,
                    confirmed: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(response.output, "ran click confirmed=false");
        assert_eq!(
            provider.last_tool.read().unwrap().as_deref(),
            Some("click")
        );

        let resets = registry.reset_all_emergency_stops().await;
        assert_eq!(resets.len(), 1);
        assert!(resets[0].1.is_ok());
        assert_eq!(provider.reset_count.load(Ordering::Relaxed), 1);

        // Unavailable provider is hidden from role specs and resolution.
        provider.available.store(false, Ordering::Relaxed);
        assert!(registry.specs_for_role(AgentRole::Assistant).is_empty());
        assert!(registry.resolve("computer_use_click").is_none());
    }

    #[test]
    fn rejects_invalid_identifiers_reserved_names_and_cross_plugin_collisions() {
        let registry = ToolRegistry::new();

        // Reserved namespace prefix
        let p_conv = MockProvider::new("p1", "conversation", vec![spec("ping", &[])]);
        assert!(registry.register(p_conv, vec![spec("ping", &[])]).is_err());

        let p_auto = MockProvider::new("p2", "autonomous", vec![spec("ping", &[])]);
        assert!(registry.register(p_auto, vec![spec("ping", &[])]).is_err());

        // Built-in native tool name conflict
        let p_builtin = MockProvider::new("p3", "desktop", vec![spec("read", &[])]);
        assert!(registry.register(p_builtin, vec![spec("read", &[])]).is_err());

        // Invalid identifier
        let p_bad_ident = MockProvider::new("p4", "BadNs", vec![spec("ok", &[])]);
        assert!(registry
            .register(p_bad_ident, vec![spec("ok", &[])])
            .is_err());

        // Cross-plugin collision via already-prefixed tool name
        let p_a = MockProvider::new("plugin-a", "desk", vec![spec("click", &[])]);
        registry.register(p_a, vec![spec("click", &[])]).unwrap();

        let p_b = MockProvider::new("plugin-b", "desk", vec![spec("click", &[])]);
        assert!(registry.register(p_b, vec![spec("click", &[])]).is_err());
    }

    #[test]
    fn action_fingerprint_is_canonical_and_ignores_confirmed() {
        let fp1 = action_fingerprint(
            "computer-use",
            "click",
            &json!({"x": 100, "y": 200, "nested": {"b": 2, "a": 1}}),
        );
        let fp2 = action_fingerprint(
            "computer-use",
            "click",
            &json!({"nested": {"a": 1, "b": 2}, "y": 200, "x": 100, "confirmed": true}),
        );
        let fp3 = action_fingerprint(
            "computer-use",
            "click",
            &json!({"x": 101, "y": 200, "nested": {"a": 1, "b": 2}}),
        );
        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp3);
        assert_eq!(fp1.len(), 64);
    }

    #[test]
    fn classifies_user_confirmation_denial_and_emergency_stop_reset() {
        for text in [
            "确认",
            "同意",
            "允许",
            "继续",
            "执行",
            "可以",
            "好",
            "好的！",
            "yes",
            "Confirm",
            "approve",
            "allow",
            "proceed",
        ] {
            assert_eq!(
                classify_user_confirmation(text),
                UserConfirmationDecision::Approve,
                "expected approve for `{text}`"
            );
        }

        for text in [
            "取消",
            "拒绝",
            "不要",
            "不要继续",
            "停止",
            "不同意",
            "不需要继续",
            "不必继续",
            "禁止继续",
            "暂不执行",
            "请勿执行",
            "别再继续",
            "先别",
            "先别执行",
            "不可以继续",
            "cancel",
            "deny",
            "no",
            "reject",
            "stop",
            "do not proceed",
            "don't confirm",
            "don’t proceed",
            "never",
            "never proceed",
            "not yet",
            "not yet, let me check",
            "not now",
        ] {
            assert_eq!(
                classify_user_confirmation(text),
                UserConfirmationDecision::Deny,
                "expected deny for `{text}`"
            );
        }

        for text in [
            "你好，帮我查一下日志",
            "now check status",
            "请先截图看看",
            // Pause / hesitation phrases must not auto-approve
            "等一下",
            "等一下再继续",
            "稍等",
            "稍等，我确认一下",
            "wait",
            "wait, let me confirm first",
            "hold on",
            "hold on, proceed later",
            "not sure if we should proceed",
            // Questions (with or without question marks) must never approve
            "为什么要确认？",
            "为什么要确认",
            "为何要继续执行？",
            "先确认一下目标窗口？",
            "先确认一下目标窗口",
            "确定要执行吗",
            "可不可以继续？",
            "确认？",
            "ok?",
            "Should we proceed?",
            "Should we proceed",
            "Why do you need confirmation?",
            "Which window will you proceed with",
            "Could you confirm the target app",
        ] {
            assert_eq!(
                classify_user_confirmation(text),
                UserConfirmationDecision::None,
                "expected none for `{text}`"
            );
        }

        assert!(is_emergency_stop_reset_intent("解除急停"));
        assert!(is_emergency_stop_reset_intent("请恢复桌面控制"));
        assert!(is_emergency_stop_reset_intent("Please reset emergency stop now"));
        assert!(!is_emergency_stop_reset_intent("继续执行"));
    }
}
