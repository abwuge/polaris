<script lang="ts">
  import {
    AlertTriangle,
    KeyRound,
    Save,
    ChevronDown,
    SlidersHorizontal,
  } from "@lucide/svelte";
  import type {
    ProviderListItem,
    ProviderProfile,
  } from "../../lib/protocol/generated";
  import { apiProtocols } from "./protocols";
  import { t } from "../../lib/i18n";
  import type { Session } from "../../lib/session.svelte";
  import InfoHint from "../InfoHint.svelte";

  let {
    session,
    item,
    onSaved,
  }: {
    session: Session;
    item: ProviderListItem | null;
    onSaved: (id: string) => void;
  } = $props();

  let name = $state("API");
  let endpoint = $state("https://api.openai.com/v1");
  let catalogUrl = $state("");
  let protocol = $state(Object.keys(apiProtocols)[0]);
  let key = $state("");
  let busy = $state(false);
  let initialized = false;

  $effect(() => {
    if (!initialized) {
      if (item) {
        name = item.profile.name;
        endpoint = item.profile.endpoint;
        catalogUrl = item.profile.model_catalog_url ?? "";
        protocol = item.profile.protocol;
      } else if (protocols.length) {
        protocol = protocols[0];
      }
      initialized = true;
    }
  });

  const protocols = $derived(
    Object.keys(apiProtocols).filter((name) => session.enabledProtocols.includes(name)),
  );

  const catalogUrlHasSecret = $derived(
    /(?:[?&])(?:api[_-]?key|key|token|secret)=/i.test(catalogUrl),
  );

  async function save(): Promise<void> {
    busy = true;
    const id = item?.profile.id || `api-${crypto.randomUUID()}`;
    const profile: ProviderProfile = {
      id,
      name: name.trim(),
      endpoint: endpoint.trim(),
      model_catalog_url: catalogUrl.trim() || undefined,
      protocol,
      default_model: item?.profile.default_model ?? "",
    };
    const ok = await session.perform(async () => {
      await session.request({ type: "upsert_provider", ...profile });
      if (key.trim()) {
        await session.request({
          type: "set_api_key",
          provider_id: id,
          key: key.trim(),
        });
      }
    }, t("api.notice.saved"));
    if (ok) {
      key = "";
      onSaved(id);
    }
    busy = false;
  }
</script>

<form
  class="surface-card settings-card"
  onsubmit={(e) => {
    e.preventDefault();
    void save();
  }}
>
  <h2>{item ? t("api.editTitle", { name: item.profile.name }) : t("api.addTitle")}</h2>

  <div class="field">
    <label class="field-label" for="api-endpoint">{t("api.endpoint")}</label>
    <input
      id="api-endpoint"
      class="mono-input"
      required
      type="url"
      bind:value={endpoint}
      placeholder="https://api.openai.com/v1"
    />
  </div>

  <div class="field">
    <label class="field-label" for="api-key">API Key</label>
    <div class="input-with-adornment">
      <input
        id="api-key"
        class:has-adornment={Boolean(item?.has_key)}
        type="password"
        autocomplete="off"
        bind:value={key}
        placeholder={item?.has_key ? t("api.keyPlaceholder") : ""}
      />
      {#if item?.has_key}
        <span class="key-saved-icon" title={t("api.keySaved")} aria-label={t("api.keySaved")}>
          <KeyRound size={13} />
        </span>
      {/if}
    </div>
  </div>

  <details class="disclosure">
    <summary>
      <span class="row-gap">
        <SlidersHorizontal size={14} />
        <span>{t("api.advanced")}</span>
      </span>
      <ChevronDown size={14} />
    </summary>
    <div class="disclosure-body">
      <div class="field">
        <div class="field-label-row">
          <label class="field-label" for="api-catalog">{t("api.catalogUrl")}</label>
          <InfoHint text={t("api.catalogHint")} />
        </div>
        <input
          id="api-catalog"
          class="mono-input"
          type="url"
          bind:value={catalogUrl}
          placeholder={t("api.catalogPlaceholder")}
        />
        {#if catalogUrlHasSecret}
          <p class="danger-hint" role="alert">
            <AlertTriangle size={13} />
            <span>{t("api.catalogKeyWarning")}</span>
          </p>
        {/if}
      </div>
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="api-name">{t("api.name")}</label>
          <input id="api-name" required bind:value={name} />
        </div>
        <div class="field">
          <label class="field-label" for="api-protocol">{t("api.protocol")}</label>
          <select id="api-protocol" bind:value={protocol}>
            {#each protocols as p}
              <option value={p}>{apiProtocols[p]}</option>
            {/each}
          </select>
        </div>
      </div>
    </div>
  </details>

  <div class="form-actions">
    <button
      class="primary"
      type="submit"
      disabled={busy || !session.connected}
    >
      <Save size={14} />
      <span>{busy ? t("common.saving") : t("api.save")}</span>
    </button>
  </div>
</form>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .input-with-adornment {
    position: relative;
    display: flex;
    align-items: center;
  }

  .input-with-adornment input.has-adornment {
    padding-right: 34px;
  }

  .key-saved-icon {
    position: absolute;
    right: 10px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--status-success);
  }

  .field-label-row {
    display: inline-flex;
    align-items: center;
    gap: 6px;
  }

  .danger-hint {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12.5px;
    color: var(--status-danger);
    padding: 8px 11px;
    border-radius: var(--radius-sm);
    background: var(--status-danger-soft);
    border: 1px solid color-mix(in srgb, var(--status-danger) 32%, transparent);
  }

  details.disclosure {
    overflow: visible;
  }

  details.disclosure > summary {
    border-radius: var(--radius-md);
  }

  details.disclosure[open] > summary {
    border-radius: var(--radius-md) var(--radius-md) 0 0;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  .form-actions {
    display: flex;
    justify-content: flex-end;
    padding-top: 4px;
  }
</style>
