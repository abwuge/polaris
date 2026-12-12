<script lang="ts">
  import { KeyRound, Save, ChevronDown, SlidersHorizontal } from "@lucide/svelte";
  import type {
    ProviderListItem,
    ProviderProfile,
    } from "../../lib/protocol/generated";
  import { apiProtocols } from "./protocols";
  import type { Session } from "../../lib/session.svelte";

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
  <div class="row-between">
    <div>
      <h2>{item ? `编辑配置 · ${item.profile.name}` : "添加 API 模型配置"}</h2>
      <p class="field-hint">
        支持 OpenAI、Anthropic、Gemini、Ollama、xAI、DeepSeek 及兼容接口。
      </p>
    </div>
    {#if item?.has_key}
      <span class="pill success">
        <KeyRound size={11} />
        密钥已保存
      </span>
    {/if}
  </div>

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
    <input
      id="api-key"
      type="password"
      autocomplete="off"
      bind:value={key}
      placeholder={item?.has_key ? "已保存，输入新密钥可替换" : ""}
    />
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
        <label class="field-label" for="api-catalog">模型目录 URL（可选）</label>
        <input id="api-catalog" class="mono-input" type="url" bind:value={catalogUrl}
          placeholder="留空使用默认模型列表" aria-describedby="api-catalog-hint" />
        <p id="api-catalog-hint" class="field-hint">复用当前密钥，地址须与 API 同源。请勿在 URL 中填写密钥。</p>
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
