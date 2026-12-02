<script lang="ts">
  import { Eye, EyeOff } from "@lucide/svelte";

  let {
    enabled,
    disabled = false,
    ontoggle,
  }: {
    enabled: boolean;
    disabled?: boolean;
    ontoggle: (enabled: boolean) => void | Promise<void>;
  } = $props();

  let updating = $state(false);

  async function toggle(): Promise<void> {
    updating = true;
    try {
      await ontoggle(!enabled);
    } finally {
      updating = false;
    }
  }
</script>

<button
  type="button"
  class="icon-btn"
  aria-label="本次任务使用长期记忆"
  aria-pressed={enabled}
  title={enabled ? "长期记忆已开启" : "长期记忆已关闭"}
  disabled={disabled || updating}
  onclick={toggle}
>
  {#if enabled}
    <Eye size={14} aria-hidden="true" />
  {:else}
    <EyeOff size={14} aria-hidden="true" />
  {/if}
</button>

<style>
  button.icon-btn {
    color: var(--text-muted);
  }
</style>
