<script lang="ts">
  import {
    Plus,
    Check,
    ExternalLink,
    Sparkles,
    Cpu,
    Layers,
    BrainCircuit,
    Palette,
    Plug,
    FolderOpen,
    Container,
    Laptop,
    RefreshCw,
    Trash2,
    LogOut,
    ChevronDown,
    SlidersHorizontal,
    AlertTriangle,
    Monitor,
    Sun,
    Moon,
  } from "@lucide/svelte";
  import type { Session, SettingsTab } from "../lib/session.svelte";
  import { openExternal } from "../lib/session.svelte";
  import type { AppSettings, ModelOption } from "../lib/protocol/generated";
  import { protocolLabel } from "../lib/i18n";
  import ApiProviderEditor from "./ApiProviderEditor.svelte";
  import RoleBinding from "./RoleBinding.svelte";
  import MemorySettings from "./MemorySettings.svelte";
  import ConnectionSettings from "./ConnectionSettings.svelte";
  import ContextSettings from "./ContextSettings.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";
  import type { Theme, ThemeMode } from "../lib/theme.svelte";

  let { session, theme }: { session: Session; theme: Theme } = $props();

  let draft = $state<AppSettings | null>(null);
  let selected = $state("");
  let editing = $state(false);
  let models = $state<ModelOption[]>([]);
  let model = $state("");
  let busy = $state(false);

  const tab = $derived(session.settingsTab);
  const effectiveTab = $derived<SettingsTab>(
    !session.connected && tab !== "appearance" ? "connection" : tab,
  );

  const item = $derived(
    session.providers.find((p) => p.profile.id === selected) ?? null,
  );

  $effect(() => {
    if (!draft && session.settings) {
      draft = structuredClone($state.snapshot(session.settings));
    }
  });

  function setTab(next: SettingsTab): void {
    session.settingsTab = next;
  }

  async function choose(id: string): Promise<void> {
    selected = id;
    editing = true;
    models = [];
    model =
      session.providers.find((p) => p.profile.id === id)?.profile
        .default_model || "";
    if (
      session.providers.find((p) => p.profile.id === id)?.account?.plan_enabled
    ) {
      await session.perform(async () => {
        const result = await session.request({
          type: "list_provider_models",
          provider_id: id,
        });
        if (result.type === "provider_models" && selected === id) {
          models = result.models;
        }
      });
    }
  }

  async function save(): Promise<void> {
    if (!draft) return;
    busy = true;
    await session.perform(
      () => session.saveSettings($state.snapshot(draft!)),
      "设置已保存",
    );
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

  async function remove(id: string): Promise<void> {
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
      if (!revocationConfirmed) {
        session.notice =
          "账号已移除；远程撤销未确认，可在 ChatGPT 设置中断开 Polaris。";
      }
      selected = "";
      editing = false;
      draft = structuredClone($state.snapshot(session.settings));
    }
    busy = false;
  }

  async function signOut(id: string): Promise<void> {
    await session.perform(() =>
      session.request({ type: "sign_out_account", provider_id: id }),
    );
  }

  async function saveModel(): Promise<void> {
    if (!item) return;
    busy = true;
    await session.perform(
      () =>
        session.request({
          type: "upsert_provider",
          ...item.profile,
          default_model: model,
        }),
      "模型已保存",
    );
    busy = false;
  }

  const showSaveFooter = $derived(
    session.connected &&
      !session.settingsError &&
      Boolean(draft) &&
      (tab === "execution" || tab === "context" || tab === "memory"),
  );

  const navItems: Array<{ id: SettingsTab; label: string }> = [
    { id: "models", label: "模型与账号" },
    { id: "execution", label: "执行与角色" },
    { id: "context", label: "上下文压缩" },
    { id: "memory", label: "记忆策略" },
    { id: "appearance", label: "外观主题" },
    { id: "connection", label: "工作环境" },
  ];

  const themeOptions: Array<{ mode: ThemeMode; title: string; desc: string }> = [
    { mode: "system", title: "跟随系统", desc: "自动匹配操作系统浅色/深色外观" },
    { mode: "dark", title: "深邃松影", desc: "低眩光深色画布，适合长时间聚焦" },
    { mode: "light", title: "青瓷浅色", desc: "高对比度柔和浅色，日间清晰明快" },
  ];
</script>

<div class="settings-studio">
  <header class="settings-header">
    <div>
      <h1>设置</h1>
      <p class="muted">管理模型接入、团队角色分配、上下文压缩、记忆与工作环境。</p>
    </div>
  </header>

  <div class="settings-body">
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
          {:else if nav.id === "context"}
            <Layers size={15} />
          {:else if nav.id === "memory"}
            <BrainCircuit size={15} />
          {:else if nav.id === "appearance"}
            <Palette size={15} />
          {:else}
            <Plug size={15} />
          {/if}
          <span>{nav.label}</span>
        </button>
      {/each}
    </nav>

    <div class="settings-pane">
      <div class="settings-scroll">
        <div class="settings-stack">
          {#if tab === "appearance"}
            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>外观主题</h2>
                <p class="field-hint">
                  切换界面色彩风格，偏好将自动保存在当前设备。
                </p>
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
                      <span class="muted">{opt.desc}</span>
                    </div>
                  </button>
                {/each}
              </div>
            </section>
          {:else if tab === "connection" || !session.connected}
            <ConnectionSettings {session} />
          {:else if session.settingsError}
            <section class="surface-card settings-card error-recovery">
              <div class="row-gap">
                <AlertTriangle size={18} />
                <h2>设置无法载入</h2>
              </div>
              <p class="secondary">
                恢复默认设置会重置角色绑定、任务限额与记忆策略；已有 API 配置、凭据、任务历史与记忆数据均会保留。
              </p>
              <div>
                <button
                  class="primary"
                  disabled={busy}
                  onclick={restoreDefaults}
                >
                  恢复默认设置
                </button>
              </div>
            </section>
          {:else if tab === "models"}
            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>模型与账号</h2>
                <p class="field-hint">
                  配置一个模型即可开始工作；如需按角色区分规划与执行模型，可前往“执行与角色”。
                </p>
              </div>

              <div class="setup-actions">
                {#if session.enabledProtocols.includes("chat_gpt")}
                <button
                  type="button"
                  class="chatgpt-cta"
                  disabled={session.loginPending}
                  onclick={() => session.login("chat_gpt")}
                >
                  <Sparkles size={15} />
                  <span>Continue with ChatGPT</span>
                </button>
                {/if}
                {#if session.enabledProtocols.some((protocol) => protocol !== "chat_gpt")}
                <button
                  type="button"
                  onclick={() => {
                    selected = "";
                    editing = true;
                  }}
                >
                  <Plus size={15} />
                  <span>添加 API 配置</span>
                </button>
                {/if}
              </div>

              {#if session.loginPending}
                <div class="oauth-banner">
                  <div>
                    <strong>等待在浏览器中完成 ChatGPT 授权</strong>
                    {#if !window.__POLARIS_BOOTSTRAP__}
                      <p class="field-hint">
                        请在运行 Polaris 服务的电脑上打开登录页完成回调。
                      </p>
                    {/if}
                  </div>
                  <div class="row-gap">
                    <button
                      type="button"
                      class="sm primary"
                      onclick={() => openExternal(session.loginUrl)}
                    >
                      打开登录页
                      <ExternalLink size={13} />
                    </button>
                    <button
                      type="button"
                      class="sm"
                      onclick={() => session.cancelLogin()}
                    >
                      取消登录
                    </button>
                  </div>
                </div>
              {/if}

              <div class="provider-list">
                {#each session.providers as p (p.profile.id)}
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
                        <span class="pill sm-pill">
                          {protocolLabel(p.profile.protocol)}
                        </span>
                        {#if p.account}
                          <span
                            class="pill sm-pill"
                            class:success={p.account.plan_enabled}
                            class:warn={p.account.signed_in &&
                              !p.account.plan_enabled}
                          >
                            {p.account.plan_enabled
                              ? "订阅已授权"
                              : p.account.signed_in
                                ? "订阅未授权"
                                : "已退出"}
                          </span>
                        {:else if p.has_key}
                          <span class="pill sm-pill success">密钥已配置</span>
                        {/if}
                      </div>
                      <span class="provider-sub">
                        {p.profile.default_model || "未指定默认模型"}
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
                      onclick={() => remove(p.profile.id)}
                    >
                      <Trash2 size={14} />
                    </button>
                  </div>
                {:else}
                  <div class="empty-providers">
                    尚未配置任何模型提供方，点击上方按钮接入 ChatGPT 或 API。
                  </div>
                {/each}
              </div>

              {#if draft && session.providers.length > 0}
                <div class="field default-provider-field">
                  <label class="field-label" for="default-provider">
                    默认执行配置
                  </label>
                  <select
                    id="default-provider"
                    bind:value={draft.executor.profile_id}
                    onchange={() => save()}
                  >
                    <option value="">自动选择可用配置</option>
                    {#each session.providers as p}
                      <option value={p.profile.id}>{p.profile.name}</option>
                    {/each}
                  </select>
                </div>
              {/if}
            </section>

            {#if editing}
              {#if item?.profile.protocol === "chat_gpt"}
                <section class="surface-card settings-card">
                  <div class="row-between">
                    <div>
                      <h2>{item.profile.name}</h2>
                      <p class="field-hint">
                        {item.account?.email || "ChatGPT 订阅授权账号"}
                      </p>
                    </div>
                    <div class="row-gap">
                      <button
                        type="button"
                        class="sm"
                        disabled={session.loginPending}
                        onclick={() => session.login(item!.profile.protocol, item!.profile.id)}
                      >
                        {item.account?.plan_enabled
                          ? "重新授权"
                          : "登录并授权订阅"}
                      </button>
                      {#if item.account?.signed_in}
                        <button
                          type="button"
                          class="sm"
                          onclick={() => signOut(item!.profile.id)}
                        >
                          <LogOut size={13} />
                          退出账号
                        </button>
                      {/if}
                      <button
                        type="button"
                        class="sm ghost"
                        onclick={() =>
                          openExternal("https://chatgpt.com/settings/usage")}
                      >
                        用量与额度
                        <ExternalLink size={13} />
                      </button>
                    </div>
                  </div>

                  {#if item.account?.plan_enabled}
                    <div class="field">
                      <label class="field-label" for="chatgpt-model">
                        默认推理模型
                      </label>
                      <select id="chatgpt-model" bind:value={model}>
                        {#if model && !models.some((m) => m.id === model)}
                          <option value={model}>{model}</option>
                        {/if}
                        {#each models as m}
                          <option value={m.id}>{m.name}</option>
                        {/each}
                      </select>
                    </div>
                    <div class="form-actions">
                      <button
                        type="button"
                        class="sm"
                        onclick={() => choose(item!.profile.id)}
                      >
                        <RefreshCw size={13} />
                        刷新模型列表
                      </button>
                      <button
                        type="button"
                        class="primary sm"
                        disabled={!model || busy}
                        onclick={saveModel}
                      >
                        <Check size={13} />
                        保存模型
                      </button>
                    </div>
                  {/if}
                </section>
              {:else}
                {#key selected}
                  <ApiProviderEditor
                    {session}
                    {item}
                    onSaved={(id) => {
                      selected = id;
                    }}
                  />
                {/key}
              {/if}
            {/if}
          {:else if draft}
            {#if tab === "execution"}
              <section class="surface-card settings-card">
                <div class="card-head">
                  <h2>工作目录</h2>
                  <p class="field-hint">
                    启动新任务时的默认项目路径，每次任务也可以单独指定。
                  </p>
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

              <section class="surface-card settings-card">
                <div class="card-head">
                  <h2>团队角色模型绑定</h2>
                  <p class="field-hint">
                    留空时自动沿用默认配置；可为规划、指导、执行与质检分别指定不同模型。
                  </p>
                </div>
                <div class="binding-list">
                  <RoleBinding
                    label="助理 / 目标守护"
                    description="承接用户目标与总控调度"
                    icon="assistant"
                    binding={draft.assistant}
                    providers={session.providers}
                  />
                  <RoleBinding
                    label="技术负责人"
                    description="拆分架构与技术方案指导"
                    icon="tech_director"
                    binding={draft.tech_director}
                    providers={session.providers}
                  />
                  <RoleBinding
                    label="执行者"
                    description="编码、调试与工具调用"
                    icon="executor"
                    binding={draft.executor}
                    providers={session.providers}
                  />
                  <RoleBinding
                    label="质检负责人"
                    description="旁路监管偏离与验收核查"
                    icon="quality_gate"
                    binding={draft.quality_gate}
                    providers={session.providers}
                  />
                </div>
              </section>

              <section class="surface-card settings-card">
                <div class="card-head">
                  <h2>执行环境</h2>
                  <p class="field-hint">
                    选择执行者运行命令与修改文件所处的隔离环境。
                  </p>
                </div>

                <div class="env-mode-grid" role="radiogroup" aria-label="执行环境">
                  <button
                    type="button"
                    class="env-mode-card"
                    class:active={draft.sandbox.kind === "local"}
                    onclick={() => {
                      if (draft) draft.sandbox.kind = "local";
                    }}
                  >
                    <Laptop size={16} />
                    <div>
                      <strong>本机执行</strong>
                      <span class="muted">直接使用当前主机工具链与环境</span>
                    </div>
                  </button>
                  <button
                    type="button"
                    class="env-mode-card"
                    class:active={draft.sandbox.kind === "docker"}
                    onclick={() => {
                      if (draft) draft.sandbox.kind = "docker";
                    }}
                  >
                    <Container size={16} />
                    <div>
                      <strong>Docker 容器</strong>
                      <span class="muted">在隔离容器镜像中受限运行</span>
                    </div>
                  </button>
                </div>

                {#if draft.sandbox.kind === "docker"}
                  <div class="docker-fields">
                    <div class="field">
                      <label class="field-label" for="docker-img">镜像名称</label>
                      <input
                        id="docker-img"
                        class="mono-input"
                        bind:value={draft.sandbox.docker_image}
                      />
                    </div>
                    <div class="field-grid">
                      <div class="field">
                        <label class="field-label" for="docker-mem">
                          内存上限（MB）
                        </label>
                        <input
                          id="docker-mem"
                          type="number"
                          min="128"
                          bind:value={draft.sandbox.docker_memory_mb}
                        />
                      </div>
                      <div class="field">
                        <label class="field-label" for="docker-cpu">
                          CPU 核数
                        </label>
                        <input
                          id="docker-cpu"
                          type="number"
                          min="0.1"
                          step="0.1"
                          bind:value={draft.sandbox.docker_cpus}
                        />
                      </div>
                    </div>
                  </div>
                {/if}
              </section>

              <details class="disclosure">
                <summary>
                  <span class="row-gap">
                    <SlidersHorizontal size={14} />
                    <span>任务限额与运行节奏</span>
                  </span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  <p class="field-hint">
                    默认持续运行直至验收完成或手动停止。填写限额后，达到上限将自动停止继续调用；token 用量以接口返回值为准。
                  </p>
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
                    <div class="field">
                      <label class="field-label" for="supervise-every">
                        监管间隔（步）
                      </label>
                      <input
                        id="supervise-every"
                        type="number"
                        min="1"
                        bind:value={draft.default_supervise_every}
                      />
                    </div>
                    <div class="field">
                      <label class="field-label" for="checkpoint-every">
                        检查点间隔（步）
                      </label>
                      <input
                        id="checkpoint-every"
                        type="number"
                        min="1"
                        bind:value={draft.default_checkpoint_every}
                      />
                    </div>
                  </div>
                </div>
              </details>
            {:else if tab === "context"}
              <ContextSettings bind:config={draft.context} />
            {:else}
              <MemorySettings
                bind:config={draft.memory}
                providers={session.providers}
              />
            {/if}
          {:else}
            <div class="loading-box">正在载入设置…</div>
          {/if}
        </div>
      </div>

      {#if showSaveFooter}
        <footer class="settings-footer">
          <span class="muted">修改后点击保存即可同步到 Polaris 服务。</span>
          <button
            type="button"
            class="primary"
            disabled={busy}
            onclick={save}
          >
            <Check size={15} />
            <span>{busy ? "正在保存…" : "保存设置"}</span>
          </button>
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

  .settings-header {
    padding: 16px 24px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .settings-header p {
    margin-top: 3px;
  }

  .settings-body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 210px minmax(0, 1fr);
    overflow: hidden;
  }

  .settings-rail {
    padding: 14px 12px;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    display: flex;
    flex-direction: column;
    gap: 4px;
    overflow-y: auto;
  }

  .settings-nav-btn {
    justify-content: flex-start;
    padding: 9px 12px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    border-radius: 9px;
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
    max-width: 780px;
    display: flex;
    flex-direction: column;
    gap: 18px;
  }

  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .settings-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 28px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  /* Appearance Theme Cards */
  .theme-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 12px;
  }

  .theme-card {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    padding: 10px;
    gap: 10px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .theme-card.active {
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 8%, var(--bg-surface));
    box-shadow: 0 0 0 1px var(--accent-soft);
  }

  .theme-preview {
    height: 76px;
    border-radius: 8px;
    border: 1px solid var(--border);
    display: grid;
    grid-template-columns: 28% 1fr;
    overflow: hidden;
    background-clip: padding-box;
  }

  .pv-rail,
  .pv-stage {
    height: 100%;
  }

  .theme-preview[data-preview="dark"] {
    background: #0c110e;
  }
  .theme-preview[data-preview="dark"] .pv-rail {
    background: #131b17;
    border-right: 1px solid rgba(210, 236, 220, 0.1);
  }
  .theme-preview[data-preview="dark"] .pv-bar {
    background: #1b2520;
  }
  .theme-preview[data-preview="dark"] .pv-card {
    background: #161f1a;
    border: 1px solid rgba(210, 236, 220, 0.1);
  }
  .theme-preview[data-preview="dark"] .pv-pill {
    background: #9ae0b0;
  }

  .theme-preview[data-preview="light"] {
    background: #f3f6f2;
  }
  .theme-preview[data-preview="light"] .pv-rail {
    background: #e7ede5;
    border-right: 1px solid rgba(20, 48, 32, 0.1);
  }
  .theme-preview[data-preview="light"] .pv-bar {
    background: #ffffff;
  }
  .theme-preview[data-preview="light"] .pv-card {
    background: #ffffff;
    border: 1px solid rgba(20, 48, 32, 0.1);
  }
  .theme-preview[data-preview="light"] .pv-pill {
    background: #1f5e3e;
  }

  .theme-preview[data-preview="system"] {
    background: linear-gradient(135deg, #0c110e 50%, #f3f6f2 50%);
  }
  .theme-preview[data-preview="system"] .pv-rail {
    background: rgba(20, 32, 26, 0.85);
    border-right: 1px solid rgba(154, 224, 176, 0.2);
  }
  .theme-preview[data-preview="system"] .pv-bar {
    background: rgba(154, 224, 176, 0.18);
  }
  .theme-preview[data-preview="system"] .pv-card {
    background: rgba(255, 255, 255, 0.14);
    border: 1px solid rgba(154, 224, 176, 0.2);
  }
  .theme-preview[data-preview="system"] .pv-pill {
    background: #6fe7a8;
  }

  .pv-stage {
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .pv-bar {
    height: 8px;
    border-radius: 3px;
    width: 65%;
  }

  .pv-card {
    flex: 1;
    border-radius: 4px;
  }

  .pv-pill {
    height: 6px;
    width: 34%;
    border-radius: 99px;
    align-self: flex-end;
  }

  .theme-card-foot {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .theme-card-foot strong {
    font-size: 13px;
    font-weight: 600;
  }

  /* Models & Providers */
  .setup-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
  }

  .chatgpt-cta {
    background: var(--text-primary);
    border-color: var(--text-primary);
    color: var(--bg-canvas);
    font-weight: 600;
    padding: 9px 16px;
  }

  .chatgpt-cta:hover:not(:disabled) {
    opacity: 0.9;
    background: var(--text-primary);
    border-color: var(--text-primary);
  }

  .oauth-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    padding: 13px 15px;
    border-radius: var(--radius-md);
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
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
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 8%, var(--bg-surface));
  }

  .provider-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 5px;
    padding: 13px 14px;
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

  .default-provider-field {
    padding-top: 6px;
    border-top: 1px solid var(--border-subtle);
  }

  .binding-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .env-mode-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }

  .env-mode-card {
    display: flex;
    align-items: flex-start;
    justify-content: flex-start;
    gap: 11px;
    padding: 13px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .env-mode-card.active {
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 8%, var(--bg-surface));
    color: var(--text-primary);
  }

  .env-mode-card div {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .env-mode-card strong {
    font-size: 13.5px;
    font-weight: 600;
  }

  .docker-fields {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding-top: 4px;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  .form-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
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
    .settings-rail {
      flex-direction: row;
      overflow-x: auto;
      border-right: 0;
      border-bottom: 1px solid var(--border-subtle);
      padding: 10px 14px;
    }
    .settings-scroll {
      padding: 18px 16px 32px;
    }
    .settings-footer {
      padding: 12px 16px;
    }
    .theme-grid {
      grid-template-columns: 1fr;
    }
    .env-mode-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
