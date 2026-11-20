<script lang="ts">
  import {
    Play,
    FolderOpen,
    ArrowUpRight,
    CheckSquare,
    Terminal,
    ChevronDown,
    SlidersHorizontal,
    Sparkles,
    AlertTriangle,
    WifiOff,
    LoaderCircle,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import PrimaryModel from "./PrimaryModel.svelte";
  import TaskWorkspace from "./TaskWorkspace.svelte";

  let { session }: { session: Session } = $props();

  let goal = $state("");
  let workspace = $state("");
  let criteria = $state("");
  let checks = $state("");
  let useMemory = $state(true);
  let showOptions = $state(false);
  let showModels = $state(false);
  let busy = $state(false);

  const assistantModel = $derived(session.primaryProvider?.profile.default_model || "");

  const criteriaLines = $derived(lines(criteria));
  const checkLines = $derived(lines(checks));
  const resolvedWorkspace = $derived(
    workspace.trim() || session.settings?.default_workspace || "",
  );

  const canStart = $derived(
    session.ready && Boolean(goal.trim()) && Boolean(resolvedWorkspace) && !busy && !showModels,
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
      useMemory = true;
      showOptions = false;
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
                ? "正在连接…"
                : "尚未连接到工作环境"}
            </strong>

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
            <strong>正在载入设置…</strong>
          </div>
        </section>
      {:else if !session.ready}
        <section class="setup-callout accent">
          <div class="setup-callout-icon">
            <Sparkles size={18} />
          </div>
          <div class="setup-callout-body">
            <strong>连接模型即可开始</strong>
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
            placeholder="你想完成什么？"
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
              "工作目录"}
          />

        </div>

        {#if showOptions}
          <div class="composer-drawers">
            <div class="field">
              <label class="field-label" for="dod-criteria">
                <CheckSquare size={13} />
                补充验收条件
              </label>
              <textarea
                id="dod-criteria"
                rows="3"
                bind:value={criteria}

              ></textarea>
            </div>

            <div class="field">
              <label class="field-label" for="dod-checks">
                <Terminal size={13} />
                检查命令
              </label>
              <textarea
                id="dod-checks"
                class="mono-input"
                rows="3"
                bind:value={checks}

              ></textarea>
            </div>
            {#if session.settings?.memory.enabled}
              <label class="memory-option">
                <input type="checkbox" checked={!useMemory}
                  onchange={(event) => { useMemory = !event.currentTarget.checked; }} />
                本次不使用长期记忆
              </label>
            {/if}
          </div>
        {/if}

        <div class="composer-footer">
          <div class="composer-meta">
            {#if assistantModel}
              <button type="button" class="model-pill" aria-expanded={showModels}
                aria-label={`切换主模型，当前 ${assistantModel}`}
                onclick={() => { showModels = !showModels; }}>
                <Sparkles size={12} />
                <span>{assistantModel}</span>
                <ChevronDown size={12} />
              </button>
            {/if}
            <button type="button" class="composer-more ghost" aria-expanded={showOptions}
              onclick={() => { showOptions = !showOptions; }}>
              <SlidersHorizontal size={13} />
              <span>更多选项</span>
              {#if !useMemory || criteriaLines.length || checkLines.length}<span aria-label="已设置选项">·</span>{/if}
            </button>
          </div>

          <div class="composer-submit">
            <button type="submit" class="primary launch-btn" disabled={!canStart}>
              <Play size={14} />
              <span>{busy ? "正在启动…" : "开始任务"}</span>
            </button>
          </div>
        </div>
      </form>

      {#if showModels}
        <PrimaryModel {session} compact onSaved={() => { showModels = false; }} />
      {/if}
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


  .composer-more {
    font-size: 12px;
    color: var(--text-secondary);
  }

  .memory-option {
    display: flex;
    gap: 8px;
    align-items: center;
    font-size: 13px;
  }

  .memory-option input {
    width: auto;
    margin: 0;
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




  .composer-submit {
    display: flex;
    align-items: center;
    gap: 10px;
    margin-left: auto;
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
    .setup-callout {
      flex-wrap: wrap;
    }
  }
</style>
