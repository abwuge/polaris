<script lang="ts">
  import { Check, ChevronDown } from "@lucide/svelte";
  import { t, tDynamic } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";

  let { session, onSaved }: { session: Session; onSaved: (id: string) => void } = $props();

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
  const agent = $derived(connection && session.isAgent(connection.profile.protocol));
  const canSave = $derived(Boolean(connection?.ready && model.trim() && !busy && !loading && (!agent || notes)));

  $effect(() => {
    model = connection?.profile.default_model ?? "";
  });

  async function save(): Promise<void> {
    if (!canSave || !connection) return;
    const providerId = connection.profile.id;
    busy = true;
    const ok = await session.perform(
      () =>
        session.request({
          type: "set_primary_model",
          provider_id: providerId,
          model: model.trim(),
        }),
      t("primaryModel.notice.saved"),
    );
    if (ok) onSaved(providerId);
    busy = false;
  }
</script>

<section class="surface-card settings-card">
  <h2>{t("primaryModel.title")}</h2>

  {#if connections.length > 1}
    <div class="field-grid">
      <div class="field">
        <label class="field-label" for="primary-connection">{t("primaryModel.connection")}</label>
        <select
          id="primary-connection"
          value={connection?.profile.id ?? ""}
          onchange={(event) => {
            selectedId = event.currentTarget.value;
          }}
        >
          {#each connections as provider (provider.profile.id)}
            <option value={provider.profile.id}>{provider.profile.name}</option>
          {/each}
        </select>
      </div>
      {#if models.length || loading}
        <div class="field">
          <label class="field-label" for="primary-model">{t("primaryModel.model")}</label>
          <select
            id="primary-model"
            aria-label={t("primaryModel.title")}
            bind:value={model}
            disabled={loading || busy}
          >
            {#if !model}<option value="" disabled>{t("primaryModel.selectModel")}</option>{/if}
            {#if loading}<option value={model}>{t("primaryModel.loadingModels")}</option>{/if}
            {#if !loading && model && !models.some((candidate) => candidate.id === model)}
              <option value={model} disabled={agent}>{model}{agent ? t("primaryModel.unavailableSuffix") : ""}</option>
            {/if}
            {#each models as candidate (candidate.id)}
              <option value={candidate.id}>{candidate.name}</option>
            {/each}
          </select>
        </div>
      {/if}
    </div>
  {:else if models.length || loading}
    <div class="field">
      <label class="field-label" for="primary-model">{t("primaryModel.model")}</label>
      <div class="single-model-row">
        <select
          id="primary-model"
          aria-label={t("primaryModel.title")}
          bind:value={model}
          disabled={loading || busy}
        >
          {#if !model}<option value="" disabled>{t("primaryModel.selectModel")}</option>{/if}
          {#if loading}<option value={model}>{t("primaryModel.loadingModels")}</option>{/if}
          {#if !loading && model && !models.some((candidate) => candidate.id === model)}
            <option value={model} disabled={agent}>{model}{agent ? t("primaryModel.unavailableSuffix") : ""}</option>
          {/if}
          {#each models as candidate (candidate.id)}
            <option value={candidate.id}>{candidate.name}</option>
          {/each}
        </select>
        <button
          type="button"
          class="primary apply-btn"
          onclick={() => save()}
          disabled={!canSave}
        >
          <Check size={14} /> {t("primaryModel.setPrimary")}
        </button>
      </div>
    </div>
  {/if}

  {#if !agent && connection?.account == null && !loading}
    <details class="disclosure" open={!models.length}>
      <summary>{t("primaryModel.manualEntry")} <ChevronDown size={14} /></summary>
      <div class="field disclosure-body">
        <label class="field-label" for="primary-model-name">{t("primaryModel.modelName")}</label>
        <input id="primary-model-name" class="mono-input" bind:value={model} />
      </div>
    </details>
  {/if}

  {#if connection && !loading && !models.length && (agent || connection.account || failed)}
    <div class="row-between">
      <p class="field-hint">{failed ? tDynamic(catalog?.error ?? "") : t("primaryModel.noModels")}</p>
      {#if failed || agent}
        <button
          type="button"
          class="sm"
          onclick={() => {
            if (connection) void session.refreshModelCatalog(connection);
          }}
        >
          {t("common.retry")}
        </button>
      {/if}
    </div>
  {/if}

  {#if notes?.capabilities || notes?.cost_hint}
    <details class="disclosure">
      <summary>{t("primaryModel.capabilities")} <ChevronDown size={14} /></summary>
      <div class="disclosure-body">
        {#if notes.capabilities}<p>{notes.capabilities}</p>{/if}
        {#if notes.cost_hint}<p>{notes.cost_hint}</p>{/if}
      </div>
    </details>
  {/if}

  {#if connections.length > 1 || (!models.length && !loading)}
    <div class="row-gap">
      <button
        type="button"
        class="primary"
        onclick={() => save()}
        disabled={!canSave}
      >
        <Check size={14} /> {t("primaryModel.setPrimary")}
      </button>
    </div>
  {/if}
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .single-model-row {
    display: flex;
    align-items: stretch;
    gap: 10px;
  }

  .single-model-row select {
    flex: 1;
    min-width: 0;
  }

  .apply-btn {
    flex-shrink: 0;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  @media (max-width: 520px) {
    .single-model-row {
      flex-direction: column;
    }
  }
</style>
