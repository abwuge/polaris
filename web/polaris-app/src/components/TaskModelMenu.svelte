<script lang="ts">
  import { Check, ChevronDown, LoaderCircle, Sparkles, Users } from "@lucide/svelte";
  import { t, tDynamic } from "../lib/i18n";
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
  const blocked = $derived(disabled || busy);

  $effect(() => {
    if (blocked) open = false;
  });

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
      <span>{primaryModel?.name ?? reasoning.model}</span> <ChevronDown size={12} />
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
        {#if connections.length > 1}<div class="task-control-group">{provider.profile.name}</div>{/if}
        {#if current && !session.isAgent(provider.profile.protocol) && !catalog?.models.some((item) => item.id === current)}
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
    </div>
  {/if}
</div>

<style>
  .all-roles-badge {
    display: inline-flex;
    align-items: center;
    color: var(--link-color);
  }

  .switch-row {
    display: flex;
    justify-content: space-between;
    padding: 7px 9px 10px;
    border-bottom: 1px solid var(--border-subtle);
    font-size: 12px;
  }
</style>
