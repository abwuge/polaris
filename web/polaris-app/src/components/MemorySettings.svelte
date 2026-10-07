<script lang="ts">
  import type { MemorySettings, ProviderListItem } from "../lib/protocol/generated";
  import RoleBinding from "./RoleBinding.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";
  let { config = $bindable(), providers }: { config: MemorySettings; providers: ProviderListItem[] } = $props();
</script>

<section class="settings-section">
  <h2>长期记忆</h2>
  <label class="toggle"><input type="checkbox" bind:checked={config.enabled} />启用长期记忆</label>
  <label class="toggle"><input type="checkbox" bind:checked={config.maintenance_paused} />暂停自动维护</label>
</section>
<section class="settings-section">
  <h2>检索</h2>
  <label>索引方式<select bind:value={config.embedding.backend}>
    <option value="local">本地 multilingual-e5-small</option>
    <option value="remote">远程 Embedding API</option>
    <option value="disabled">全文与关联</option>
  </select></label>
  {#if config.embedding.backend === "local"}
    <p class="muted">首次下载约 487 MB。</p>
  {:else if config.embedding.backend === "remote"}
    <label>凭据<select bind:value={config.embedding.provider_id}>
      <option value="">无凭据</option>
      {#each providers.filter((p) => p.profile.protocol !== "chat_gpt") as p}<option value={p.profile.id}>{p.profile.name}</option>{/each}
    </select></label>
    <label>API 地址<input bind:value={config.embedding.endpoint} placeholder="https://…/v1" /></label>
    <label>Embedding 模型<input bind:value={config.embedding.model} /></label>
  {/if}
</section>
<section class="settings-section">
  <h2>自动反思</h2>
  <RoleBinding label="反思模型" binding={config.reflection} {providers} automatic="使用质检模型" />
  <details>
    <summary>高级设置</summary>
    {#if config.embedding.backend === "local"}<label>本地模型目录<input bind:value={config.embedding.local_model_dir} placeholder="自动下载并缓存" /></label>{/if}
    <div class="field-grid">
      <label>最多召回条数<input type="number" min="0" max="32" bind:value={config.max_items} /></label>
      <OptionalNumber label="召回材料字符上限" min={0} bind:value={config.recall_max_chars} />
      <OptionalNumber label="单次输出 token 上限" bind:value={config.reflection_max_tokens} placeholder="使用模型接口默认值" />
      <OptionalNumber label="每日反思 token 限额（UTC）" min={0} bind:value={config.reflection_daily_tokens} />
      <label>请求超时（秒）<input type="number" min="1" bind:value={config.reflection_timeout_secs} /></label>
    </div>
    {#if config.reflection_daily_tokens !== null && config.reflection_daily_tokens > 0 && config.reflection_max_tokens === null}
      <p class="muted">设置每日限额时，请同时填写单次输出上限，供请求失败时预留用量。</p>
    {/if}
  </details>
</section>
