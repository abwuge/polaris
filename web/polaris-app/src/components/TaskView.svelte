<script lang="ts">
  import polarisIcon from "../../../../assets/branding/polaris-icon.svg";
  import {
    Play,
    ArrowUpRight,
    Sparkles,
    AlertTriangle,
    WifiOff,
    LoaderCircle,
  } from "@lucide/svelte";
  import type { ModelOption, TaskReasoning } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import ImagePreviews from "./ImagePreviews.svelte";
  import TaskMemoryToggle from "./TaskMemoryToggle.svelte";
  import TaskModelMenu from "./TaskModelMenu.svelte";
  import WorkspacePicker from "./WorkspacePicker.svelte";
  import TaskWorkspace from "./TaskWorkspace.svelte";

  let { session, onOpen }: { session: Session; onOpen: (id: string) => void } = $props();

  const draft = $derived(session.taskDraft);
  const clipboard = $derived(draft.clipboard);
  let changingModel = $state(false);
  const reasoningStorageKey = "polaris.task-reasoning";
  let preferences = $state(readReasoningPreferences());
  const primary = $derived(session.primaryProvider?.profile);
  const primaryModel = $derived(primary && session.modelCatalogs[primary.id]?.models
    .find((entry) => entry.id === primary.default_model));

  function modelKey(providerId: string, model: string): string {
    return JSON.stringify([session.connectionProfileId, providerId, model]);
  }

  function getEffort(providerId: string, model: string, option: ModelOption | undefined): string {
    const saved = preferences[modelKey(providerId, model)];
    const levels = option?.reasoning_efforts;
    if (typeof saved === "string" && saved &&
      (session.modelCatalogs[providerId]?.status === "loading" || levels?.includes(saved))) {
      return saved;
    }
    const preferred = option?.default_reasoning_effort;
    if (preferred && (!levels?.length || levels.includes(preferred))) return preferred;
    if (!levels?.length || levels.includes("medium")) return "medium";
    return levels[Math.floor(levels.length / 2)];
  }

  const reasoning: TaskReasoning | undefined = $derived(primary && {
    provider_id: primary.id,
    model: primary.default_model,
    effort: getEffort(primary.id, primary.default_model, primaryModel),
    ...(draft.allRoles ? { all_roles: true } : {}),
  });

  function readReasoningPreferences(): Record<string, unknown> {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(reasoningStorageKey) ?? "{}");
      if (saved && typeof saved === "object" && !Array.isArray(saved)) {
        return saved as Record<string, unknown>;
      }
    } catch {
      // Preferences remain usable for the session when storage is unavailable.
    }
    return {};
  }

  function chooseReasoning(providerId: string, model: string, effort: string): void {
    const key = modelKey(providerId, model);
    if (preferences[key] === effort) return;
    preferences[key] = effort;
    try {
      localStorage.setItem(reasoningStorageKey, JSON.stringify(preferences));
    } catch {
      // Keep the choice in memory if it cannot be saved.
    }
  }
  const busy = $derived(draft.busy);

  const resolvedWorkspace = $derived(session.projectWorkspace);
  const waitingForEffort = $derived(primary && session.modelCatalogs[primary.id]?.status === "loading");
  const budgetConflict = $derived(session.primaryIsAgent && session.settings?.task_budget.max_tokens != null);
  const cappedRoles = $derived(draft.allRoles ? "" : session.cappedAgentRoles(session.settings));
  const unavailable = $derived(session.primaryIsAgent && !waitingForEffort &&
    !primaryModel?.default_reasoning_effort && !primaryModel?.reasoning_efforts?.length);

  const canStart = $derived(
    session.ready && !session.updating && !waitingForEffort && !budgetConflict && !unavailable &&
    Boolean(draft.goal.trim() || clipboard.images.length) && !clipboard.reading &&
    Boolean(resolvedWorkspace) && !busy && !changingModel,
  );

  async function start(): Promise<void> {
    if (!canStart) return;
    const submitted = draft;
    submitted.busy = true;
    const ok = await session.perform(() =>
      session.request({
        type: "start_task",
        request_id: crypto.randomUUID(),
        goal: submitted.goal.trim(),
        workspace: resolvedWorkspace,
        use_memory: submitted.useMemory,
        reasoning,
        ...(clipboard.images.length ? { images: [...clipboard.images] } : {}),
      }),
    );
    if (ok) {
      submitted.goal = "";
      submitted.clipboard.clear();
      submitted.useMemory = true;
      submitted.allRoles = false;
    }
    submitted.busy = false;
  }
</script>

{#if session.selected}
  {#key session.selected}
    <TaskWorkspace {session} {onOpen} />
  {/key}
{:else}
  <div class="launchpad">

    <div class="launchpad-inner">
      <header class="launchpad-hero">
        <img class="hero-emblem" src={polarisIcon} alt="" />
        <h1>新建任务</h1>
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
      {:else if budgetConflict}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>此连接不支持任务 token 限额。请切换模型或清空限额。</strong>
          </div>
          <button class="primary sm" onclick={() => session.openSettings("execution")}>
            调整限额 <ArrowUpRight size={14} />
          </button>
        </section>
      {:else if unavailable}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>无法确认所选模型的思考档位，请重新加载或切换模型。</strong>
          </div>
          <button class="primary sm"
            onclick={() => session.primaryProvider && session.refreshModelCatalog(session.primaryProvider)}>
            重新加载
          </button>
        </section>
      {:else if cappedRoles}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>{cappedRoles}使用的模型不支持任务 token 限额。</strong>
          </div>
          <button class="primary sm" disabled={busy || changingModel} onclick={() => (draft.allRoles = true)}>
            本次全用主模型
          </button>
        </section>
      {:else if draft.useMemory && session.reflectionBudgetConflict(session.settings.memory)}
        <section class="setup-callout warn">
          <div class="setup-callout-icon"><AlertTriangle size={18} /></div>
          <div class="setup-callout-body">
            <strong>当前反思模型不支持 token 限额，仍可召回已有记忆。</strong>
          </div>
          <button class="primary sm" onclick={() => session.openSettings("memory")}>
            调整反思限额 <ArrowUpRight size={14} />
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
            bind:value={draft.goal}
            readonly={busy}
            onpaste={(event) => void clipboard.paste(event, busy)}
            placeholder="你想完成什么？"
            onkeydown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                void start();
              }
            }}
          ></textarea>
          <ImagePreviews images={clipboard.images} remove={(index) => clipboard.remove(index)} disabled={busy} />
          {#if clipboard.error}<div role="alert">{clipboard.error}</div>{/if}
        </div>

        <div class="composer-footer">
          <div class="composer-meta">
            {#if reasoning?.model}
              <TaskModelMenu {session} {reasoning} {primaryModel} bind:allRoles={draft.allRoles} bind:busy={changingModel} disabled={busy}
                getEffort={(id, model) => getEffort(id, model.id, model)} onEffortChange={chooseReasoning} />
            {/if}
            <WorkspacePicker {session} current={resolvedWorkspace} onChoose={(path) => session.chooseProjectWorkspace(path)} />
            {#if session.settings?.memory.enabled}
              <TaskMemoryToggle enabled={draft.useMemory} disabled={busy} tooltipAlign="start"
                ontoggle={(enabled) => { draft.useMemory = enabled; }} />
            {/if}
          </div>

          <div class="composer-submit">
            {#if session.updating}<span role="status">Polaris 正在更新，暂时无法启动任务。</span>{/if}
            <button type="submit" class="primary launch-btn" disabled={!canStart}>
              <Play size={14} />
              <span>{busy ? "正在启动…" : waitingForEffort ? "正在读取思考档位…" : "开始任务"}</span>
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

  .launchpad-inner {
    width: 100%;
    max-width: 740px;
    margin: auto 0;
    display: flex;
    flex-direction: column;
    gap: 20px;
  }





  .launchpad-hero {
    display: grid;
    justify-items: center;
    gap: 12px;
  }

  .hero-emblem {
    width: 48px;
    height: 48px;
  }

  .launchpad-hero h1 {
    font-size: 26px;
    font-weight: 680;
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

  .composer-footer {
    border-radius: 0 0 var(--radius-xl) var(--radius-xl);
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
