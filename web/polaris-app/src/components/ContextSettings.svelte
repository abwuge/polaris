<script lang="ts">
  import { ChevronDown, SlidersHorizontal } from "@lucide/svelte";
  import { t } from "../lib/i18n";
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
    <h2>{t("context.title")}</h2>
  </div>

  <div class="setting-rows">
    <label class="setting-row">
      <div class="setting-info">
        <span class="setting-title">
          <strong>{t("context.autoCompact")}</strong>
          <InfoHint text={t("context.autoCompactHint")} />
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
            <label for="ctx-keep-steps"><strong>{t("context.keepSteps")}</strong></label>
            <InfoHint text={t("context.keepStepsHint")} />
          </span>
        </div>
        <div class="unit-input compact-unit">
          <input
            id="ctx-keep-steps"
            type="number"
            min="1"
            bind:value={config.keep_recent_steps}
          />
          <span class="unit-suffix" aria-hidden="true">{t("context.stepsUnit")}</span>
        </div>
      </div>
    {/if}
  </div>

  {#if config.enabled}
    <details class="disclosure">
      <summary>
        <span class="row-gap">
          <SlidersHorizontal size={14} />
          <span>{t("context.earlyThreshold")}</span>
        </span>
        <ChevronDown size={14} />
      </summary>
      <div class="disclosure-body">
        <OptionalNumber
          label={t("context.activeWindowThreshold")}
          unit="B"
          bind:value={config.trigger_bytes}
          placeholder={t("common.auto")}
          hint={t("context.activeWindowHint")}
        />
      </div>
    </details>
  {/if}
</section>

{#if files}
  <section class="surface-card settings-card">
    <div class="card-head">
      <h2>{t("context.files.title")}</h2>
    </div>

    <div class="setting-rows">
      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-title">
            <label for="files-max-file-mib"><strong>{t("context.files.maxFileSize")}</strong></label>
            <InfoHint
              text={t("context.files.maxFileSizeHint")}
              label={t("common.helpFor", { label: t("context.files.maxFileSize") })}
            />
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
            <label for="files-max-files"><strong>{t("context.files.maxFiles")}</strong></label>
            <InfoHint
              text={t("context.files.maxFilesHint")}
              label={t("common.helpFor", { label: t("context.files.maxFiles") })}
            />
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
          <span class="unit-suffix" aria-hidden="true">{t("context.files.filesUnit")}</span>
        </div>
      </div>

      <div class="setting-row">
        <div class="setting-info">
          <span class="setting-title">
            <label for="files-max-total-mib"><strong>{t("context.files.maxTotalSize")}</strong></label>
            <InfoHint
              text={t("context.files.maxTotalSizeHint")}
              label={t("common.helpFor", { label: t("context.files.maxTotalSize") })}
            />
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
