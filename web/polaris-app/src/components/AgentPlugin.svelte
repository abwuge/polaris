<script lang="ts">
  import { KeyRound, Plus, Save } from "@lucide/svelte";
  import type {
    AgentPluginMeta,
    ProviderListItem,
    ProviderProfile,
  } from "../lib/protocol/generated";
  import { t, tDynamic } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";

  let {
    session,
    agent,
    item = null,
    mode,
    create,
    onSaved,
  }: {
    session: Session;
    agent?: AgentPluginMeta;
    item?: ProviderListItem | null;
    mode: "connect" | "edit";
    create?: () => void;
    onSaved?: (id: string) => void;
  } = $props();

  let name = $state("");
  let endpoint = $state("");
  let key = $state("");
  let busy = $state(false);
  let initialized = false;

  $effect(() => {
    if (!initialized && agent) {
      name = item?.profile.name || agent.name;
      endpoint = item?.profile.endpoint || "";
      initialized = true;
    }
  });

  async function save(): Promise<void> {
    if (!agent || busy) return;
    busy = true;
    const id = item?.profile.id || `${agent.protocol}-${crypto.randomUUID()}`;
    const profile: ProviderProfile = {
      id,
      name: name.trim() || agent.name,
      endpoint: endpoint.trim(),
      model_catalog_url: undefined,
      protocol: agent.protocol,
      default_model: item?.profile.default_model ?? "",
    };
    const ok = await session.perform(async () => {
      await session.request({ type: "upsert_provider", ...profile });
      if (key.trim()) {
        await session.request({
          type: "set_api_key",
          provider_id: id,
          key: key.trim(),
        });
      }
    }, t("api.notice.saved"));
    if (ok) {
      key = "";
      onSaved?.(id);
    }
    busy = false;
  }
</script>

{#if agent && mode === "connect"}
  <button type="button" onclick={create}>
    <Plus size={15} />
    <span>{t("agentPlugin.add", { name: tDynamic(agent.name) })}</span>
  </button>
{:else if agent && mode === "edit"}
  <form
    class="surface-card settings-card"
    onsubmit={(e) => {
      e.preventDefault();
      void save();
    }}
  >
    <h2>
      {item
        ? t("api.editTitle", { name: item.profile.name })
        : t("agentPlugin.addTitle", { name: tDynamic(agent.name) })}
    </h2>

    <div class="field">
      <label class="field-label" for="agent-name">{t("api.name")}</label>
      <input id="agent-name" required bind:value={name} placeholder={tDynamic(agent.name)} />
    </div>

    <div class="field">
      <label class="field-label" for="agent-key">{t("agentPlugin.apiKey")}</label>
      <div class="input-with-adornment">
        <input
          id="agent-key"
          class:has-adornment={Boolean(item?.has_key)}
          type="password"
          autocomplete="off"
          bind:value={key}
          placeholder={item?.has_key ? t("api.keyPlaceholder") : t("agentPlugin.apiKeyPlaceholder")}
        />
        {#if item?.has_key}
          <span class="key-saved-icon" title={t("api.keySaved")} aria-label={t("api.keySaved")}>
            <KeyRound size={13} />
          </span>
        {/if}
      </div>
    </div>

    <div class="field">
      <label class="field-label" for="agent-endpoint">{t("agentPlugin.endpoint")}</label>
      <input
        id="agent-endpoint"
        class="mono-input"
        type="url"
        bind:value={endpoint}
        placeholder={t("agentPlugin.endpointPlaceholder")}
      />
    </div>

    <div class="actions">
      <button type="submit" class="primary" disabled={busy}>
        <Save size={14} />
        <span>{t("agentPlugin.save")}</span>
      </button>
    </div>
  </form>
{/if}
