<script lang="ts">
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
      await session.connect(p);
      token = "";
    });
    busy = false;
  }
</script>

<section class="settings-section">
  <h2>工作环境</h2>
  <div class="connection-list">
    {#each session.profiles as p}<div class="row-between">
        <div>
          <strong>{p.id === "desktop-local" ? "本机" : p.label}</strong><small
            >{p.id === "desktop-local" ? "桌面服务" : p.url}</small
          >
        </div>
        <div class="button-row">
          <button
            disabled={busy || session.connection === "connecting"}
            onclick={() => session.connect(p)}
            >{session.connected && session.connectionName === p.label
              ? "已连接"
              : "连接"}</button
          >{#if p.id !== "desktop-local"}<button
              onclick={() => {
                removeProfile(p.id);
                session.profiles = readProfiles();
              }}>移除</button
            >{/if}
        </div>
      </div>{:else}<p class="empty">暂无工作环境</p>{/each}
  </div>
  <details open={!window.__POLARIS_BOOTSTRAP__ && !session.profiles.length}>
    <summary>添加工作环境</summary>
    <form
      onsubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      <label>名称<input bind:value={label} placeholder="我的电脑" /></label
      ><label
        >连接地址<input
          bind:value={url}
          placeholder="服务器地址；留空使用 Polaris 根节点"
        /></label
      ><label
        >访问令牌<input
          required
          type="password"
          autocomplete="off"
          bind:value={token}
        /></label
      ><button class="primary" disabled={busy}
        >{busy ? "正在连接" : "保存并连接"}</button
      >
    </form>
  </details>
</section>
