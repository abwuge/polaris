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
  import InfoHint from "./InfoHint.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";

  let {
    config = $bindable(),
    agentConflict,
    providers,
    embeddingPlugins,
  }: {
    config: MemorySettings;
    agentConflict: boolean;
    providers: ProviderListItem[];
    embeddingPlugins: PluginManifest[];
  } = $props();

  let limitsOpen = $state(false);
  $effect(() => {
    if (agentConflict) limitsOpen = true;
  });
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>长期记忆</h2>
  </div>

  <div class="setting-rows">
    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>启用长期记忆</strong>
          <InfoHint text="跨任务自动召回相关事实、偏好与项目状态。" />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" bind:checked={config.enabled} />
      </span>
    </label>

    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>暂停自动维护</strong>
          <InfoHint text="保留只读召回，暂停后台反思与归并。" />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" bind:checked={config.maintenance_paused} />
      </span>
    </label>
  </div>
</section>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>语义检索与索引</h2>
  </div>

  <div class="backend-grid" role="radiogroup" aria-label="索引方式">
    {#each embeddingPlugins as plugin (plugin.id)}
      <button
        type="button"
        class="backend-card"
        class:active={config.embedding.provider === plugin.id}
        title={plugin.description || undefined}
        onclick={() => (config.embedding.provider = plugin.id)}
      >
        <span class="backend-icon"><HardDrive size={15} /></span>
        <strong>{plugin.name}</strong>
        <span class="muted backend-tag">{plugin.description || "本地向量"}</span>
      </button>
    {/each}

    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.provider === "remote"}
      onclick={() => (config.embedding.provider = "remote")}
    >
      <span class="backend-icon"><Cloud size={15} /></span>
      <strong>远程 Embedding API</strong>
      <span class="muted">云端向量</span>
    </button>

    <button
      type="button"
      class="backend-card"
      class:active={config.embedding.provider === null}
      onclick={() => (config.embedding.provider = null)}
    >
      <span class="backend-icon"><FileSearch size={15} /></span>
      <strong>仅全文与关联</strong>
      <span class="muted">无向量</span>
    </button>
  </div>

  {#if config.embedding.provider !== null && config.embedding.provider !== "remote" && !embeddingPlugins.some((plugin) => plugin.id === config.embedding.provider)}
    <p class="warn-hint">所选向量插件未启用，当前降级为全文与关联召回。</p>
  {/if}

  {#if config.embedding.provider === "remote"}
    <div class="remote-fields">
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="emb-provider">凭据来源</label>
          <select id="emb-provider" bind:value={config.embedding.remote.credential_id}>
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
            bind:value={config.embedding.remote.model}
            placeholder="text-embedding-3-small"
          />
        </div>
      </div>
      <div class="field">
        <label class="field-label" for="emb-endpoint">API 地址</label>
        <input
          id="emb-endpoint"
          bind:value={config.embedding.remote.endpoint}
          placeholder="https://…/v1"
        />
      </div>
    </div>
  {/if}
</section>

<details class="disclosure" bind:open={limitsOpen}>
  <summary>
    <span class="row-gap">
      <SlidersHorizontal size={14} />
      <span>召回与反思限额</span>
    </span>
    <ChevronDown size={14} />
  </summary>
  <div class="disclosure-body">
    <div class="field-grid">
      <OptionalNumber
        label="召回字符上限"
        min={0}
        bind:value={config.recall_max_chars}
        placeholder="按当前模型和可用上下文"
      />
      <OptionalNumber
        label="单次输出 token 上限"
        bind:value={config.reflection_max_tokens}
        placeholder="使用模型接口默认值"
      />
      <OptionalNumber
        label="每日反思 token 限额"
        unit="UTC"
        min={0}
        bind:value={config.reflection_daily_tokens}
      />
      <div class="field">
        <label class="field-label" for="mem-timeout">请求超时</label>
        <div class="unit-input">
          <input
            id="mem-timeout"
            type="number"
            min="1"
            bind:value={config.reflection_timeout_secs}
          />
          <span class="unit-suffix" aria-hidden="true">秒</span>
        </div>
      </div>
    </div>

    {#if agentConflict}
      <p class="warn-hint">清空单次和每日限额后，代理模型才能执行记忆反思。</p>
    {:else if config.reflection_daily_tokens !== null && config.reflection_daily_tokens > 0 && config.reflection_max_tokens === null}
      <p class="warn-hint">
        设置每日限额时，需同时填写单次输出上限。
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
