<script lang="ts">
  import type {
    MemorySettings,
    ProviderListItem,
  } from "../lib/protocol/generated";
  import RoleBinding from "./RoleBinding.svelte";
  let {
    config = $bindable(),
    providers,
  }: { config: MemorySettings; providers: ProviderListItem[] } = $props();
</script>

<section class="settings-section">
  <h2>长期记忆</h2>
  <label class="toggle"
    ><input type="checkbox" bind:checked={config.enabled} />启用长期记忆</label
  ><label class="toggle"
    ><input
      type="checkbox"
      bind:checked={config.maintenance_paused}
    />暂停自动维护</label
  >
  <div class="field-grid">
    <label
      >召回条数<input
        type="number"
        min="0"
        max="32"
        bind:value={config.max_items}
      /></label
    ><label
      >上下文 token 预算<input
        type="number"
        min="0"
        max="8000"
        bind:value={config.context_tokens}
      /></label
    >
  </div>
</section>
<section class="settings-section">
  <h2>检索</h2>
  <label
    >索引方式<select bind:value={config.embedding.backend}
      ><option value="local">本地 multilingual-e5-small</option><option
        value="remote">远程 Embedding API</option
      ><option value="disabled">全文与关联</option></select
    ></label
  >
  {#if config.embedding.backend === "local"}<label
      >模型目录<input
        bind:value={config.embedding.local_model_dir}
        placeholder="自动下载并缓存"
      /></label
    >
    <p class="muted">首次下载约 487 MB。</p>
  {:else if config.embedding.backend === "remote"}<label
      >凭据<select bind:value={config.embedding.provider_id}
        ><option value="">无凭据</option
        >{#each providers.filter((p) => p.profile.protocol !== "chat_gpt") as p}<option
            value={p.profile.id}>{p.profile.name}</option
          >{/each}</select
      ></label
    ><label
      >API 地址<input
        bind:value={config.embedding.endpoint}
        placeholder="https://…/v1"
      /></label
    ><label>Embedding 模型<input bind:value={config.embedding.model} /></label
    >{/if}
</section>
<section class="settings-section">
  <h2>自动反思</h2>
  <RoleBinding
    label="反思模型"
    binding={config.reflection}
    {providers}
    automatic="使用质检模型"
  />
  <div class="field-grid">
    <label
      >每次输出 token 上限<input
        type="number"
        min="256"
        max="16000"
        bind:value={config.reflection_max_tokens}
      /></label
    ><label
      >每次总 token 预算<input
        type="number"
        min="1024"
        max="64000"
        bind:value={config.reflection_budget_tokens}
      /></label
    ><label
      >每日 token 预算（UTC）<input
        type="number"
        min="0"
        bind:value={config.reflection_daily_tokens}
      /></label
    ><label
      >超时（秒）<input
        type="number"
        min="1"
        max="180"
        bind:value={config.reflection_timeout_secs}
      /></label
    >
  </div>
</section>
