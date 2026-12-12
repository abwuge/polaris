<script lang="ts">
  import { ExternalLink, LogOut, Sparkles } from "@lucide/svelte";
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
        notice = agent ? "Polaris 已断开连接，本机账号仍保持登录。" :
          result.revocation_confirmed ? "已退出账号" :
          "已在本机退出。远程撤销未确认，请在账号服务的设置中断开 Polaris。";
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
  <span>{ui.login}</span>
</button>
{:else if ui && mode === "pending"}
{#if session.pendingLogin}
  <div class="oauth-banner">
    <div>
      <strong>{ui.pending}</strong>
      {#if session.pendingLogin.url && !window.__POLARIS_BOOTSTRAP__}
        <p class="field-hint">
          请在运行 Polaris 服务的电脑上打开登录页完成回调。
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
          打开登录页
          <ExternalLink size={13} />
        </button>
      {/if}
      <button
        type="button"
        class="sm"
        onclick={() => session.cancelLogin()}
      >
        取消登录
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
        {item.account?.email || ui.name}
      </p>
    </div>
    <div class="row-gap">
      <button
        type="button"
        class="sm"
        disabled={session.pendingLogin !== null}
        onclick={() => session.login(item!.profile.protocol, item!.profile.id)}
      >
        {agent ? (item.ready ? "重新连接" : "连接账号") :
          (item.account?.authorized ? "重新授权" : "登录并授权")}
      </button>
      {#if item.account?.signed_in}
        <button
          type="button"
          class="sm"
          disabled={session.pendingLogin !== null}
          onclick={() => signOut(item!.profile.id)}
        >
          <LogOut size={13} />
          {agent ? "断开连接" : "退出账号"}
        </button>
      {/if}
      {#if ui.usage_url}
      <button
        type="button"
        class="sm ghost"
        onclick={() =>
          openExternal(ui!.usage_url!)}
      >
        用量与额度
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
