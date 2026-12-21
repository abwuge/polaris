import { SvelteMap } from "svelte/reactivity";
import type { ArtifactRef, PluginInfo } from "./protocol/generated";
import type { Session } from "./session.svelte";

export type PreviewMode = "inline" | "panel" | "modal";

export interface PreviewContext {
  artifact: ArtifactRef;
  bytes: Uint8Array;
  config: Record<string, string>;
  theme: "dark" | "light";
  mode: PreviewMode;
  onDownload?: () => void;
  onExpand?: () => void;
}

export interface ArtifactPreviewPlugin {
  id: string;
  packageId: string;
  label: string;
  canPreview(artifact: ArtifactRef, config: Record<string, string>): boolean;
  shouldInline?(artifact: ArtifactRef, config: Record<string, string>): boolean;
  mount(host: HTMLElement, ctx: PreviewContext): () => void;
  setTheme?(host: HTMLElement, theme: "dark" | "light"): void;
}

export function previewDefaultMode(config: Record<string, string>): PreviewMode {
  const mode = (config["default-mode"] ?? "panel").trim().toLowerCase();
  if (mode === "modal" || mode === "inline" || mode === "panel") return mode;
  return "panel";
}

const MAX_PLUGIN_WEB_BYTES = 1024 * 1024;
const loaded = new SvelteMap<string, ArtifactPreviewPlugin>();
const loadedCacheKeys = new Map<string, string>();
const inflight = new Map<string, { key: string; promise: Promise<void> }>();
let syncGeneration = 0;

function pluginCacheKey(plugin: PluginInfo): string {
  return `${plugin.manifest.version}:${plugin.web_sha256 ?? ""}`;
}

async function loadPreviewModule(source: string, expectedPackage?: string): Promise<ArtifactPreviewPlugin> {
  if (source.length > MAX_PLUGIN_WEB_BYTES) {
    throw new Error("Preview plugin bundle exceeds 1 MiB limit");
  }
  const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
  try {
    const mod = (await import(/* @vite-ignore */ url)).default as Partial<ArtifactPreviewPlugin> | undefined;
    if (
      !mod ||
      typeof mod.id !== "string" ||
      !/^[a-z0-9-]{1,64}$/.test(mod.id) ||
      typeof mod.packageId !== "string" ||
      !/^[a-z0-9-]{1,64}$/.test(mod.packageId) ||
      typeof mod.label !== "string" ||
      typeof mod.canPreview !== "function" ||
      typeof mod.mount !== "function"
    ) {
      throw new Error("Invalid preview plugin module interface");
    }
    if (expectedPackage && mod.packageId !== expectedPackage) {
      throw new Error("Preview plugin package ID mismatch");
    }
    return mod as ArtifactPreviewPlugin;
  } finally {
    URL.revokeObjectURL(url);
  }
}

export async function registerPreviewSource(
  packageId: string,
  source: string,
  cacheKey?: string,
): Promise<void> {
  const plugin = await loadPreviewModule(source, packageId);
  loaded.set(packageId, plugin);
  if (cacheKey !== undefined) {
    loadedCacheKeys.set(packageId, cacheKey);
  } else {
    loadedCacheKeys.delete(packageId);
  }
}

export function unloadPreviewPlugin(packageId: string): void {
  loaded.delete(packageId);
  loadedCacheKeys.delete(packageId);
  inflight.delete(packageId);
}

export function clearPreviewPlugins(): void {
  syncGeneration++;
  loaded.clear();
  loadedCacheKeys.clear();
  inflight.clear();
}

export async function syncPreviewPlugins(session: Session): Promise<void> {
  const generation = syncGeneration;
  const active = session.plugins.filter(
    (plugin) =>
      !plugin.incompatible &&
      plugin.enabled &&
      plugin.manifest.kind === "preview" &&
      plugin.manifest.browser_extension,
  );
  const activeIds = new Set(active.map((plugin) => plugin.manifest.id));
  for (const id of [...loaded.keys()]) {
    if (!activeIds.has(id)) {
      loaded.delete(id);
      loadedCacheKeys.delete(id);
    }
  }
  await Promise.all(
    active.map(async (plugin) => {
      const id = plugin.manifest.id;
      const cacheKey = pluginCacheKey(plugin);
      if (loaded.has(id) && loadedCacheKeys.get(id) === cacheKey) return;
      const currentInflight = inflight.get(id);
      if (currentInflight && currentInflight.key === cacheKey) {
        await currentInflight.promise;
        return;
      }
      const task = (async () => {
        try {
          const event = await session.request({ type: "get_plugin_web", id });
          if (generation !== syncGeneration || event.type !== "plugin_web") return;
          const mod = await loadPreviewModule(event.source, id);
          if (generation !== syncGeneration) return;
          loaded.set(id, mod);
          loadedCacheKeys.set(id, cacheKey);
        } catch (error) {
          console.warn(`Failed to load preview plugin ${id}`, error);
        } finally {
          if (inflight.get(id)?.key === cacheKey) {
            inflight.delete(id);
          }
        }
      })();
      inflight.set(id, { key: cacheKey, promise: task });
      await task;
    }),
  );
}

export function findPreviewPlugin(
  artifact: ArtifactRef,
  plugins: PluginInfo[],
): { plugin: ArtifactPreviewPlugin; info: PluginInfo } | null {
  for (const info of plugins) {
    if (info.incompatible || !info.enabled || info.manifest.kind !== "preview") continue;
    const plugin = loaded.get(info.manifest.id);
    if (!plugin) continue;
    try {
      if (plugin.canPreview(artifact, info.config)) {
        return { plugin, info };
      }
    } catch {
      continue;
    }
  }
  return null;
}
