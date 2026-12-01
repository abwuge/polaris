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
  import OptionalNumber from "./OptionalNumber.svelte";

  let {
    config = $bindable(),
    providers,
    localPlugin,
  }: { config: MemorySettings; providers: ProviderListItem[]; localPlugin?: PluginManifest } = $props();
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>自主记忆策略</h2>
    <p class="field-hint">
      任务经验提取、修订与冲突消解默认自主运行，无需审批队列；您仍可随时在记忆库中查看、编辑、撤销或锁定任意条目。
    </p>
  </div>

  <div class="switch-group">
    <div class="switch-card">
      <label class="switch-row">
        <input type="checkbox" bind:checked={config.enabled} />
        <div>
          <strong>启用长期记忆</strong>
          <span class="field-hint">跨任务自动召回相关事实、偏好与项目状态。</span>
        </div>
      </label>
    </div>

    <div class="switch-card">
      <label class="switch-row">
        <input type="checkbox" bind:checked={config.maintenance_paused} />
        <div>
          <strong>暂停自动维护</strong>
          <span class="field-hint">仅保留只读召回，暂停后台自动反思与归并。</span>
        </div>
      </label>
    </div>
  </div>
</section>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>语义检索与索引</h2>
    <p class="field-hint">选择用于记忆相似度召回的向量索引方式。</p>
  </div>

  <div class="backend-grid" role="radiogroup" aria-label="索引方式">
    {#if localPlugin}
    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.backend === "local"}
      onclick={() => (config.embedding.backend = "local")}
    >
      <span class="backend-icon"><HardDrive size={16} /></span>
      <strong>{localPlugin.name}</strong>
      <span class="muted">{localPlugin.description}</span>
    </button>
    {/if}

    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.backend === "remote"}
      onclick={() => (config.embedding.backend = "remote")}
    >
      <span class="backend-icon"><Cloud size={16} /></span>
      <strong>远程 Embedding API</strong>
      <span class="muted">通过兼容接口计算向量</span>
    </button>

    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.backend === "disabled" || (config.embedding.backend === "local" && !localPlugin)}
      onclick={() => (config.embedding.backend = "disabled")}
    >
      <span class="backend-icon"><FileSearch size={16} /></span>
      <strong>仅全文与关联</strong>
      <span class="muted">不计算向量，低资源占用</span>
    </button>
  </div>

  {#if config.embedding.backend === "remote"}
    <div class="remote-fields">
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="emb-provider">凭据来源</label>
          <select id="emb-provider" bind:value={config.embedding.provider_id}>
            <option value="">无凭据</option>
            {#each providers.filter((p) => Object.hasOwn(apiProtocols, p.profile.protocol)) as p}
              <option value={p.profile.id}>{p.profile.name}</option>
            {/each}
          </select>
        </div>
        <div class="field">
          <label class="field-label" for="emb-model">Embedding 模型</label>
          <input
            id="emb-model"
            bind:value={config.embedding.model}
            placeholder="text-embedding-3-small"
          />
        </div>
      </div>
      <div class="field">
        <label class="field-label" for="emb-endpoint">API 地址</label>
        <input
          id="emb-endpoint"
          bind:value={config.embedding.endpoint}
          placeholder="https://…/v1"
        />
      </div>
    </div>
  {/if}
</section>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>自动反思与召回限额</h2>
    <p class="field-hint">设置反思与召回的使用限额。</p>
  </div>


  <details class="disclosure">
    <summary>
      <span class="row-gap">
        <SlidersHorizontal size={14} />
        <span>高级参数与每日限额</span>
      </span>
      <ChevronDown size={14} />
    </summary>
    <div class="disclosure-body">
      {#if config.embedding.backend === "local" && localPlugin?.embedding_path_label}
        <div class="field">
          <label class="field-label" for="emb-local-dir">{localPlugin.embedding_path_label}</label>
          <input
            id="emb-local-dir"
            bind:value={config.embedding.local_model_dir}
            placeholder="留空则自动下载并缓存"
          />
        </div>
      {/if}
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="mem-max-items">最多召回条数</label>
          <input
            id="mem-max-items"
            type="number"
            min="0"
            max="32"
            bind:value={config.max_items}
          />
        </div>
        <OptionalNumber
          label="召回材料字符上限"
          min={0}
          bind:value={config.recall_max_chars}
        />
        <OptionalNumber
          label="单次输出 token 上限"
          bind:value={config.reflection_max_tokens}
          placeholder="使用模型接口默认值"
        />
        <OptionalNumber
          label="每日反思 token 限额（UTC）"
          min={0}
          bind:value={config.reflection_daily_tokens}
        />
        <div class="field">
          <label class="field-label" for="mem-timeout">请求超时（秒）</label>
          <input
            id="mem-timeout"
            type="number"
            min="1"
            bind:value={config.reflection_timeout_secs}
          />
        </div>
      </div>

      {#if config.reflection_daily_tokens !== null && config.reflection_daily_tokens > 0 && config.reflection_max_tokens === null}
        <p class="warn-hint">
          设置每日限额时，建议同时填写单次输出上限，供请求失败时预留用量。
        </p>
      {/if}
    </div>
  </details>
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .switch-group {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 12px;
  }

  .switch-card {
    padding: 13px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .switch-card .switch-row {
    align-items: flex-start;
  }

  .switch-card .switch-row div {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .switch-card strong {
    font-size: 13.5px;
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
    gap: 6px;
    padding: 13px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .backend-card.active {
    background: color-mix(in srgb, var(--accent) 9%, var(--bg-surface));
    border-color: var(--accent-border);
  }

  .backend-icon {
    width: 30px;
    height: 30px;
    border-radius: 8px;
    display: grid;
    place-items: center;
    background: var(--bg-surface);
    color: var(--text-secondary);
    border: 1px solid var(--border-subtle);
  }

  .backend-card.active .backend-icon {
    background: var(--accent-soft);
    color: var(--accent);
    border-color: var(--accent-border);
  }

  .backend-card strong {
    font-size: 13px;
    font-weight: 600;
  }

  .remote-fields {
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding-top: 4px;
  }

  .warn-hint {
    font-size: 12.5px;
    color: var(--status-warn);
    padding: 9px 12px;
    border-radius: var(--radius-sm);
    background: var(--status-warn-soft);
  }

  @media (max-width: 720px) {
    .switch-group,
    .backend-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
