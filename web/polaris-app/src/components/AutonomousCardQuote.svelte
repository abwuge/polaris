<script lang="ts">
  import { formatDocumentEntitiesPlainText } from "../lib/conversation-link";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import EntityText from "./EntityText.svelte";

  let { text, session }: { text: string; session: Session } = $props();
  const [rawHeading, rawExcerpt] = $derived(text.split("\n", 2));
  const heading = $derived(
    formatDocumentEntitiesPlainText(rawHeading ?? "", window.location, {
      desktop: Boolean(window.__POLARIS_BOOTSTRAP__),
      resolveTitle: (id) => session.conversationTitle(id),
      resolveReference: (ref) => session.resolveConversationReference(ref),
      resolveGitCommit: session.activeWorkspace
        ? (hash) => session.getGitCommit(session.activeWorkspace, hash)
        : undefined,
    }),
  );
</script>

{#if rawExcerpt}
  <details class="card-quote">
    <summary title={t("msg.launchpadCard")}>{heading}</summary>
    <blockquote><EntityText text={rawExcerpt} compact /></blockquote>
  </details>
{:else}
  <blockquote class="card-quote" title={t("msg.launchpadCard")}>
    <EntityText text={rawHeading ?? ""} compact />
  </blockquote>
{/if}

<style>
  .card-quote {
    margin: 0 0 6px;
    padding: 4px 10px;
    border-left: 2px solid var(--border-strong);
    border-radius: 0 6px 6px 0;
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    font-size: 12px;
    text-align: left;
    overflow-wrap: anywhere;
  }

  summary {
    cursor: pointer;
  }

  summary:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  details blockquote {
    margin: 4px 0 0;
    color: var(--text-muted);
  }
</style>
