<script lang="ts">
  import type { Session } from "../lib/session.svelte";
  import type { Command } from "../lib/protocol/generated";
  import { installedTransports, installTransport, removeTransport } from "../lib/protocol/wire";

  let { session }: { session: Session } = $props();
  let packagePath = $state("");
  let endpoints = $state<Record<string, string>>({});
  let browserPlugins = $state(installedTransports());
  let busy = $state(false);
  const nativePicker = $derived(session.connectionProfileId === "desktop-local" && window.__POLARIS_PICK_PLUGIN__);

  async function apply(command: Command, notice: string): Promise<boolean> {
    busy = true;
    try {
      return await session.perform(async () => {
        await session.request(command);
        await session.request({ type: "list_plugins" });
      }, notice);
    } finally {
      busy = false;
    }
  }

  async function install(): Promise<void> {
    if (await apply({ type: "install_plugin", path: packagePath.trim() }, "插件已安装")) packagePath = "";
  }

  async function pick(): Promise<void> {
    if (!nativePicker) return;
    const path = await nativePicker(packagePath);
    if (!path) return;
    if (!path.endsWith("/plugin.json")) {
      session.fail("请选择插件包里的 plugin.json 文件");
      return;
    }
    packagePath = path;
    await install();
  }

  async function installBrowser(source: () => Promise<string>): Promise<void> {
    await session.perform(async () => {
      await installTransport(await source());
      browserPlugins = installedTransports();
    }, "浏览器组件已安装");
  }

  async function fromServer(id: string): Promise<void> {
    await installBrowser(async () => {
      const event = await session.request({ type: "get_plugin_web", id });
      if (event.type !== "plugin_web") throw new Error("服务未返回浏览器组件");
      return event.source;
    });
  }
</script>

<section class="surface-card plugin-section">
  <h2>服务端插件</h2>
  {#if session.connected}
    {#each session.plugins as { manifest, enabled, endpoint, error } (manifest.id)}
      <div class="plugin-row">
        <div class="row-between">
          <div>
            <strong>{manifest.name}</strong>
            <p class="field-hint">{manifest.description}</p>
          </div>
          <div class="row-gap">
            <button class="sm" disabled={busy} onclick={() => apply(
              { type: "set_plugin_enabled", id: manifest.id, enabled: !enabled },
              enabled ? "插件已停用" : "插件已启用",
            )}>{enabled ? "停用" : "启用"}</button>
            <button class="sm danger" disabled={busy} onclick={() => apply(
              { type: "remove_plugin", id: manifest.id }, "插件已卸载",
            )}>卸载</button>
          </div>
        </div>
        {#if error}<p class="field-hint">{error}</p>{/if}
        {#if manifest.kind === "transport"}
          <form class="row-gap" onsubmit={(event) => {
            event.preventDefault();
            void apply({ type: "set_plugin_endpoint", id: manifest.id, endpoint: endpoints[manifest.id] ?? endpoint }, "远程连接已更新");
          }}>
            <input aria-label="信令地址" placeholder="wss://example.com/p2p" value={endpoints[manifest.id] ?? endpoint}
              oninput={(event) => { endpoints[manifest.id] = event.currentTarget.value; }} />
            <button class="sm" disabled={busy}>保存信令地址</button>
            <button class="sm" type="button" onclick={() => fromServer(manifest.id)}>安装浏览器组件</button>
          </form>
        {/if}
      </div>
    {:else}
      <p class="field-hint">尚未安装服务端插件。</p>
    {/each}
    <form class="row-gap" onsubmit={(event) => {
      event.preventDefault();
      void install();
    }}>
      {#if nativePicker}
        <button class="primary" type="button" disabled={busy} onclick={pick}>选择插件包并安装</button>
        <span class="field-hint">选择插件包里的 plugin.json</span>
      {:else}
        <input aria-label="插件包路径" placeholder="服务所在电脑上的 plugin.json 路径" bind:value={packagePath} />
        <button class="primary" disabled={busy || !packagePath.trim()}>安装插件</button>
      {/if}
    </form>
  {:else}
    <p class="field-hint">连接工作环境后可管理它的服务端插件。</p>
  {/if}
</section>

<section class="surface-card plugin-section">
  <h2>浏览器插件</h2>
  {#each browserPlugins as plugin (plugin.id)}
    <div class="row-between">
      <strong>{plugin.label}</strong>
      <button class="sm danger" onclick={() => session.perform(async () => {
        removeTransport(plugin.id);
        browserPlugins = installedTransports();
      }, "浏览器组件已卸载")}>卸载</button>
    </div>
  {/each}
  <details class="disclosure">
    <summary>手动安装浏览器组件</summary>
    <label class="field">
      <span>选择 WebRTC 插件包里的 transport.js</span>
      <input type="file" accept=".js" onchange={(event) => {
        const input = event.currentTarget;
        const file = input.files?.[0];
        if (file?.name === "transport.js") {
          void installBrowser(() => file.text());
        } else if (file) {
          session.fail("请选择 WebRTC 插件包里的 transport.js。安装服务端插件请用上方入口。");
        }
        input.value = "";
      }} />
    </label>
  </details>
</section>

<style>
  .plugin-section { display: grid; gap: 14px; }
  .plugin-row { display: grid; gap: 8px; padding-block: 10px; border-bottom: 1px solid var(--border-subtle); }
  form { flex-wrap: wrap; }
  form input { flex: 1; min-width: 180px; }
</style>
