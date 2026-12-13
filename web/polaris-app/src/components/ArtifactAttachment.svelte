<script lang="ts">
  import { onMount } from "svelte";
  import { Download, File, Maximize2, X } from "@lucide/svelte";
  import type { ArtifactRef } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { inlineArtifact, readArtifact } from "../lib/artifacts";

  let { session, taskId, artifact }: { session: Session; taskId: string; artifact: ArtifactRef } = $props();
  const visual = $derived(inlineArtifact(artifact));
  let url = $state("");
  let loading = $state(false);
  let error = $state("");
  const controller = new AbortController();
  let figure: HTMLElement;
  let dialog = $state<HTMLDialogElement>();

  async function load(): Promise<string> {
    if (url || loading) return url;
    loading = true;
    error = "";
    try {
      const blob = await readArtifact(session, taskId, artifact, controller.signal);
      if (controller.signal.aborted) return "";
      url = URL.createObjectURL(blob);
      return url;
    } catch (cause) {
      if (!controller.signal.aborted) error = cause instanceof Error ? cause.message : String(cause);
      return "";
    } finally {
      loading = false;
    }
  }

  async function download() {
    const source = url || await load();
    if (!source || controller.signal.aborted) return;
    const anchor = document.createElement("a");
    anchor.href = source;
    anchor.download = artifact.name;
    anchor.click();
  }

  onMount(() => {
    const observer = visual ? new IntersectionObserver(([entry], observer) => {
      if (!entry.isIntersecting) return;
      observer.disconnect();
      void load();
    }) : null;
    observer?.observe(figure);
    return () => {
      observer?.disconnect();
      controller.abort();
      if (url) URL.revokeObjectURL(url);
    };
  });
</script>

<figure class="artifact" bind:this={figure}>
  {#if visual && url}
    <button
      type="button"
      class="image hover-host"
      aria-label={`查看原图 ${artifact.name}`}
      title="查看原图"
      onclick={() => dialog?.showModal()}
    >
      <img src={url} alt={artifact.name} />
      <span class="expand hover-actions" aria-hidden="true"><Maximize2 size={14} /></span>
    </button>
  {/if}

  {#if loading}<p class="detail" role="status">正在读取附件…</p>{/if}
  {#if error}
    <p class="detail" role="alert">附件读取失败：{error}</p>
    <button type="button" class="sm" onclick={() => visual ? load() : download()}>重试</button>
  {/if}
  <figcaption>
    <File size={16} />
    <span class="file-name">{artifact.name}</span>
    <small>{artifact.size_bytes >= 1024 * 1024 ? (artifact.size_bytes / (1024 * 1024)).toFixed(1) + " MiB" : (artifact.size_bytes / 1024).toFixed(1) + " KiB"}</small>
    <button type="button" class="sm ghost" aria-label={`下载 ${artifact.name}`} disabled={loading} onclick={download}><Download size={15} /></button>
  </figcaption>
</figure>

{#if visual && url}
  <dialog bind:this={dialog} aria-label={artifact.name} class="original">
    <div class="original-header">
      <strong>{artifact.name}</strong>
      <button type="button" class="sm ghost" aria-label="关闭原图" onclick={() => dialog?.close()}><X size={20}/></button>
    </div>
    <div class="original-scroll"><img src={url} alt={artifact.name} /></div>
  </dialog>
{/if}

<style>
  .artifact { margin: 10px 0 0; border: 1px solid var(--border); border-radius: 8px; overflow: hidden; }
  .image { display: block; position: relative; padding: 0; border: 0; background: transparent; width: 100%; cursor: zoom-in; text-align: left; }
  .image img { display: block; width: auto; height: auto; max-width: 100%; max-height: 72vh; margin: auto; }
  .expand { position: absolute; right: 8px; bottom: 8px; width: 28px; height: 28px; padding: 0; display: grid; place-items: center; background: var(--bg-glass); color: var(--text-primary); border: 1px solid var(--border); border-radius: 6px; backdrop-filter: blur(8px); }
  .image:focus-visible .expand { opacity: 1; }
  @media (hover: none) { .expand { opacity: 1; } }
  figcaption { display: flex; align-items: center; gap: 7px; padding: 7px 9px; min-width: 0; }
  .file-name { overflow-wrap: anywhere; flex: 1; }
  small { white-space: nowrap; opacity: .7; }
  .detail { margin: 5px 9px; font-size: 12px; }
  .original { width: min(96vw, 1600px); max-width: 96vw; max-height: 94vh; padding: 0; color: inherit; background: var(--bg-surface); border: 1px solid var(--border); border-radius: 10px; }
  .original::backdrop { background: #0009; }
  .original-header { display: flex; justify-content: space-between; align-items: center; padding: 8px 12px; }
  .original-scroll { overflow: auto; max-height: 84vh; }
  .original-scroll img { display: block; max-width: none; height: auto; }
</style>
