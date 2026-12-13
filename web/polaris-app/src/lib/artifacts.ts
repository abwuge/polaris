import type { ArtifactRef } from "./protocol/generated";
import type { Session } from "./session.svelte";

const raster = new Set(["image/png", "image/jpeg", "image/webp"]);
const defaultMaxFileMib = 16;
const absoluteMaxFileMib = 64;

export function inlineArtifact(artifact: ArtifactRef): boolean {
  return raster.has(artifact.mime);
}

function maxArtifactBytes(session: Session): number {
  const configured = session.settings?.files.max_file_mib;
  const mib =
    typeof configured === "number" && Number.isInteger(configured) && configured >= 1 && configured <= absoluteMaxFileMib
      ? configured
      : defaultMaxFileMib;
  return mib * 1024 * 1024;
}

/** The only content address is a task-scoped opaque ID, not a local path. */
export async function readArtifactBytes(
  session: Session,
  taskId: string,
  artifact: ArtifactRef,
  signal: AbortSignal,
): Promise<Uint8Array> {
  signal.throwIfAborted();
  const limit = maxArtifactBytes(session);
  if (!Number.isInteger(artifact.size_bytes) || artifact.size_bytes <= 0 || artifact.size_bytes > limit) {
    throw new Error("Invalid artifact size");
  }
  const bytes = new Uint8Array(artifact.size_bytes);
  let offset = 0;
  while (offset < bytes.length) {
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
  return bytes;
}

export async function readArtifact(session: Session, taskId: string, artifact: ArtifactRef, signal: AbortSignal): Promise<Blob> {
  const bytes = await readArtifactBytes(session, taskId, artifact, signal);
  // Do not render active formats (SVG/HTML) directly in a browser context.
  return new Blob([bytes.buffer as ArrayBuffer], { type: inlineArtifact(artifact) ? artifact.mime : "application/octet-stream" });
}
