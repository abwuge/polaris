<script lang="ts">
  import { ChevronDown, SlidersHorizontal } from "@lucide/svelte";
  import type { ContextSettings } from "../lib/protocol/generated";
  import OptionalNumber from "./OptionalNumber.svelte";

  let { config = $bindable() }: { config: ContextSettings } = $props();
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <div>
      <h2>上下文压缩</h2>
      <p class="field-hint">
        GPT 模型优先调用接口级远程压缩；其他模型自动将较早的执行历史整理为摘要。当前目标、验收标准、用户补充与最近步骤始终保留原文。
      </p>
    </div>
  </div>

  <div class="switch-card">
    <label class="switch-row">
      <input type="checkbox" bind:checked={config.enabled} />
      <div>
        <strong>自动压缩执行历史</strong>
        <span class="field-hint">
          长任务运行中自动控制上下文长度，避免溢出与 token 浪费。
        </span>
      </div>
    </label>
  </div>

  {#if config.enabled}
    <details class="disclosure">
      <summary>
        <span class="row-gap">
          <SlidersHorizontal size={14} />
          <span>触发阈值与保留策略</span>
        </span>
        <ChevronDown size={14} />
      </summary>
      <div class="disclosure-body">
        <div class="field-grid">
          <OptionalNumber
            label="提前压缩的历史长度（UTF-8 字节）"
            bind:value={config.trigger_bytes}
            placeholder="根据模型接口限制触发"
          />
          <div class="field">
            <label class="field-label" for="ctx-keep-steps">
              保留原文的最近步数
            </label>
            <input
              id="ctx-keep-steps"
              type="number"
              min="1"
              bind:value={config.keep_recent_steps}
            />
          </div>
        </div>
      </div>
    </details>
  {/if}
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
</style>
