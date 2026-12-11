<script lang="ts">
  import { ChevronDown, SlidersHorizontal } from "@lucide/svelte";
  import type { ContextSettings } from "../lib/protocol/generated";
  import OptionalNumber from "./OptionalNumber.svelte";

  let { config = $bindable() }: { config: ContextSettings } = $props();
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>上下文压缩</h2>
  </div>

  <div class="setting-rows">
    <label class="setting-row">
      <div class="setting-info">
        <strong>自动压缩执行历史</strong>
        <span class="field-hint">
          平时只追加执行历史，接近模型上下文上限才压缩。支持远程压缩的连接使用原生压缩；最近未处理的工具结果保持原文。
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" bind:checked={config.enabled} />
      </span>
    </label>

    {#if config.enabled}
      <div class="setting-row">
        <div class="setting-info">
          <label for="ctx-keep-steps"><strong>文本摘要保留原文的最近步数（非远程压缩）</strong></label>
        </div>
        <input
          id="ctx-keep-steps"
          class="compact-num"
          type="number"
          min="1"
          bind:value={config.keep_recent_steps}
        />
      </div>
    {/if}
  </div>

  {#if config.enabled}
    <details class="disclosure">
      <summary>
        <span class="row-gap">
          <SlidersHorizontal size={14} />
          <span>提前压缩阈值</span>
        </span>
        <ChevronDown size={14} />
      </summary>
      <div class="disclosure-body">
        <OptionalNumber
          label="提前压缩的活跃窗口长度（UTF-8 字节）"
          bind:value={config.trigger_bytes}
          placeholder="根据模型窗口与实际 token 用量触发"
        />
      </div>
    </details>
  {/if}
</section>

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
    overflow: hidden;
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
    cursor: default;
  }

  .setting-info {
    flex: 1 1 180px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .setting-info strong {
    font-size: 13px;
    font-weight: 600;
  }

  .compact-num {
    width: 96px !important;
    flex-shrink: 0;
    text-align: center;
  }

  @media (max-width: 520px) {
    .setting-row {
      flex-wrap: wrap;
    }
  }
</style>
