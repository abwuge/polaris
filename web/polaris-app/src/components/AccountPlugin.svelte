<script lang="ts">
  import {
    Check,
    Copy,
    ExternalLink,
    LogOut,
    RefreshCw,
    Sparkles,
  } from "@lucide/svelte";
  import { t, tDynamic } from "../lib/i18n";
  import { openExternal, type Session } from "../lib/session.svelte";
  import type {
    AccountLoginMode,
    AccountPluginUi,
    ProviderListItem,
  } from "../lib/protocol/generated";
  import AgentUsage from "./AgentUsage.svelte";
  import InfoHint from "./InfoHint.svelte";

  let {
    session,
    ui,
    item = null,
    mode,
  }: {
    session: Session;
    ui?: AccountPluginUi;
    item?: ProviderListItem | null;
    mode: "connect" | "pending" | "edit";
  } = $props();

  const agent = $derived(Boolean(ui && session.isAgent(ui.protocol)));

  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let authCode = $state("");
  let codeError = $state("");
  let submitting = $state(false);

  $effect(() => {
    if (!session.pendingLogin?.needs_code) {
      authCode = "";
      codeError = "";
      submitting = false;
    }
  });

  $effect(() => () => clearTimeout(copyTimer));

  async function copyUrl(url: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(url);
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => {
        copied = false;
      }, 1800);
    } catch {
      // Clipboard access may be unavailable in restricted contexts.
    }
  }

  async function switchLoginMode(nextMode: AccountLoginMode): Promise<void> {
    if (!ui) return;
    const isCode = Boolean(session.pendingLogin?.needs_code);
    if ((nextMode === "code") === isCode) return;
    authCode = "";
    codeError = "";
    await session.login(ui.protocol, null, nextMode);
  }

  async function submitCode(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (submitting) return;
    const trimmed = authCode.trim();
    if (!trimmed) {
      codeError = t("account.codeRequired");
      return;
    }
    codeError = "";
    submitting = true;
    try {
      const ok = await session.submitLoginCode(trimmed);
      if (ok) authCode = "";
    } finally {
      submitting = false;
    }
  }

  async function signOut(id: string): Promise<void> {
    let notice = "";
    const ok = await session.perform(async () => {
      const result = await session.request({
        type: "sign_out_account",
        provider_id: id,
      });
      if (result.type === "account_signed_out") {
        notice = agent
          ? t("account.notice.agentDisconnected")
          : result.revocation_confirmed
            ? t("account.notice.signedOut")
            : t("account.notice.signedOutUnconfirmed");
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
    {@const pending = session.pendingLogin}
    {@const isCodeMode = Boolean(pending.needs_code)}
    <div class="login-card">
      <div class="login-head">
        <div class="login-title-row">
          <span class="status-dot running" aria-hidden="true"></span>
          <strong>
            {pending.detected_email
              ? t("account.connectingEmail", { email: pending.detected_email })
              : tDynamic(ui.pending)}
          </strong>
          {#if agent}
            <InfoHint
              text={t("account.loginModeHint")}
              label={t("common.helpFor", { label: tDynamic(ui.name) })}
            />
          {:else if pending.url && !window.__POLARIS_BOOTSTRAP__}
            <InfoHint
              text={t("account.loginCallbackHint")}
              label={t("common.helpFor", { label: tDynamic(ui.name) })}
            />
          {/if}
        </div>

        <div class="login-head-right">
          {#if agent}
            <div class="segmented login-mode-switch" role="group" aria-label={tDynamic(ui.name)}>
              <button
                type="button"
                class:active={!isCodeMode}
                aria-pressed={!isCodeMode}
                onclick={() => void switchLoginMode("browser")}
              >
                {t("account.mode.browser")}
              </button>
              <button
                type="button"
                class:active={isCodeMode}
                aria-pressed={isCodeMode}
                onclick={() => void switchLoginMode("code")}
              >
                {t("account.mode.code")}
              </button>
            </div>
          {/if}
          {#if !pending.url && !isCodeMode}
            <button
              type="button"
              class="sm"
              onclick={() => session.cancelLogin()}
            >
              {t("account.cancelLogin")}
            </button>
          {/if}
        </div>
      </div>

      {#if pending.url}
        <div class="login-url-row">
          <code class="login-url" title={pending.url}>{pending.url}</code>
          <button
            type="button"
            class="icon-btn copy-url-btn"
            aria-label={t("account.copyLoginUrl")}
            title={copied ? t("common.copied") : t("account.copyLoginUrl")}
            onclick={() => pending.url && void copyUrl(pending.url)}
          >
            {#if copied}
              <Check size={13} />
            {:else}
              <Copy size={13} />
            {/if}
          </button>
          <button
            type="button"
            class="sm primary"
            onclick={() => pending.url && openExternal(pending.url)}
          >
            {t("account.openLogin")}
            <ExternalLink size={13} />
          </button>
        </div>
      {/if}

      {#if isCodeMode}
        <form class="login-code-form" onsubmit={submitCode}>
          <div class="login-code-row">
            <input
              type="text"
              class="mono-input"
              aria-label={t("account.codeLabel")}
              placeholder={t("account.codePlaceholder")}
              aria-invalid={Boolean(codeError)}
              disabled={submitting}
              bind:value={authCode}
              oninput={() => {
                if (codeError) codeError = "";
              }}
            />
            <button type="submit" class="sm primary" disabled={submitting}>
              {submitting ? t("common.processing") : t("account.verifyCode")}
            </button>
          </div>
          {#if codeError}
            <p class="code-error" role="alert">{codeError}</p>
          {/if}
        </form>
      {/if}

      {#if pending.url || isCodeMode}
        <div class="login-foot">
          <button
            type="button"
            class="sm ghost"
            onclick={() => session.cancelLogin()}
          >
            {t("account.cancelLogin")}
          </button>
        </div>
      {/if}
    </div>
  {/if}
{:else if ui && item}
  <section class="surface-card settings-card">
    <div class="row-between">
      <div class="account-meta">
        <div class="account-heading">
          <h2>{item.profile.name}</h2>
          {#if agent}
            <InfoHint
              text={t("account.agentDisconnectHint")}
              label={t("common.helpFor", { label: item.profile.name })}
            />
          {/if}
        </div>
        <p class="field-hint">
          {item.account?.email || tDynamic(ui.name)}
        </p>
      </div>
      <div class="row-gap">
        {#if agent}
          {#if item.ready}
            <button
              type="button"
              class="sm"
              disabled={session.pendingLogin !== null}
              onclick={() =>
                session.login(item!.profile.protocol, null, "browser")}
            >
              <RefreshCw size={13} />
              {t("account.switchAccount")}
            </button>
            <button
              type="button"
              class="sm"
              disabled={session.pendingLogin !== null}
              onclick={() => signOut(item!.profile.id)}
            >
              <LogOut size={13} />
              {t("account.disconnect")}
            </button>
          {:else}
            <button
              type="button"
              class="sm primary"
              disabled={session.pendingLogin !== null}
              onclick={() =>
                session.login(item!.profile.protocol, item!.profile.id)}
            >
              {t("account.connect")}
            </button>
            {#if item.account?.signed_in}
              <button
                type="button"
                class="sm"
                disabled={session.pendingLogin !== null}
                onclick={() => signOut(item!.profile.id)}
              >
                <LogOut size={13} />
                {t("account.disconnect")}
              </button>
            {/if}
          {/if}
        {:else}
          <button
            type="button"
            class="sm"
            disabled={session.pendingLogin !== null}
            onclick={() => session.login(item!.profile.protocol, item!.profile.id)}
          >
            {item.account?.authorized
              ? t("account.reauthorize")
              : t("account.signIn")}
          </button>
          {#if item.account?.signed_in}
            <button
              type="button"
              class="sm"
              disabled={session.pendingLogin !== null}
              onclick={() => signOut(item!.profile.id)}
            >
              <LogOut size={13} />
              {t("account.signOut")}
            </button>
          {/if}
          {#if ui.usage_url}
            <button
              type="button"
              class="sm ghost"
              onclick={() => openExternal(ui!.usage_url!)}
            >
              {t("account.usageAndQuota")}
              <ExternalLink size={13} />
            </button>
          {/if}
        {/if}
      </div>
    </div>
    {#if agent && item.ready && session.pendingLogin?.protocol !== ui.protocol}
      {#key item.account?.email}
        <AgentUsage
          {session}
          providerId={item.profile.id}
          onReauth={() => session.login(item!.profile.protocol, null, "browser")}
        />
      {/key}
    {/if}
  </section>
{/if}

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .row-between {
    flex-wrap: wrap;
    overflow-wrap: anywhere;
  }

  .account-meta {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .account-heading {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }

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

  .login-card {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 13px 14px;
    border-radius: var(--radius-md);
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
    min-width: 0;
  }

  .login-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }

  .login-title-row {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .login-head-right {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .login-mode-switch button {
    padding: 4px 9px;
    font-size: 12px;
  }

  .login-url-row {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex-wrap: wrap;
  }

  .login-url {
    flex: 1 1 180px;
    min-width: 0;
    padding: 6px 9px;
    border-radius: var(--radius-xs);
    background: var(--bg-input);
    border: 1px solid var(--border);
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .copy-url-btn {
    flex-shrink: 0;
    border: 1px solid var(--border);
    background: var(--bg-surface);
  }

  .login-code-form {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }

  .login-code-row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    flex-wrap: wrap;
  }

  .login-code-row input {
    flex: 1 1 200px;
    min-width: 0;
    padding: 6px 10px;
    font-size: 12.5px;
    font-family: var(--font-mono);
  }

  .code-error {
    font-size: 12px;
    color: var(--status-danger);
  }

  .login-foot {
    display: flex;
    justify-content: flex-end;
  }
</style>
