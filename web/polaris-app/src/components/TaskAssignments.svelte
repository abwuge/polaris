<script lang="ts">
  import { ChevronDown } from "@lucide/svelte";
  import { memberLabel } from "../lib/chat";
  import { effortLabel, roleLabel, t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";

  let { session }: { session: Session } = $props();

  const plans = $derived(session.taskModels.filter((plan) =>
    plan.role !== "reflection" || (session.taskMemory && session.settings?.memory.enabled)));

  // A delegated member may have a different binding from its role's plan.
  const overrides = $derived.by(() => session.agents.flatMap((node) => {
    const binding = node.model_binding;
    if (!binding?.profile_id || !binding.model_override) return [];
    const plan = plans.find((entry) => entry.role === node.role);
    if (plan?.connection_id === binding.profile_id && plan.model === binding.model_override &&
      plan.reasoning_effort === binding.reasoning_effort) return [];
    return [{ id: node.id, role: node.role, binding }];
  }));
</script>

{#snippet assignment(id: string, model: string, effort?: string)}
  {@const name = session.modelCatalogs[id]?.models.find((entry) => entry.id === model)?.name}
  {@const connection = session.providers.find((provider) => provider.profile.id === id)?.profile.name}
  <dd title={model}>{[name || model, effort && effortLabel(effort), connection || id].filter(Boolean).join(" · ")}</dd>
{/snippet}

{#if plans.length || overrides.length}
  <details class="disclosure">
    <summary>{t("assignments.summary")} <ChevronDown size={14} /></summary>
    <dl class="disclosure-body">
      {#each plans as plan (plan.role)}
        <dt>
          {roleLabel(plan.role)}{#if plan.role === "quality_gate" || overrides.some((node) => node.role === plan.role)}{t("assignments.defaultSuffix")}{/if}
        </dt>
        {@render assignment(plan.connection_id, plan.model, plan.reasoning_effort)}
      {/each}
      {#each overrides as node (node.id)}
        <dt>{memberLabel(session.agents, node.id)}</dt>
        {@render assignment(node.binding.profile_id, node.binding.model_override, node.binding.reasoning_effort)}
      {/each}
    </dl>
  </details>
{/if}

<style>
  details { flex-shrink: 0; }
  details[open] summary :global(svg) { transform: rotate(180deg); }
  dl {
    margin: 0;
    gap: 6px !important;
    overflow-wrap: anywhere;
  }
  dt { font-size: 11.5px; color: var(--text-muted); }
  dd { margin: 0 0 6px; font-size: 12px; color: var(--text-secondary); }
</style>
