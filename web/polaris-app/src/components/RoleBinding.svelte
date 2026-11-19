<script lang="ts">
  import {
    Compass,
    Layers,
    Terminal,
    ShieldCheck,
    Sparkles,
  } from "@lucide/svelte";
  import type {
    RoleSettings,
    ProviderListItem,
  } from "../lib/protocol/generated";

  let {
    label,
    description = "",
    icon = "executor",
    binding = $bindable(),
    providers,
    automatic = "自动",
  }: {
    label: string;
    description?: string;
    icon?: "executor" | "assistant" | "quality_gate" | "tech_director" | "reflection";
    binding: RoleSettings;
    providers: ProviderListItem[];
    automatic?: string;
  } = $props();
</script>

<div class="binding-card">
  <div class="binding-info">
    <span class="binding-icon" data-role={icon}>
      {#if icon === "assistant"}
        <Compass size={15} />
      {:else if icon === "tech_director"}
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
        <span class="muted">{description}</span>
      {/if}
    </div>
  </div>

  <div class="binding-inputs">
    <select aria-label={`${label}模型配置`} bind:value={binding.profile_id}>
      <option value="">{automatic}</option>
      {#each providers as p}
        <option value={p.profile.id}>{p.profile.name}</option>
      {/each}
    </select>
    <input
      aria-label={`${label}模型名称`}
      class="mono-input"
      bind:value={binding.model_override}
      placeholder="使用配置默认模型"
    />
  </div>
</div>

<style>
  .binding-card {
    display: grid;
    grid-template-columns: minmax(150px, 190px) minmax(0, 1fr);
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
    display: flex;
    flex-direction: column;
    gap: 1px;
    min-width: 0;
  }

  .binding-text strong {
    font-size: 13px;
    font-weight: 600;
  }

  .binding-inputs {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 10px;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  @media (max-width: 680px) {
    .binding-card {
      grid-template-columns: 1fr;
    }
    .binding-inputs {
      grid-template-columns: 1fr;
    }
  }
</style>
