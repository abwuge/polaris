<script lang="ts">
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
  let protocol = $state<Protocol>("open_ai_cc");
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
    "open_ai_cc",
    "open_ai",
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
      if (key.trim())
        await session.request({
          type: "set_api_key",
          provider_id: id,
          key: key.trim(),
        });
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
  class="settings-section"
  onsubmit={(e) => {
    e.preventDefault();
    void save();
  }}
>
  <h2>{item ? "编辑 API" : "添加 API"}</h2>
  <label>API 地址<input required type="url" bind:value={endpoint} /></label
  ><label
    >API Key<input
      type="password"
      autocomplete="off"
      bind:value={key}
      placeholder={item?.has_key ? "已保存，输入新密钥可替换" : "API Key"}
    /></label
  ><label
    >模型<input
      required
      bind:value={model}
      placeholder="接口支持的模型名称"
    /></label
  >
  <details>
    <summary>名称与协议</summary><label
      >名称<input required bind:value={name} /></label
    ><label
      >协议<select bind:value={protocol}
        >{#each protocols as p}<option value={p}>{protocolLabel(p)}</option
          >{/each}</select
      ></label
    >
  </details>
  <button class="primary" type="submit" disabled={busy || !session.connected}
    >{busy ? "正在保存" : "保存 API"}</button
  >
</form>
