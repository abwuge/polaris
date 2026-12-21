<script lang="ts">
  import { apiProtocols } from "./api/protocols";
  import {
    HardDrive,
    Cloud,
    FileSearch,
    ChevronDown,
    SlidersHorizontal,
  } from "@lucide/svelte";
  import type {
    MemorySettings,
    ProviderListItem,
    PluginManifest,
  } from "../lib/protocol/generated";
  import { t, tDynamic } from "../lib/i18n";
  import { validReflectionTimeout } from "../lib/runtime-settings";
  import InfoHint from "./InfoHint.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";

  let {
    config = $bindable(),
    agentConflict,
    providers,
    embeddingPlugins,
    revealLimitsToken = 0,
  }: {
    config: MemorySettings;
    agentConflict: boolean;
    providers: ProviderListItem[];
    embeddingPlugins: PluginManifest[];
    revealLimitsToken?: number;
  } = $props();

  const invalidTimeout = $derived(!validReflectionTimeout(config.reflection_timeout_secs));
  let limitsOpen = $state(false);
  let lastRevealToken = 0;
  $effect(() => {
    if (agentConflict || invalidTimeout) limitsOpen = true;
  });
  $effect(() => {
    if (revealLimitsToken > lastRevealToken) {
      lastRevealToken = revealLimitsToken;
      limitsOpen = true;
    }
  });
</script>

<section class="surface-card settings-card" data-settings-anchor="memory-toggle">
  <div class="card-head">
    <h2>{t("memorySettings.title")}</h2>
  </div>

  <div class="setting-rows">
    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>{t("memorySettings.enable")}</strong>
          <InfoHint text={t("memorySettings.enableHint")} />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" bind:checked={config.enabled} />
      </span>
    </label>

    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>{t("memorySettings.pause")}</strong>
          <InfoHint text={t("memorySettings.pauseHint")} />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" bind:checked={config.maintenance_paused} />
      </span>
    </label>
  </div>
</section>

<section class="surface-card settings-card" data-settings-anchor="memory-embedding">
  <div class="card-head">
    <h2>{t("memorySettings.semanticTitle")}</h2>
  </div>

  <div class="backend-grid" role="radiogroup" aria-label={t("memorySettings.indexMethod")}>
    {#each embeddingPlugins as plugin (plugin.id)}
      <button
        type="button"
        class="backend-card"
        class:active={config.embedding.provider === plugin.id}
        title={plugin.description ? tDynamic(plugin.description) : undefined}
        onclick={() => (config.embedding.provider = plugin.id)}
      >
        <span class="backend-icon"><HardDrive size={15} /></span>
        <strong>{tDynamic(plugin.name)}</strong>
        <span class="muted backend-tag">{plugin.description ? tDynamic(plugin.description) : t("memorySettings.localVector")}</span>
      </button>
    {/each}

    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.provider === "remote"}
      onclick={() => (config.embedding.provider = "remote")}
    >
      <span class="backend-icon"><Cloud size={15} /></span>
      <strong>{t("memorySettings.remoteApi")}</strong>
      <span class="muted">{t("memorySettings.cloudVector")}</span>
    </button>

    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.provider === null}
      onclick={() => (config.embedding.provider = null)}
    >
      <span class="backend-icon"><FileSearch size={15} /></span>
      <strong>{t("memorySettings.fullTextOnly")}</strong>
      <span class="muted">{t("memorySettings.noVector")}</span>
    </button>
  </div>

  {#if config.embedding.provider !== null && config.embedding.provider !== "remote" && !embeddingPlugins.some((plugin) => plugin.id === config.embedding.provider)}
    <p class="warn-hint">{t("memorySettings.pluginDisabledWarn")}</p>
  {/if}

  {#if config.embedding.provider === "remote"}
    <div class="remote-fields">
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="emb-provider">{t("memorySettings.credentialSource")}</label>
          <select id="emb-provider" bind:value={config.embedding.remote.credential_id}>
            <option value="">{t("memorySettings.noCredential")}</option>
            {#each providers.filter((p) => Object.hasOwn(apiProtocols, p.profile.protocol)) as p}
              <option value={p.profile.id}>{p.profile.name}</option>
            {/each}
          </select>
        </div>
        <div class="field">
          <label class="field-label" for="emb-model">{t("memorySettings.embeddingModel")}</label>
          <input
            id="emb-model"
            bind:value={config.embedding.remote.model}
            placeholder="text-embedding-3-small"
          />
        </div>
      </div>
      <div class="field">
        <label class="field-label" for="emb-endpoint">{t("memorySettings.apiEndpoint")}</label>
        <input
          id="emb-endpoint"
          bind:value={config.embedding.remote.endpoint}
          placeholder="https://…/v1"
        />
      </div>
    </div>
  {/if}
</section>

<details class="disclosure" bind:open={limitsOpen} data-settings-anchor="memory-limits">
  <summary>
    <span class="row-gap">
      <SlidersHorizontal size={14} />
      <span>{t("memorySettings.limitsTitle")}</span>
    </span>
    <ChevronDown size={14} />
  </summary>
  <div class="disclosure-body">
    <div class="field-grid">
      <OptionalNumber
        label={t("memorySettings.recallCharLimit")}
        min={0}
        bind:value={config.recall_max_chars}
        placeholder={t("memorySettings.recallCharPlaceholder")}
      />
      <OptionalNumber
        label={t("memorySettings.reflectionOutputLimit")}
        bind:value={config.reflection_max_tokens}
        placeholder={t("memorySettings.reflectionOutputPlaceholder")}
      />
      <OptionalNumber
        label={t("memorySettings.reflectionDailyLimit")}
        unit="UTC"
        min={0}
        bind:value={config.reflection_daily_tokens}
      />
      <div class="field">
        <div class="field-label">
          <label for="mem-timeout">{t("memorySettings.timeout")}</label>
          <InfoHint text={t("memorySettings.timeoutHint")} label={t("common.helpFor", { label: t("memorySettings.timeout") })} align="end" />
        </div>
        <div class="unit-input">
          <input
            id="mem-timeout"
            type="number"
            min="1"
            step="1"
            required
            aria-invalid={invalidTimeout}
            bind:value={config.reflection_timeout_secs}
          />
          <span class="unit-suffix" aria-hidden="true">{t("settings.limits.seconds")}</span>
        </div>
        {#if invalidTimeout}<span class="warn-hint">{t("memorySettings.timeoutInvalid")}</span>{/if}
      </div>
    </div>

    {#if agentConflict}
      <p class="warn-hint">{t("memorySettings.agentReflectionWarn")}</p>
    {:else if config.reflection_daily_tokens !== null && config.reflection_daily_tokens > 0 && config.reflection_max_tokens === null}
      <p class="warn-hint">
        {t("memorySettings.dailyRequiresPerRun")}
      </p>
    {/if}
  </div>
</details>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .setting-rows {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
  }

  .setting-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 12px 14px;
    cursor: pointer;
  }

  .setting-row + .setting-row {
    border-top: 1px solid var(--border-subtle);
  }

  .setting-info {
    flex: 1 1 180px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .setting-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .setting-info strong {
    font-size: 13px;
    font-weight: 600;
  }

  .backend-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px;
  }

  .backend-card {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 5px;
    padding: 12px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .backend-card.active {
    background: var(--link-soft);
    border-color: var(--link-color);
  }

  .backend-icon {
    width: 28px;
    height: 28px;
    border-radius: 7px;
    display: grid;
    place-items: center;
    background: var(--bg-surface);
    color: var(--text-secondary);
    border: 1px solid var(--border-subtle);
  }

  .backend-card.active .backend-icon {
    background: var(--bg-surface);
    color: var(--link-color);
    border-color: color-mix(in srgb, var(--link-color) 32%, transparent);
  }

  .backend-card strong {
    font-size: 13px;
    font-weight: 600;
  }

  .backend-tag {
    width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .remote-fields {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding-top: 2px;
  }

  .warn-hint {
    font-size: 12.5px;
    color: var(--status-warn);
    padding: 9px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-warn-soft);
  }

  @media (max-width: 720px) {
    .backend-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
