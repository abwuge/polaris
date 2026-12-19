<script lang="ts">
  import { untrack } from "svelte";
  import {
    AlertTriangle,
    Check,
    ChevronDown,
    LoaderCircle,
    RefreshCw,
    Sparkles,
    X,
  } from "@lucide/svelte";
  import { t, tDynamic } from "../lib/i18n";
  import {
    compactPercent,
    formatResetCountdown,
    groupQuotaTone,
    quotaTone,
    shortBucketLabel,
  } from "../lib/agent-usage";
  import type {
    ModelOption,
    ModelSwitchTiming,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import TaskModelEffort from "./TaskModelEffort.svelte";

  type PendingCandidate = {
    providerId: string;
    model: string;
    effort: string;
    timing: ModelSwitchTiming;
  };

  let {
    session,
    taskId,
    disabled = false,
  }: {
    session: Session;
    taskId: string;
    disabled?: boolean;
  } = $props();

  const id = $props.id();
  const listId = `${id}-runtime-model-list`;
  let open = $state(false);
  let busy = $state(false);
  let timing = $state<ModelSwitchTiming>("next_user_request");
  let root = $state<HTMLDivElement>();
  let trigger = $state<HTMLButtonElement>();
  let warningDialog = $state<HTMLDialogElement>();
  let pendingWarning = $state<PendingCandidate | null>(null);
  let ignoreForever = $state(false);

  // Remember effort preference per (connection, provider, model) for options in the menu.
  const reasoningStorageKey = "polaris.task-reasoning";
  let preferences = $state<Record<string, unknown>>(readReasoningPreferences());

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

  function modelKey(providerId: string, model: string): string {
    return JSON.stringify([session.connectionProfileId, providerId, model]);
  }

  function saveEffortPreference(providerId: string, model: string, effort: string): void {
    const key = modelKey(providerId, model);
    if (preferences[key] === effort) return;
    preferences[key] = effort;
    try {
      localStorage.setItem(reasoningStorageKey, JSON.stringify(preferences));
    } catch {
      // Keep in memory if storage is unavailable.
    }
  }

  function resolveOptionEffort(
    providerId: string,
    modelId: string,
    option: ModelOption | undefined,
    fallback?: string,
  ): string {
    const levels = option?.reasoning_efforts;
    if (fallback && (!levels?.length || levels.includes(fallback))) {
      return fallback;
    }
    const saved = preferences[modelKey(providerId, modelId)];
    if (
      typeof saved === "string" &&
      saved &&
      (session.modelCatalogs[providerId]?.status === "loading" || !levels?.length || levels.includes(saved))
    ) {
      return saved;
    }
    const preferred = option?.default_reasoning_effort;
    if (preferred && (!levels?.length || levels.includes(preferred))) return preferred;
    if (!levels?.length || levels.includes("medium")) return "medium";
    return levels[Math.floor(levels.length / 2)];
  }

  const connections = $derived(session.providers.filter((provider) => provider.ready));
  const readyAgentProviders = $derived(
    connections.filter((provider) => session.isAgent(provider.profile.protocol)),
  );

  const activeAssignment = $derived(
    session.taskModels.find((item) => item.role === "assistant") ?? null,
  );
  const pendingSwitch = $derived(session.pendingModelSwitch);

  const activeProviderId = $derived(
    activeAssignment?.connection_id || session.primaryProvider?.profile.id || "",
  );
  const activeModelId = $derived(
    activeAssignment?.model || session.primaryProvider?.profile.default_model || "",
  );
  const activeEffort = $derived(activeAssignment?.reasoning_effort || "medium");

  const displayProviderId = $derived(pendingSwitch?.connection_id || activeProviderId);
  const displayModelId = $derived(pendingSwitch?.model || activeModelId);
  const displayEffort = $derived(pendingSwitch?.reasoning_effort || activeEffort);

  const displayProvider = $derived(
    connections.find((provider) => provider.profile.id === displayProviderId),
  );
  const displayModelOption = $derived(
    displayProviderId
      ? session.modelCatalogs[displayProviderId]?.models.find((m) => m.id === displayModelId)
      : undefined,
  );
  const displayModelName = $derived(displayModelOption?.name ?? displayModelId);

  const displayIsAgent = $derived(
    Boolean(displayProvider && session.isAgent(displayProvider.profile.protocol)),
  );
  const currentUsageGroup = $derived(
    displayIsAgent && displayProviderId
      ? session.usageGroupForModel(displayProviderId, displayModelName, displayModelId)
      : undefined,
  );
  const triggerBucket = $derived(currentUsageGroup?.buckets[0] ?? null);
  const triggerCountdown = $derived(
    formatResetCountdown(triggerBucket?.reset_time, session.usageNow),
  );
  const footerGroup = $derived(
    currentUsageGroup ??
      readyAgentProviders
        .map((provider) => session.agentUsage[provider.profile.id]?.groups[0])
        .find(Boolean),
  );
  const footerResetBucket = $derived(
    footerGroup?.buckets.find((bucket) => Boolean(bucket.reset_time)) ?? null,
  );
  const footerCountdown = $derived(
    formatResetCountdown(footerResetBucket?.reset_time, session.usageNow),
  );
  const anyUsageLoading = $derived(
    readyAgentProviders.some(
      (provider) => session.agentUsage[provider.profile.id]?.status === "loading",
    ),
  );
  const anyCatalogRefreshing = $derived(
    connections.some((provider) => {
      const catalog = session.modelCatalogs[provider.profile.id];
      return catalog?.status === "loading" || Boolean(catalog?.refreshing);
    }),
  );
  const anyRefreshing = $derived(anyUsageLoading || anyCatalogRefreshing);
  const blocked = $derived(
    disabled || busy || !session.connected || session.updating || !displayModelId || connections.length === 0,
  );

  // Sync the timing selector when a task has a server-reported pending switch,
  // while keeping `next_user_request` as the default when none is queued.
  $effect(() => {
    const queued = pendingSwitch?.timing;
    if (queued) {
      timing = queued;
    } else {
      timing = "next_user_request";
    }
  });

  $effect(() => {
    if (blocked) open = false;
  });

  $effect(() => {
    if (open) {
      untrack(() => {
        session.refreshAllAgentUsage();
        session.refreshAllModelCatalogs();
      });
    }
  });

  function providerDisplayName(providerId: string): string {
    return (
      session.providers.find((provider) => provider.profile.id === providerId)?.profile.name ||
      providerId
    );
  }

  function modelDisplayName(providerId: string, modelId: string): string {
    return (
      session.modelCatalogs[providerId]?.models.find((m) => m.id === modelId)?.name || modelId
    );
  }

  function refreshMenuData(): void {
    for (const provider of readyAgentProviders) {
      void session.refreshAgentUsage(provider.profile.id);
    }
    session.refreshAllModelCatalogs({ force: true });
  }

  function dismissOutside(event: MouseEvent): void {
    if (root && !root.contains(event.target as Node)) open = false;
  }

  function navigate(event: KeyboardEvent): void {
    if (event.defaultPrevented || !root) return;
    if (event.key === "Escape" && open) {
      event.preventDefault();
      open = false;
      if (root.contains(document.activeElement) && !blocked) trigger?.focus();
      return;
    }
    if (blocked || !root.contains(document.activeElement) || event.target instanceof HTMLInputElement) return;
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    if (!open) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        open = true;
      }
      return;
    }
    const options = Array.from(root.querySelectorAll<HTMLButtonElement>(".task-control-option"));
    if (!options.length) return;
    event.preventDefault();
    const current = options.indexOf(document.activeElement as HTMLButtonElement);
    const next =
      event.key === "Home"
        ? 0
        : event.key === "End"
          ? options.length - 1
          : event.key === "ArrowUp"
            ? current <= 0
              ? options.length - 1
              : current - 1
            : (current + 1) % options.length;
    options[next].focus();
  }

  async function commitSwitch(candidate: PendingCandidate): Promise<void> {
    busy = true;
    try {
      await session.setTaskModel(
        taskId,
        candidate.providerId,
        candidate.model,
        candidate.effort,
        candidate.timing,
      );
    } finally {
      busy = false;
    }
  }

  async function requestSwitch(
    providerId: string,
    model: string,
    effort: string,
    selectedTiming: ModelSwitchTiming = timing,
    skipCrossServicePrompt = false,
  ): Promise<void> {
    if (blocked) return;
    const isSameDisplayed =
      displayProviderId === providerId &&
      displayModelId === model &&
      displayEffort === effort &&
      (!pendingSwitch || pendingSwitch.timing === selectedTiming);
    if (isSameDisplayed) {
      open = false;
      return;
    }
    const revertingToActive =
      activeProviderId === providerId &&
      activeModelId === model &&
      activeEffort === effort;
    const isCrossService =
      !revertingToActive &&
      Boolean(activeProviderId) &&
      activeProviderId !== providerId;
    const shouldWarn =
      isCrossService &&
      !skipCrossServicePrompt &&
      !session.settings?.ignore_cross_service_switch_warning;

    open = false;
    if (shouldWarn) {
      pendingWarning = { providerId, model, effort, timing: selectedTiming };
      ignoreForever = false;
      warningDialog?.showModal();
      return;
    }
    await commitSwitch({ providerId, model, effort, timing: selectedTiming });
    trigger?.focus();
  }

  async function confirmCrossServiceSwitch(): Promise<void> {
    const candidate = pendingWarning;
    if (!candidate) return;
    const shouldIgnore = ignoreForever;
    warningDialog?.close();
    pendingWarning = null;
    ignoreForever = false;
    if (shouldIgnore) {
      await session.setIgnoreCrossServiceSwitchWarning(true);
    }
    await commitSwitch(candidate);
    trigger?.focus();
  }

  function selectTiming(nextTiming: ModelSwitchTiming): void {
    timing = nextTiming;
    // If a switch is already pending, updating the timing updates the queued
    // switch immediately without closing the popup or re-prompting.
    if (pendingSwitch && pendingSwitch.timing !== nextTiming && !blocked) {
      void session.setTaskModel(
        taskId,
        pendingSwitch.connection_id,
        pendingSwitch.model,
        pendingSwitch.reasoning_effort,
        nextTiming,
      );
    }
  }

  function handleOptionEffortChange(providerId: string, modelId: string, effort: string): void {
    saveEffortPreference(providerId, modelId, effort);
    if (displayProviderId === providerId && displayModelId === modelId) {
      void requestSwitch(providerId, modelId, effort, timing, true);
    }
  }

  const pendingTooltip = $derived.by(() => {
    if (!pendingSwitch) return "";
    const name = modelDisplayName(pendingSwitch.connection_id, pendingSwitch.model);
    return pendingSwitch.timing === "next_agent_loop" || pendingSwitch.armed
      ? t("runtimeModel.pendingNextLoop", { model: name })
      : t("runtimeModel.pendingNextRequest", { model: name });
  });
</script>

<svelte:window onpointerdown={dismissOutside} onclick={dismissOutside} onkeydown={navigate} />

{#if displayModelId && connections.length > 0}
  <div class="task-control runtime-model-control" role="group" bind:this={root}>
    {#key JSON.stringify([session.connectionProfileId, taskId, displayProviderId, displayModelId])}
      <TaskModelEffort
        bind:button={trigger}
        buttonClass="task-control-trigger runtime-model-trigger"
        label={pendingSwitch
          ? t("runtimeModel.switchLabelPending", { model: displayModelName })
          : t("runtimeModel.switchLabel", { model: displayModelName })}
        {listId}
        expanded={open}
        disabled={blocked}
        levels={displayModelOption?.reasoning_efforts ?? []}
        effort={displayIsAgent && !displayModelOption ? "" : displayEffort}
        onEffortChange={(effort) => {
          saveEffortPreference(displayProviderId, displayModelId, effort);
          void requestSwitch(displayProviderId, displayModelId, effort, timing, true);
        }}
        onclick={() => {
          open = !open;
        }}
      >
        {#if session.modelCatalogs[displayProviderId]?.status === "loading"}
          <LoaderCircle size={13} class="spin" aria-label={t("modelMenu.loadingCatalog")} />
        {:else if pendingSwitch}
          <span
            class="status-dot pending-switch-dot"
            title={pendingTooltip}
            aria-label={pendingTooltip}
          ></span>
        {:else}
          <Sparkles size={13} />
        {/if}
        <span class="model-name-label" title={pendingTooltip || displayModelName}>
          {displayModelName}
        </span>
        {#if triggerBucket}
          {@const tone = quotaTone(triggerBucket.remaining_fraction)}
          <span
            class="trigger-quota"
            title={triggerCountdown
              ? t("usage.resetsIn", { duration: triggerCountdown })
              : currentUsageGroup?.name}
          >
            <span class="trigger-quota-sep" aria-hidden="true"></span>
            <span class="quota-dot tone-{tone}" aria-hidden="true"></span>
            <span class="trigger-quota-pct tabular tone-{tone}">
              {compactPercent(triggerBucket.remaining_fraction)}
            </span>
          </span>
        {/if}
        <ChevronDown size={12} />
      </TaskModelEffort>
    {/key}

    {#if open}
      <div
        id={listId}
        class="task-control-popup runtime-model-popup"
        aria-label={t("runtimeModel.listLabel")}
      >
        <div class="timing-bar">
          <span class="timing-label">{t("runtimeModel.timingLabel")}</span>
          <div class="segmented timing-segmented" role="radiogroup" aria-label={t("runtimeModel.timingLabel")}>
            <button
              type="button"
              role="radio"
              class:active={timing === "next_user_request"}
              aria-checked={timing === "next_user_request"}
              title={t("runtimeModel.timing.nextRequestHint")}
              onclick={() => selectTiming("next_user_request")}
            >
              {t("runtimeModel.timing.nextRequest")}
            </button>
            <button
              type="button"
              role="radio"
              class:active={timing === "next_agent_loop"}
              aria-checked={timing === "next_agent_loop"}
              title={t("runtimeModel.timing.nextLoopHint")}
              onclick={() => selectTiming("next_agent_loop")}
            >
              {t("runtimeModel.timing.nextLoop")}
            </button>
          </div>
        </div>

        {#if pendingSwitch && activeProviderId && activeModelId}
          <div class="pending-banner">
            <span class="pending-banner-text">{pendingTooltip}</span>
            <button
              type="button"
              class="ghost sm pending-cancel-btn"
              onclick={() =>
                void requestSwitch(activeProviderId, activeModelId, activeEffort, timing, true)}
            >
              {t("runtimeModel.cancelPending", {
                model: modelDisplayName(activeProviderId, activeModelId),
              })}
            </button>
          </div>
        {/if}

        {#each connections as provider (provider.profile.id)}
          {@const pid = provider.profile.id}
          {@const catalog = session.modelCatalogs[pid]}
          {@const current = provider.profile.default_model}
          {@const isAgent = session.isAgent(provider.profile.protocol)}
          {@const usage = isAgent ? session.agentUsage[pid] : undefined}
          {#if connections.length > 1}
            <div class="task-control-group">{provider.profile.name}</div>
          {/if}
          {#if usage && usage.groups.length > 0}
            <div class="menu-quota-summary" aria-label={t("usage.title")}>
              {#each usage.groups as group (group.name)}
                {@const tone = groupQuotaTone(group)}
                <div class="menu-quota-row">
                  <span class="menu-quota-group">
                    <span class="quota-dot tone-{tone}" aria-hidden="true"></span>
                    <span class="menu-quota-name">{group.name}</span>
                  </span>
                  <span class="menu-quota-buckets tabular">
                    {#each group.buckets as bucket, idx (bucket.name)}
                      {@const bTone = quotaTone(bucket.remaining_fraction)}
                      {#if idx > 0}<span class="menu-quota-mid" aria-hidden="true">·</span>{/if}
                      <span
                        class="menu-quota-bucket"
                        class:depleted={bucket.remaining_fraction === 0}
                        class:tone-danger={bTone === "danger"}
                        class:tone-warn={bTone === "warn"}
                      >
                        {shortBucketLabel(bucket.name)} {compactPercent(bucket.remaining_fraction)}
                      </span>
                    {/each}
                  </span>
                </div>
              {/each}
            </div>
          {/if}
          {#if current && !isAgent && !catalog?.models.some((item) => item.id === current)}
            {@const isPending =
              pendingSwitch?.connection_id === pid && pendingSwitch.model === current}
            {@const isActive = activeProviderId === pid && activeModelId === current}
            {@const effort = resolveOptionEffort(
              pid,
              current,
              undefined,
              isPending ? pendingSwitch?.reasoning_effort : isActive ? activeEffort : undefined,
            )}
            <button
              type="button"
              class="task-control-option"
              onclick={() => void requestSwitch(pid, current, effort)}
            >
              <span>{current}</span>
              {#if isPending}
                <span class="pending-opt-tag">{t("runtimeModel.pendingTag")}</span>
              {:else if isActive}
                <Check size={14} />
              {/if}
            </button>
          {/if}
          {#each catalog?.models ?? [] as model (model.id)}
            {@const isPending =
              pendingSwitch?.connection_id === pid && pendingSwitch.model === model.id}
            {@const isActive = activeProviderId === pid && activeModelId === model.id}
            {@const effort = resolveOptionEffort(
              pid,
              model.id,
              model,
              isPending ? pendingSwitch?.reasoning_effort : isActive ? activeEffort : undefined,
            )}
            <TaskModelEffort
              buttonClass="task-control-option"
              label={model.name}
              modelName={model.name}
              levels={model.reasoning_efforts ?? []}
              {effort}
              onEffortChange={(nextEffort) => handleOptionEffortChange(pid, model.id, nextEffort)}
              onclick={() => void requestSwitch(pid, model.id, effort)}
            >
              <span>{model.name}</span>
              {#if isPending}
                <span class="pending-opt-tag">{t("runtimeModel.pendingTag")}</span>
              {:else if isActive}
                <Check size={14} />
              {/if}
            </TaskModelEffort>
          {/each}
          {#if catalog?.status === "loading"}
            <div class="task-control-group">{t("common.loading")}</div>
          {:else if catalog?.status === "failed"}
            <div class="task-control-group">{tDynamic(catalog.error ?? "")}</div>
            <button
              type="button"
              class="task-control-option"
              onclick={() => session.refreshModelCatalog(provider)}
            >
              {t("common.reload")}
            </button>
          {/if}
        {/each}

        {#if readyAgentProviders.length > 0}
          <div class="menu-quota-footer">
            <span class="menu-quota-reset tabular">
              {#if footerCountdown}
                {t("usage.resetsIn", { duration: footerCountdown })}
              {:else}
                {t("usage.title")}
              {/if}
            </span>
            <button
              type="button"
              class="icon-btn menu-quota-refresh"
              aria-label={t("usage.refreshLabel")}
              title={t("usage.refreshLabel")}
              disabled={anyRefreshing}
              onclick={refreshMenuData}
            >
              <span class="refresh-glyph" class:spinning={anyRefreshing} aria-hidden="true">
                <RefreshCw size={12} />
              </span>
            </button>
          </div>
        {/if}
      </div>
    {/if}
  </div>
{/if}

<dialog
  bind:this={warningDialog}
  class="modal"
  onclose={() => {
    pendingWarning = null;
    ignoreForever = false;
  }}
>
  {#if pendingWarning}
    {@const fromLabel = `${providerDisplayName(activeProviderId)} / ${modelDisplayName(activeProviderId, activeModelId)}`}
    {@const toLabel = `${providerDisplayName(pendingWarning.providerId)} / ${modelDisplayName(pendingWarning.providerId, pendingWarning.model)}`}
    <form
      onsubmit={(event) => {
        event.preventDefault();
        void confirmCrossServiceSwitch();
      }}
    >
      <div class="modal-header">
        <div class="row-gap">
          <span class="warn-icon"><AlertTriangle size={16} /></span>
          <h3>{t("runtimeModel.crossServiceTitle")}</h3>
        </div>
        <button
          type="button"
          class="icon-btn"
          aria-label={t("common.close")}
          onclick={() => warningDialog?.close()}
        >
          <X size={16} />
        </button>
      </div>
      <div class="modal-body cross-service-body">
        <div class="cross-service-transition">
          {t("runtimeModel.crossServiceTransition", { from: fromLabel, to: toLabel })}
        </div>
        <ul class="cross-service-reasons">
          <li>{t("runtimeModel.crossServiceReasonSession")}</li>
          <li>{t("runtimeModel.crossServiceReasonCache")}</li>
          <li>{t("runtimeModel.crossServiceReasonData")}</li>
        </ul>
        <label class="ignore-forever-row">
          <input type="checkbox" bind:checked={ignoreForever} />
          <span>{t("runtimeModel.crossServiceIgnoreForever")}</span>
        </label>
      </div>
      <div class="modal-footer">
        <button type="button" onclick={() => warningDialog?.close()}>
          {t("common.cancel")}
        </button>
        <button class="primary" type="submit">
          {t("runtimeModel.crossServiceConfirm")}
        </button>
      </div>
    </form>
  {/if}
</dialog>

<style>
  .runtime-model-control {
    max-width: min(260px, 55vw);
  }

  .runtime-model-popup {
    top: auto;
    bottom: calc(100% + 7px);
    z-index: 25;
    min-width: 260px;
    max-width: min(360px, 84vw);
    max-height: min(360px, 60vh);
  }

  .model-name-label {
    min-width: 0;
  }

  .pending-switch-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--status-warn);
    flex-shrink: 0;
  }

  .timing-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 8px 8px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .timing-label {
    font-size: 11px;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .timing-segmented {
    display: inline-flex;
    font-size: 11px;
  }

  .timing-segmented button {
    padding: 3px 8px;
    font-size: 11px;
  }

  .pending-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    font-size: 11px;
    color: var(--text-secondary);
  }

  .pending-banner-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .pending-cancel-btn {
    flex-shrink: 0;
    font-size: 11px;
    padding: 2px 6px;
  }

  .pending-opt-tag {
    flex-shrink: 0;
    font-size: 11px;
    color: var(--status-warn);
    font-weight: 500;
  }

  .trigger-quota {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex-shrink: 0;
    overflow: visible;
    pointer-events: auto;
  }

  .trigger-quota-sep {
    width: 1px;
    height: 11px;
    background: var(--border-strong);
    flex-shrink: 0;
    overflow: visible;
  }

  .quota-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    flex-shrink: 0;
    overflow: visible;
    background: var(--text-muted);
  }

  .quota-dot.tone-ok {
    background: var(--status-success);
  }

  .quota-dot.tone-warn {
    background: var(--status-warn);
  }

  .quota-dot.tone-danger {
    background: var(--status-danger);
  }

  .trigger-quota-pct {
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    flex-shrink: 0;
    overflow: visible;
    color: var(--text-secondary);
  }

  .trigger-quota-pct.tone-ok {
    color: var(--status-success);
  }

  .trigger-quota-pct.tone-warn {
    color: var(--status-warn);
  }

  .trigger-quota-pct.tone-danger {
    color: var(--status-danger);
  }

  .menu-quota-summary {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 6px 9px;
    margin: 2px 0 4px;
    border-radius: var(--radius-xs);
    background: var(--bg-surface-2);
    font-size: 11px;
  }

  .menu-quota-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-width: 0;
  }

  .menu-quota-group {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    color: var(--text-secondary);
  }

  .menu-quota-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .menu-quota-buckets {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .menu-quota-mid {
    opacity: 0.55;
  }

  .menu-quota-bucket.tone-warn {
    color: var(--status-warn);
  }

  .menu-quota-bucket.tone-danger,
  .menu-quota-bucket.depleted {
    color: var(--status-danger);
    font-weight: 600;
  }

  .menu-quota-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-top: 4px;
    padding: 5px 7px 3px 9px;
    border-top: 1px solid var(--border-subtle);
  }

  .menu-quota-reset {
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .menu-quota-refresh {
    width: 22px;
    height: 22px;
    flex-shrink: 0;
  }

  .refresh-glyph {
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  .refresh-glyph.spinning {
    animation: runtime-quota-spin 0.9s linear infinite;
  }

  @keyframes runtime-quota-spin {
    to {
      transform: rotate(360deg);
    }
  }

  .warn-icon {
    display: inline-flex;
    align-items: center;
    color: var(--status-warn);
  }

  .cross-service-body {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .cross-service-transition {
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }

  .cross-service-reasons {
    margin: 0;
    padding-inline-start: 18px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    line-height: 1.5;
    color: var(--text-secondary);
  }

  .ignore-forever-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
    color: var(--text-primary);
    cursor: pointer;
    user-select: none;
  }

  .ignore-forever-row input {
    width: auto;
    margin: 0;
  }
</style>
