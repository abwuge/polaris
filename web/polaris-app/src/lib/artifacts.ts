import type { ArtifactRef } from "./protocol/generated";
import type { Session } from "./session.svelte";

const raster = new Set(["image/png", "image/jpeg", "image/webp"]);
const maxBytes = 16 * 1024 * 1024;

export function inlineArtifact(artifact: ArtifactRef): boolean {
  return raster.has(artifact.mime);
}

/** The only content address is a task-scoped opaque ID, not a local path. */
export async function readArtifact(session: Session, taskId: string, artifact: ArtifactRef, signal: AbortSignal): Promise<Blob> {
  signal.throwIfAborted();
  if (!Number.isInteger(artifact.size_bytes) || artifact.size_bytes <= 0 || artifact.size_bytes > maxBytes) {
    throw new Error("附件大小无效");
  }
  const bytes = new Uint8Array(artifact.size_bytes);
  let offset = 0;
  while (offset < bytes.length) {
    const response = await session.request({ type: "get_artifact_chunk", task_id: taskId, artifact_id: artifact.id, offset });
    signal.throwIfAborted();
    if (response.type !== "artifact_chunk" || response.task_id !== taskId ||
        response.artifact_id !== artifact.id || response.offset !== offset ||
        response.data.length > 350_000) {
      throw new Error("附件响应无效");
    }
    const chunk = atob(response.data);
    if (!chunk.length || offset + chunk.length > bytes.length) throw new Error("附件长度无效");
    for (let i = 0; i < chunk.length; i++) bytes[offset + i] = chunk.charCodeAt(i);
    offset += chunk.length;
    if (response.eof !== (offset === bytes.length)) throw new Error("附件传输未完成");
  }
  if (globalThis.crypto?.subtle) {
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    signal.throwIfAborted();
    const hash = Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
    if (hash !== artifact.sha256) throw new Error("附件校验失败");
  }
  // Do not render active formats (SVG/HTML) in a browser context.
  return new Blob([bytes], { type: inlineArtifact(artifact) ? artifact.mime : "application/octet-stream" });
}
