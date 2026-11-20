<script lang="ts">
  import { Check, ChevronDown } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";

  let { session, onSaved, compact = false }: { session: Session; onSaved: (id: string) => void; compact?: boolean } = $props();

  const connections = $derived(session.providers.filter((provider) => provider.ready));
  let selectedId = $state("");
  const connection = $derived(
    connections.find((p) => p.profile.id === selectedId) ??
      connections.find((p) => p.profile.id === session.primaryProvider?.profile.id) ??
      connections[0],
  );
  let model = $state("");
  let busy = $state(false);
  const catalog = $derived(connection && session.modelCatalogs[connection.profile.id]);
  const models = $derived(catalog?.models ?? []);
  const loading = $derived(catalog?.status === "loading");
  const failed = $derived(catalog?.status === "failed");
  const notes = $derived(models.find((candidate) => candidate.id === model));

  $effect(() => {
    model = connection?.profile.default_model ?? "";
  });

  async function save(selectedModel = model): Promise<void> {
    if (!connection?.ready || !selectedModel.trim() || busy) return;
    const providerId = connection.profile.id;
    busy = true;
    const ok = await session.perform(
      () => session.request({
        type: "set_primary_model", provider_id: providerId, model: selectedModel.trim(),
      }),
      compact ? "" : "主模型已保存",
    );
    if (ok) onSaved(providerId);
    busy = false;
  }
</script>

<section class="surface-card settings-card">
  {#if !compact}<h2>主模型</h2>{/if}

  <div class="field-grid">
    {#if connections.length > 1}
      <div class="field">
        <label for="primary-connection">连接</label>
        <select
          id="primary-connection"
          value={connection?.profile.id ?? ""}
          onchange={(event) => { selectedId = event.currentTarget.value; }}
        >
          {#each connections as provider (provider.profile.id)}
            <option value={provider.profile.id}>{provider.profile.name}</option>
          {/each}
        </select>
      </div>
    {/if}
    {#if models.length || loading}
      <div class="field">
        {#if !compact}<label for="primary-model">模型</label>{/if}
        <select id="primary-model" aria-label="主模型" bind:value={model}
          onchange={(event) => { if (compact) void save(event.currentTarget.value); }}
          disabled={loading || busy}>
          {#if !model}<option value="" disabled>选择模型</option>{/if}
          {#if loading}<option value={model}>正在读取模型…</option>{/if}
          {#if !loading && model && !models.some((candidate) => candidate.id === model)}
            <option value={model}>{model}</option>
          {/if}
          {#each models as candidate (candidate.id)}
            <option value={candidate.id}>{candidate.name}</option>
          {/each}
        </select>
      </div>
    {/if}
  </div>
  {#if connection?.account == null && !loading && (!compact || !models.length)}
    <details class="disclosure" open={!models.length}>
      <summary>手动填写模型 <ChevronDown size={14} /></summary>
      <div class="field disclosure-body">
        <label for="primary-model-name">模型名称</label>
        <input id="primary-model-name" bind:value={model} />
      </div>
    </details>
  {/if}

  {#if connection && !loading && !models.length && (connection.account || failed)}
    <div class="row-between">
      <p class="field-hint">{failed ? "模型列表读取失败" : "没有可用模型"}</p>
      {#if failed}
        <button type="button" class="sm" onclick={() => {
          if (connection) void session.refreshModelCatalog(connection);
        }}>重试</button>
      {/if}
    </div>
  {/if}

  {#if !compact && (notes?.capabilities || notes?.cost_hint)}
    <details class="disclosure">
      <summary>模型能力与成本 <ChevronDown size={14} /></summary>
      <div class="disclosure-body">
        {#if notes.capabilities}<p>{notes.capabilities}</p>{/if}
        {#if notes.cost_hint}<p>{notes.cost_hint}</p>{/if}
      </div>
    </details>
  {/if}

  {#if !compact || (!loading && (!models.length || connection?.profile.id !== session.primaryProvider?.profile.id))}
  <div class="row-gap">
    <button type="button" class="primary" onclick={() => save()} disabled={!connection?.ready || !model.trim() || busy || loading}>
      <Check size={14} /> 设为主模型
    </button>
  </div>
  {/if}
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
</style>
