import { unzipSync } from "fflate";
import { t } from "./i18n";
import type { PolarisClient } from "./protocol/client";
import type { PluginManifest } from "./protocol/generated";

const maxPackage = 128 * 1024 * 1024;
const chunkSize = 1024 * 1024;

export function checkPackage(file: File): void {
  if (!file.name.toLowerCase().endsWith(".zip")) throw new Error(t("plugins.error.notZip"));
  if (file.size === 0 || file.size > maxPackage) throw new Error(t("plugins.error.invalidSize"));
}

function base64(bytes: Uint8Array): string {
  const text = [];
  for (let start = 0; start < bytes.length; start += 16_384) {
    text.push(String.fromCharCode(...bytes.subarray(start, start + 16_384)));
  }
  return btoa(text.join(""));
}

export async function uploadPackage(
  client: PolarisClient,
  file: File,
  progress: (sent: number) => void,
): Promise<{ manifest: PluginManifest; source: string | null }> {
  await client.request({ type: "begin_plugin_install", bytes: file.size });
  try {
    for (let offset = 0; offset < file.size; offset += chunkSize) {
      const end = Math.min(offset + chunkSize, file.size);
      const bytes = new Uint8Array(await file.slice(offset, end).arrayBuffer());
      await client.request({ type: "upload_plugin_chunk", data: base64(bytes) }, 60_000);
      progress(end / file.size);
    }
    const result = await client.request({ type: "finish_plugin_install" }, 60_000);
    if (result.type !== "plugin_installed") throw new Error(t("plugins.error.installUnconfirmed"));
    return result;
  } catch (error) {
    await client.request({ type: "cancel_plugin_install" }).catch(() => {});
    throw error;
  }
}

export async function readLocalInterface(
  file: File,
): Promise<{ id: string; kind: "transport" | "locale"; source: string }> {
  let files: Record<string, Uint8Array>;
  try {
    files = unzipSync(new Uint8Array(await file.arrayBuffer()), {
      filter: ({ name, originalSize }) =>
        (name === "plugin.json" && originalSize <= 64 * 1024) ||
        (name === "client.js" && originalSize <= 1024 * 1024),
    });
  } catch {
    throw new Error(t("plugins.error.cannotOpenZip"));
  }
  if (!files["plugin.json"]) throw new Error(t("plugins.error.missingManifest"));
  const decoder = new TextDecoder();
  let manifest: Partial<PluginManifest>;
  try {
    const value: unknown = JSON.parse(decoder.decode(files["plugin.json"]));
    if (!value || typeof value !== "object") throw new Error();
    manifest = value;
  } catch {
    throw new Error(t("plugins.error.invalidManifest"));
  }
  if (
    manifest.version !== 3 ||
    (manifest.kind !== "transport" && manifest.kind !== "locale") ||
    manifest.browser_extension !== true ||
    !files["client.js"]
  ) {
    throw new Error(t("plugins.error.connectFirst"));
  }
  if (typeof manifest.id !== "string") throw new Error(t("plugins.error.invalidId"));
  return { id: manifest.id, kind: manifest.kind, source: decoder.decode(files["client.js"]) };
}
