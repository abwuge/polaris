<script lang="ts">
  import { Check, ChevronDown } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type { ModelOption } from "../lib/protocol/generated";

  let { session, onSaved }: { session: Session; onSaved: (id: string) => void } = $props();

  const connections = $derived(session.providers.filter((provider) => provider.ready));
  let selectedId = $state("");
  const connection = $derived(
    connections.find((p) => p.profile.id === selectedId) ??
      connections.find((p) => p.profile.id === session.primaryProvider?.profile.id) ??
      connections[0],
  );
  let model = $state("");
  let models = $state<ModelOption[]>([]);
  let loading = $state(false);
  let busy = $state(false);
  let manual = $state(false);
  let discovery = $state<AbortController | null>(null);
  const notes = $derived(models.find((candidate) => candidate.id === model));

  $effect(() => {
    if (connection?.ready) {
      const { id, default_model } = connection.profile;
      model = default_model;
      const stop = new AbortController();
      discovery = stop;
      void load(id, stop.signal);
      return () => stop.abort();
    }
  });

  async function load(id: string, signal: AbortSignal): Promise<void> {
    models = [];
    loading = true;
    manual = false;
    try {
      const result = await session.request({ type: "list_provider_models", provider_id: id });
      if (!signal.aborted && result.type === "provider_models") {
        models = result.models;
        if (!model && models.length) model = models[0].id;
      }
    } catch {
      if (!signal.aborted) manual = true;
    } finally {
      if (!signal.aborted) loading = false;
    }
  }

  async function save(): Promise<void> {
    if (!connection?.ready || !model.trim()) return;
    const providerId = connection.profile.id;
    busy = true;
    const ok = await session.perform(
      () => session.request({
        type: "set_primary_model", provider_id: providerId, model: model.trim(),
      }),
      "主模型已保存",
    );
    if (ok) onSaved(providerId);
    busy = false;
  }
</script>

<section class="surface-card settings-card">
  <div class="row-between">
    <h2>主模型</h2>
    {#if session.primaryProvider?.ready && session.primaryProvider.profile.default_model}
      <span class="pill success">{session.primaryProvider.profile.default_model}</span>
    {/if}
  </div>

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
        <label for="primary-model">模型</label>
        <select id="primary-model" bind:value={model} disabled={loading}>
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
  {#if connection?.account == null && !loading}
    <details class="disclosure" open={manual || !models.length}>
      <summary>手动填写模型 <ChevronDown size={14} /></summary>
      <div class="field disclosure-body">
        <label for="primary-model-name">模型名称</label>
        <input id="primary-model-name" bind:value={model} />
      </div>
    </details>
  {/if}

  {#if connection?.account && !loading && !models.length}
    <div class="row-between">
      <p class="field-hint">{manual ? "暂时无法读取模型列表。" : "当前账号没有可用模型。"}</p>
      {#if manual}
        <button type="button" class="sm" onclick={() => {
          if (connection && discovery) void load(connection.profile.id, discovery.signal);
        }}>重试</button>
      {/if}
    </div>
  {/if}

  {#if notes?.capabilities || notes?.cost_hint}
    <details class="disclosure">
      <summary>模型能力与成本 <ChevronDown size={14} /></summary>
      <div class="disclosure-body">
        {#if notes.capabilities}<p>{notes.capabilities}</p>{/if}
        {#if notes.cost_hint}<p>{notes.cost_hint}</p>{/if}
      </div>
    </details>
  {/if}

  <div class="row-gap">
    <button type="button" class="primary" onclick={save} disabled={!connection?.ready || !model.trim() || busy || loading}>
      <Check size={14} /> 设为主模型
    </button>
  </div>
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }
</style>
