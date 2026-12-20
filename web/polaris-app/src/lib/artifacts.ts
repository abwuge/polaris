import { DEFAULT_SETTINGS, type ArtifactRef } from "./protocol/generated";
import { fileRange, inRange } from "./runtime-settings";
import type { Session } from "./session.svelte";

const raster = new Set(["image/png", "image/jpeg", "image/webp"]);

const DIFFABLE_MIMES = new Set([
  "text/plain",
  "text/markdown",
  "text/html",
  "text/csv",
  "text/css",
  "text/javascript",
  "text/xml",
  "text/yaml",
  "application/json",
  "application/javascript",
  "application/xml",
  "application/x-yaml",
  "image/svg+xml",
]);

const DIFFABLE_EXTENSIONS = new Set([
  "txt", "md", "markdown", "json", "csv", "html", "htm", "svg",
  "css", "js", "mjs", "cjs", "ts", "tsx", "jsx", "svelte",
  "xml", "yaml", "yml", "toml", "ini", "conf", "log",
  "rs", "py", "sh", "bash", "zsh", "sql", "go", "java",
  "c", "cpp", "h", "hpp", "diff", "patch",
]);

export function inlineArtifact(artifact: ArtifactRef): boolean {
  return raster.has(artifact.mime);
}

export function artifactExtension(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot >= 0 ? name.slice(dot + 1).toLowerCase() : "";
}

export function isDiffableArtifact(artifact: ArtifactRef): boolean {
  if (inlineArtifact(artifact)) return false;
  const mime = artifact.mime.toLowerCase().split(";")[0].trim();
  if (mime === "application/pdf") return false;
  if (DIFFABLE_MIMES.has(mime) || mime.startsWith("text/")) return true;
  return DIFFABLE_EXTENSIONS.has(artifactExtension(artifact.name));
}

export function isJsonArtifact(artifact: ArtifactRef): boolean {
  const mime = artifact.mime.toLowerCase().split(";")[0].trim();
  return mime === "application/json" || artifactExtension(artifact.name) === "json";
}

export function formatArtifactSize(bytes: number): string {
  if (bytes >= 1024 * 1024) {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  }
  return `${(bytes / 1024).toFixed(1)} KiB`;
}

export function downloadArtifactBytes(bytes: Uint8Array, name: string, existingUrl?: string): void {
  const downloadUrl =
    existingUrl ||
    URL.createObjectURL(new Blob([bytes.buffer as ArrayBuffer], { type: "application/octet-stream" }));
  const anchor = document.createElement("a");
  anchor.href = downloadUrl;
  anchor.download = name;
  anchor.click();
  if (!existingUrl) {
    window.setTimeout(() => URL.revokeObjectURL(downloadUrl), 1000);
  }
}

const MAX_USER_ATTACHMENT_BYTES = 64 * 1024 * 1024;
const MAX_CACHE_ENTRIES = 48;
const MAX_CACHE_BYTES = 64 * 1024 * 1024;

interface CacheRecord {
  key: string;
  taskId: string;
  bytes: Uint8Array;
}

interface InflightRead {
  promise: Promise<Uint8Array>;
  controller: AbortController;
  subscribers: number;
}

const byteCache = new Map<string, CacheRecord>();
const inflightReads = new Map<string, InflightRead>();
let cachedTotalBytes = 0;

function cacheKey(taskId: string, artifact: ArtifactRef): string {
  return `${taskId}:${artifact.id}:${artifact.sha256}`;
}

function storeCachedBytes(taskId: string, artifact: ArtifactRef, bytes: Uint8Array): void {
  if (bytes.byteLength > MAX_CACHE_BYTES) return;
  const key = cacheKey(taskId, artifact);
  const existing = byteCache.get(key);
  if (existing) {
    cachedTotalBytes -= existing.bytes.byteLength;
    byteCache.delete(key);
  }
  while (
    byteCache.size >= MAX_CACHE_ENTRIES ||
    cachedTotalBytes + bytes.byteLength > MAX_CACHE_BYTES
  ) {
    const oldestKey = byteCache.keys().next().value;
    if (!oldestKey) break;
    const oldest = byteCache.get(oldestKey);
    if (oldest) cachedTotalBytes -= oldest.bytes.byteLength;
    byteCache.delete(oldestKey);
  }
  byteCache.set(key, { key, taskId, bytes });
  cachedTotalBytes += bytes.byteLength;
}

export function getCachedArtifactBytes(taskId: string, artifact: ArtifactRef): Uint8Array | null {
  const key = cacheKey(taskId, artifact);
  const record = byteCache.get(key);
  if (!record) return null;
  // Refresh LRU recency
  byteCache.delete(key);
  byteCache.set(key, record);
  return record.bytes;
}

export function clearTaskArtifactCache(taskId: string): void {
  for (const [key, record] of byteCache.entries()) {
    if (record.taskId === taskId) {
      cachedTotalBytes -= record.bytes.byteLength;
      byteCache.delete(key);
    }
  }
}

function maxArtifactBytes(session: Session): number {
  const files = session.settings?.files ?? DEFAULT_SETTINGS.files;
  const mib = inRange(files.max_file_mib, fileRange(files, "max_file_mib"))
    ? files.max_file_mib
    : DEFAULT_SETTINGS.files.max_file_mib;
  return Math.max(mib * 1024 * 1024, MAX_USER_ATTACHMENT_BYTES);
}

function awaitWithSignal<T>(promise: Promise<T>, signal: AbortSignal): Promise<T> {
  if (signal.aborted) {
    return Promise.reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
  }
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
    signal.addEventListener("abort", onAbort, { once: true });
    promise.then(
      (value) => {
        signal.removeEventListener("abort", onAbort);
        resolve(value);
      },
      (error) => {
        signal.removeEventListener("abort", onAbort);
        reject(error);
      },
    );
  });
}

async function fetchAndVerifyArtifactBytes(
  session: Session,
  taskId: string,
  artifact: ArtifactRef,
  signal: AbortSignal,
): Promise<Uint8Array> {
  signal.throwIfAborted();
  const limit = maxArtifactBytes(session);
  if (!Number.isInteger(artifact.size_bytes) || artifact.size_bytes < 0 || artifact.size_bytes > limit) {
    throw new Error("Invalid artifact size");
  }
  const bytes = new Uint8Array(artifact.size_bytes);
  let offset = 0;
  while (offset < bytes.length) {
    signal.throwIfAborted();
    const response = await session.request({ type: "get_artifact_chunk", task_id: taskId, artifact_id: artifact.id, offset });
    signal.throwIfAborted();
    if (
      response.type !== "artifact_chunk" ||
      response.task_id !== taskId ||
      response.artifact_id !== artifact.id ||
      response.offset !== offset ||
      response.data.length > 350_000
    ) {
      throw new Error("Invalid artifact chunk response");
    }
    const chunk = atob(response.data);
    if (!chunk.length || offset + chunk.length > bytes.length) throw new Error("Invalid artifact chunk length");
    for (let i = 0; i < chunk.length; i++) bytes[offset + i] = chunk.charCodeAt(i);
    offset += chunk.length;
    if (response.eof !== (offset === bytes.length)) throw new Error("Incomplete artifact transfer");
  }
  if (globalThis.crypto?.subtle) {
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    signal.throwIfAborted();
    const hash = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
    if (hash !== artifact.sha256) throw new Error("Artifact integrity verification failed");
  }
  storeCachedBytes(taskId, artifact, bytes);
  return bytes;
}

/** The only content address is a task-scoped opaque ID, not a local path. */
export async function readArtifactBytes(
  session: Session,
  taskId: string,
  artifact: ArtifactRef,
  signal: AbortSignal,
): Promise<Uint8Array> {
  signal.throwIfAborted();
  const cached = getCachedArtifactBytes(taskId, artifact);
  if (cached) return cached;

  const key = cacheKey(taskId, artifact);
  let entry = inflightReads.get(key);
  if (!entry) {
    const controller = new AbortController();
    const promise = fetchAndVerifyArtifactBytes(session, taskId, artifact, controller.signal).finally(() => {
      if (inflightReads.get(key)?.promise === promise) {
        inflightReads.delete(key);
      }
    });
    entry = { promise, controller, subscribers: 0 };
    inflightReads.set(key, entry);
  }

  entry.subscribers += 1;
  let released = false;
  const release = (aborted: boolean) => {
    if (released) return;
    released = true;
    entry!.subscribers = Math.max(0, entry!.subscribers - 1);
    if (aborted && entry!.subscribers === 0) {
      entry!.controller.abort(signal.reason);
      if (inflightReads.get(key) === entry) {
        inflightReads.delete(key);
      }
    }
  };

  const onAbort = () => release(true);
  signal.addEventListener("abort", onAbort, { once: true });
  try {
    return await awaitWithSignal(entry.promise, signal);
  } finally {
    signal.removeEventListener("abort", onAbort);
    release(signal.aborted);
  }
}

export async function readArtifact(session: Session, taskId: string, artifact: ArtifactRef, signal: AbortSignal): Promise<Blob> {
  const bytes = await readArtifactBytes(session, taskId, artifact, signal);
  // Do not render active formats (SVG/HTML) directly in a browser context.
  return new Blob([bytes.buffer as ArrayBuffer], { type: inlineArtifact(artifact) ? artifact.mime : "application/octet-stream" });
}
