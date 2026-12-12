<script lang="ts">
  import { Check, ChevronDown, Sparkles } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import TaskModelEffort from "./TaskModelEffort.svelte";

  let {
    session,
    busy = $bindable(false),
    disabled = false,
    getEffort,
    onEffortChange,
  }: {
    session: Session;
    busy?: boolean;
    disabled?: boolean;
    getEffort: (providerId: string, model: string) => string | undefined;
    onEffortChange: (providerId: string, model: string, effort: string | undefined) => void;
  } = $props();

  const id = $props.id();
  const listId = `${id}-model-list`;
  let open = $state(false);
  let root: HTMLDivElement;
  let trigger = $state<HTMLButtonElement>();

  const primary = $derived(session.primaryProvider?.profile);
  const connections = $derived(session.providers.filter((provider) => provider.ready));
  const primaryModel = $derived(primary && session.modelCatalogs[primary.id]?.models
    .find((model) => model.id === primary.default_model));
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
    if (primary?.id === providerId && primary.default_model === model) return;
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
  {#key JSON.stringify([session.connectionProfileId, primary?.id, primary?.default_model])}
    <TaskModelEffort bind:button={trigger} buttonClass="task-control-trigger"
      label={`切换主模型，当前 ${primary?.default_model ?? ""}`} {listId} expanded={open} disabled={blocked}
      levels={primaryModel?.reasoning_efforts ?? []}
      effort={primary && getEffort(primary.id, primary.default_model)}
      onEffortChange={(effort) => { if (primary) onEffortChange(primary.id, primary.default_model, effort); }}
      onclick={() => { open = !open; }}>
      <Sparkles size={13} /> <span>{primaryModel?.name ?? primary?.default_model}</span> <ChevronDown size={12} />
    </TaskModelEffort>
  {/key}
  {#if open}
    <div id={listId} class="task-control-popup" aria-label="主模型列表">
      {#if primary?.protocol === "openai" && primaryModel?.reasoning_efforts === null}
        {@const profile = primary}
        <label class="task-control-group custom-effort">
          思考强度
          <input placeholder="默认" maxlength="64"
            value={getEffort(profile.id, profile.default_model) ?? ""}
            oninput={({ currentTarget }) => {
              const value = currentTarget.value.replace(/[^a-zA-Z0-9._-]/g, "");
              currentTarget.value = value;
              onEffortChange(profile.id, profile.default_model, value || undefined);
            }} />
        </label>
      {/if}
      {#each connections as provider (provider.profile.id)}
        {@const id = provider.profile.id}
        {@const catalog = session.modelCatalogs[id]}
        {@const current = provider.profile.default_model}
        {#if connections.length > 1}<div class="task-control-group">{provider.profile.name}</div>{/if}
        {#if current && !catalog?.models.some((item) => item.id === current)}
          <button type="button" class="task-control-option" onclick={() => select(id, current)}>
            <span>{current}</span>{#if primary?.id === id && primary.default_model === current}<Check size={14} />{/if}
          </button>
        {/if}
        {#each catalog?.models ?? [] as model (model.id)}
          {@const selected = primary?.id === id && primary.default_model === model.id}
          {#snippet content()}
            <span>{model.name}</span>{#if selected}<Check size={14} />{/if}
          {/snippet}
          {#if model.reasoning_efforts?.length}
            <TaskModelEffort buttonClass="task-control-option" label={model.name} modelName={model.name}
              levels={model.reasoning_efforts} effort={getEffort(id, model.id)}
              onEffortChange={(effort) => onEffortChange(id, model.id, effort)}
              onclick={() => select(id, model.id)}>
              {@render content()}
            </TaskModelEffort>
          {:else}
            <button type="button" class="task-control-option" onclick={() => select(id, model.id)}>
              {@render content()}
            </button>
          {/if}
        {/each}
        {#if catalog?.status === "loading"}
          <div class="task-control-group">正在加载…</div>
        {:else if catalog?.status === "failed"}
          <button type="button" class="task-control-option" onclick={() => session.refreshModelCatalog(provider)}>重新加载</button>
        {/if}
      {/each}
    </div>
  {/if}
</div>

<style>
  .custom-effort {
    display: flex;
    align-items: center;
    gap: 8px;
    white-space: nowrap;
  }
  .custom-effort input {
    min-width: 0;
    width: 100%;
    padding: 4px 6px;
  }
</style>
