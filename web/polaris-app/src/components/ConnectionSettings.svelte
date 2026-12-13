<script lang="ts">
  import {
    Laptop,
    Globe,
    Plus,
    Trash2,
    Plug,
    RotateCcw,
    ChevronDown,
  } from "@lucide/svelte";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import {
    createProfile,
    upsertProfile,
    readProfiles,
    removeProfile,
  } from "../lib/profile";

  let { session }: { session: Session } = $props();
  let label = $state("");
  let url = $state("");
  let token = $state("");
  let busy = $state(false);

  async function save(): Promise<void> {
    busy = true;
    await session.perform(async () => {
      const p = createProfile(label.trim(), url.trim(), token.trim());
      upsertProfile(p);
      session.profiles = readProfiles();
      const ok = await session.connect(p);
      if (!ok) {
        throw new Error(session.error || t("connection.error.connectFailed"));
      }
      label = "";
      url = "";
      token = "";
    }, t("connection.notice.connected"));
    busy = false;
  }
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>{t("connection.title")}</h2>
  </div>

  <div class="env-list">
    {#each session.profiles as p (p.id)}
      {@const isCurrent =
        session.connected && session.connectionProfileId === p.id}
      {@const displayName = p.id === "desktop-local" ? t("common.local") : p.label}
      {@const displaySub = p.id === "desktop-local" ? t("connection.localSub") : p.url}
      <div class="env-row" class:connected={isCurrent} class:selectable={!isCurrent}>
        {#if isCurrent}
          <div class="env-left">
            <span class="env-icon online">
              {#if p.id === "desktop-local"}
                <Laptop size={16} />
              {:else}
                <Globe size={16} />
              {/if}
            </span>
            <div class="env-info">
              <div class="row-gap">
                <strong>{displayName}</strong>
                <span class="status-dot online" title={t("connection.connected")} aria-label={t("connection.connected")}></span>
              </div>
              <span class="env-url">{displaySub}</span>
            </div>
          </div>
        {:else}
          <button
            type="button"
            class="env-main"
            disabled={busy || session.connection === "connecting"}
            title={t("connection.connectTo", { name: displayName })}
            onclick={() => session.connect(p)}
          >
            <span class="env-icon">
              {#if p.id === "desktop-local"}
                <Laptop size={16} />
              {:else}
                <Globe size={16} />
              {/if}
            </span>
            <span class="env-info">
              <strong>{displayName}</strong>
              <span class="env-url">{displaySub}</span>
            </span>
          </button>
        {/if}

        {#if isCurrent || p.id !== "desktop-local"}
          <div class="env-actions">
            {#if isCurrent}
              <button
                type="button"
                class="icon-btn"
                aria-label={t("connection.reconnect")}
                title={t("connection.reconnect")}
                disabled={busy || session.connection === "connecting"}
                onclick={() => session.connect(p)}
              >
                <RotateCcw size={14} />
              </button>
            {/if}

            {#if p.id !== "desktop-local"}
              <button
                type="button"
                class="sm danger"
                aria-label={t("settings.provider.removeLabel", { name: p.label })}
                title={t("common.remove")}
                onclick={() => {
                  removeProfile(p.id);
                  session.profiles = readProfiles();
                }}
              >
                <Trash2 size={13} />
              </button>
            {/if}
          </div>
        {/if}
      </div>
    {:else}
      <div class="env-empty">{t("connection.empty")}</div>
    {/each}
  </div>

  <details
    class="disclosure"
    open={!window.__POLARIS_BOOTSTRAP__ && !session.profiles.length}
  >
    <summary>
      <span class="row-gap">
        <Plus size={14} />
        <span>{t("connection.add")}</span>
      </span>
      <ChevronDown size={14} />
    </summary>
    <form
      class="disclosure-body"
      onsubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <div class="field-grid">
        <div class="field">
          <label class="field-label" for="conn-label">{t("connection.name")}</label>
          <input id="conn-label" bind:value={label} placeholder={t("connection.namePlaceholder")} />
        </div>
        <div class="field">
          <label class="field-label" for="conn-token">{t("connection.token")}</label>
          <input
            id="conn-token"
            required
            type="password"
            autocomplete="off"
            bind:value={token}
            placeholder={t("connection.tokenPlaceholder")}
          />
        </div>
      </div>

      <div class="field">
        <label class="field-label" for="conn-url">{t("connection.url")}</label>
        <input
          id="conn-url"
          required
          class="mono-input"
          bind:value={url}
          placeholder="127.0.0.1:8787"
        />
      </div>

      <div class="form-actions">
        <button class="primary" type="submit" disabled={busy || !token.trim() || !url.trim()}>
          <Plug size={14} />
          <span>{busy ? t("connection.connecting") : t("connection.saveAndConnect")}</span>
        </button>
      </div>
    </form>
  </details>
</section>

<style>
  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .env-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .env-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    transition: border-color 0.15s ease, background 0.15s ease;
  }

  .env-row.connected {
    border-color: color-mix(in srgb, var(--status-success) 48%, transparent);
    background: color-mix(in srgb, var(--status-success-soft) 72%, var(--bg-surface-2));
  }

  .env-row.selectable:hover {
    border-color: var(--border-strong);
    background: var(--bg-elevated);
  }

  .env-left {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 11px;
    min-width: 0;
    padding: 12px 14px;
  }

  .env-main {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    justify-content: flex-start;
    gap: 11px;
    padding: 12px 14px;
    border: 0;
    border-radius: var(--radius-md);
    background: transparent;
    text-align: left;
    white-space: normal;
  }

  .env-main:hover:not(:disabled) {
    background: transparent;
    border-color: transparent;
  }

  .env-main:active:not(:disabled) {
    transform: none;
  }

  .env-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding-right: 12px;
    flex-shrink: 0;
  }

  .env-icon {
    width: 34px;
    height: 34px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .env-icon.online {
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 38%, transparent);
    color: var(--status-success);
  }

  .env-info {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .env-url {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  .env-empty {
    padding: 20px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  .form-actions {
    display: flex;
    justify-content: flex-end;
  }
</style>
