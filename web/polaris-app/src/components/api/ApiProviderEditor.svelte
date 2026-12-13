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
    }, "模型配置已保存");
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
  <h2>{item ? `编辑配置 · ${item.profile.name}` : "添加 API 模型配置"}</h2>

  <div class="field">
    <label class="field-label" for="api-endpoint">API 地址</label>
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
        placeholder={item?.has_key ? "••••••••（输入可替换）" : ""}
      />
      {#if item?.has_key}
        <span class="key-saved-icon" title="密钥已保存" aria-label="密钥已保存">
          <KeyRound size={13} />
        </span>
      {/if}
    </div>
  </div>

  <details class="disclosure">
    <summary>
      <span class="row-gap">
        <SlidersHorizontal size={14} />
        <span>显示名称、接口协议与模型目录</span>
      </span>
      <ChevronDown size={14} />
    </summary>
    <div class="disclosure-body">
      <div class="field">
        <div class="field-label-row">
          <label class="field-label" for="api-catalog">模型目录 URL</label>
          <InfoHint text="复用当前密钥，地址须与 API 同源。请勿在 URL 中填写密钥。" />
        </div>
        <input
          id="api-catalog"
          class="mono-input"
          type="url"
          bind:value={catalogUrl}
          placeholder="留空使用默认模型列表"
        />
        {#if catalogUrlHasSecret}
          <p class="danger-hint" role="alert">
            <AlertTriangle size={13} />
            <span>检测到 URL 疑似包含密钥参数，请勿在 URL 中填写密钥。</span>
          </p>
        {/if}
      </div>
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="api-name">配置名称</label>
          <input id="api-name" required bind:value={name} />
        </div>
        <div class="field">
          <label class="field-label" for="api-protocol">接口协议</label>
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
      <span>{busy ? "正在保存…" : "保存 API 配置"}</span>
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
