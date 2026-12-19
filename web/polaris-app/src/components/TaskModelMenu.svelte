<script lang="ts">
  import { untrack } from "svelte";
  import { Check, ChevronDown, LoaderCircle, RefreshCw, Sparkles, Users } from "@lucide/svelte";
  import { t, tDynamic } from "../lib/i18n";
  import {
    compactPercent,
    formatResetCountdown,
    groupQuotaTone,
    quotaTone,
    shortBucketLabel,
  } from "../lib/agent-usage";
  import type { ModelOption, TaskReasoning } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import TaskModelEffort from "./TaskModelEffort.svelte";

  let {
    session,
    reasoning,
    primaryModel,
    allRoles = $bindable(false),
    busy = $bindable(false),
    disabled = false,
    getEffort,
    onEffortChange,
  }: {
    session: Session;
    reasoning: TaskReasoning;
    primaryModel: ModelOption | undefined;
    allRoles: boolean;
    busy?: boolean;
    disabled?: boolean;
    getEffort: (providerId: string, model: ModelOption) => string;
    onEffortChange: (providerId: string, model: string, effort: string) => void;
  } = $props();

  const id = $props.id();
  const listId = `${id}-model-list`;
  let open = $state(false);
  let root: HTMLDivElement;
  let trigger = $state<HTMLButtonElement>();

  const connections = $derived(session.providers.filter((provider) => provider.ready));
  const readyAgentProviders = $derived(
    connections.filter((provider) => session.isAgent(provider.profile.protocol)),
  );
  const primaryProviderItem = $derived(
    connections.find((provider) => provider.profile.id === reasoning.provider_id),
  );
  const primaryIsReadyAgent = $derived(
    Boolean(primaryProviderItem && session.isAgent(primaryProviderItem.profile.protocol)),
  );
  const currentUsageGroup = $derived(
    primaryIsReadyAgent
      ? session.usageGroupForModel(
          reasoning.provider_id,
          primaryModel?.name ?? reasoning.model,
          reasoning.model,
        )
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
  const blocked = $derived(disabled || busy);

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

  function refreshMenuData(): void {
    for (const provider of readyAgentProviders) {
      void session.refreshAgentUsage(provider.profile.id);
    }
    session.refreshAllModelCatalogs({ force: true });
  }

  function dismissOutside(event: MouseEvent): void {
    if (!root.contains(event.target as Node)) open = false;
  }

  function navigate(event: KeyboardEvent): void {
    if (event.defaultPrevented) return;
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
    const next = event.key === "Home" ? 0 : event.key === "End" ? options.length - 1 :
      event.key === "ArrowUp" ? (current <= 0 ? options.length - 1 : current - 1) : (current + 1) % options.length;
    options[next].focus();
  }

  async function select(providerId: string, model: string): Promise<void> {
    if (blocked) return;
    open = false;
    trigger?.focus();
    if (reasoning.provider_id === providerId && reasoning.model === model) return;
    busy = true;
    try {
      await session.perform(() => session.request({type: "set_primary_model", provider_id: providerId, model}));
    } finally {
      busy = false;
    }
  }
</script>

<svelte:window onpointerdown={dismissOutside} onclick={dismissOutside} onkeydown={navigate} />
<div class="task-control" role="group" bind:this={root}>
  {#key JSON.stringify([session.connectionProfileId, reasoning.provider_id, reasoning.model])}
    <TaskModelEffort bind:button={trigger} buttonClass="task-control-trigger"
      label={allRoles ? t("modelMenu.switchLabelAllRoles", { model: reasoning.model }) : t("modelMenu.switchLabel", { model: reasoning.model })} {listId} expanded={open} disabled={blocked}
      levels={primaryModel?.reasoning_efforts ?? []}
      effort={session.primaryIsAgent && !primaryModel ? "" : reasoning.effort}
      onEffortChange={(effort) => onEffortChange(reasoning.provider_id, reasoning.model, effort)}
      onclick={() => { open = !open; }}>
      {#if session.modelCatalogs[reasoning.provider_id]?.status === "loading"}
        <LoaderCircle size={13} class="spin" aria-label={t("modelMenu.loadingCatalog")} />
      {:else if allRoles}
        <span class="all-roles-badge" data-all-roles="true" title={t("modelMenu.applyAllRoles")}>
          <Users size={13} />
        </span>
      {:else}
        <Sparkles size={13} />
      {/if}
      <span class="model-name-label">{primaryModel?.name ?? reasoning.model}</span>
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
    <div id={listId} class="task-control-popup" aria-label={t("modelMenu.listLabel")}>
      <label class="switch-row">
        {t("modelMenu.applyAllRoles")}
        <input type="checkbox" role="switch" bind:checked={allRoles} />
      </label>
      {#each connections as provider (provider.profile.id)}
        {@const id = provider.profile.id}
        {@const catalog = session.modelCatalogs[id]}
        {@const current = provider.profile.default_model}
        {@const isAgent = session.isAgent(provider.profile.protocol)}
        {@const usage = isAgent ? session.agentUsage[id] : undefined}
        {#if connections.length > 1}<div class="task-control-group">{provider.profile.name}</div>{/if}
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
          <button type="button" class="task-control-option" onclick={() => select(id, current)}>
            <span>{current}</span>{#if reasoning.provider_id === id && reasoning.model === current}<Check size={14} />{/if}
          </button>
        {/if}
        {#each catalog?.models ?? [] as model (model.id)}
          {@const selected = reasoning.provider_id === id && reasoning.model === model.id}
          <TaskModelEffort buttonClass="task-control-option" label={model.name} modelName={model.name}
            levels={model.reasoning_efforts ?? []} effort={getEffort(id, model)}
            onEffortChange={(effort) => onEffortChange(id, model.id, effort)}
            onclick={() => select(id, model.id)}>
            <span>{model.name}</span>{#if selected}<Check size={14} />{/if}
          </TaskModelEffort>
        {/each}
        {#if catalog?.status === "loading"}
          <div class="task-control-group">{t("common.loading")}</div>
        {:else if catalog?.status === "failed"}
          <div class="task-control-group">{tDynamic(catalog.error ?? "")}</div>
          <button type="button" class="task-control-option" onclick={() => session.refreshModelCatalog(provider)}>{t("common.reload")}</button>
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

<style>
  .all-roles-badge {
    display: inline-flex;
    align-items: center;
    color: var(--link-color);
  }

  .model-name-label {
    min-width: 0;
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

  .switch-row {
    display: flex;
    justify-content: space-between;
    padding: 7px 9px 10px;
    border-bottom: 1px solid var(--border-subtle);
    font-size: 12px;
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
    animation: menu-quota-spin 0.9s linear infinite;
  }

  @keyframes menu-quota-spin {
    to {
      transform: rotate(360deg);
    }
  }
</style>
