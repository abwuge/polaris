<script lang="ts">
  import type {
    RoleSettings,
    ProviderListItem,
  } from "../lib/protocol/generated";
  let {
    label,
    binding = $bindable(),
    providers,
    automatic = "自动",
  }: {
    label: string;
    binding: RoleSettings;
    providers: ProviderListItem[];
    automatic?: string;
  } = $props();
</script>

<div class="binding-row">
  <strong>{label}</strong><select
    aria-label={`${label}模型配置`}
    bind:value={binding.profile_id}
    ><option value="">{automatic}</option>{#each providers as p}<option
        value={p.profile.id}>{p.profile.name}</option
      >{/each}</select
  ><input
    aria-label={`${label}模型名称`}
    bind:value={binding.model_override}
    placeholder="使用默认模型"
  />
</div>
