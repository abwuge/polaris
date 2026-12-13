<script lang="ts">
  import { ChevronDown, SlidersHorizontal } from "@lucide/svelte";
  import type { ContextSettings, FileSettings } from "../lib/protocol/generated";
  import InfoHint from "./InfoHint.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";

  let {
    config = $bindable(),
    files = $bindable(),
  }: {
    config: ContextSettings;
    files?: FileSettings;
  } = $props();
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>上下文压缩</h2>
  </div>

  <div class="setting-rows">
    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>自动压缩执行历史</strong>
          <InfoHint text="平时只追加执行历史，接近模型上下文上限才压缩。支持远程压缩的连接使用原生压缩；最近未处理的工具结果保持原文。" />
        </span>
      </div>
      <span class="switch-row">
        <input type="checkbox" bind:checked={config.enabled} />
      </span>
    </label>

    {#if config.enabled}
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-title">
            <label for="ctx-keep-steps"><strong>摘要保留原文</strong></label>
            <InfoHint text="仅在非远程压缩时生效：对较早历史生成文本摘要，保留最近指定步数的完整原文。" />
          </span>
        </div>
        <div class="unit-input compact-unit">
          <input
            id="ctx-keep-steps"
            type="number"
            min="1"
            bind:value={config.keep_recent_steps}
          />
          <span class="unit-suffix" aria-hidden="true">步</span>
        </div>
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
          label="活跃窗口阈值"
          unit="B"
          bind:value={config.trigger_bytes}
          placeholder="自动"
          hint="提前压缩的活跃窗口长度（UTF-8 字节），留空则按模型窗口与实际 token 用量自动触发。"
        />
      </div>
    </details>
  {/if}
</section>

{#if files}
  <section class="surface-card settings-card">
    <div class="card-head">
      <h2>File delivery</h2>
    </div>

    <div class="setting-rows">
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-title">
            <label for="files-max-file-mib"><strong>Max file size</strong></label>
            <InfoHint text="Maximum size for a single delivered attachment (1–64 MiB)." label="Max file size info" />
          </span>
        </div>
        <div class="unit-input compact-unit">
          <input
            id="files-max-file-mib"
            type="number"
            min="1"
            max="64"
            bind:value={files.max_file_mib}
          />
          <span class="unit-suffix" aria-hidden="true">MiB</span>
        </div>
      </div>

      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-title">
            <label for="files-max-files"><strong>Max files per delivery</strong></label>
            <InfoHint text="Maximum number of attachments included in a single delivery (1–24)." label="Max files info" />
          </span>
        </div>
        <div class="unit-input compact-unit">
          <input
            id="files-max-files"
            type="number"
            min="1"
            max="24"
            bind:value={files.max_files}
          />
          <span class="unit-suffix" aria-hidden="true">files</span>
        </div>
      </div>

      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-title">
            <label for="files-max-total-mib"><strong>Max total size</strong></label>
            <InfoHint text="Maximum combined size of all attachments in a single delivery (up to 256 MiB)." label="Max total size info" />
          </span>
        </div>
        <div class="unit-input compact-unit">
          <input
            id="files-max-total-mib"
            type="number"
            min="1"
            max="256"
            bind:value={files.max_total_mib}
          />
          <span class="unit-suffix" aria-hidden="true">MiB</span>
        </div>
      </div>
    </div>
  </section>
{/if}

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
    cursor: default;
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

  .compact-unit {
    width: 112px;
    flex-shrink: 0;
  }

  .compact-unit input {
    text-align: center;
  }

  details.disclosure {
    overflow: visible;
  }

  details.disclosure > summary {
    border-radius: var(--radius-md);
  }

  details.disclosure[open] > summary {
    border-radius: var(--radius-md) var(--radius-md) 0 0;
  }

  @media (max-width: 520px) {
    .setting-row {
      flex-wrap: wrap;
    }
  }
</style>
