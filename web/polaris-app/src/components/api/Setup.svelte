<script lang="ts">
  import { Plus } from "@lucide/svelte";
  import { t } from "../../lib/i18n";
  import type { ProviderSetupProps } from "../../lib/provider-plugin";

  let { create }: ProviderSetupProps = $props();
</script>

<button type="button" onclick={create}>
  <Plus size={15} />
  <span>{t("api.addConfig")}</span>
</button>
