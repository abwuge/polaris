<script lang="ts">
  import { ChevronDown, Plus, RotateCcw, Trash2 } from "@lucide/svelte";
  import { t } from "../lib/i18n";
  import { DEFAULT_SETTINGS, TUNING_GROUPS, type AppSettings, type PromptProfile } from "../lib/protocol/generated";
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
  const profiles = $derived<Record<PromptProfile, string>>({
    auto: t("common.auto"), generic: t("tuning.profile.generic"),
    gpt: "GPT", gemini: "Gemini", claude: "Claude", deepseek: "DeepSeek",
    grok: "Grok", local: t("tuning.profile.local"),
  });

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
  const profileChanged = $derived(settings.tuning.prompt_profile !== defaults.prompt_profile ||
    Object.keys(settings.prompt_overrides).length > 0);

  const groups = $derived.by(() => TUNING_GROUPS.map((group) => {
    const title = t(`tuning.group.${group.key}`);
    const all = !query || title.toLowerCase().includes(query) || group.key.includes(query);
    const prompts = group.key === "tools" && (!modifiedOnly || profileChanged) && (all ||
      ["prompt_profile", "prompt_overrides", t("tuning.prompt"), t("tuning.promptOverrides"),
        ...Object.keys(settings.prompt_overrides)].some((name) => name.toLowerCase().includes(query)));
    const fields = group.fields.filter((field) => {
      const { key } = field;
      return !inRange(settings.tuning[key], field) || (
        (!modifiedOnly || settings.tuning[key] !== defaults[key]) &&
        (all || key.includes(query) || t(`tuning.field.${key}`).toLowerCase().includes(query))
      );
    });
    const invalid = fields.some((field) => !inRange(settings.tuning[field.key], field));
    return { key: group.key, title, applies: t(`tuning.applies.${group.applies}`), prompts, fields, invalid };
  }).filter(({ prompts, fields }) => prompts || fields.length));

  let overridesOpen = $derived(Object.keys(settings.prompt_overrides).length > 0);
  let model = $state("");
  let profile = $state<PromptProfile>("auto");
  const modelId = $derived(model.trim());
  const duplicate = $derived(Object.hasOwn(settings.prompt_overrides, modelId));
  const modelIds = $derived([...new Set([
    ...session.providers.map(({ profile }) => profile.default_model),
    ...Object.values(session.modelCatalogs).flatMap(({ models }) => models.map(({ id }) => id)),
    settings.executor.model_override, settings.tech_director.model_override,
    settings.quality_gate.model_override, settings.memory.reflection.model_override,
  ])].filter((id) => id && !Object.hasOwn(settings.prompt_overrides, id)));

  function addOverride(event: SubmitEvent) {
    event.preventDefault();
    if (!modelId || duplicate || /\p{Cc}/u.test(modelId)) return;
    settings.prompt_overrides = { ...settings.prompt_overrides, [modelId]: profile };
    model = "";
    profile = "auto";
  }

  function displayUnit(unit: string) {
    if (unit === "s" || unit === "ms" || unit === "chars" || unit === "lines" || unit === "d" || unit === "tasks") {
      return t(`tuning.unit.${unit}`);
    }
    return unit;
  }
</script>

{#snippet profileOptions()}
  {#each Object.entries(profiles) as [id, name]}
    <option value={id}>{name}</option>
  {/each}
{/snippet}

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
            {#if group.prompts}
              {@const label = t("tuning.prompt")}
              <div class="field">
                <div class="field-label">
                  <label for="runtime-prompt">{label}</label>
                  {#if settings.tuning.prompt_profile !== defaults.prompt_profile}
                    {@render reset(label, profiles[defaults.prompt_profile], () => settings.tuning.prompt_profile = defaults.prompt_profile)}
                  {/if}
                  <InfoHint text={t("tuning.promptHint") + " " + group.applies} label={t("common.helpFor", { label })} align="end" />
                </div>
                <select id="runtime-prompt" bind:value={settings.tuning.prompt_profile}>{@render profileOptions()}</select>
              </div>
            {/if}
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
          {#if group.prompts}
            <button type="button" class="sm ghost overrides" aria-expanded={overridesOpen}
              onclick={() => { overridesOpen = !overridesOpen; }}>
              <ChevronDown size={14} />
              {t("tuning.promptOverrides")}
            </button>
            {#if overridesOpen}
              <div class="override-list">
                {#each Object.keys(settings.prompt_overrides) as id (id)}
                  {@const remove = t("tuning.removeOverride", { model: id })}
                  <div class="override-row">
                    <label for={"profile-" + id}>{id}</label>
                    <select id={"profile-" + id} bind:value={settings.prompt_overrides[id]}>{@render profileOptions()}</select>
                    <button class="icon-btn" type="button" title={remove} aria-label={remove}
                      onclick={() => { delete settings.prompt_overrides[id]; }}><Trash2 size={14} /></button>
                  </div>
                {/each}
                <form class="override-row" onsubmit={addOverride}>
                  <input list="runtime-models" placeholder={t("tuning.modelId")} aria-label={t("tuning.modelId")} bind:value={model} />
                  <datalist id="runtime-models">
                    {#each modelIds as id}<option value={id}></option>{/each}
                  </datalist>
                  <select aria-label={t("tuning.newProfile")} bind:value={profile}>{@render profileOptions()}</select>
                  <button class="icon-btn" type="submit" aria-label={t("tuning.addOverride")} title={t("tuning.addOverride")}
                    disabled={!modelId || duplicate || /\p{Cc}/u.test(modelId)}><Plus size={15} /></button>
                </form>
                {#if duplicate}<p class="field-hint invalid">{t("tuning.duplicateOverride")}</p>{/if}
                <p class="field-hint">{t("tuning.overrideHint")}</p>
              </div>
            {/if}
          {/if}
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
  .runtime-groups, .override-list { display: flex; flex-direction: column; gap: 10px; }
  details.disclosure { overflow: visible; }
  details.disclosure > summary { border-radius: var(--radius-md); }
  details.disclosure[open] > summary { border-radius: var(--radius-md) var(--radius-md) 0 0; }
  .field { min-width: 0; }
  .field-label { min-height: 20px; }
  .field-label label { flex: 1; overflow-wrap: anywhere; }
  .reset-field { width: 20px; height: 20px; flex-shrink: 0; }
  .invalid, details.disclosure > summary.invalid { color: var(--status-danger); }
  .unit-input.invalid { border-color: var(--status-danger); }
  .overrides { align-self: flex-start; padding-inline: 0; }
  .overrides[aria-expanded="false"] :global(svg) { transform: rotate(-90deg); }
  .override-row { display: grid; grid-template-columns: minmax(0, 1fr) minmax(96px, 30%) auto; align-items: center; gap: 8px; }
  .override-row > * { min-width: 0; }
  .override-row label { font-family: var(--font-mono); font-size: 12px; overflow-wrap: anywhere; }
</style>
