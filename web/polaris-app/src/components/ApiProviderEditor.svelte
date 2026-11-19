<script lang="ts">
  import { KeyRound, Save, ChevronDown, SlidersHorizontal } from "@lucide/svelte";
  import type {
    ProviderListItem,
    ProviderProfile,
    Protocol,
  } from "../lib/protocol/generated";
  import { protocolLabel } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";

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
  let model = $state("");
  let protocol = $state<Protocol>("open_ai");
  let key = $state("");
  let busy = $state(false);
  let initialized = false;

  $effect(() => {
    if (!initialized) {
      if (item) {
        name = item.profile.name;
        endpoint = item.profile.endpoint;
        model = item.profile.default_model;
        protocol = item.profile.protocol;
      }
      initialized = true;
    }
  });

  const protocols: Protocol[] = [
    "open_ai",
    "open_ai_cc",
    "anthropic",
    "gemini",
    "ollama",
    "xai",
    "deep_seek",
  ];

  async function save(): Promise<void> {
    busy = true;
    const id = item?.profile.id || `api-${crypto.randomUUID()}`;
    const profile: ProviderProfile = {
      id,
      name: name.trim(),
      endpoint: endpoint.trim(),
      protocol,
      default_model: model.trim(),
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
      await session.request({ type: "list_providers" });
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

  <div class="field-grid">
    <div class="field">
      <label class="field-label" for="api-key">API Key</label>
      <input
        id="api-key"
        type="password"
        autocomplete="off"
        bind:value={key}
        placeholder={item?.has_key ? "已保存，输入新密钥可替换" : "sk-…"}
      />
    </div>

    <div class="field">
      <label class="field-label" for="api-model">默认模型</label>
      <input
        id="api-model"
        class="mono-input"
        required
        bind:value={model}
        placeholder="例如 gpt-5.2 / claude-sonnet-4-5"
      />
    </div>
  </div>

  <details class="disclosure" open={!item}>
    <summary>
      <span class="row-gap">
        <SlidersHorizontal size={14} />
        <span>显示名称与接口协议</span>
      </span>
      <ChevronDown size={14} />
    </summary>
    <div class="disclosure-body">
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="api-name">配置名称</label>
          <input id="api-name" required bind:value={name} />
        </div>
        <div class="field">
          <label class="field-label" for="api-protocol">接口协议</label>
          <select id="api-protocol" bind:value={protocol}>
            {#each protocols as p}
              <option value={p}>{protocolLabel(p)}</option>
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
