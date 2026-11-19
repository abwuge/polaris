<script lang="ts">
  import {
    Play,
    FolderOpen,
    ArrowUpRight,
    CheckSquare,
    Terminal,
    BrainCircuit,
    Sparkles,
    AlertTriangle,
    WifiOff,
    LoaderCircle,
  } from "@lucide/svelte";
  import { openExternal, type Session } from "../lib/session.svelte";
  import TaskWorkspace from "./TaskWorkspace.svelte";

  let { session }: { session: Session } = $props();

  let goal = $state("");
  let workspace = $state("");
  let criteria = $state("");
  let checks = $state("");
  let useMemory = $state(true);
  let showCriteria = $state(false);
  let showChecks = $state(false);
  let busy = $state(false);

  const assistantProvider = $derived(
    session.settings?.assistant.profile_id
      ? session.providers.find(
          (p) => p.profile.id === session.settings?.assistant.profile_id,
        )
      : session.primaryProvider,
  );

  const assistantModel = $derived(
    session.settings?.assistant.model_override ||
      assistantProvider?.profile.default_model ||
      "",
  );

  const criteriaLines = $derived(lines(criteria));
  const checkLines = $derived(lines(checks));
  const resolvedWorkspace = $derived(
    workspace.trim() || session.settings?.default_workspace || "",
  );

  const canStart = $derived(
    session.ready && Boolean(goal.trim()) && Boolean(resolvedWorkspace) && !busy,
  );

  function lines(value: string): string[] {
    return value
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
  }

  async function start(): Promise<void> {
    if (!canStart) return;
    busy = true;
    const ok = await session.perform(() =>
      session.request({
        type: "start_task",
        goal: goal.trim(),
        workspace: resolvedWorkspace,
        use_memory: useMemory,
        dod: { criteria: criteriaLines, checks: checkLines },
      }),
    );
    if (ok) {
      goal = "";
      criteria = "";
      checks = "";
      showCriteria = false;
      showChecks = false;
    }
    busy = false;
  }
</script>

{#if session.selected}
  {#key session.selected}
    <TaskWorkspace {session} />
  {/key}
{:else}
  <div class="launchpad">
    <div class="launchpad-glow" aria-hidden="true"></div>

    <div class="launchpad-inner">
      <header class="launchpad-hero">
        <div class="hero-emblem">
          <img src="./polaris-icon.png" alt="" />
        </div>
        <h1>交由 Polaris 编排执行</h1>
        <p class="hero-sub">
          描述目标与工作目录，助理将按需调度技术负责人、执行者与独立质检协同交付。
        </p>
      </header>

      {#if !session.connected}
        <section class="setup-callout">
          <div class="setup-callout-icon">
            {#if session.connection === "connecting"}
              <LoaderCircle size={18} class="spin" />
            {:else}
              <WifiOff size={18} />
            {/if}
          </div>
          <div class="setup-callout-body">
            <strong>
              {session.connection === "connecting"
                ? "正在连接 Polaris 服务…"
                : "尚未连接到工作环境"}
            </strong>
            <span>
              {session.detail || "前往连接设置配置本机或远程 Polaris 服务地址与令牌。"}
            </span>
          </div>
          <button
            class="primary sm"
            onclick={() => session.openSettings("connection")}
          >
            连接设置
            <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if session.settingsError}
        <section class="setup-callout warn">
          <div class="setup-callout-icon">
            <AlertTriangle size={18} />
          </div>
          <div class="setup-callout-body">
            <strong>设置无法载入</strong>
            <span>可在设置中恢复默认配置，已有 API 凭据与任务历史会保留。</span>
          </div>
          <button
            class="primary sm"
            onclick={() => session.openSettings("models")}
          >
            打开设置
            <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if !session.settings}
        <section class="setup-callout">
          <div class="setup-callout-icon">
            <LoaderCircle size={18} class="spin" />
          </div>
          <div class="setup-callout-body">
            <strong>正在载入工作区配置…</strong>
            <span>正在同步模型与角色配置。</span>
          </div>
        </section>
      {:else if !session.ready}
        <section class="setup-callout accent">
          <div class="setup-callout-icon">
            <Sparkles size={18} />
          </div>
          <div class="setup-callout-body">
            <strong>连接模型即可开始</strong>
            <span>添加任意模型 API，或通过 Continue with ChatGPT 完成订阅授权。</span>
          </div>
          <button
            class="primary sm"
            onclick={() => session.openSettings("models")}
          >
            配置模型
            <ArrowUpRight size={14} />
          </button>
        </section>
      {/if}

      <form
        class="composer-card"
        onsubmit={(e) => {
          e.preventDefault();
          void start();
        }}
      >
        <div class="composer-editor">
          <textarea
            class="goal-textarea"
            aria-label="任务目标"
            rows="4"
            bind:value={goal}
            placeholder="你想完成什么？例如：重构认证模块、修复并发竞态并补充单元测试…"
            onkeydown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                void start();
              }
            }}
          ></textarea>
        </div>

        <div class="composer-workspace">
          <span class="workspace-icon"><FolderOpen size={15} /></span>
          <input
            class="workspace-input"
            aria-label="工作目录"
            bind:value={workspace}
            placeholder={session.settings?.default_workspace ||
              "工作目录路径，例如 /Users/name/project/repo"}
          />
          {#if !workspace && session.settings?.default_workspace}
            <span class="workspace-default-tag">默认</span>
          {/if}
        </div>

        <div class="composer-options">
          <button
            type="button"
            class="option-chip"
            class:active={showCriteria || criteriaLines.length > 0}
            onclick={() => (showCriteria = !showCriteria)}
          >
            <CheckSquare size={13} />
            <span>验收标准</span>
            {#if criteriaLines.length > 0}
              <span class="chip-count">{criteriaLines.length}</span>
            {/if}
          </button>

          <button
            type="button"
            class="option-chip"
            class:active={showChecks || checkLines.length > 0}
            onclick={() => (showChecks = !showChecks)}
          >
            <Terminal size={13} />
            <span>检查命令</span>
            {#if checkLines.length > 0}
              <span class="chip-count">{checkLines.length}</span>
            {/if}
          </button>

          <button
            type="button"
            class="option-chip"
            class:active={useMemory}
            aria-pressed={useMemory}
            onclick={() => (useMemory = !useMemory)}
          >
            <BrainCircuit size={13} />
            <span>长期记忆：{useMemory ? "开启" : "关闭"}</span>
          </button>
        </div>

        {#if showCriteria || showChecks}
          <div class="composer-drawers">
            {#if showCriteria}
              <div class="field">
                <label class="field-label" for="dod-criteria">
                  <CheckSquare size={13} />
                  验收标准（每行一项）
                </label>
                <textarea
                  id="dod-criteria"
                  rows="3"
                  bind:value={criteria}
                  placeholder="例如：&#10;所有 API 响应保持向后兼容&#10;关键错误路径提供清晰提示"
                ></textarea>
              </div>
            {/if}

            {#if showChecks}
              <div class="field">
                <label class="field-label" for="dod-checks">
                  <Terminal size={13} />
                  检查命令（每行一条）
                </label>
                <textarea
                  id="dod-checks"
                  class="mono-input"
                  rows="3"
                  bind:value={checks}
                  placeholder="例如：&#10;cargo test --workspace&#10;npm run check"
                ></textarea>
              </div>
            {/if}
          </div>
        {/if}

        <div class="composer-footer">
          <div class="composer-meta">
            {#if assistantModel}
              <span class="model-pill" title="当前助理模型">
                <Sparkles size={12} />
                <span>{assistantModel}</span>
              </span>
            {/if}
            {#if assistantProvider?.account?.plan_enabled}
              <span class="plan-info">
                ChatGPT · {assistantProvider.account.email}
                <button
                  type="button"
                  class="inline-link"
                  onclick={() =>
                    openExternal("https://chatgpt.com/settings/usage")}
                >
                  查看用量
                </button>
              </span>
            {/if}
          </div>

          <div class="composer-submit">
            <span class="shortcut-hint">⌘↵ 开始</span>
            <button type="submit" class="primary launch-btn" disabled={!canStart}>
              <Play size={14} />
              <span>{busy ? "正在启动…" : "开始任务"}</span>
            </button>
          </div>
        </div>
      </form>
    </div>
  </div>
{/if}

<style>
  .launchpad {
    position: relative;
    flex: 1;
    height: 100%;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 48px 24px 64px;
  }

  .launchpad-glow {
    position: absolute;
    top: -120px;
    left: 50%;
    transform: translateX(-50%);
    width: min(760px, 100%);
    height: 360px;
    background: radial-gradient(
      ellipse at center,
      var(--accent-glow) 0%,
      transparent 70%
    );
    pointer-events: none;
    opacity: 0.9;
  }

  .launchpad-inner {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 740px;
    margin: auto 0;
    display: flex;
    flex-direction: column;
    gap: 20px;
  }

  .launchpad-hero {
    text-align: center;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    margin-bottom: 4px;
  }

  .hero-emblem {
    width: 48px;
    height: 48px;
    border-radius: 14px;
    overflow: hidden;
    box-shadow:
      0 8px 26px rgba(0, 0, 0, 0.3),
      0 0 28px var(--accent-glow);
    margin-bottom: 4px;
  }

  .hero-emblem img {
    width: 100%;
    height: 100%;
    display: block;
  }

  .launchpad-hero h1 {
    font-size: 26px;
    font-weight: 680;
    letter-spacing: -0.03em;
  }

  .hero-sub {
    color: var(--text-secondary);
    font-size: 13.5px;
    max-width: 520px;
    line-height: 1.6;
    text-wrap: balance;
  }

  /* Setup Callout */
  .setup-callout {
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 13px 16px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
  }

  .setup-callout.accent {
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 6%, var(--bg-surface));
  }

  .setup-callout.warn {
    border-color: color-mix(in srgb, var(--status-warn) 38%, transparent);
    background: color-mix(in srgb, var(--status-warn) 6%, var(--bg-surface));
  }

  .setup-callout-icon {
    width: 36px;
    height: 36px;
    border-radius: 10px;
    display: grid;
    place-items: center;
    background: var(--bg-surface-2);
    color: var(--accent);
    flex-shrink: 0;
  }

  .setup-callout.warn .setup-callout-icon {
    color: var(--status-warn);
  }

  .setup-callout-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .setup-callout-body strong {
    font-size: 13.5px;
    font-weight: 600;
  }

  .setup-callout-body span {
    font-size: 12.5px;
    color: var(--text-secondary);
    line-height: 1.45;
  }

  /* Composer Card */
  .composer-card {
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-xl);
    box-shadow: var(--shadow-md);
    overflow: hidden;
    display: flex;
    flex-direction: column;
    transition: border-color 0.2s ease, box-shadow 0.2s ease;
  }

  .composer-card:focus-within {
    border-color: var(--accent-border);
    box-shadow:
      var(--shadow-md),
      0 0 0 3px var(--accent-soft);
  }

  .composer-editor {
    padding: 18px 20px 10px;
  }

  .goal-textarea {
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 0 !important;
    font-size: 15.5px;
    line-height: 1.65;
    min-height: 112px;
    resize: none;
  }

  .composer-workspace {
    display: flex;
    align-items: center;
    gap: 8px;
    margin: 4px 16px 12px;
    padding: 7px 12px;
    border-radius: 10px;
    background: var(--bg-input);
    border: 1px solid var(--border-subtle);
  }

  .composer-workspace:focus-within {
    border-color: var(--accent-border);
  }

  .workspace-icon {
    color: var(--text-muted);
    display: flex;
    flex-shrink: 0;
  }

  .workspace-input {
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 0 !important;
    font-family: var(--font-mono);
    font-size: 12.5px;
    color: var(--text-primary);
  }

  .workspace-default-tag {
    font-size: 10.5px;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    color: var(--text-muted);
    border: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .composer-options {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    padding: 0 16px 14px;
  }

  .option-chip {
    padding: 5px 11px;
    font-size: 12px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
  }

  .option-chip.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--accent);
  }

  .chip-count {
    font-size: 10.5px;
    font-weight: 650;
    min-width: 16px;
    height: 16px;
    padding: 0 4px;
    border-radius: var(--radius-pill);
    background: var(--accent);
    color: var(--accent-ink);
    display: inline-grid;
    place-items: center;
    font-variant-numeric: tabular-nums;
  }

  .composer-drawers {
    padding: 14px 16px;
    border-top: 1px solid var(--border-subtle);
    background: color-mix(in srgb, var(--bg-surface-2) 55%, transparent);
    display: grid;
    gap: 14px;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px;
  }

  .composer-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-wrap: wrap;
  }

  .composer-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    min-width: 0;
  }

  .model-pill {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 12px;
    font-family: var(--font-mono);
    color: var(--text-secondary);
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .plan-info {
    font-size: 12px;
    color: var(--text-muted);
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }

  .inline-link {
    border: 0;
    background: transparent;
    padding: 0;
    font-size: 12px;
    color: var(--accent);
    text-decoration: underline;
    text-underline-offset: 2px;
  }

  .inline-link:hover:not(:disabled) {
    background: transparent;
    color: var(--accent-hover);
  }

  .composer-submit {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-left: auto;
  }

  .shortcut-hint {
    font-size: 11.5px;
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .launch-btn {
    padding: 8px 16px;
    border-radius: 10px;
  }

  :global(.spin) {
    animation: spin 1s linear infinite;
  }

  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }

  @media (max-width: 600px) {
    .launchpad {
      padding: 24px 14px 40px;
    }
    .launchpad-hero h1 {
      font-size: 22px;
    }
    .setup-callout {
      flex-wrap: wrap;
    }
    .shortcut-hint {
      display: none;
    }
  }
</style>
