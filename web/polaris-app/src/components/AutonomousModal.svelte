<script lang="ts">
  import { protectComposition } from "../lib/composition";
  import { onDestroy, tick, untrack } from "svelte";
  import {
    ArrowUp,
    ArrowUpRight,
    Check,
    ChevronLeft,
    ChevronRight,
    Copy,
    KeyRound,
    LoaderCircle,
    RotateCcw,
    X,
  } from "@lucide/svelte";
  import type { AutonomousFeedbackKind, AutonomousItem } from "../lib/protocol/generated";
  import {
    findLinkedPendingSigning,
    isEditableEventTarget,
  } from "../lib/autonomous-triage";
  import { assistantMainMessages, rootAssistant } from "../lib/chat";
  import { copyPlainText } from "../lib/conversation-link";
  import { normalizeCommitSubject } from "../lib/git-commits";
  import { i18n, t } from "../lib/i18n";
  import {
    composeAutonomousSubmission,
    matchQuickReply,
    parsePreviewBridgeMessage,
    type PreviewSelection,
  } from "../lib/preview-choice-bridge";
  import { prepareAutonomousPreviewDocument } from "../lib/rich-markdown";
  import type { Session } from "../lib/session.svelte";
  import { formatRelativeTime, workspaceShortName } from "../lib/sidebar-tasks";
  import AutonomousCardQuote from "./AutonomousCardQuote.svelte";
  import Markdown from "./Markdown.svelte";

  export type AutonomousModalTarget =
    | { mode: "onboarding"; taskId: string }
    | { mode: "item"; item: AutonomousItem };

  let {
    session,
    target,
    queueIndex = -1,
    queueTotal = 0,
    onStep,
    onAdvanceAfterDismiss,
    onClose,
    onOpen,
  }: {
    session: Session;
    target: AutonomousModalTarget;
    queueIndex?: number;
    queueTotal?: number;
    onStep?: (delta: -1 | 1) => void;
    onAdvanceAfterDismiss?: (dismissedId: string) => boolean;
    onClose: () => void;
    onOpen: (id: string) => void;
  } = $props();

  const MAX_PREVIEW_BYTES = 8 * 1024 * 1024;

  let busy = $state(false);
  let actionError = $state("");
  let pending: { id: string; action: AutonomousFeedbackKind; note?: string; requestId: string } | null = null;
  let inputText = $state("");
  let decisionNote = $state("");
  let selectedChoice = $state<PreviewSelection | null>(null);
  let userInteractedChoice = $state(false);
  let bridgeToken = $state(crypto.randomUUID());
  let overrideTaskId = $state<string | null>(null);
  let handedOff = false;
  let chatViewport = $state<HTMLDivElement>();
  let chatInput = $state<HTMLTextAreaElement>();
  let previewFrame = $state<HTMLIFrameElement>();

  let artifactHtml = $state<string | null>(null);
  let artifactLoading = $state(false);
  let artifactError = $state("");

  const snapshotItem = $derived.by(() => {
    if (target.mode !== "item") return null;
    return session.autonomous?.items.find((item) => item.id === target.item.id);
  });
  const liveItem = $derived(target.mode === "item" ? snapshotItem ?? target.item : null);
  const itemCommitWorkspace = $derived(liveItem?.workspace?.trim() || session.activeWorkspace);
  const resolvedItemCommit = $derived.by(() => {
    const sha = liveItem?.commit_sha?.trim();
    const ws = itemCommitWorkspace;
    if (!sha || !ws) return null;
    return session.getGitCommit(ws, sha) ?? null;
  });
  const itemCommitSubject = $derived(normalizeCommitSubject(resolvedItemCommit?.subject));
  const linkedPendingSigning = $derived(
    findLinkedPendingSigning(liveItem, session.autonomous?.pending_signing ?? []),
  );
  const itemRelativeTime = $derived(formatRelativeTime(liveItem?.created_at));
  const itemFullLocalTime = $derived.by(() => {
    const iso = liveItem?.created_at;
    if (!iso) return "";
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) return iso;
    return date.toLocaleString(i18n.locale);
  });
  let copiedCommit = $state(false);
  let copiedCommitTimer = 0;
  let copiedSummary = $state(false);
  let copiedSummaryTimer = 0;
  let signingBusy = $state(false);

  $effect(() => {
    const sha = liveItem?.commit_sha?.trim();
    const ws = itemCommitWorkspace;
    if (!sha || !ws || !session.connected) return;
    untrack(() => session.requestGitCommits(ws, [sha]));
  });

  onDestroy(() => {
    if (copiedCommitTimer) window.clearTimeout(copiedCommitTimer);
    if (copiedSummaryTimer) window.clearTimeout(copiedSummaryTimer);
  });

  async function copyItemCommitSha(sha: string, shortHash?: string): Promise<void> {
    try {
      await copyPlainText(sha);
      copiedCommit = true;
      if (copiedCommitTimer) window.clearTimeout(copiedCommitTimer);
      copiedCommitTimer = window.setTimeout(() => {
        copiedCommit = false;
        copiedCommitTimer = 0;
      }, 1500);
      session.notifyCommitCopied(shortHash || sha.slice(0, 8));
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  }

  async function copyItemSummary(): Promise<void> {
    const summary = liveItem?.summary;
    if (!summary?.trim()) return;
    try {
      await copyPlainText(summary);
      copiedSummary = true;
      if (copiedSummaryTimer) window.clearTimeout(copiedSummaryTimer);
      copiedSummaryTimer = window.setTimeout(() => {
        copiedSummary = false;
        copiedSummaryTimer = 0;
      }, 1400);
    } catch {
      // Ignore clipboard failures in restricted contexts.
    }
  }

  async function retryLinkedSigning(): Promise<void> {
    const linked = linkedPendingSigning;
    if (!linked || signingBusy) return;
    signingBusy = true;
    actionError = "";
    try {
      const result = await session.retryPendingIntegrations([linked.task_id]);
      if ("error" in result) {
        actionError = result.error;
        session.fail(result.error);
      } else if (result.queued.length > 0) {
        session.notice = t("autonomous.signing.queued", { count: result.queued.length });
      } else {
        session.notice = t("autonomous.signing.noneQueued");
      }
    } finally {
      signingBusy = false;
    }
  }
  const noLongerActive = $derived(
    target.mode === "item" && target.item.status === "active" && !overrideTaskId &&
    !busy && session.autonomous != null && snapshotItem?.status !== "active",
  );

  const isChatMode = $derived(
    target.mode === "onboarding" || liveItem?.kind === "ask",
  );

  const isPreviewMode = $derived(liveItem?.kind === "preview");

  const supportsDecisionBar = $derived(
    liveItem?.kind === "preview" || liveItem?.kind === "topic",
  );

  const quickReplies = $derived(liveItem?.quick_replies ?? []);

  const activeTaskId = $derived(
    target.mode === "onboarding"
      ? target.taskId
      : (overrideTaskId ?? liveItem?.task_id ?? null),
  );

  const modalTitle = $derived(
    target.mode === "onboarding"
      ? t("autonomous.onboarding.title")
      : (liveItem?.title || t("autonomous.title")),
  );

  const dotKind = $derived(
    target.mode === "onboarding" ? "ask" : (liveItem?.kind ?? "topic"),
  );

  const miniChat = $derived(
    activeTaskId && session.miniChat?.taskId === activeTaskId
      ? session.miniChat
      : null,
  );

  const assistantNode = $derived(miniChat ? rootAssistant(miniChat.agents) : undefined);

  const privatePosts = $derived(
    new Set(miniChat?.messages.filter((m) => m.private).map((m) => m.id)),
  );

  const visibleMessages = $derived.by(() => {
    if (!miniChat) return [];
    const main = assistantMainMessages(
      miniChat.messages.filter((m) => !m.private && (!m.reply_to || !privatePosts.has(m.reply_to))),
      assistantNode?.id,
    );
    return main.filter(
      (msg) =>
        (msg.kind === "message" || msg.kind === "reply" || msg.kind === "delivery") &&
        Boolean(msg.content.trim()),
    );
  });

  // A shared patrol conversation may contain answers to several other cards.
  const openQuestion = $derived.by(() => {
    const item = liveItem;
    if (item?.kind !== "ask" || item.status !== "active" || noLongerActive || overrideTaskId) return null;
    const answered = visibleMessages.some(({ quote }) =>
      quote?.source.type === "autonomous_item" && quote.source.item_id === item.id,
    );
    return answered ? null : item;
  });

  // Drafts and the raw result have no reply target. In a mixed conversation
  // show only attributed public messages in this shared view.
  const fallbackAssistantResult = $derived(
    assistantNode?.status === "succeeded" &&
      assistantNode.result.trim() &&
      privatePosts.size === 0 &&
      !visibleMessages.some((m) => m.sender.type === "role")
      ? assistantNode.result.trim()
      : "",
  );

  const liveGeneration = $derived(
    assistantNode && privatePosts.size === 0 ? miniChat?.generations.get(assistantNode.id) : undefined,
  );

  const pendingSummary = $derived.by(() => {
    const question = openQuestion?.summary.trim();
    if (!question || liveGeneration?.text || fallbackAssistantResult === question) return "";
    const last = visibleMessages.at(-1);
    return last?.sender.type === "role" && last.content.trim() === question ? "" : question;
  });

  const isAssistantThinking = $derived(
    Boolean(
      miniChat &&
        (miniChat.status === "running" ||
          miniChat.status === "pending" ||
          assistantNode?.status === "running" ||
          liveGeneration),
    ),
  );

  const resolvedPreviewHtml = $derived(
    liveItem?.preview_html?.trim()
      ? liveItem.preview_html
      : (artifactHtml ?? ""),
  );

  const bridgedPreviewHtml = $derived(
    resolvedPreviewHtml
      ? prepareAutonomousPreviewDocument(resolvedPreviewHtml, bridgeToken)
      : "",
  );

  const matchedQuickReply = $derived(
    selectedChoice ? matchQuickReply(selectedChoice.choice, quickReplies) : null,
  );

  const effectiveChoice = $derived.by(() => {
    if (!selectedChoice) return null;
    if (selectedChoice.source === "chip") return selectedChoice.choice;
    if (matchedQuickReply && matchedQuickReply.length >= selectedChoice.choice.length) {
      return matchedQuickReply;
    }
    return selectedChoice.choice;
  });

  const submissionPreview = $derived(
    composeAutonomousSubmission({
      choice: effectiveChoice,
      detail: selectedChoice?.detail,
      note: decisionNote,
    }),
  );

  const showIframeSelectionPill = $derived(
    Boolean(selectedChoice && !matchedQuickReply),
  );

  const hasCustomNoteOnly = $derived(
    Boolean(!effectiveChoice && decisionNote.trim()),
  );

  const decisionPlaceholder = $derived(
    liveItem?.kind === "topic"
      ? t("autonomous.topic.replyPlaceholder")
      : effectiveChoice
        ? t("autonomous.preview.noteWithChoicePlaceholder")
        : t("autonomous.preview.notePlaceholder"),
  );

  $effect(() => {
    target;
    overrideTaskId = null;
    pending = null;
    actionError = "";
    inputText = "";
    decisionNote = "";
    selectedChoice = null;
    userInteractedChoice = false;
    bridgeToken = crypto.randomUUID();
    busy = false;
    signingBusy = false;
    copiedSummary = false;
    if (copiedSummaryTimer) {
      window.clearTimeout(copiedSummaryTimer);
      copiedSummaryTimer = 0;
    }
    handedOff = false;
  });

  $effect(() => {
    if (!isPreviewMode) return;
    const expectedToken = bridgeToken;
    const onMessage = (event: MessageEvent) => {
      if (busy || noLongerActive) return;
      if (!previewFrame?.contentWindow || event.source !== previewFrame.contentWindow) {
        return;
      }
      const parsed = parsePreviewBridgeMessage(event.data, expectedToken);
      if (!parsed) return;
      if (parsed.kind === "clear") {
        if (selectedChoice?.source !== "chip") {
          selectedChoice = null;
        }
        return;
      }
      if (
        parsed.selection.source === "iframe_initial" &&
        (userInteractedChoice || selectedChoice)
      ) {
        return;
      }
      if (parsed.selection.source === "iframe") {
        userInteractedChoice = true;
      }
      selectedChoice = parsed.selection;
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  });

  $effect(() => {
    if (!isChatMode || !activeTaskId) return;
    const taskId = activeTaskId;
    untrack(() => session.openMiniChat(taskId));
    return () => {
      if (!handedOff) untrack(() => session.closeMiniChat(taskId));
    };
  });

  const MINI_CHAT_FOLLOW_DISTANCE = 48;
  let miniChatFollowing = $state(true);

  function handleMiniChatScroll(): void {
    if (!chatViewport) return;
    const distance =
      chatViewport.scrollHeight - chatViewport.scrollTop - chatViewport.clientHeight;
    miniChatFollowing = distance <= MINI_CHAT_FOLLOW_DISTANCE;
  }

  $effect(() => {
    if (!isChatMode || !activeTaskId) return;
    miniChatFollowing = true;
  });

  $effect(() => {
    if (!isChatMode) return;
    visibleMessages.length;
    liveGeneration?.text;
    liveGeneration?.status;
    fallbackAssistantResult;
    pendingSummary;
    if (!miniChatFollowing) return;
    void tick().then(() => {
      if (chatViewport && miniChatFollowing) {
        chatViewport.scrollTop = chatViewport.scrollHeight;
      }
    });
  });

  $effect(() => {
    if (!isChatMode) return;
    void tick().then(() => chatInput?.focus());
  });

  async function loadPreviewArtifact(
    taskId: string,
    artifactId: string,
    signal: AbortSignal,
  ): Promise<string> {
    const chunks: Uint8Array[] = [];
    let offset = 0;
    while (true) {
      signal.throwIfAborted();
      const response = await session.request({
        type: "get_artifact_chunk",
        task_id: taskId,
        artifact_id: artifactId,
        offset,
      });
      signal.throwIfAborted();
      if (
        response.type !== "artifact_chunk" ||
        response.task_id !== taskId ||
        response.artifact_id !== artifactId ||
        response.offset !== offset
      ) {
        throw new Error(t("autonomous.preview.error"));
      }
      const binary = atob(response.data);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
      if (offset + bytes.length > MAX_PREVIEW_BYTES) {
        throw new Error(t("autonomous.preview.error"));
      }
      if (bytes.length > 0) {
        chunks.push(bytes);
        offset += bytes.length;
      }
      if (response.eof || bytes.length === 0) break;
    }
    const merged = new Uint8Array(offset);
    let pos = 0;
    for (const chunk of chunks) {
      merged.set(chunk, pos);
      pos += chunk.length;
    }
    return new TextDecoder().decode(merged);
  }

  $effect(() => {
    const item = liveItem;
    if (!item || item.kind !== "preview" || item.preview_html?.trim()) {
      artifactHtml = null;
      artifactLoading = false;
      artifactError = "";
      return;
    }
    if (!item.preview_artifact_id || !item.task_id) {
      artifactHtml = null;
      artifactLoading = false;
      artifactError = "";
      return;
    }
    const controller = new AbortController();
    artifactLoading = true;
    artifactError = "";
    artifactHtml = null;
    void loadPreviewArtifact(item.task_id, item.preview_artifact_id, controller.signal)
      .then((html) => {
        if (!controller.signal.aborted) {
          artifactHtml = html;
          artifactLoading = false;
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          artifactError = t("autonomous.preview.error");
          artifactLoading = false;
        }
      });
    return () => controller.abort();
  });

  function openFullTask(taskId: string): void {
    handedOff = true;
    onClose();
    onOpen(taskId);
  }

  function toggleChoiceChip(reply: string): void {
    userInteractedChoice = true;
    if (matchedQuickReply === reply || selectedChoice?.choice === reply) {
      selectedChoice = null;
      return;
    }
    selectedChoice = { choice: reply, source: "chip" };
  }

  function clearSelectedChoice(): void {
    userInteractedChoice = true;
    selectedChoice = null;
  }

  function applyInlineChoice(choice: string, detail?: string): void {
    const line = detail && detail !== choice ? `${choice} — ${detail}` : choice;
    const existing = inputText.trim();
    inputText = existing ? `${existing}\n${line}` : line;
    void tick().then(() => chatInput?.focus());
  }

  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
  });

  async function submitCard(action: AutonomousFeedbackKind, note?: string) {
    if (!liveItem || busy || noLongerActive) return null;
    const id = liveItem.id;
    const submitsWork = action === "reply" || (action === "accept" && liveItem.kind === "preview");
    if (submitsWork && (pending?.id !== id || pending.action !== action || pending.note !== note)) {
      pending = { id, action, note, requestId: crypto.randomUUID() };
    }
    busy = true;
    actionError = "";
    try {
      const result = await session.actOnAutonomousItem(
        id, action, note, submitsWork ? pending?.requestId : undefined,
      );
      if (destroyed || liveItem?.id !== id) return null;
      if ("error" in result) {
        actionError = result.error;
        return null;
      }
      pending = null;
      return result;
    } finally {
      if (!destroyed && liveItem?.id === id) busy = false;
    }
  }

  async function sendChat(textOverride?: string): Promise<void> {
    const text = (textOverride ?? inputText).trim();
    if (!text || busy || miniChat?.sending) return;
    let sent = false;
    if (target.mode === "item" && target.item.status === "active" && !overrideTaskId) {
      const result = await submitCard("reply", text);
      if (result?.taskId) {
        overrideTaskId = result.taskId;
        sent = true;
      }
    } else if (activeTaskId) {
      sent = await session.sendMiniChatMessage(activeTaskId, text);
    }
    if (sent) {
      miniChatFollowing = true;
      if (!textOverride) inputText = "";
    }
    void tick().then(() => chatInput?.focus());
  }

  async function handleDecisionSubmit(): Promise<void> {
    if (!liveItem || busy) return;
    const submission = submissionPreview;
    if (liveItem.kind === "topic" && !submission) {
      await handleOpenItem();
      return;
    }
    const nav = session.navigationRevision;
    const action = liveItem.kind === "preview" && !hasCustomNoteOnly ? "accept" : "reply";
    const result = await submitCard(action, submission);
    if (!result) return;
    onClose();
    if (result.taskId && session.navigationRevision === nav) onOpen(result.taskId);
  }

  async function handleOpenItem(): Promise<void> {
    if (!liveItem || busy) return;
    if (liveItem.task_id) {
      openFullTask(liveItem.task_id);
    } else if (await submitCard("open")) {
      onClose();
    }
  }

  async function finishCard(action: "accept" | "revert" | "dismiss"): Promise<void> {
    const currentId = liveItem?.id;
    if (await submitCard(action)) {
      if (action === "dismiss" && currentId && onAdvanceAfterDismiss?.(currentId)) {
        return;
      }
      onClose();
    }
  }

  function handleWindowKeyDown(event: KeyboardEvent): void {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
      return;
    }
    if (
      (event.key === "ArrowLeft" || event.key === "ArrowRight") &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.shiftKey &&
      !busy &&
      target.mode === "item" &&
      queueTotal > 1 &&
      onStep &&
      !isEditableEventTarget(event.target)
    ) {
      event.preventDefault();
      onStep(event.key === "ArrowLeft" ? -1 : 1);
    }
  }

  function handleInputKeyDown(event: KeyboardEvent): void {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void sendChat();
    }
  }

  function handleDecisionKeyDown(event: KeyboardEvent): void {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      if (submissionPreview) {
        void handleDecisionSubmit();
      }
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeyDown} />

<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  class="auto-modal-backdrop"
  onclick={(event) => {
    if (event.target === event.currentTarget) onClose();
  }}
>
  <div
    class="auto-modal"
    class:is-preview={isPreviewMode}
    class:is-chat={isChatMode}
    role="dialog"
    aria-modal="true"
    aria-label={modalTitle}
  >
    <header class="auto-modal-head">
      <div class="auto-modal-title-group">
        <span class="kind-dot kind-{dotKind}" aria-hidden="true"></span>
        <h2>{modalTitle}</h2>
        {#if liveItem?.workspace}
          <span class="meta-pill">{workspaceShortName(liveItem.workspace)}</span>
        {/if}
        {#if itemRelativeTime}
          <span
            class="meta-pill tabular"
            data-autonomous-modal-time
            title={itemFullLocalTime}
          >
            {itemRelativeTime}
          </span>
        {/if}
        {#if liveItem?.cost_summary}
          <span class="meta-pill tabular">{liveItem.cost_summary}</span>
        {/if}
      </div>
      <div class="auto-modal-head-actions">
        {#if target.mode === "item" && queueTotal > 1 && queueIndex >= 0 && onStep}
          <div
            class="modal-nav"
            role="group"
            aria-label={t("autonomous.modal.queueLabel", { current: queueIndex + 1, total: queueTotal })}
          >
            <button
              type="button"
              class="icon-btn modal-nav-btn"
              data-autonomous-modal-prev
              aria-label={t("autonomous.modal.prev")}
              title={t("autonomous.modal.prevHint")}
              disabled={busy}
              onclick={() => onStep(-1)}
            >
              <ChevronLeft size={14} />
            </button>
            <span class="modal-nav-count tabular" data-autonomous-modal-counter>
              {queueIndex + 1}/{queueTotal}
            </span>
            <button
              type="button"
              class="icon-btn modal-nav-btn"
              data-autonomous-modal-next
              aria-label={t("autonomous.modal.next")}
              title={t("autonomous.modal.nextHint")}
              disabled={busy}
              onclick={() => onStep(1)}
            >
              <ChevronRight size={14} />
            </button>
          </div>
        {/if}
        {#if liveItem?.summary?.trim()}
          <button
            type="button"
            class="icon-btn modal-copy-btn"
            class:is-copied={copiedSummary}
            data-autonomous-copy-summary
            data-copied={copiedSummary ? "1" : undefined}
            aria-label={copiedSummary
              ? t("autonomous.modal.summaryCopied")
              : t("autonomous.modal.copySummary")}
            title={copiedSummary
              ? t("autonomous.modal.summaryCopied")
              : t("autonomous.modal.copySummary")}
            onclick={() => void copyItemSummary()}
          >
            {#if copiedSummary}
              <Check size={14} />
            {:else}
              <Copy size={14} />
            {/if}
          </button>
        {/if}
        {#if activeTaskId}
          <button
            type="button"
            class="icon-btn"
            aria-label={t("autonomous.action.openTask")}
            title={t("autonomous.action.openTask")}
            onclick={() => openFullTask(activeTaskId)}
          >
            <ArrowUpRight size={15} />
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn"
          aria-label={t("common.close")}
          title={t("common.close")}
          onclick={onClose}
        >
          <X size={16} />
        </button>
      </div>
    </header>

    {#if isChatMode}
      {#if linkedPendingSigning}
        <div
          class="modal-signing-banner"
          data-autonomous-modal-signing={linkedPendingSigning.task_id}
        >
          <span
            class="meta-signing-badge"
            title={linkedPendingSigning.detail || t("autonomous.signing.title")}
          >
            <KeyRound size={12} />
            <span>{t("autonomous.modal.pendingSigningBadge")}</span>
          </span>
          <button
            type="button"
            class="primary sm meta-signing-btn"
            data-autonomous-modal-sign-btn
            disabled={signingBusy || !session.connected}
            onclick={() => void retryLinkedSigning()}
          >
            {#if signingBusy}
              <LoaderCircle size={12} class="spin" />
            {:else}
              <RotateCcw size={12} />
            {/if}
            <span>{t("autonomous.signing.signOne")}</span>
          </button>
        </div>
      {/if}
      <div
        class="mini-chat-body"
        bind:this={chatViewport}
        onscroll={handleMiniChatScroll}
      >
        {#if miniChat?.loading && visibleMessages.length === 0}
          <div class="chat-status-row">
            <LoaderCircle size={13} class="spin" />
            <span>{t("autonomous.chat.connecting")}</span>
          </div>
        {:else}
          {#each visibleMessages as msg (msg.id)}
            <div
              class="chat-bubble"
              class:is-user={msg.sender.type === "user"}
              class:is-assistant={msg.sender.type !== "user"}
            >
              {#if msg.quote?.source.type === "autonomous_item"}
                <AutonomousCardQuote text={msg.quote.text} {session} />
              {/if}
              <Markdown
                text={msg.content}
                mode={msg.sender.type === "user" ? "user" : "document"}
                rich={msg.sender.type !== "user"}
                workspace={liveItem?.workspace ?? undefined}
                onSelectChoice={msg.sender.type !== "user" ? applyInlineChoice : undefined}
              />
            </div>
          {/each}

          {#if fallbackAssistantResult}
            <div class="chat-bubble is-assistant">
              <Markdown
                text={fallbackAssistantResult}
                rich
                workspace={liveItem?.workspace ?? undefined}
                onSelectChoice={applyInlineChoice}
              />
            </div>
          {/if}

          {#if liveGeneration?.text}
            <div class="chat-bubble is-assistant is-streaming">
              <Markdown
                text={liveGeneration.text}
                rich
                workspace={liveItem?.workspace ?? undefined}
              />
            </div>
          {:else if isAssistantThinking}
            <div class="chat-status-row">
              <span class="thinking-dot" aria-hidden="true"></span>
              <span>{t("autonomous.chat.thinking")}</span>
            </div>
          {:else if visibleMessages.length === 0 && !fallbackAssistantResult && !liveItem?.summary}
            <div class="chat-empty">{t("autonomous.chat.empty")}</div>
          {/if}
        {/if}

        {#if pendingSummary}
          <div class="chat-bubble is-assistant">
            <Markdown
              text={pendingSummary}
              rich
              workspace={openQuestion?.workspace ?? undefined}
              onSelectChoice={applyInlineChoice}
            />
          </div>
        {/if}

        {#if noLongerActive}
          <div class="card-ended" role="status">{t("autonomous.card.closed")}</div>
        {:else if actionError || miniChat?.error}
          <div class="chat-error" role="alert">{actionError || miniChat?.error}</div>
        {/if}
      </div>

      <footer class="mini-chat-foot">
        {#if openQuestion && openQuestion.quick_replies.length > 0}
          <div class="quick-replies">
            {#each openQuestion.quick_replies as reply (reply)}
              <button
                type="button"
                class="quick-chip"
                disabled={busy || Boolean(miniChat?.sending)}
                onclick={() => void sendChat(reply)}
              >
                {reply}
              </button>
            {/each}
          </div>
        {/if}
        <form
          class="mini-chat-form"
          onsubmit={(event) => {
            event.preventDefault();
            void sendChat();
          }}
        >
          <textarea
            use:protectComposition
            bind:this={chatInput}
            class="mini-chat-input"
            rows="1"
            bind:value={inputText}
            readonly={noLongerActive}
            placeholder={t("autonomous.chat.placeholder")}
            disabled={busy || Boolean(miniChat?.sending) || !session.connected}
            onkeydown={handleInputKeyDown}
          ></textarea>
          <button
            type="submit"
            class="primary mini-send-btn"
            aria-label={t("autonomous.action.send")}
            title={t("autonomous.action.send")}
            disabled={!inputText.trim() || noLongerActive || busy || Boolean(miniChat?.sending) || !session.connected}
          >
            {#if busy || miniChat?.sending}
              <LoaderCircle size={14} class="spin" />
            {:else}
              <ArrowUp size={15} />
            {/if}
          </button>
        </form>
      </footer>
    {:else if liveItem}
      <div class="auto-modal-body">
        {#if liveItem.kind === "preview"}
          <div class="preview-stage">
            {#if artifactLoading}
              <div class="preview-placeholder">
                <LoaderCircle size={16} class="spin" />
                <span>{t("autonomous.preview.loading")}</span>
              </div>
            {:else if artifactError}
              <div class="preview-placeholder is-error">{artifactError}</div>
            {:else if bridgedPreviewHtml}
              {#key liveItem.id}
                <iframe
                  bind:this={previewFrame}
                  class="preview-frame"
                  sandbox="allow-scripts"
                  referrerpolicy="no-referrer"
                  title={t("autonomous.preview.frameTitle", { title: liveItem.title })}
                  srcdoc={bridgedPreviewHtml}
                ></iframe>
              {/key}
            {/if}
          </div>
        {/if}

        {#if liveItem.summary}
          <div class="item-summary">
            <Markdown text={liveItem.summary} workspace={liveItem.workspace ?? undefined} />
          </div>
        {/if}

        {#if liveItem.workspace || liveItem.commit_sha || linkedPendingSigning}
          <div class="item-meta">
            {#if liveItem.workspace}
              <span class="meta-item" title={liveItem.workspace}>
                {workspaceShortName(liveItem.workspace)}
              </span>
            {/if}
            {#if liveItem.commit_sha}
              {@const sha = liveItem.commit_sha}
              {@const shortHash = resolvedItemCommit?.short_hash || sha.slice(0, 8)}
              <button
                type="button"
                class="entity-chip entity-chip-commit entity-chip-compact meta-commit-btn"
                title={t("markdown.commitBadgeTooltip", { hash: shortHash })}
                data-commit-hash={shortHash}
                data-copied={copiedCommit ? "1" : undefined}
                onclick={() => void copyItemCommitSha(sha, shortHash)}
              >
                {itemCommitSubject || shortHash}
              </button>
            {/if}
            {#if linkedPendingSigning}
              <div
                class="meta-signing-group"
                data-autonomous-modal-signing={linkedPendingSigning.task_id}
              >
                <span
                  class="meta-signing-badge"
                  title={linkedPendingSigning.detail || t("autonomous.signing.title")}
                >
                  <KeyRound size={12} />
                  <span>{t("autonomous.modal.pendingSigningBadge")}</span>
                </span>
                <button
                  type="button"
                  class="primary sm meta-signing-btn"
                  data-autonomous-modal-sign-btn
                  disabled={signingBusy || !session.connected}
                  onclick={() => void retryLinkedSigning()}
                >
                  {#if signingBusy}
                    <LoaderCircle size={12} class="spin" />
                  {:else}
                    <RotateCcw size={12} />
                  {/if}
                  <span>{t("autonomous.signing.signOne")}</span>
                </button>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      <footer class="auto-modal-foot" class:has-decision={supportsDecisionBar}>
        {#if noLongerActive}
          <div class="card-ended" role="status">{t("autonomous.card.closed")}</div>
        {:else if actionError}
          <div class="chat-error" role="alert">{actionError}</div>
        {/if}
        {#if supportsDecisionBar && (quickReplies.length > 0 || showIframeSelectionPill)}
          <div
            class="decision-options"
            role="group"
            aria-label={t("autonomous.preview.optionsLabel")}
          >
            {#each quickReplies as reply (reply)}
              {@const selected =
                matchedQuickReply === reply || selectedChoice?.choice === reply}
              <button
                type="button"
                class="choice-chip"
                class:is-selected={selected}
                aria-pressed={selected}
                disabled={busy || noLongerActive}
                onclick={() => toggleChoiceChip(reply)}
              >
                {#if selected}
                  <Check size={12} aria-hidden="true" />
                {/if}
                <span>{reply}</span>
              </button>
            {/each}

            {#if showIframeSelectionPill && selectedChoice}
              <div
                class="selected-choice-pill"
                data-selected-choice={selectedChoice.choice}
                title={selectedChoice.detail
                  ? `${selectedChoice.choice}\n${selectedChoice.detail}`
                  : selectedChoice.choice}
              >
                <Check size={12} aria-hidden="true" />
                <span class="selected-choice-text">
                  {t("autonomous.preview.selectedLabel", { choice: selectedChoice.choice })}
                </span>
                <button
                  type="button"
                  class="selected-choice-clear"
                  aria-label={t("autonomous.preview.clearSelection")}
                  title={t("autonomous.preview.clearSelection")}
                  disabled={busy || noLongerActive}
                  onclick={clearSelectedChoice}
                >
                  <X size={11} />
                </button>
              </div>
            {/if}
          </div>
        {/if}

        <div class="foot-bar">
          {#if liveItem.kind === "done"}
            {#if liveItem.commit_sha}
              <button
                type="button"
                class="danger sm"
                disabled={busy || noLongerActive}
                onclick={() => void finishCard("revert")}
              >
                <RotateCcw size={13} />
                <span>{t("autonomous.action.revert")}</span>
              </button>
            {:else}
              <span></span>
            {/if}
          {:else}
            <button
              type="button"
              class="ghost sm"
              disabled={busy || noLongerActive}
              onclick={() => void finishCard("dismiss")}
            >
              {t("autonomous.action.dismiss")}
            </button>
          {/if}

          {#if supportsDecisionBar}
            <input
              use:protectComposition
              type="text"
              class="decision-note-input"
              bind:value={decisionNote}
              readonly={noLongerActive}
              placeholder={decisionPlaceholder}
              aria-label={decisionPlaceholder}
              disabled={busy || !session.connected}
              onkeydown={handleDecisionKeyDown}
            />
          {/if}

          <div class="foot-right">
            {#if liveItem.kind === "preview"}
              <button
                type="button"
                class="primary sm"
                disabled={busy || noLongerActive || !session.connected}
                title={submissionPreview || t("autonomous.action.accept")}
                onclick={() => void handleDecisionSubmit()}
              >
                {#if busy}
                  <LoaderCircle size={13} class="spin" />
                {:else if hasCustomNoteOnly}
                  <ArrowUp size={14} />
                {:else}
                  <Check size={14} />
                {/if}
                <span>
                  {effectiveChoice
                    ? t("autonomous.action.acceptSelected")
                    : hasCustomNoteOnly
                      ? t("autonomous.action.send")
                      : t("autonomous.action.accept")}
                </span>
              </button>
            {:else if liveItem.kind === "topic"}
              <button
                type="button"
                class="primary sm"
                disabled={busy || noLongerActive || (Boolean(submissionPreview) && !session.connected)}
                title={submissionPreview || t("autonomous.action.open")}
                onclick={() => void handleDecisionSubmit()}
              >
                {#if busy}
                  <LoaderCircle size={13} class="spin" />
                {:else if submissionPreview}
                  <ArrowUp size={14} />
                {:else}
                  <ArrowUpRight size={13} />
                {/if}
                <span>
                  {submissionPreview
                    ? t("autonomous.action.send")
                    : t("autonomous.action.open")}
                </span>
              </button>
            {:else if liveItem.kind === "done"}
              {#if liveItem.task_id}
                <button
                  type="button"
                  class="ghost sm"
                  disabled={busy}
                  onclick={() => void handleOpenItem()}
                >
                  <ArrowUpRight size={13} />
                  <span>{t("autonomous.action.open")}</span>
                </button>
              {/if}
              <button
                type="button"
                class="primary sm"
                disabled={busy || noLongerActive}
                onclick={() => void finishCard("accept")}
              >
                {#if busy}
                  <LoaderCircle size={13} class="spin" />
                {:else}
                  <Check size={14} />
                {/if}
                <span>{t("autonomous.action.acknowledge")}</span>
              </button>
            {:else if liveItem.task_id}
              <button
                type="button"
                class="primary sm"
                disabled={busy}
                onclick={() => void handleOpenItem()}
              >
                <ArrowUpRight size={13} />
                <span>{t("autonomous.action.open")}</span>
              </button>
            {/if}
          </div>
        </div>
      </footer>
    {/if}
  </div>
</div>

<style>
  .auto-modal-backdrop {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: grid;
    place-items: center;
    padding: 20px;
    background: rgba(0, 0, 0, 0.42);
    backdrop-filter: blur(6px);
    -webkit-backdrop-filter: blur(6px);
    animation: modal-fade-in 0.16s ease-out;
  }

  .auto-modal {
    width: min(540px, 94vw);
    max-height: min(82vh, 680px);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    border-radius: var(--radius-xl);
    background: var(--bg-glass);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-lg);
    backdrop-filter: blur(20px);
    -webkit-backdrop-filter: blur(20px);
    animation: modal-rise-in 0.18s cubic-bezier(0.2, 0.8, 0.2, 1);
  }

  .auto-modal.is-preview {
    width: min(880px, 94vw);
    max-height: min(88vh, 800px);
  }

  .auto-modal.is-chat {
    width: min(560px, 94vw);
    height: min(76vh, 600px);
  }

  .auto-modal-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 13px 16px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .auto-modal-title-group {
    display: flex;
    align-items: center;
    gap: 9px;
    min-width: 0;
  }

  .auto-modal-title-group h2 {
    font-size: 14.5px;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .auto-modal-head-actions {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .modal-nav {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    margin-right: 4px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .modal-nav-btn {
    width: 24px;
    height: 24px;
    border-radius: 50%;
  }

  .modal-nav-count {
    font-size: 11.5px;
    font-weight: 560;
    color: var(--text-secondary);
    padding: 0 5px;
    user-select: none;
  }

  .kind-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex-shrink: 0;
    background: var(--text-muted);
  }
  .kind-dot.kind-ask {
    background: var(--status-warn);
  }
  .kind-dot.kind-preview {
    background: var(--status-info);
  }
  .kind-dot.kind-topic {
    background: var(--status-director);
  }
  .kind-dot.kind-done {
    background: var(--status-success);
  }

  .meta-pill {
    font-size: 11.5px;
    color: var(--text-muted);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-pill);
    padding: 2px 8px;
    flex-shrink: 0;
  }

  /* Preview & Item Body */
  .auto-modal-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .preview-stage {
    width: 100%;
    height: min(52vh, 460px);
    min-height: 260px;
    border-radius: var(--radius-md);
    border: 1px solid var(--border-subtle);
    background: var(--bg-canvas);
    overflow: hidden;
    display: flex;
  }

  .preview-frame {
    width: 100%;
    height: 100%;
    border: 0;
    background: transparent;
  }

  .preview-placeholder {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    color: var(--text-muted);
    font-size: 13px;
  }

  .preview-placeholder.is-error {
    color: var(--status-danger);
  }

  .item-summary {
    font-size: 13.5px;
    line-height: 1.6;
    color: var(--text-secondary);
  }

  .item-meta {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 10px;
    font-size: 12px;
    color: var(--text-muted);
  }

  .modal-copy-btn.is-copied {
    color: var(--status-success);
  }

  .modal-signing-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px;
    padding: 8px 16px;
    border-bottom: 1px solid var(--border-subtle);
    background: color-mix(in srgb, var(--status-warn) 8%, var(--bg-surface-2));
    flex-shrink: 0;
  }

  .meta-signing-group {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin-left: auto;
  }

  .meta-signing-badge {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 8px;
    border-radius: var(--radius-pill);
    background: color-mix(in srgb, var(--status-warn) 14%, transparent);
    border: 1px solid color-mix(in srgb, var(--status-warn) 32%, transparent);
    color: var(--status-warn);
    font-size: 11.5px;
    font-weight: 560;
    line-height: 1.4;
  }

  .meta-signing-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 3px 9px;
    font-size: 11.5px;
    white-space: nowrap;
  }

  .meta-sha {
    padding: 1px 6px;
    border-radius: var(--radius-xs);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    font-size: 11.5px;
  }

  .auto-modal-foot {
    display: flex;
    flex-direction: column;
    gap: 9px;
    padding: 11px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .decision-options {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }

  .choice-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 100%;
    padding: 4px 11px;
    border-radius: var(--radius-pill);
    font-size: 12px;
    line-height: 1.35;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    color: var(--text-primary);
    transition: border-color 0.14s ease, background 0.14s ease, color 0.14s ease;
  }

  .choice-chip:hover:not(:disabled) {
    border-color: var(--border-strong);
    background: var(--bg-elevated);
  }

  .choice-chip.is-selected {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 520;
  }

  .selected-choice-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 100%;
    padding: 4px 6px 4px 10px;
    border-radius: var(--radius-pill);
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
    color: var(--text-primary);
    font-size: 12px;
    line-height: 1.35;
  }

  .selected-choice-text {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .selected-choice-clear {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 18px;
    height: 18px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: transparent;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .selected-choice-clear:hover:not(:disabled) {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .foot-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }

  .decision-note-input {
    flex: 1;
    min-width: 0;
    height: 32px;
    padding: 0 11px;
    border-radius: var(--radius-md);
    font-size: 12.5px;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    color: var(--text-primary);
  }

  .decision-note-input:focus {
    border-color: var(--accent-border);
    outline: none;
  }

  .foot-right {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  @media (max-width: 600px) {
    .auto-modal-head {
      flex-wrap: wrap;
      row-gap: 6px;
      padding: 11px 12px;
    }

    .auto-modal-title-group {
      flex: 1 1 200px;
      flex-wrap: wrap;
      row-gap: 4px;
    }

    .foot-bar {
      flex-wrap: wrap;
    }

    .decision-note-input {
      order: -1;
      flex: 1 1 100%;
    }
  }

  /* Mini-Chat Mode */
  .mini-chat-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .chat-bubble {
    max-width: 88%;
    padding: 9px 13px;
    border-radius: var(--radius-md);
    font-size: 13.5px;
    line-height: 1.55;
    word-break: break-word;
  }

  .chat-bubble.is-assistant {
    align-self: flex-start;
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-primary);
  }

  .chat-bubble.is-user {
    align-self: flex-end;
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
    color: var(--text-primary);
  }

  .chat-bubble.is-streaming {
    border-color: var(--border);
  }

  .chat-status-row {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-size: 12.5px;
    color: var(--text-muted);
    padding: 4px 2px;
  }

  .thinking-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--status-running);
    animation: pulse-dot 1.3s ease-in-out infinite;
  }

  .chat-empty {
    margin: auto 0;
    text-align: center;
    color: var(--text-muted);
    font-size: 13px;
    padding: 18px 8px;
  }

  .card-ended {
    color: var(--text-muted);
    font-size: 13px;
  }

  .chat-error {
    overflow: auto;
    max-height: 6em;
    overflow-wrap: anywhere;
    font-size: 12.5px;
    color: var(--status-danger);
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--status-danger-soft);
  }

  .mini-chat-foot {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 14px 12px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .quick-replies {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .quick-chip {
    padding: 5px 11px;
    border-radius: var(--radius-pill);
    font-size: 12px;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    color: var(--text-primary);
  }

  .quick-chip:hover:not(:disabled) {
    border-color: var(--border-strong);
    background: var(--bg-elevated);
  }

  .mini-chat-form {
    display: flex;
    align-items: flex-end;
    gap: 8px;
  }

  .mini-chat-input {
    flex: 1;
    min-height: 36px;
    max-height: 112px;
    resize: none;
    padding: 7px 11px;
    font-size: 13.5px;
    line-height: 1.45;
    border-radius: var(--radius-md);
  }

  .mini-send-btn {
    width: 34px;
    height: 34px;
    padding: 0;
    border-radius: 10px;
    flex-shrink: 0;
  }

  @keyframes modal-fade-in {
    from {
      opacity: 0;
    }
    to {
      opacity: 1;
    }
  }

  @keyframes modal-rise-in {
    from {
      opacity: 0;
      transform: translateY(8px) scale(0.985);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }

  @keyframes pulse-dot {
    0%,
    100% {
      opacity: 0.4;
      transform: scale(0.88);
    }
    50% {
      opacity: 1;
      transform: scale(1.1);
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .auto-modal-backdrop,
    .auto-modal,
    .thinking-dot {
      animation: none;
    }
  }
</style>
