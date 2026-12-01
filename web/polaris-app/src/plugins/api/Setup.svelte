<script lang="ts">
  import { Plus } from "@lucide/svelte";
  import type { ProviderSetupProps } from "../../lib/provider-plugin";

  let { create }: ProviderSetupProps = $props();
</script>

<button type="button" onclick={create}>
  <Plus size={15} />
  <span>添加 API 配置</span>
</button>
