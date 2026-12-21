<script lang="ts">
  import { ChevronDown, RotateCcw, Trash2 } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import {
    i18n,
    installLocalePlugin,
    removeLocalePlugin,
    t,
    tDynamic,
  } from "../lib/i18n";
  import { checkPackage, readLocalInterface, uploadPackage } from "../lib/plugin-package";
  import { registerPreviewSource, unloadPreviewPlugin } from "../lib/preview-plugins.svelte";
  import type { PluginInfo, PluginSetting } from "../lib/protocol/generated";
  import { inRange } from "../lib/runtime-settings";
  import { installedTransports, installTransport, removeTransport } from "../lib/protocol/wire";
  import InfoHint from "./InfoHint.svelte";

  let { session }: { session: Session } = $props();
  let configs = $state<Record<string, Record<string, string>>>({});
  let expanded = $state<Record<string, boolean>>({});

  function invalidValue({ range }: PluginSetting, value: string): boolean {
    if (!range) return false;
    const [min, max] = range;
    return !/^\d+$/.test(value) || !inRange(Number(value), { min, max });
  }

  function edit(id: string, field: string, value: string): void {
    configs[id] = { ...configs[id], [field]: value };
  }

  let localPlugins = $state(installedTransports());
  let busy = $state(false);
  let packageFile: HTMLInputElement;
  let replaceTarget = $state<string | null>(null);
  let transfer = $state<number | null>(null);
  const localOnlyTransports = $derived(localPlugins.filter((local) =>
    !session.plugins.some((installed) => installed.manifest.id === local.packageId),
  ));
  const localOnlyLocales = $derived(i18n.localOnlyPackages().filter((local) =>
    !session.plugins.some((installed) => installed.manifest.id === local.id),
  ));

  function openPackagePicker(targetId: string | null = null): void {
    replaceTarget = targetId;
    packageFile.click();
  }

  async function apply(action: () => Promise<void>, notice: string | (() => string)): Promise<boolean> {
    busy = true;
    try {
      return await session.perform(action, notice);
    } finally {
      localPlugins = installedTransports();
      busy = false;
    }
  }

  async function loadWebSource(id: string): Promise<string> {
    const event = await session.request({ type: "get_plugin_web", id });
    if (event.type !== "plugin_web") throw new Error(t("plugins.error.loadWeb"));
    return event.source;
  }

  async function loadInterface(id: string): Promise<void> {
    await installTransport(await loadWebSource(id), id);
  }

  function removeInterface(packageId: string): void {
    const local = localPlugins.find((plugin) => plugin.packageId === packageId);
    if (local) removeTransport(local.id);
  }

  async function install(file: File): Promise<void> {
    const replacingId = replaceTarget;
    replaceTarget = null;
    let installedId: string | null = null;
    try {
      await apply(async () => {
        checkPackage(file);
        const client = session.client;
        if (!client) {
          const { id, kind, source } = await readLocalInterface(file);
          installedId = id;
          if (kind === "locale") {
            await installLocalePlugin(source, id, { serverManaged: false, activate: true });
          } else {
            await installTransport(source, id);
          }
          return;
        }
        transfer = 0;
        const existingIds = new Set(session.plugins.map((plugin) => plugin.manifest.id));
        const { manifest, source } = await uploadPackage(client, file, (sent) => { transfer = sent; });
        installedId = manifest.id;
        const wasExisting = replacingId === manifest.id || existingIds.has(manifest.id);
        if (source !== null) {
          try {
            if (manifest.kind === "transport") {
              await installTransport(source, manifest.id);
            } else if (manifest.kind === "preview") {
              await registerPreviewSource(manifest.id, source);
            } else if (manifest.kind === "locale") {
              await installLocalePlugin(source, manifest.id, { serverManaged: true, activate: true });
            }
          } catch (error) {
            if (!wasExisting) {
              await client.request({ type: "remove_plugin", id: manifest.id });
            }
            await client.request({ type: "list_plugins" });
            throw error;
          }
        }
        await client.request({ type: "list_plugins" });
      }, () => (replacingId && installedId === replacingId
        ? t("plugins.notice.replaced")
        : t("plugins.notice.installed")));
    } finally {
      transfer = null;
    }
  }

  function active(plugin: PluginInfo): boolean {
    if (plugin.incompatible) return false;
    if (plugin.manifest.kind === "transport") {
      return plugin.enabled && localPlugins.some((local) => local.packageId === plugin.manifest.id);
    }
    if (plugin.manifest.kind === "locale") {
      return plugin.enabled && i18n.hasPackage(plugin.manifest.id);
    }
    return plugin.enabled;
  }

  async function toggle(plugin: PluginInfo): Promise<void> {
    if (plugin.incompatible) return;
    const { id, kind, browser_extension } = plugin.manifest;
    const enabled = !active(plugin);
    await apply(async () => {
      await session.request({ type: "set_plugin_enabled", id, enabled });
      if (enabled && browser_extension) {
        if (kind === "transport") {
          try {
            await loadInterface(id);
          } catch (error) {
            if (!plugin.enabled) await session.request({ type: "set_plugin_enabled", id, enabled: false });
            throw error;
          }
        } else if (kind === "locale") {
          try {
            await installLocalePlugin(await loadWebSource(id), id, {
              serverManaged: true,
              activate: true,
            });
          } catch (error) {
            if (!plugin.enabled) await session.request({ type: "set_plugin_enabled", id, enabled: false });
            throw error;
          }
        }
      }
      if (!enabled) {
        if (kind === "transport") removeInterface(id);
        if (kind === "preview") unloadPreviewPlugin(id);
        if (kind === "locale") removeLocalePlugin(id);
      }
      await session.request({ type: "list_plugins" });
    }, () => (enabled ? t("plugins.notice.enabled") : t("plugins.notice.disabled")));
  }

  async function remove(plugin: PluginInfo): Promise<void> {
    const { id, kind } = plugin.manifest;
    await apply(async () => {
      await session.request({ type: "remove_plugin", id });
      if (kind === "transport") removeInterface(id);
      if (kind === "preview") unloadPreviewPlugin(id);
      if (kind === "locale") removeLocalePlugin(id);
      await session.request({ type: "list_plugins" });
    }, () => t("plugins.notice.uninstalled"));
  }
</script>

<section class="surface-card plugin-section">
  <div class="row-between">
    <h2>{t("plugins.title")}</h2>
    <button class="primary sm" type="button" disabled={busy} onclick={() => openPackagePicker(null)}>
      {transfer !== null && transfer < 1
        ? t("plugins.uploading", { pct: Math.floor(transfer * 100) })
        : busy
          ? t("common.processing")
          : t("plugins.installZip")}
    </button>
  </div>

  {#if session.plugins.length || localOnlyTransports.length || localOnlyLocales.length}
    <div class="plugin-list">
      {#each session.plugins as plugin (plugin.manifest.id)}
        {@const { manifest, config, error, incompatible } = plugin}
        {@const isActive = active(plugin)}
        {@const pluginName = tDynamic(manifest.name)}
        {@const pluginDesc = manifest.description ? tDynamic(manifest.description) : ""}
        <div class="plugin-row" class:incompatible>
          <div class="row-between plugin-head">
            <div class="plugin-info">
              <div class="plugin-title">
                <strong>{pluginName}</strong>
                {#if incompatible}
                  <span class="plugin-badge incompatible">{t("plugins.incompatibleBadge")}</span>
                {/if}
                {#if pluginDesc && pluginDesc.length > 28}
                  <InfoHint text={pluginDesc} label={t("common.helpFor", { label: pluginName })} />
                {/if}
              </div>
              {#if pluginDesc && pluginDesc.length <= 28}
                <p class="field-hint plugin-desc">{pluginDesc}</p>
              {/if}
            </div>
            <div class="plugin-actions">
              {#if incompatible}
                <button
                  type="button"
                  class="sm plugin-replace-btn"
                  disabled={busy}
                  title={t("plugins.replaceHint")}
                  aria-label={t("plugins.replaceLabel", { name: pluginName })}
                  onclick={() => openPackagePicker(manifest.id)}
                >
                  {t("plugins.replaceZip")}
                </button>
              {/if}
              <label
                class="switch-row"
                title={incompatible
                  ? t("plugins.incompatibleToggleHint")
                  : isActive
                    ? t("common.disable")
                    : t("common.enable")}
              >
                <input
                  type="checkbox"
                  role="switch"
                  checked={isActive}
                  disabled={busy || incompatible}
                  aria-label={t("plugins.toggleLabel", {
                    action: isActive ? t("common.disable") : t("common.enable"),
                    name: pluginName,
                  })}
                  onchange={(event) => {
                    event.currentTarget.checked = isActive;
                    void toggle(plugin);
                  }}
                />
              </label>
              <button
                type="button"
                class="icon-btn danger"
                aria-label={t("plugins.uninstallLabel", { name: pluginName })}
                title={t("plugins.uninstall")}
                disabled={busy}
                onclick={() => remove(plugin)}
              >
                <Trash2 size={14} />
              </button>
            </div>
          </div>
          {#if error || incompatible}
            <p class="plugin-error">{error ? tDynamic(error) : t("plugins.incompatibleFallback")}</p>
          {/if}
          {#if !incompatible && manifest.settings.length}
            {@const fields = manifest.settings}
            {@const open = expanded[manifest.id] ?? fields.length === 1}
            {@const values = Object.fromEntries(fields.map((field) =>
              [field.id, configs[manifest.id]?.[field.id] ?? config[field.id] ?? field.default],
            ))}
            {@const invalid = fields.some((field) => invalidValue(field, values[field.id]))}
            <details class="disclosure plugin-fields" {open}
              ontoggle={(event) => { expanded[manifest.id] = event.currentTarget.open; }}>
              <summary>
                <span class="row-gap">
                  {t("plugins.fields")}
                  {#if manifest.kind === "agent" || manifest.kind === "account"}
                    <InfoHint text={t("plugins.hostTimeouts")} />
                  {/if}
                </span>
                <ChevronDown size={14} />
              </summary>
              {#if open}
                <form class="disclosure-body" onsubmit={(event) => {
                  event.preventDefault();
                  if (invalid) return;
                  void apply(async () => {
                    await session.request({ type: "set_plugin_config", id: manifest.id, config: values });
                    delete configs[manifest.id];
                    await session.request({ type: "list_plugins" });
                  }, () => t("plugins.notice.settingsSaved"));
                }}>
                  <div class="field-grid">
                    {#each fields as field (field.id)}
                      {@const id = manifest.id + "-" + field.id}
                      {@const label = tDynamic(field.label)}
                      {@const value = values[field.id]}
                      {@const fallback = field.default || t("settings.emptyValue")}
                      {@const range = field.range ? { min: field.range[0], max: field.range[1] } : undefined}
                      {@const limits = range ? t("tuning.limits", { value: fallback, ...range }) : t("settings.defaultValue", { value: fallback })}
                      {@const hint = [tDynamic(field.placeholder), limits].filter(Boolean).join(" · ")}
                      {@const badInput = invalidValue(field, value)}
                      <div class="field" class:wide={fields.length === 1}>
                        <div class="field-label">
                          <label for={id}>{label}</label>
                          {#if value !== field.default}
                            <button type="button" class="icon-btn reset-field" disabled={busy}
                              aria-label={t("settings.restoreField", { label, value: fallback })}
                              title={t("settings.restoreField", { label, value: fallback })}
                              onclick={() => edit(manifest.id, field.id, field.default)}>
                              <RotateCcw size={13} />
                            </button>
                          {/if}
                          <InfoHint text={hint} label={t("common.helpFor", { label })} align="end" />
                        </div>
                        <input {id} {value} disabled={busy} placeholder={tDynamic(field.placeholder)}
                          type={range ? "number" : "text"} inputmode={range ? "numeric" : "text"}
                          min={range?.min} max={range?.max} step={range ? 1 : undefined}
                          required={!!range} aria-invalid={badInput}
                          oninput={(event) => edit(manifest.id, field.id, event.currentTarget.value)} />
                        {#if badInput && range}
                          <span class="field-hint plugin-error">{t("tuning.integer", range)}</span>
                        {/if}
                      </div>
                    {/each}
                  </div>
                  <div>
                    <button class="sm" disabled={busy || invalid || fields.every((field) => values[field.id] === (config[field.id] ?? field.default))}>
                      {t("plugins.saveSettings")}
                    </button>
                  </div>
                </form>
              {/if}
            </details>
          {/if}
        </div>
      {/each}

      {#each localOnlyTransports as plugin (plugin.id)}
        {@const localLabel = tDynamic(plugin.label)}
        <div class="plugin-row row-between">
          <strong>{localLabel}</strong>
          <button
            type="button"
            class="icon-btn danger"
            aria-label={t("plugins.uninstallLabel", { name: localLabel })}
            title={t("plugins.uninstall")}
            disabled={busy}
            onclick={() => apply(async () => {
              removeTransport(plugin.id);
            }, () => t("plugins.notice.uninstalled"))}
          >
            <Trash2 size={14} />
          </button>
        </div>
      {/each}

      {#each localOnlyLocales as localePkg (localePkg.id)}
        <div class="plugin-row row-between">
          <strong>{localePkg.nativeName} ({localePkg.locale})</strong>
          <button
            type="button"
            class="icon-btn danger"
            aria-label={t("plugins.uninstallLabel", { name: localePkg.nativeName })}
            title={t("plugins.uninstall")}
            disabled={busy}
            onclick={() => apply(async () => {
              removeLocalePlugin(localePkg.id);
            }, () => t("plugins.notice.uninstalled"))}
          >
            <Trash2 size={14} />
          </button>
        </div>
      {/each}
    </div>
  {:else}
    <div class="plugin-empty">{t("plugins.empty")}</div>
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
  }
  .plugin-row {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px 14px;
  }
  .plugin-row + .plugin-row { border-top: 1px solid var(--border-subtle); }
  .plugin-row.row-between { flex-direction: row; align-items: center; }
  .plugin-head { align-items: center; gap: 12px; }
  .plugin-info { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .plugin-row.incompatible {
    background: color-mix(in srgb, var(--status-danger-soft) 35%, transparent);
  }
  .plugin-title { display: inline-flex; align-items: center; gap: 6px; min-width: 0; flex-wrap: wrap; }
  .plugin-badge.incompatible {
    display: inline-flex;
    align-items: center;
    padding: 1px 6px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 500;
    line-height: 1.4;
    color: var(--status-danger);
    background: var(--status-danger-soft);
    border: 1px solid color-mix(in srgb, var(--status-danger) 30%, transparent);
    flex-shrink: 0;
  }
  .plugin-replace-btn { white-space: nowrap; }
  .plugin-desc { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .plugin-actions { display: inline-flex; align-items: center; gap: 8px; flex-shrink: 0; }
  .icon-btn.danger {
    color: var(--status-danger);
    background: transparent;
    border-color: transparent;
  }
  .icon-btn.danger:hover:not(:disabled) {
    color: var(--status-danger);
    background: var(--status-danger-soft);
    border-color: color-mix(in srgb, var(--status-danger) 35%, transparent);
  }
  .plugin-error { font-size: 12px; color: var(--status-danger); }
  details.plugin-fields { overflow: visible; background: var(--bg-surface); }
  .field { min-width: 0; }
  .wide { grid-column: 1 / -1; }
  .field-label { min-height: 20px; }
  .field-label label { flex: 1; overflow-wrap: anywhere; }
  .reset-field { height: 20px; width: 20px; flex-shrink: 0; }
  .plugin-empty {
    padding: 24px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }
</style>
