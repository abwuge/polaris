<script lang="ts">
  import type { ContextSettings } from "../lib/protocol/generated";
  import OptionalNumber from "./OptionalNumber.svelte";
  let { config = $bindable() }: { config: ContextSettings } = $props();
</script>

<section class="settings-section">
  <h2>上下文压缩</h2>
  <label class="toggle"><input type="checkbox" bind:checked={config.enabled} />自动压缩执行历史</label>
  <p class="muted">GPT 使用模型接口的远程压缩；其他模型将较早的执行历史整理成摘要。当前目标、验收标准、补充方向和最近的步骤保留原文。</p>
  {#if config.enabled}
    <details>
      <summary>高级设置</summary>
      <OptionalNumber label="提前压缩的历史长度（UTF-8 字节）" bind:value={config.trigger_bytes} placeholder="根据模型接口限制触发" />
      <label>保留原文的最近步数<input type="number" min="1" bind:value={config.keep_recent_steps} /></label>
    </details>
  {/if}
</section>
