<script lang="ts">
  import { ExternalLink, LogOut, Sparkles } from "@lucide/svelte";
  import { t, tDynamic } from "../lib/i18n";
  import { openExternal, type Session } from "../lib/session.svelte";
  import type { AccountPluginUi, ProviderListItem } from "../lib/protocol/generated";
  import AgentUsage from "./AgentUsage.svelte";

  let {
    session, ui, item = null, mode,
  }: {
    session: Session;
    ui?: AccountPluginUi;
    item?: ProviderListItem | null;
    mode: "connect" | "pending" | "edit";
  } = $props();

  const agent = $derived(ui && session.isAgent(ui.protocol));

  async function signOut(id: string): Promise<void> {
    let notice = "";
    const ok = await session.perform(async () => {
      const result = await session.request({ type: "sign_out_account", provider_id: id });
      if (result.type === "account_signed_out") {
        notice = agent ? t("account.notice.agentDisconnected") :
          result.revocation_confirmed ? t("account.notice.signedOut") :
          t("account.notice.signedOutUnconfirmed");
      }
    });
    if (ok) session.notice = notice;
  }

</script>

{#if ui && mode === "connect"}
<button
  type="button"
  class="account-cta"
  disabled={session.pendingLogin !== null}
  onclick={() => session.login(ui!.protocol)}
>
  <Sparkles size={15} />
  <span>{tDynamic(ui.login)}</span>
</button>
{:else if ui && mode === "pending"}
{#if session.pendingLogin}
  <div class="oauth-banner">
    <div>
      <strong>{tDynamic(ui.pending)}</strong>
      {#if session.pendingLogin.url && !window.__POLARIS_BOOTSTRAP__}
        <p class="field-hint">
          {t("account.loginCallbackHint")}
        </p>
      {/if}
    </div>
    <div class="row-gap">
      {#if session.pendingLogin.url}
        <button
          type="button"
          class="sm primary"
          onclick={() => session.pendingLogin?.url && openExternal(session.pendingLogin.url)}
        >
          {t("account.openLogin")}
          <ExternalLink size={13} />
        </button>
      {/if}
      <button
        type="button"
        class="sm"
        onclick={() => session.cancelLogin()}
      >
        {t("account.cancelLogin")}
      </button>
    </div>
  </div>
{/if}
{:else if ui && item}
<section class="surface-card settings-card">
  <div class="row-between">
    <div>
      <h2>{item.profile.name}</h2>
      <p class="field-hint">
        {item.account?.email || tDynamic(ui.name)}
      </p>
    </div>
    <div class="row-gap">
      <button
        type="button"
        class="sm"
        disabled={session.pendingLogin !== null}
        onclick={() => session.login(item!.profile.protocol, item!.profile.id)}
      >
        {agent ? (item.ready ? t("account.reconnect") : t("account.connect")) :
          (item.account?.authorized ? t("account.reauthorize") : t("account.signIn"))}
      </button>
      {#if item.account?.signed_in}
        <button
          type="button"
          class="sm"
          disabled={session.pendingLogin !== null}
          onclick={() => signOut(item!.profile.id)}
        >
          <LogOut size={13} />
          {agent ? t("account.disconnect") : t("account.signOut")}
        </button>
      {/if}
      {#if ui.usage_url}
      <button
        type="button"
        class="sm ghost"
        onclick={() =>
          openExternal(ui!.usage_url!)}
      >
        {t("account.usageAndQuota")}
        <ExternalLink size={13} />
      </button>
      {/if}
    </div>
  </div>
  {#if agent && item.ready && session.pendingLogin?.protocol !== ui.protocol}
    {#key item.account?.email}
      <AgentUsage {session} providerId={item.profile.id} />
    {/key}
  {/if}
</section>
{/if}

<style>
  .settings-card { display: flex; flex-direction: column; gap: 16px; }
  .row-between { flex-wrap: wrap; overflow-wrap: anywhere; }
  .account-cta {
    background: var(--text-primary);
    border-color: var(--text-primary);
    color: var(--bg-canvas);
    font-weight: 600;
    padding: 9px 16px;
  }
  .account-cta:hover:not(:disabled) {
    opacity: 0.9;
    background: var(--text-primary);
    border-color: var(--text-primary);
  }
  .oauth-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    padding: 13px 15px;
    border-radius: var(--radius-md);
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
  }
</style>
