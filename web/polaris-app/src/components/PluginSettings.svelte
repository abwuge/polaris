<script lang="ts">
  import type { Session } from "../lib/session.svelte";
  import { checkPackage, readLocalInterface, uploadPackage } from "../lib/plugin-package";
  import type { PluginInfo } from "../lib/protocol/generated";
  import { installedTransports, installTransport, removeTransport } from "../lib/protocol/wire";

  let { session }: { session: Session } = $props();
  let configs = $state<Record<string, Record<string, string>>>({});
  let localPlugins = $state(installedTransports());
  let busy = $state(false);
  let packageFile: HTMLInputElement;
  let transfer = $state<number | null>(null);
  const localOnly = $derived(localPlugins.filter((local) =>
    !session.plugins.some((installed) => installed.manifest.id === local.packageId),
  ));

  async function apply(action: () => Promise<void>, notice: string): Promise<boolean> {
    busy = true;
    try {
      return await session.perform(action, notice);
    } finally {
      localPlugins = installedTransports();
      busy = false;
    }
  }

  async function loadInterface(id: string): Promise<void> {
    const event = await session.request({ type: "get_plugin_web", id });
    if (event.type !== "plugin_web") throw new Error("无法加载插件所需的文件");
    await installTransport(event.source, id);
  }

  function removeInterface(packageId: string): void {
    const local = localPlugins.find((plugin) => plugin.packageId === packageId);
    if (local) removeTransport(local.id);
  }

  async function install(file: File): Promise<void> {
    try {
      await apply(async () => {
        checkPackage(file);
        const client = session.client;
        if (!client) {
          const { id, source } = await readLocalInterface(file);
          await installTransport(source, id);
          return;
        }
        transfer = 0;
        const { manifest, source } = await uploadPackage(client, file, (sent) => { transfer = sent; });
        if (source !== null) {
          try {
            await installTransport(source, manifest.id);
          } catch (error) {
            await client.request({ type: "remove_plugin", id: manifest.id });
            await client.request({ type: "list_plugins" });
            throw error;
          }
        }
        await client.request({ type: "list_plugins" });
      }, "插件已安装");
    } finally {
      transfer = null;
    }
  }

  function active(plugin: PluginInfo): boolean {
    return plugin.enabled && (!plugin.manifest.browser_extension ||
      localPlugins.some((local) => local.packageId === plugin.manifest.id));
  }

  async function toggle(plugin: PluginInfo): Promise<void> {
    const { id, browser_extension } = plugin.manifest;
    const enabled = !active(plugin);
    await apply(async () => {
      await session.request({ type: "set_plugin_enabled", id, enabled });
      if (enabled && browser_extension) {
        try {
          await loadInterface(id);
        } catch (error) {
          if (!plugin.enabled) await session.request({ type: "set_plugin_enabled", id, enabled: false });
          throw error;
        }
      }
      if (!enabled) removeInterface(id);
      await session.request({ type: "list_plugins" });
    }, enabled ? "插件已启用" : "插件已停用");
  }

  async function remove(id: string): Promise<void> {
    await apply(async () => {
      await session.request({ type: "remove_plugin", id });
      removeInterface(id);
      await session.request({ type: "list_plugins" });
    }, "插件已卸载");
  }
</script>

<section class="surface-card plugin-section">
  <div class="row-between">
    <h2>已安装的插件</h2>
    <button class="primary sm" type="button" disabled={busy} onclick={() => packageFile.click()}>
      {transfer !== null && transfer < 1 ? `正在上传 ${Math.floor(transfer * 100)}%` : busy ? "处理中…" : "安装 ZIP 插件"}
    </button>
  </div>

  {#if session.plugins.length || localOnly.length}
    <div class="plugin-list">
      {#each session.plugins as plugin (plugin.manifest.id)}
        {@const { manifest, config, error } = plugin}
        {@const isActive = active(plugin)}
        <div class="plugin-row">
          <div class="row-between plugin-head">
            <div class="plugin-info">
              <div class="row-gap">
                <strong>{manifest.name}</strong>
                <span class="pill sm-pill" class:success={isActive}>
                  {isActive ? "已启用" : "未启用"}
                </span>
              </div>
              <p class="field-hint">{manifest.description}</p>
            </div>
            <div class="row-gap">
              <button class="sm" disabled={busy} onclick={() => toggle(plugin)}>{isActive ? "停用" : "启用"}</button>
              <button class="sm danger" disabled={busy} onclick={() => remove(manifest.id)}>卸载</button>
            </div>
          </div>
          {#if error}<p class="plugin-error">{error}</p>{/if}
          {#if manifest.settings.length}
            <form class="plugin-form" onsubmit={(event) => {
              event.preventDefault();
              void apply(async () => {
                await session.request({ type: "set_plugin_config", id: manifest.id, config: { ...config, ...configs[manifest.id] } });
                delete configs[manifest.id];
                await session.request({ type: "list_plugins" });
              }, "插件设置已保存");
            }}>
              {#each manifest.settings as field (field.id)}
                <div class="field">
                  <label class="field-label" for={manifest.id + "-" + field.id}>{field.label}</label>
                  <input id={manifest.id + "-" + field.id} placeholder={field.placeholder}
                    value={configs[manifest.id]?.[field.id] ?? config[field.id] ?? field.default}
                    oninput={(event) => {
                      configs[manifest.id] = { ...configs[manifest.id], [field.id]: event.currentTarget.value };
                    }} />
                </div>
              {/each}
              <div>
                <button class="sm" disabled={busy}>保存设置</button>
              </div>
            </form>
          {/if}
        </div>
      {/each}

      {#each localOnly as plugin (plugin.id)}
        <div class="plugin-row row-between">
          <strong>{plugin.label}</strong>
          <button class="sm danger" disabled={busy} onclick={() => apply(async () => {
            removeTransport(plugin.id);
          }, "插件已卸载")}>卸载</button>
        </div>
      {/each}
    </div>
  {:else}
    <div class="plugin-empty">尚未安装插件。</div>
  {/if}

  <input type="file" hidden accept=".zip,application/zip" bind:this={packageFile} onchange={(event) => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (file) void install(file);
  }} />
</section>

<style>
  .plugin-section { display: flex; flex-direction: column; gap: 14px; }
  .plugin-list {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    overflow: hidden;
  }
  .plugin-row {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px 14px;
  }
  .plugin-row + .plugin-row { border-top: 1px solid var(--border-subtle); }
  .plugin-row.row-between { flex-direction: row; align-items: center; }
  .plugin-head { align-items: flex-start; flex-wrap: wrap; }
  .plugin-info { flex: 1; min-width: 180px; display: flex; flex-direction: column; gap: 3px; }
  .plugin-error { font-size: 12px; color: var(--status-danger); }
  .plugin-form { display: flex; flex-direction: column; gap: 10px; padding-top: 4px; }
  .plugin-empty {
    padding: 24px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }
  .sm-pill { font-size: 10.5px; padding: 1px 7px; }
</style>
