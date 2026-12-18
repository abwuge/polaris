<script lang="ts">
  import { tick, untrack } from "svelte";
  import {
    ArrowUp,
    ArrowUpRight,
    Check,
    LoaderCircle,
    RotateCcw,
    X,
  } from "@lucide/svelte";
  import type { AutonomousItem } from "../lib/protocol/generated";
  import { assistantMainMessages, rootAssistant } from "../lib/chat";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import { workspaceShortName } from "../lib/sidebar-tasks";
  import Markdown from "./Markdown.svelte";

  export type AutonomousModalTarget =
    | { mode: "onboarding"; taskId: string }
    | { mode: "item"; item: AutonomousItem };

  let {
    session,
    target,
    onClose,
    onOpen,
  }: {
    session: Session;
    target: AutonomousModalTarget;
    onClose: () => void;
    onOpen: (id: string) => void;
  } = $props();

  const MAX_PREVIEW_BYTES = 8 * 1024 * 1024;

  let busy = $state(false);
  let inputText = $state("");
  let overrideTaskId = $state<string | null>(null);
  let handedOff = false;
  let chatViewport = $state<HTMLDivElement>();
  let chatInput = $state<HTMLTextAreaElement>();

  let artifactHtml = $state<string | null>(null);
  let artifactLoading = $state(false);
  let artifactError = $state("");

  const liveItem = $derived.by(() => {
    if (target.mode !== "item") return null;
    return session.autonomous?.items.find((item) => item.id === target.item.id) ?? target.item;
  });

  const isChatMode = $derived(
    target.mode === "onboarding" || liveItem?.kind === "ask",
  );

  const isPreviewMode = $derived(liveItem?.kind === "preview");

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

  const visibleMessages = $derived.by(() => {
    if (!miniChat) return [];
    const main = assistantMainMessages(miniChat.messages, assistantNode?.id);
    return main.filter(
      (msg) =>
        (msg.kind === "message" || msg.kind === "reply" || msg.kind === "delivery") &&
        Boolean(msg.content.trim()),
    );
  });

  const fallbackAssistantResult = $derived(
    assistantNode?.status === "succeeded" &&
      assistantNode.result.trim() &&
      !visibleMessages.some((m) => m.sender.type === "role")
      ? assistantNode.result.trim()
      : "",
  );

  const liveGeneration = $derived.by(() => {
    if (!miniChat) return undefined;
    if (assistantNode) return miniChat.generations.get(assistantNode.id);
    for (const gen of miniChat.generations.values()) return gen;
    return undefined;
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

  $effect(() => {
    target;
    overrideTaskId = null;
    inputText = "";
    busy = false;
    handedOff = false;
  });

  $effect(() => {
    if (!isChatMode || !activeTaskId) return;
    const taskId = activeTaskId;
    untrack(() => session.openMiniChat(taskId));
    return () => {
      if (!handedOff) untrack(() => session.closeMiniChat(taskId));
    };
  });

  $effect(() => {
    if (!isChatMode) return;
    visibleMessages.length;
    liveGeneration?.text;
    liveGeneration?.status;
    fallbackAssistantResult;
    void tick().then(() => {
      if (chatViewport) chatViewport.scrollTop = chatViewport.scrollHeight;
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

  async function sendChat(textOverride?: string): Promise<void> {
    const text = (textOverride ?? inputText).trim();
    if (!text || busy || miniChat?.sending) return;
    if (!textOverride) inputText = "";
    busy = true;
    try {
      if (activeTaskId) {
        await session.sendMiniChatMessage(activeTaskId, text);
      } else if (liveItem) {
        const started = await session.actOnAutonomousItem(liveItem.id, "reply", text);
        if (started) overrideTaskId = started;
      }
    } finally {
      busy = false;
      void tick().then(() => chatInput?.focus());
    }
  }

  async function sendQuickReply(reply: string): Promise<void> {
    if (!liveItem || busy || miniChat?.sending) return;
    busy = true;
    try {
      const started = await session.actOnAutonomousItem(liveItem.id, "reply", reply);
      if (started) {
        overrideTaskId = started;
      } else if (!activeTaskId) {
        onClose();
      }
    } finally {
      busy = false;
    }
  }

  async function handleAccept(): Promise<void> {
    if (!liveItem || busy) return;
    busy = true;
    try {
      const started = await session.actOnAutonomousItem(
        liveItem.id,
        "accept",
        undefined,
        crypto.randomUUID(),
      );
      onClose();
      if (started) onOpen(started);
    } finally {
      busy = false;
    }
  }

  async function handleOpenItem(): Promise<void> {
    if (!liveItem || busy) return;
    if (liveItem.task_id) {
      openFullTask(liveItem.task_id);
      return;
    }
    busy = true;
    try {
      const started = await session.actOnAutonomousItem(
        liveItem.id,
        "open",
        undefined,
        crypto.randomUUID(),
      );
      onClose();
      if (started) onOpen(started);
    } finally {
      busy = false;
    }
  }

  async function handleRevert(): Promise<void> {
    if (!liveItem || busy) return;
    busy = true;
    try {
      await session.actOnAutonomousItem(liveItem.id, "revert");
      onClose();
    } finally {
      busy = false;
    }
  }

  async function handleDismiss(): Promise<void> {
    if (!liveItem || busy) return;
    busy = true;
    try {
      await session.actOnAutonomousItem(liveItem.id, "dismiss");
      onClose();
    } finally {
      busy = false;
    }
  }

  function handleWindowKeyDown(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }

  function handleInputKeyDown(event: KeyboardEvent): void {
    if (event.isComposing || event.keyCode === 229) return;
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void sendChat();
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
        {#if liveItem?.cost_summary}
          <span class="meta-pill tabular">{liveItem.cost_summary}</span>
        {/if}
      </div>
      <div class="auto-modal-head-actions">
        {#if isChatMode && activeTaskId}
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
      <div class="mini-chat-body" bind:this={chatViewport}>
        {#if liveItem?.summary && visibleMessages.length === 0 && !liveGeneration?.text}
          <div class="chat-bubble is-assistant">
            <Markdown text={liveItem.summary} />
          </div>
        {/if}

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
              <Markdown text={msg.content} mode={msg.sender.type === "user" ? "user" : "document"} />
            </div>
          {/each}

          {#if fallbackAssistantResult}
            <div class="chat-bubble is-assistant">
              <Markdown text={fallbackAssistantResult} />
            </div>
          {/if}

          {#if liveGeneration?.text}
            <div class="chat-bubble is-assistant is-streaming">
              <Markdown text={liveGeneration.text} />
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

        {#if miniChat?.error}
          <div class="chat-error" role="alert">{miniChat.error}</div>
        {/if}
      </div>

      <footer class="mini-chat-foot">
        {#if liveItem && liveItem.quick_replies.length > 0 && visibleMessages.every((m) => m.sender.type !== "user")}
          <div class="quick-replies">
            {#each liveItem.quick_replies as reply (reply)}
              <button
                type="button"
                class="quick-chip"
                disabled={busy || Boolean(miniChat?.sending)}
                onclick={() => void sendQuickReply(reply)}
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
            bind:this={chatInput}
            class="mini-chat-input"
            rows="1"
            bind:value={inputText}
            placeholder={t("autonomous.chat.placeholder")}
            disabled={busy || Boolean(miniChat?.sending) || !session.connected}
            onkeydown={handleInputKeyDown}
          ></textarea>
          <button
            type="submit"
            class="primary mini-send-btn"
            aria-label={t("autonomous.action.send")}
            title={t("autonomous.action.send")}
            disabled={!inputText.trim() || busy || Boolean(miniChat?.sending) || !session.connected}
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
            {:else if resolvedPreviewHtml}
              <iframe
                class="preview-frame"
                sandbox="allow-scripts"
                title={t("autonomous.preview.frameTitle", { title: liveItem.title })}
                srcdoc={resolvedPreviewHtml}
              ></iframe>
            {/if}
          </div>
        {/if}

        {#if liveItem.summary}
          <div class="item-summary">
            <Markdown text={liveItem.summary} />
          </div>
        {/if}

        {#if liveItem.workspace || liveItem.commit_sha}
          <div class="item-meta">
            {#if liveItem.workspace}
              <span class="meta-item" title={liveItem.workspace}>
                {workspaceShortName(liveItem.workspace)}
              </span>
            {/if}
            {#if liveItem.commit_sha}
              <code class="meta-sha" title={liveItem.commit_sha}>
                {liveItem.commit_sha.slice(0, 8)}
              </code>
            {/if}
          </div>
        {/if}
      </div>

      <footer class="auto-modal-foot">
        <button
          type="button"
          class="ghost sm"
          disabled={busy}
          onclick={() => void handleDismiss()}
        >
          {t("autonomous.action.dismiss")}
        </button>

        <div class="foot-right">
          {#if liveItem.kind === "done" && liveItem.commit_sha}
            <button
              type="button"
              class="danger sm"
              disabled={busy}
              onclick={() => void handleRevert()}
            >
              <RotateCcw size={13} />
              <span>{t("autonomous.action.revert")}</span>
            </button>
          {/if}

          {#if liveItem.kind === "preview"}
            {#if liveItem.task_id}
              <button
                type="button"
                class="sm"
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
              disabled={busy}
              onclick={() => void handleAccept()}
            >
              <Check size={14} />
              <span>{t("autonomous.action.accept")}</span>
            </button>
          {:else if liveItem.kind === "topic"}
            <button
              type="button"
              class="primary sm"
              disabled={busy}
              onclick={() => void handleOpenItem()}
            >
              <ArrowUpRight size={13} />
              <span>{t("autonomous.action.open")}</span>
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

  .meta-sha {
    padding: 1px 6px;
    border-radius: var(--radius-xs);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    font-size: 11.5px;
  }

  .auto-modal-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 12px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .foot-right {
    display: flex;
    align-items: center;
    gap: 8px;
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

  .chat-error {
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
