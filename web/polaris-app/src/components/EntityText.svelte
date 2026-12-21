<script lang="ts">
  import { getContext, onDestroy, untrack } from "svelte";
  import {
    conversationReferenceContext,
    conversationTitleContext,
    copyPlainText,
    followConversationLink,
    inlineEntityParts,
    type ConversationReferenceResolver,
    type ConversationTitleResolver,
    type DocumentEntityPart,
  } from "../lib/conversation-link";
  import { gitCommitContext, type GitCommitResolverContext } from "../lib/git-commits";

  let {
    text,
    workspace,
    interactive = true,
    stopPropagation = false,
    compact = false,
  }: {
    text: string;
    workspace?: string;
    interactive?: boolean;
    stopPropagation?: boolean;
    compact?: boolean;
  } = $props();

  const resolveConversationTitle = getContext<ConversationTitleResolver | undefined>(
    conversationTitleContext,
  );
  const resolveConversationReference = getContext<ConversationReferenceResolver | undefined>(
    conversationReferenceContext,
  );
  const gitContext = getContext<GitCommitResolverContext | undefined>(gitCommitContext);
  const desktop = typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__);

  const activeWorkspace = $derived(
    (workspace?.trim() || gitContext?.defaultWorkspace().trim() || ""),
  );

  let copiedHash = $state<string | null>(null);
  let copyTimer = 0;

  onDestroy(() => {
    if (copyTimer) window.clearTimeout(copyTimer);
  });

  const computed = $derived.by((): { parts: DocumentEntityPart[]; pendingHashes: string[] } => {
    if (!text) return { parts: [], pendingHashes: [] };
    const ws = activeWorkspace;
    const pendingHashes: string[] = [];
    const seen = new Set<string>();
    const parts = inlineEntityParts(text, window.location, {
      desktop,
      resolveTitle: resolveConversationTitle,
      resolveReference: resolveConversationReference,
      resolveGitCommit: ws && gitContext ? (hash) => gitContext.getCommit(ws, hash) : undefined,
      onCandidateGitHash: ws && gitContext
        ? (hash) => {
            if (!seen.has(hash)) {
              seen.add(hash);
              pendingHashes.push(hash);
            }
          }
        : undefined,
    });
    return { parts, pendingHashes };
  });

  $effect(() => {
    const ws = activeWorkspace;
    const connected = gitContext?.connected() ?? false;
    const hashes = computed.pendingHashes;
    if (!ws || !connected || !gitContext || hashes.length === 0) return;
    untrack(() => gitContext.requestCommits(ws, hashes));
  });

  async function copyCommit(copyHash: string, shortHash: string): Promise<void> {
    try {
      await copyPlainText(copyHash);
      copiedHash = copyHash;
      if (copyTimer) window.clearTimeout(copyTimer);
      copyTimer = window.setTimeout(() => {
        copiedHash = null;
        copyTimer = 0;
      }, 1500);
      gitContext?.notifyCopied?.(shortHash || copyHash);
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  }
</script>

{#each computed.parts as part, idx (idx)}{#if part.kind === "conversation"}{#if interactive}<a
        class="conversation-link entity-chip entity-chip-conv"
        class:entity-chip-compact={compact}
        href={part.href}
        title={part.title}
        data-conversation-id={part.id}
        onclick={(event) => {
          if (stopPropagation) event.stopPropagation();
          followConversationLink(event, part.href);
        }}
      >{part.text}</a>{:else}<span
        class="entity-chip entity-chip-conv is-static"
        class:entity-chip-compact={compact}
        title={part.title}
      >{part.text}</span>{/if}{:else if part.kind === "commit"}{#if interactive}<button
        type="button"
        class="entity-chip entity-chip-commit"
        class:entity-chip-compact={compact}
        title={part.title}
        data-commit-hash={part.commit.short_hash}
        data-copied={copiedHash === part.copyHash ? "1" : undefined}
        onclick={(event) => {
          if (stopPropagation) event.stopPropagation();
          void copyCommit(part.copyHash, part.commit.short_hash);
        }}
      >{part.text}</button>{:else}<span
        class="entity-chip entity-chip-commit is-static"
        class:entity-chip-compact={compact}
        title={part.title}
      >{part.text}</span>{/if}{:else}{part.text}{/if}{/each}
