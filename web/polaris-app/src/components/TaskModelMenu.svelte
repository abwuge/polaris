<script lang="ts">
  import { Check, ChevronDown, Sparkles } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";

  let { session, busy = $bindable(false) }: { session: Session; busy?: boolean } = $props();
  let open = $state(false);
  let root: HTMLDivElement;
  let trigger: HTMLButtonElement;
  const primary = $derived(session.primaryProvider?.profile);
  const connections = $derived(session.providers.filter((provider) => provider.ready));

  function navigate(event: KeyboardEvent): void {
    if (event.key === "Escape" && open) {
      open = false;
      trigger.focus();
      return;
    }
    if (!root.contains(document.activeElement) || !["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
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
    open = false;
    trigger.focus();
    if (primary?.id === providerId && primary.default_model === model) return;
    busy = true;
    await session.perform(() => session.request({type: "set_primary_model", provider_id: providerId, model}));
    busy = false;
  }
</script>

<svelte:window
  onclick={(event) => { if (open && !root.contains(event.target as Node)) open = false; }}
  onkeydown={navigate}
/>
<div class="task-control" bind:this={root}>
  <button class="task-control-trigger" type="button" bind:this={trigger} aria-label={`切换主模型，当前 ${primary?.default_model ?? ""}`}
    aria-expanded={open} aria-controls="task-model-list" disabled={busy} onclick={() => { open = !open; }}>
    <Sparkles size={13} /> <span>{primary?.default_model}</span> <ChevronDown size={12} />
  </button>
  {#if open}
    <div id="task-model-list" class="task-control-popup" aria-label="主模型列表">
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
          <button type="button" class="task-control-option" onclick={() => select(id, model.id)}>
            <span>{model.name}</span>{#if primary?.id === id && primary.default_model === model.id}<Check size={14} />{/if}
          </button>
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
