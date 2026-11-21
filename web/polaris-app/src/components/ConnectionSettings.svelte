<script lang="ts">
  import {
    Laptop,
    Globe,
    Plus,
    Trash2,
    Plug,
    Check,
    ChevronDown,
  } from "@lucide/svelte";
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
        throw new Error(session.error || "连接工作环境失败");
      }
      label = "";
      url = "";
      token = "";
    }, "已连接到工作环境");
    busy = false;
  }
</script>

<section class="surface-card settings-card">
  <div class="card-head">
    <h2>已保存的工作环境</h2>
    <p class="field-hint">
      桌面端自动发现并连接本机服务；网页端可通过 WebSocket 或 P2P 信令连接远程主机。
    </p>
  </div>

  <div class="env-list">
    {#each session.profiles as p (p.id)}
      {@const isCurrent =
        session.connected && session.connectionProfileId === p.id}
      <div class="env-row" class:connected={isCurrent}>
        <div class="env-left">
          <span class="env-icon" class:online={isCurrent}>
            {#if p.id === "desktop-local"}
              <Laptop size={16} />
            {:else}
              <Globe size={16} />
            {/if}
          </span>
          <div class="env-info">
            <div class="row-gap">
              <strong>{p.id === "desktop-local" ? "本机" : p.label}</strong>
              {#if isCurrent}
                <span class="pill running">
                  <span class="status-dot running"></span>
                  已连接
                </span>
              {/if}
            </div>
            <span class="env-url">
              {p.id === "desktop-local" ? "内置桌面服务" : p.url}
            </span>
          </div>
        </div>

        <div class="row-gap">
          <button
            type="button"
            class="sm"
            class:primary={!isCurrent}
            disabled={busy || session.connection === "connecting"}
            onclick={() => session.connect(p)}
          >
            {#if isCurrent}
              <Check size={13} />
              <span>重新连接</span>
            {:else}
              <Plug size={13} />
              <span>连接</span>
            {/if}
          </button>

          {#if p.id !== "desktop-local"}
            <button
              type="button"
              class="sm danger"
              aria-label={`移除 ${p.label}`}
              onclick={() => {
                removeProfile(p.id);
                session.profiles = readProfiles();
              }}
            >
              <Trash2 size={13} />
            </button>
          {/if}
        </div>
      </div>
    {:else}
      <div class="env-empty">暂无已保存的工作环境，请在下方添加。</div>
    {/each}
  </div>

  <details
    class="disclosure"
    open={!window.__POLARIS_BOOTSTRAP__ && !session.profiles.length}
  >
    <summary>
      <span class="row-gap">
        <Plus size={14} />
        <span>添加工作环境</span>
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
          <label class="field-label" for="conn-label">名称</label>
          <input id="conn-label" bind:value={label} placeholder="我的电脑 / 工作室服务器" />
        </div>
        <div class="field">
          <label class="field-label" for="conn-token">访问令牌</label>
          <input
            id="conn-token"
            required
            type="password"
            autocomplete="off"
            bind:value={token}
            placeholder="polaris-server 启动令牌"
          />
        </div>
      </div>

      <div class="field">
        <label class="field-label" for="conn-url">连接地址</label>
        <input
          id="conn-url"
          required
          class="mono-input"
          bind:value={url}
          placeholder="127.0.0.1:8787 或 wss://example.com/p2p"
        />
      </div>

      <div class="form-actions">
        <button class="primary" type="submit" disabled={busy || !token.trim() || !url.trim()}>
          <Plug size={14} />
          <span>{busy ? "正在连接…" : "保存并连接"}</span>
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
    gap: 12px;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    flex-wrap: wrap;
  }

  .env-row.connected {
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 6%, var(--bg-surface-2));
  }

  .env-left {
    display: flex;
    align-items: center;
    gap: 11px;
    min-width: 0;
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
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--accent);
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
