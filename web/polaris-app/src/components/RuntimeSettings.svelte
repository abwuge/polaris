<script lang="ts">
  import { ChevronDown, RotateCcw } from "@lucide/svelte";
  import { t } from "../lib/i18n";
  import { DEFAULT_SETTINGS, TUNING_GROUPS, type AppSettings } from "../lib/protocol/generated";
  import { inRange } from "../lib/runtime-settings";
  import type { Session } from "../lib/session.svelte";
  import InfoHint from "./InfoHint.svelte";
  import ModelBehaviorPanel from "./ModelBehaviorPanel.svelte";

  let {
    session,
    settings = $bindable(),
    revealGroup = null,
  }: {
    session: Session;
    settings: AppSettings;
    revealGroup?: { groupKey: string; token: number } | null;
  } = $props();
  const defaults = DEFAULT_SETTINGS.tuning;

  let expanded = $state<Record<string, boolean>>({ tools: true });
  let search = $state("");
  let modifiedOnly = $state(false);
  let lastRevealToken = 0;

  $effect(() => {
    if (revealGroup && revealGroup.token > lastRevealToken) {
      lastRevealToken = revealGroup.token;
      search = "";
      modifiedOnly = false;
      expanded[revealGroup.groupKey] = true;
    }
  });
  const query = $derived(search.trim().toLowerCase());
  const filtering = $derived(!!query || modifiedOnly);

  const groups = $derived.by(() => TUNING_GROUPS.map((group) => {
    const title = t(`tuning.group.${group.key}`);
    const all = !query || title.toLowerCase().includes(query) || group.key.includes(query);
    const fields = group.fields.filter((field) => {
      const { key } = field;
      return !inRange(settings.tuning[key], field) || (
        (!modifiedOnly || settings.tuning[key] !== defaults[key]) &&
        (all || key.includes(query) || t(`tuning.field.${key}`).toLowerCase().includes(query))
      );
    });
    const invalid = fields.some((field) => !inRange(settings.tuning[field.key], field));
    return { key: group.key, title, applies: t(`tuning.applies.${group.applies}`), fields, invalid };
  }).filter(({ fields }) => fields.length));

  function displayUnit(unit: string) {
    if (unit === "s" || unit === "ms" || unit === "chars" || unit === "lines" || unit === "d" || unit === "tasks") {
      return t(`tuning.unit.${unit}`);
    }
    return unit;
  }
</script>

{#snippet reset(label: string, value: string, action: () => void)}
  {@const name = t("settings.restoreField", { label, value })}
  <button class="icon-btn reset-field" type="button" aria-label={name} title={name} onclick={action}>
    <RotateCcw size={13} />
  </button>
{/snippet}

<div data-settings-anchor="runtime-behavior">
  <ModelBehaviorPanel {session} bind:settings />
</div>

<div class="runtime-controls">
  <input type="search" aria-label={t("tuning.search")} placeholder={t("tuning.search")} bind:value={search} />
  <label class="switch-row">
    <input type="checkbox" role="switch" bind:checked={modifiedOnly} />
    {t("tuning.modified")}
  </label>
</div>

<div class="runtime-groups">
  {#each groups as group (group.key)}
    {@const open = filtering || group.invalid || expanded[group.key] === true}
    <details class="disclosure" {open} data-runtime-group={group.key}
      ontoggle={(event) => { if (!filtering) expanded[group.key] = event.currentTarget.open; }}>
      <summary class:invalid={group.invalid}>
        {group.title}
        <ChevronDown size={14} />
      </summary>
      {#if open}
        <div class="disclosure-body">
          <div class="field-grid">
            {#each group.fields as field (field.key)}
              {@const { key, min, max } = field}
              {@const label = t(`tuning.field.${key}`)}
              {@const unit = displayUnit(field.unit)}
              {@const fallback = [defaults[key], unit].filter((part) => part !== "").join(" ")}
              {@const limits = t("tuning.limits", { value: fallback, min, max })}
              {@const applies = "applies" in field ? t(`tuning.applies.${field.applies}`) : group.applies}
              {@const hint = [t(`tuning.hint.${key}`), limits, applies, key].join(" ")}
              {@const invalid = !inRange(settings.tuning[key], field)}
              <div class="field">
                <div class="field-label">
                  <label for={"runtime-" + key}>{label}</label>
                  {#if settings.tuning[key] !== defaults[key]}
                    {@render reset(label, fallback, () => settings.tuning[key] = defaults[key])}
                  {/if}
                  <InfoHint text={hint} label={t("common.helpFor", { label })} align="end" />
                </div>
                <div class="unit-input" class:invalid>
                  <input id={"runtime-" + key} type="number" {min} {max} step="1" required
                    aria-invalid={invalid} bind:value={settings.tuning[key]} />
                  {#if unit}<span class="unit-suffix" aria-hidden="true">{unit}</span>{/if}
                </div>
                {#if invalid}<span class="field-hint invalid">{t("tuning.integer", { min, max })}</span>{/if}
              </div>
            {/each}
          </div>
        </div>
      {/if}
    </details>
  {:else}
    <p class="field-hint">{t("tuning.noMatches")}</p>
  {/each}
</div>

<style>
  .runtime-controls {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px 16px;
  }
  .runtime-controls input[type="search"] { flex: 1 1 12rem; min-width: 0; }
  .runtime-groups { display: flex; flex-direction: column; gap: 10px; }
  details.disclosure { overflow: visible; }
  details.disclosure > summary { border-radius: var(--radius-md); }
  details.disclosure[open] > summary { border-radius: var(--radius-md) var(--radius-md) 0 0; }
  .field { min-width: 0; }
  .field-label { min-height: 20px; }
  .field-label label { flex: 1; overflow-wrap: anywhere; }
  .reset-field { width: 20px; height: 20px; flex-shrink: 0; }
  .invalid, details.disclosure > summary.invalid { color: var(--status-danger); }
  .unit-input.invalid { border-color: var(--status-danger); }
</style>
