<script lang="ts">
  import {
    Check,
    Sparkles,
    Cpu,
    BrainCircuit,
    Plug,
    Puzzle,
    FolderOpen,
    Trash2,
    ChevronDown,
    SlidersHorizontal,
    AlertTriangle,
    Monitor,
    Sun,
    Moon,
    RotateCcw,
    ChevronLeft,
    X,
  } from "@lucide/svelte";
  import type { Session, SettingsTab } from "../lib/session.svelte";
  import type { AppSettings } from "../lib/protocol/generated";
  import { protocolLabel, providerPlugins, providerPluginFor } from "../lib/provider-plugin";
  import PluginSettings from "./PluginSettings.svelte";
  import PrimaryModel from "./PrimaryModel.svelte";
  import RoleBinding from "./RoleBinding.svelte";
  import MemorySettings from "./MemorySettings.svelte";
  import ConnectionSettings from "./ConnectionSettings.svelte";
  import ContextSettings from "./ContextSettings.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";
  import type { Theme, ThemeMode } from "../lib/theme.svelte";

  let {
    session,
    theme,
    onBack,
  }: {
    session: Session;
    theme: Theme;
    onBack?: () => void;
  } = $props();

  let draft = $state<AppSettings | null>(null);
  const cappedRoles = $derived(session.cappedAgentRoles(draft));
  let draftProfileId = $state("");
  let selected = $state("");
  let editorPluginId = $state("");
  let busy = $state(false);

  const tab = $derived(session.settingsTab);
  const effectiveTab = $derived<SettingsTab>(
    !session.connected && tab !== "plugins" ? "connection" : tab,
  );

  const item = $derived(
    session.providers.find((p) => p.profile.id === selected) ?? null,
  );

  const availablePlugins = $derived(providerPlugins(session.plugins));
  const enabledPlugins = $derived(
    availablePlugins.filter((plugin) =>
      session.enabledProtocols.some((protocol) => Object.hasOwn(plugin.protocols, protocol)),
    ),
  );
  const editorPlugin = $derived(enabledPlugins.find((plugin) => plugin.id === editorPluginId));
  const pendingPlugin = $derived(
    providerPluginFor(session.pendingLogin?.protocol ?? "", enabledPlugins),
  );

  $effect(() => {
    const profileId = session.connectionProfileId;
    if (!session.settings) {
      draft = null;
      draftProfileId = "";
      return;
    }
    if (!draft || draftProfileId !== profileId) {
      draft = structuredClone($state.snapshot(session.settings));
      draftProfileId = profileId;
    }
  });

  const isDirty = $derived.by(() => {
    if (!draft || !session.settings) return false;
    return (
      JSON.stringify($state.snapshot(draft)) !==
      JSON.stringify($state.snapshot(session.settings))
    );
  });

  function setTab(next: SettingsTab): void {
    session.settingsTab = next;
  }

  function choose(id: string): void {
    selected = id;
    const provider = session.providers.find((entry) => entry.profile.id === id);
    editorPluginId = provider
      ? (providerPluginFor(provider.profile.protocol, enabledPlugins)?.id ?? "")
      : "";
  }

  function discard(): void {
    if (!session.settings) return;
    draft = structuredClone($state.snapshot(session.settings));
  }

  async function save(): Promise<void> {
    if (!draft) return;
    busy = true;
    const ok = await session.perform(
      () => session.saveSettings($state.snapshot(draft!)),
      "设置已保存",
    );
    if (ok && session.settings) {
      draft = structuredClone($state.snapshot(session.settings));
    }
    busy = false;
  }

  async function restoreDefaults(): Promise<void> {
    busy = true;
    const ok = await session.perform(
      () => session.request({ type: "restore_default_settings" }),
      "设置已恢复默认",
    );
    if (ok) draft = null;
    busy = false;
  }

  async function remove(id: string, agent: boolean): Promise<void> {
    busy = true;
    let revocationConfirmed = true;
    const ok = await session.perform(async () => {
      const result = await session.request({ type: "delete_provider", id });
      if (result.type === "account_signed_out") {
        revocationConfirmed = result.revocation_confirmed;
      }
      await session.request({ type: "list_providers" });
      await session.request({ type: "get_settings" });
    }, "模型配置已移除");
    if (ok) {
      if (!agent && !revocationConfirmed) {
        session.notice =
          "账号已移除；远程撤销未确认，请在账号服务的设置中断开 Polaris。";
      }
      selected = "";
      editorPluginId = "";
      draft = structuredClone($state.snapshot(session.settings));
    }
    busy = false;
  }

  const showSaveFooter = $derived(
    session.connected &&
      !session.settingsError &&
      Boolean(draft) &&
      isDirty &&
      (effectiveTab === "models" ||
        effectiveTab === "execution" ||
        effectiveTab === "memory"),
  );

  const navItems: Array<{ id: SettingsTab; label: string }> = [
    { id: "models", label: "模型与账号" },
    { id: "execution", label: "执行与上下文" },
    { id: "memory", label: "记忆" },
    { id: "plugins", label: "插件" },
    { id: "connection", label: "连接与外观" },
  ];

  const activeNavLabel = $derived(
    navItems.find((item) => item.id === effectiveTab)?.label ?? "设置",
  );

  const themeOptions: Array<{ mode: ThemeMode; title: string }> = [
    { mode: "system", title: "跟随系统" },
    { mode: "dark", title: "深色" },
    { mode: "light", title: "浅色" },
  ];
</script>

<div class="settings-studio">
  <div class="settings-body">
    <aside class="settings-sidebar">
      {#if onBack}
        <button type="button" class="rail-back-btn" onclick={onBack}>
          <ChevronLeft size={14} />
          <span>返回任务</span>
          <span class="esc-kbd">Esc</span>
        </button>
      {/if}
      <div class="rail-heading">设置</div>
      <nav class="settings-rail" aria-label="设置分类">
        {#each navItems as nav}
          <button
            type="button"
            class="settings-nav-btn"
            class:active={effectiveTab === nav.id}
            onclick={() => setTab(nav.id)}
          >
            {#if nav.id === "models"}
              <Sparkles size={15} />
            {:else if nav.id === "execution"}
              <Cpu size={15} />
            {:else if nav.id === "memory"}
              <BrainCircuit size={15} />
            {:else if nav.id === "plugins"}
              <Puzzle size={15} />
            {:else}
              <Plug size={15} />
            {/if}
            <span>{nav.label}</span>
          </button>
        {/each}
      </nav>
    </aside>

    <div class="settings-pane">
      <div class="settings-scroll">
        <div class="settings-stack">
          <div class="pane-head">
            <h1>{activeNavLabel}</h1>
            {#if onBack}
              <button
                type="button"
                class="esc-close-btn"
                aria-label="返回"
                title="关闭设置 (Esc)"
                onclick={onBack}
              >
                <X size={13} />
                <span>关闭</span>
                <span class="esc-kbd">ESC</span>
              </button>
            {/if}
          </div>
          {#if effectiveTab === "plugins"}
            <PluginSettings {session} />
          {:else if effectiveTab === "connection"}
            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>外观主题</h2>
              </div>

              <div class="theme-grid" role="radiogroup" aria-label="界面颜色">
                {#each themeOptions as opt}
                  <button
                    type="button"
                    class="theme-card"
                    class:active={theme.mode === opt.mode}
                    onclick={() => theme.setMode(opt.mode)}
                  >
                    <div class="theme-preview" data-preview={opt.mode}>
                      <span class="pv-rail"></span>
                      <span class="pv-stage">
                        <span class="pv-bar"></span>
                        <span class="pv-card"></span>
                        <span class="pv-pill"></span>
                      </span>
                    </div>
                    <div class="theme-card-foot">
                      <div class="row-gap">
                        {#if opt.mode === "system"}
                          <Monitor size={14} />
                        {:else if opt.mode === "dark"}
                          <Moon size={14} />
                        {:else}
                          <Sun size={14} />
                        {/if}
                        <strong>{opt.title}</strong>
                      </div>
                    </div>
                  </button>
                {/each}
              </div>
            </section>

            <ConnectionSettings {session} />
          {:else if session.settingsError}
            <section class="surface-card settings-card error-recovery">
              <div class="row-gap">
                <AlertTriangle size={18} />
                <h2>设置无法载入</h2>
              </div>
              <p class="secondary">
                恢复默认设置会重置模型偏好、任务限额与记忆策略；已有 API 配置、凭据、任务历史与记忆数据均会保留。
              </p>
              <div>
                <button class="primary" disabled={busy} onclick={restoreDefaults}>
                  恢复默认设置
                </button>
              </div>
            </section>
          {:else if effectiveTab === "models"}
            {#if draft && session.providers.some((p) => p.ready)}
              <PrimaryModel
                {session}
                onSaved={(id) => {
                  if (draft) draft.primary_provider = id;
                }}
              />
            {/if}

            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>模型与账号</h2>
              </div>

              <div class="setup-actions">
                {#each enabledPlugins as plugin (plugin.id)}
                  <plugin.Setup
                    {session}
                    mode="connect"
                    ui={plugin.ui}
                    create={() => {
                      selected = "";
                      editorPluginId = plugin.id;
                    }}
                  />
                {/each}
              </div>

              {#if pendingPlugin?.Pending}
                <pendingPlugin.Pending {session} mode="pending" ui={pendingPlugin.ui} />
              {/if}

              <div class="provider-list">
                {#each session.providers as p (p.profile.id)}
                  {@const agent = session.isAgent(p.profile.protocol)}
                  {@const protocol = protocolLabel(p.profile.protocol, availablePlugins)}
                  {@const model = session.modelCatalogs[p.profile.id]?.models.find((m) => m.id === p.profile.default_model)}
                  <div
                    class="provider-card"
                    class:selected={selected === p.profile.id}
                  >
                    <button
                      type="button"
                      class="provider-main"
                      onclick={() => choose(p.profile.id)}
                    >
                      <div class="provider-title-row">
                        <strong>{p.profile.name}</strong>
                        {#if protocol !== p.profile.name}
                          <span class="pill sm-pill">{protocol}</span>
                        {/if}
                        {#if p.account}
                          <span
                            class="pill sm-pill"
                            class:success={agent ? p.ready : p.account.authorized}
                            class:warn={p.account.signed_in && !p.account.authorized}
                          >
                            {agent ? (p.ready ? "已连接" : "已断开") :
                              p.account.authorized ? "已授权" : p.account.signed_in ? "未授权" : "已退出"}
                          </span>
                        {:else if p.has_key}
                          <span class="pill sm-pill success">密钥已配置</span>
                        {/if}
                      </div>
                      <span class="provider-sub" title={p.profile.default_model}>
                        {model?.name || p.profile.default_model || "未指定默认模型"}
                        {#if p.account?.email}
                          · {p.account.email}
                        {/if}
                      </span>
                    </button>

                    <button
                      type="button"
                      class="sm ghost danger-hover"
                      aria-label={`移除 ${p.profile.name}`}
                      disabled={busy}
                      onclick={() => remove(p.profile.id, agent)}
                    >
                      <Trash2 size={14} />
                    </button>
                  </div>
                {:else}
                  <div class="empty-providers">尚未配置模型连接。</div>
                {/each}
              </div>
            </section>

            {#if editorPlugin}
              {#key `${editorPlugin.id}:${selected}`}
                <editorPlugin.Editor
                  {session}
                  {item}
                  mode="edit"
                  ui={editorPlugin.ui}
                  onSaved={(id) => {
                    selected = id;
                  }}
                />
              {/key}
            {/if}

            {#if draft}
              <details class="disclosure">
                <summary>
                  <span>高级模型与角色覆盖</span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  {#if !session.primaryIsAgent}
                    <div class="field">
                      <label class="field-label" for="model-preference">选型偏好</label>
                      <textarea
                        id="model-preference"
                        rows="2"
                        bind:value={draft.model_preference}
                        placeholder="常规执行优先低成本，关键验收优先准确"
                      ></textarea>
                    </div>
                  {/if}
                  <div class="binding-list">
                    <RoleBinding
                      label="技术负责人"
                      description="拆分架构与技术方案指导"
                      icon="tech_director"
                      bind:binding={draft.tech_director}
                      {session}
                    />
                    <RoleBinding
                      label="执行者"
                      description="编码、调试与工具调用"
                      icon="executor"
                      bind:binding={draft.executor}
                      {session}
                    />
                    <RoleBinding
                      label="质检负责人"
                      description="旁路监管偏离与验收核查"
                      icon="quality_gate"
                      bind:binding={draft.quality_gate}
                      {session}
                    />
                    <RoleBinding
                      label="记忆反思"
                      description="提取和修订跨任务经验"
                      icon="reflection"
                      bind:binding={draft.memory.reflection}
                      {session}
                    />
                  </div>
                </div>
              </details>
            {/if}
          {:else if draft}
            {#if effectiveTab === "execution"}
              <section class="surface-card settings-card">
                <div class="card-head">
                  <h2>工作目录</h2>
                </div>
                <div class="field">
                  <label class="field-label" for="default-ws">
                    <FolderOpen size={13} />
                    默认工作目录
                  </label>
                  <input
                    id="default-ws"
                    class="mono-input"
                    bind:value={draft.default_workspace}
                    placeholder="/Users/name/project/repo"
                  />
                </div>
              </section>

              <ContextSettings bind:config={draft.context} />

              <details class="disclosure" open={session.settings?.task_budget.max_tokens != null &&
                (session.primaryIsAgent || Boolean(session.cappedAgentRoles(session.settings)))}>
                <summary>
                  <span class="row-gap">
                    <SlidersHorizontal size={14} />
                    <span>任务限额（默认不限）</span>
                  </span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  {#if session.primaryIsAgent}
                    <p class="field-hint">当前主模型需要将任务 token 限额留空，可设置时长和步数。</p>
                  {:else if cappedRoles}
                    <p class="field-hint">要使用{cappedRoles}的指定模型，请清空任务 token 限额，改用时长或步数。</p>
                  {:else}
                    <p class="field-hint">达到限额后将自动停止继续调用。</p>
                  {/if}
                  <div class="field-grid">
                    <OptionalNumber
                      label="任务 token 限额"
                      bind:value={draft.task_budget.max_tokens}
                    />
                    <OptionalNumber
                      label="任务时长限额（秒）"
                      bind:value={draft.task_budget.max_wall_clock_secs}
                    />
                    <OptionalNumber
                      label="任务步数限额"
                      bind:value={draft.task_budget.max_steps}
                    />
                    <OptionalNumber
                      label="最多补做次数"
                      min={0}
                      bind:value={draft.default_max_revisions}
                    />
                  </div>
                </div>
              </details>
            {:else}
              <MemorySettings
                bind:config={draft.memory}
                agentConflict={session.reflectionBudgetConflict(draft.memory)}
                providers={session.providers}
                embeddingPlugins={session.plugins
                  .filter((plugin) => plugin.enabled && plugin.manifest.kind === "embedding")
                  .map((plugin) => plugin.manifest)}
              />
            {/if}
          {:else}
            <div class="loading-box">正在载入设置…</div>
          {/if}
        </div>
      </div>

      {#if showSaveFooter}
        <footer class="settings-footer">
          <span class="dirty-label">有未保存的设置更改</span>
          <div class="row-gap">
            <button type="button" class="sm ghost" disabled={busy} onclick={discard}>
              <RotateCcw size={13} />
              <span>放弃更改</span>
            </button>
            <button type="button" class="primary sm" disabled={busy} onclick={save}>
              <Check size={14} />
              <span>{busy ? "正在保存…" : "保存设置"}</span>
            </button>
          </div>
        </footer>
      {/if}
    </div>
  </div>
</div>

<style>
  .settings-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  .settings-body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 204px minmax(0, 1fr);
    overflow: hidden;
  }

  .settings-sidebar {
    padding: 12px 10px;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    display: flex;
    flex-direction: column;
    gap: 4px;
    overflow-y: auto;
  }

  .rail-back-btn {
    width: 100%;
    justify-content: flex-start;
    gap: 6px;
    padding: 7px 10px;
    margin-bottom: 8px;
    border: 1px solid transparent;
    border-radius: 8px;
    background: transparent;
    color: var(--text-secondary);
    font-size: 12.5px;
    font-weight: 500;
  }

  .rail-back-btn:hover:not(:disabled) {
    background: var(--bg-surface);
    border-color: var(--border-subtle);
    color: var(--text-primary);
  }

  .rail-heading {
    padding: 2px 10px 4px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.05em;
    color: var(--text-muted);
    text-transform: uppercase;
  }

  .settings-rail {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .esc-kbd {
    margin-left: auto;
    font-family: var(--font-mono);
    font-size: 10px;
    padding: 1px 5px;
    border-radius: 4px;
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
    line-height: 1.3;
  }

  .pane-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding-bottom: 2px;
  }

  .pane-head h1 {
    font-size: 18px;
    font-weight: 650;
  }

  .esc-close-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 8px;
    border-radius: 7px;
    border: 1px solid var(--border-subtle);
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
  }

  .esc-close-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .esc-close-btn .esc-kbd {
    margin-left: 2px;
  }

  .settings-nav-btn {
    justify-content: flex-start;
    padding: 8px 11px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    border-radius: 8px;
    font-size: 13px;
  }

  .settings-nav-btn:hover:not(:disabled) {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .settings-nav-btn.active {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .settings-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .settings-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 22px 28px 36px;
  }

  .settings-stack {
    width: 100%;
    max-width: 920px;
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .settings-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 26px;
    border-top: 1px solid var(--border);
    background: var(--bg-surface);
    box-shadow: 0 -6px 20px rgba(0, 0, 0, 0.14);
    flex-shrink: 0;
  }

  .dirty-label {
    font-size: 12.5px;
    color: var(--text-secondary);
    font-weight: 500;
  }

  /* Appearance Theme Cards */
  .theme-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px;
  }

  .theme-card {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    padding: 9px;
    gap: 8px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .theme-card.active {
    border-color: var(--link-color);
    background: var(--link-soft);
  }

  .theme-preview {
    height: 68px;
    border-radius: 7px;
    border: 1px solid var(--border);
    display: grid;
    grid-template-columns: 28% 1fr;
    overflow: hidden;
    background: var(--bg-canvas);
  }

  .pv-rail,
  .pv-stage {
    height: 100%;
  }

  .pv-rail {
    background: var(--bg-rail);
    border-right: 1px solid var(--border);
  }

  .theme-preview[data-preview="system"] {
    background: #ffffff;
  }

  .theme-preview[data-preview="system"] .pv-rail {
    background: #1b1b1e;
  }

  .theme-preview[data-preview="system"] .pv-stage {
    --bg-surface: #ffffff;
    --bg-surface-2: #e7e8ec;
    --border: #d6d8df;
    --link-color: #2563eb;
  }

  .pv-stage {
    padding: 7px;
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .pv-bar {
    background: var(--bg-surface-2);
    height: 7px;
    border-radius: 3px;
    width: 65%;
  }

  .pv-card {
    background: var(--bg-surface);
    border: 1px solid var(--border);
    flex: 1;
    border-radius: 4px;
  }

  .pv-pill {
    background: var(--link-color);
    height: 5px;
    width: 34%;
    border-radius: 99px;
    align-self: flex-end;
  }

  .theme-card-foot strong {
    font-size: 12.5px;
    font-weight: 600;
  }

  /* Models & Providers */
  .setup-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
  }

  .provider-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .provider-card {
    display: flex;
    align-items: center;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    padding-right: 10px;
    transition: border-color 0.15s ease;
  }

  .provider-card:hover {
    border-color: var(--border);
  }

  .provider-card.selected {
    border-color: var(--link-color);
    background: var(--link-soft);
  }

  .provider-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    padding: 11px 13px;
    border: 0;
    background: transparent;
    text-align: left;
    white-space: normal;
  }

  .provider-main:hover:not(:disabled) {
    background: transparent;
  }

  .provider-title-row {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
  }

  .provider-title-row strong {
    font-size: 13.5px;
    font-weight: 600;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
  }

  .provider-sub {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  .danger-hover:hover:not(:disabled) {
    color: var(--status-danger);
    background: var(--status-danger-soft);
  }

  .empty-providers {
    padding: 20px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }

  .binding-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  .error-recovery {
    border-color: color-mix(in srgb, var(--status-warn) 38%, transparent);
  }

  .loading-box {
    padding: 40px 20px;
    text-align: center;
    color: var(--text-muted);
  }

  @media (max-width: 900px) {
    .settings-body {
      grid-template-columns: 1fr;
    }
    .settings-sidebar {
      border-right: 0;
      border-bottom: 1px solid var(--border-subtle);
      padding: 8px 12px;
      gap: 6px;
    }
    .rail-back-btn,
    .rail-heading {
      display: none;
    }
    .settings-rail {
      flex-direction: row;
      overflow-x: auto;
    }
    .settings-scroll {
      padding: 16px 14px 28px;
    }
    .settings-footer {
      padding: 10px 14px;
    }
  }

  @media (max-width: 560px) {
    .theme-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
