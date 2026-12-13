<script lang="ts">
  import {
    Layers,
    Terminal,
    ShieldCheck,
    Sparkles,
  } from "@lucide/svelte";
  import type { RoleSettings } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { effortLabel, t } from "../lib/i18n";
  import InfoHint from "./InfoHint.svelte";

  let {
    label,
    description = "",
    icon = "executor",
    binding = $bindable(),
    session,
  }: {
    label: string;
    description?: string;
    icon?: "executor" | "quality_gate" | "tech_director" | "reflection";
    binding: RoleSettings;
    session: Session;
  } = $props();

  const provider = $derived(binding.profile_id
    ? session.providers.find((item) => item.profile.id === binding.profile_id)
    : session.primaryProvider);
  const agent = $derived(provider && session.isAgent(provider.profile.protocol));
  const catalog = $derived(provider && session.modelCatalogs[provider.profile.id]);
  const models = $derived(catalog?.models ?? []);
  const model = $derived(models.find((candidate) =>
    candidate.id === (binding.model_override || provider?.profile.default_model)));
  const levels = $derived(model?.reasoning_efforts ?? []);
  const manual = $derived(Boolean(binding.profile_id || binding.model_override));
  const automatic = $derived(icon === "reflection" || session.primaryIsAgent ? t("roleBinding.followPrimary") : t("roleBinding.autoByPrimary"));

  function changeModel(id: string): void {
    binding.model_override = id;
    delete binding.reasoning_effort;
  }

  function changeConnection(id: string): void {
    binding.profile_id = id;
    changeModel("");
  }

  function changeEffort(level: string): void {
    if (level) binding.reasoning_effort = level;
    else delete binding.reasoning_effort;
  }
</script>

<div class="binding-card">
  <div class="binding-info">
    <span class="binding-icon" data-role={icon}>
      {#if icon === "tech_director"}
        <Layers size={15} />
      {:else if icon === "quality_gate"}
        <ShieldCheck size={15} />
      {:else if icon === "reflection"}
        <Sparkles size={15} />
      {:else}
        <Terminal size={15} />
      {/if}
    </span>
    <div class="binding-text">
      <strong>{label}</strong>
      {#if description}
        <InfoHint text={description} label={t("common.helpFor", { label })} />
      {/if}
    </div>
  </div>

  <div class="binding-inputs">
    <select aria-label={t("roleBinding.configLabel", { role: label })} value={binding.profile_id}
      onchange={(event) => changeConnection(event.currentTarget.value)}>
      <option value="">{!binding.profile_id && binding.model_override ? t("roleBinding.primaryConnection") : automatic}</option>
      {#if binding.profile_id && !provider}
        <option disabled value={binding.profile_id}>{t("roleBinding.connectionDisabled")}</option>
      {/if}
      {#each session.providers as p (p.profile.id)}
        <option value={p.profile.id} disabled={!p.ready}>{p.profile.name}</option>
      {/each}
    </select>
    {#if agent && manual}
      <select aria-label={t("roleBinding.modelLabel", { role: label })} value={binding.model_override}
        disabled={!models.length} onchange={(event) => changeModel(event.currentTarget.value)}>
        <option value="">{catalog?.status === "loading" ? t("common.loading") : t("roleBinding.connectionDefault")}</option>
        {#if binding.model_override && !model}
          <option disabled value={binding.model_override}>{binding.model_override}</option>
        {/if}
        {#each models as candidate (candidate.id)}
          <option value={candidate.id}>{candidate.name}</option>
        {/each}
      </select>
    {:else if !agent && (!binding.profile_id || provider)}
      <input
        aria-label={t("roleBinding.modelLabel", { role: label })}
        class="mono-input"
        value={binding.model_override}
        oninput={(event) => changeModel(event.currentTarget.value)}
        placeholder={t("roleBinding.useDefaultPlaceholder")}
      />
    {/if}
    {#if agent && manual && provider?.ready && catalog?.status === "failed"}
      <button type="button" class="sm" title={catalog.error}
        onclick={() => provider && session.refreshModelCatalog(provider)}>{t("common.reload")}</button>
    {:else if manual && (levels.length > 1 || binding.reasoning_effort)}
      <select aria-label={t("roleBinding.effortLabel", { role: label })} value={binding.reasoning_effort ?? ""}
        onchange={(event) => changeEffort(event.currentTarget.value)}>
        <option value="">{t("roleBinding.inheritEffort")}</option>
        {#if binding.reasoning_effort && !levels.includes(binding.reasoning_effort)}
          <option disabled value={binding.reasoning_effort}>{effortLabel(binding.reasoning_effort)}</option>
        {/if}
        {#each levels as level}
          <option value={level}>{effortLabel(level)}</option>
        {/each}
      </select>
    {/if}
  </div>
</div>

<style>
  .binding-card {
    display: grid;
    grid-template-columns: minmax(140px, 176px) minmax(0, 1fr);
    align-items: center;
    gap: 14px;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .binding-info {
    display: flex;
    align-items: center;
    gap: 10px;
    min-width: 0;
  }

  .binding-icon {
    width: 30px;
    height: 30px;
    border-radius: 8px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--accent-soft);
    color: var(--accent);
  }

  .binding-icon[data-role="tech_director"] {
    background: var(--status-director-soft);
    color: var(--status-director);
  }

  .binding-icon[data-role="quality_gate"] {
    background: var(--status-info-soft);
    color: var(--status-info);
  }

  .binding-icon[data-role="executor"] {
    background: var(--status-running-soft);
    color: var(--status-running);
  }

  .binding-text {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
  }

  .binding-text strong {
    font-size: 13px;
    font-weight: 600;
  }

  .binding-inputs {
    display: grid;
    grid-auto-flow: column;
    grid-auto-columns: minmax(0, 1fr);
    gap: 10px;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  @media (max-width: 900px) {
    .binding-card {
      grid-template-columns: 1fr;
    }
    .binding-inputs {
      grid-auto-flow: row;
    }
  }
</style>
