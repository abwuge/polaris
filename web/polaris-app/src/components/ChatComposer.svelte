<script lang="ts">
  import { protectComposition } from "../lib/composition";
  import { tick } from "svelte";
  import {
    Send,
    Square,
    X,
    AtSign,
    Megaphone,
    Compass,
    Layers,
    Link2,
    Paperclip,
    ShieldCheck,
    Terminal,
    Maximize2,
    Minimize2,
    RotateCcw,
    Eraser,
    Search,
    ListTree,
    Download,
    Brain,
    CheckSquare,
    Plus,
  } from "@lucide/svelte";
  import type {
    AgentId,
    AgentNode,
    ChatQuote,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { memberLabel } from "../lib/chat";
  import {
    SLASH_COMMANDS,
    computeDraftMetrics,
    detectSlashTrigger,
    filterSlashCommands,
    stepMessageHistory,
    stripSlashTrigger,
    type HistoryNavigationState,
    type LocalizedSlashCommand,
    type SlashCommandId,
    type SlashTriggerMatch,
  } from "../lib/chat-interaction";
  import {
    followConversationLink,
    formatDocumentEntitiesPlainText,
    pastedConversationLink,
  } from "../lib/conversation-link";
  import { agentStatusLabel, t } from "../lib/i18n";
  import { ClipboardImages, hasDraggedFiles } from "../lib/clipboard-images.svelte";
  import { extractUserConversationLinks } from "../lib/user-markdown";
  import ImagePreviews from "./ImagePreviews.svelte";
  import PendingFiles from "./PendingFiles.svelte";
  import RuntimeModelMenu from "./RuntimeModelMenu.svelte";

  type MentionOption = {
    id: AgentId | "__all__";
    label: string;
    role: AgentNode["role"] | "all";
    statusLabel: string;
    summary: string;
  };

  type UndoDraftState = {
    text: string;
    reason: "clear" | "replace";
  };

  let {
    session,
    taskId = "",
    mode,
    role = null,
    failedTask = false,
    busy = false,
    resending = "",
    canStop = false,
    stopping = false,
    onStop,
    canToggleMemory = false,
    sentHistory = [],
    onSlashCommand,
    draft = $bindable(""),
    draftQuote = $bindable<ChatQuote | null>(null),
    quoteSender = "",
    recipients = $bindable<AgentId[]>([]),
    broadcast = $bindable(false),
    clipboard,
    onsubmit,
  }: {
    session: Session;
    taskId?: string;
    mode: "assistant" | "group" | "dm";
    role?: AgentId | null;
    failedTask?: boolean;
    busy?: boolean;
    resending?: string;
    canStop?: boolean;
    stopping?: boolean;
    onStop?: () => Promise<void> | void;
    canToggleMemory?: boolean;
    sentHistory?: string[];
    onSlashCommand?: (command: Exclude<SlashCommandId, "clear" | "stop">) => void;
    draft: string;
    draftQuote: ChatQuote | null;
    quoteSender?: string;
    recipients: AgentId[];
    broadcast: boolean;
    clipboard: ClipboardImages;
    onsubmit: (confirmed?: boolean) => Promise<void>;
  } = $props();

  let composer = $state<HTMLTextAreaElement>();
  let fileInput = $state<HTMLInputElement>();
  let dragDepth = $state(0);
  let dialog: HTMLDialogElement;
  let confirmInput = $state<HTMLInputElement>();
  let confirmation = $state("");
  const draggingFiles = $derived(dragDepth > 0 && !busy);

  let isComposing = $state(false);
  let expanded = $state(false);
  let historyState = $state<HistoryNavigationState>({ index: -1, stashedDraft: "" });
  let undoState = $state<UndoDraftState | null>(null);
  let undoTimer: number | null = null;

  let mentionOpen = $state(false);
  let mentionQuery = $state("");
  let mentionIndex = $state(0);
  let mentionTriggerAt = $state<number | null>(null);

  let slashMatch = $state<SlashTriggerMatch | null>(null);
  let slashIndex = $state(0);
  let slashDismissedSignature = $state<string | null>(null);

  const taskRoles = $derived(session.agents.map((n) => n.id));
  const roleName = (id: AgentId) => memberLabel(session.agents, id);

  const mentionOptions = $derived.by((): MentionOption[] => {
    if (mode !== "group" || taskRoles.length === 0) return [];
    const latestSummary = (id: AgentId) => {
      const ev = session.events
        .filter((e) => e.agent_id === id && e.kind.type === "role_activity")
        .at(-1);
      if (ev?.kind.type === "role_activity" && ev.kind.summary) return ev.kind.summary;
      return session.agents.find((n) => n.id === id)?.result || "";
    };
    const items: MentionOption[] = [
      ...session.agents.map((node) => ({
        id: node.id,
        label: roleName(node.id),
        role: node.role,
        statusLabel: agentStatusLabel(node.status, node.wait_reason),
        summary: latestSummary(node.id),
      })),
      {
        id: "__all__",
        label: t("composer.allMembers"),
        role: "all",
        statusLabel: t("composer.broadcast"),
        summary: t("composer.broadcastSummary"),
      },
    ];
    const q = mentionQuery.trim().toLowerCase();
    if (!q) return items;
    return items.filter(
      (item) =>
        item.label.toLowerCase().includes(q) ||
        item.summary.toLowerCase().includes(q),
    );
  });

  const hasDraftContent = $derived(
    Boolean(draft.trim() || clipboard.hasAny),
  );

  const canSend = $derived(
    session.connected &&
      !session.updating &&
      hasDraftContent &&
      !clipboard.reading &&
      !busy &&
      !resending,
  );

  const showStop = $derived(
    Boolean(
      canStop &&
        onStop &&
        !busy &&
        !resending,
    ),
  );

  const draftMetrics = $derived(computeDraftMetrics(draft));

  const localizedSlashCommands = $derived.by((): LocalizedSlashCommand[] =>
    SLASH_COMMANDS.map((spec) => ({
      ...spec,
      label: t(`composer.slash.${spec.id}.label`),
      description: t(`composer.slash.${spec.id}.desc`),
      keywords: t(`composer.slash.${spec.id}.keywords`),
    })),
  );

  const slashOpen = $derived(
    Boolean(
      slashMatch &&
        !mentionOpen &&
        !isComposing &&
        slashDismissedSignature !== `${slashMatch.start}:${slashMatch.end}:${slashMatch.query}`,
    ),
  );

  const slashOptions = $derived.by((): LocalizedSlashCommand[] => {
    if (!slashOpen || !slashMatch) return [];
    return filterSlashCommands(localizedSlashCommands, slashMatch.query, {
      canStop: showStop,
      canToggleMemory,
    });
  });

  $effect(() => {
    if (mentionIndex >= mentionOptions.length) {
      mentionIndex = Math.max(0, mentionOptions.length - 1);
    }
  });

  $effect(() => {
    if (slashIndex >= slashOptions.length) {
      slashIndex = Math.max(0, slashOptions.length - 1);
    }
  });

  $effect(() => {
    taskId;
    historyState = { index: -1, stashedDraft: "" };
    slashMatch = null;
    slashDismissedSignature = null;
  });

  $effect(() => {
    return () => {
      if (undoTimer !== null) {
        window.clearTimeout(undoTimer);
        undoTimer = null;
      }
    };
  });

  function clearUndoTimer(): void {
    if (undoTimer !== null) {
      window.clearTimeout(undoTimer);
      undoTimer = null;
    }
  }

  function armUndo(text: string, reason: "clear" | "replace"): void {
    clearUndoTimer();
    undoState = { text, reason };
    undoTimer = window.setTimeout(() => {
      undoState = null;
      undoTimer = null;
    }, 8000);
  }

  function dismissUndo(): void {
    clearUndoTimer();
    undoState = null;
  }

  export function focus(): void {
    composer?.focus();
  }

  export function focusToEnd(): void {
    void tick().then(() => {
      if (!composer) return;
      composer.focus();
      const end = composer.value.length;
      composer.setSelectionRange(end, end);
      composer.scrollTop = composer.scrollHeight;
    });
  }

  export function loadTextForEdit(text: string): void {
    if (busy) return;
    if (draft.trim() && draft !== text) {
      armUndo(draft, "replace");
    } else {
      dismissUndo();
    }
    historyState = { index: -1, stashedDraft: "" };
    slashMatch = null;
    slashDismissedSignature = null;
    draft = text;
    focusToEnd();
  }

  function clearDraftWithUndo(): void {
    if (!draft || busy) return;
    const previous = draft;
    draft = "";
    historyState = { index: -1, stashedDraft: "" };
    slashMatch = null;
    slashDismissedSignature = null;
    armUndo(previous, "clear");
    void tick().then(() => composer?.focus());
  }

  function restoreUndoDraft(): void {
    if (!undoState || busy) return;
    const restored = undoState.text;
    dismissUndo();
    historyState = { index: -1, stashedDraft: "" };
    slashMatch = null;
    draft = restored;
    focusToEnd();
  }

  function autoResize(): void {
    if (!composer) return;
    if (expanded) {
      composer.style.height = "";
      return;
    }
    const box = composer.parentElement;
    const prevMinHeight = box?.style.minHeight ?? "";
    const prevBoxHeight = box?.getBoundingClientRect().height ?? 0;
    const savedScrollTop = composer.scrollTop;
    // Keep the outer composer box at its current height while collapsing the
    // textarea to "auto" for measurement, so the sibling .chat-stream viewport
    // never briefly expands and clamps its scrollTop back to the 1-line max.
    if (box && prevBoxHeight > 0) {
      box.style.minHeight = `${prevBoxHeight}px`;
    }
    try {
      composer.style.height = "auto";
      composer.style.height = `${Math.min(180, Math.max(42, composer.scrollHeight))}px`;
      composer.scrollTop = savedScrollTop;
    } finally {
      if (box) {
        box.style.minHeight = prevMinHeight;
      }
    }
  }

  $effect(() => {
    draft;
    expanded;
    void tick().then(autoResize);
  });

  function detectMentionTrigger(): void {
    if (mode !== "group" || !composer) {
      mentionOpen = false;
      return;
    }
    const cursor = composer.selectionStart ?? draft.length;
    const before = draft.slice(0, cursor);
    const match = before.match(/(?:^|\s)@([^\s@]{0,24})$/);
    if (match) {
      const nextQuery = match[1] ?? "";
      const nextTriggerAt = cursor - nextQuery.length - 1;
      const changed = !mentionOpen || mentionQuery !== nextQuery || mentionTriggerAt !== nextTriggerAt;
      mentionOpen = true;
      mentionQuery = nextQuery;
      mentionTriggerAt = nextTriggerAt;
      if (changed) mentionIndex = 0;
    } else if (mentionTriggerAt !== null) {
      mentionOpen = false;
      mentionQuery = "";
      mentionTriggerAt = null;
    }
  }

  function detectSlash(): void {
    if (!composer || isComposing || mentionOpen) {
      slashMatch = null;
      return;
    }
    const cursor = composer.selectionStart ?? draft.length;
    const match = detectSlashTrigger(draft, cursor);
    if (!match) {
      slashMatch = null;
      slashDismissedSignature = null;
      return;
    }
    const sig = `${match.start}:${match.end}:${match.query}`;
    if (slashDismissedSignature && slashDismissedSignature !== sig) {
      slashDismissedSignature = null;
    }
    const changed =
      !slashMatch || slashMatch.start !== match.start || slashMatch.query !== match.query;
    slashMatch = match;
    if (changed) slashIndex = 0;
  }

  function handleComposerInput(event: Event): void {
    if ((event as InputEvent).isComposing || isComposing) {
      slashMatch = null;
      return;
    }
    historyState = { index: -1, stashedDraft: "" };
    if (undoState && draft.length > 0) {
      dismissUndo();
    }
    detectMentionTrigger();
    detectSlash();
  }

  function runSlashCommand(cmd: LocalizedSlashCommand): void {
    const activeMatch = slashMatch;
    slashMatch = null;
    slashDismissedSignature = null;
    if (cmd.id === "clear") {
      clearDraftWithUndo();
      return;
    }
    if (activeMatch) {
      draft = stripSlashTrigger(draft, activeMatch);
    }
    if (cmd.id === "stop") {
      void onStop?.();
      return;
    }
    onSlashCommand?.(cmd.id);
  }

  function pickMention(id: AgentId | "__all__"): void {
    if (id === "__all__") {
      broadcast = true;
      recipients = [];
    } else {
      broadcast = false;
      if (!recipients.includes(id)) {
        const next = [...recipients, id];
        if (next.length === taskRoles.length && taskRoles.length > 0) {
          recipients = [];
          broadcast = true;
        } else {
          recipients = next;
        }
      }
    }
    if (mentionTriggerAt !== null && composer) {
      const cursor = composer.selectionStart ?? draft.length;
      draft = draft.slice(0, mentionTriggerAt) + draft.slice(cursor);
      const nextPos = mentionTriggerAt;
      void tick().then(() => {
        composer?.focus();
        composer?.setSelectionRange(nextPos, nextPos);
      });
    } else {
      composer?.focus();
    }
    mentionOpen = false;
    mentionQuery = "";
    mentionTriggerAt = null;
  }

  function removeRecipient(id: AgentId): void {
    recipients = recipients.filter((r) => r !== id);
  }

  function toggleMentionButton(): void {
    if (mentionOpen) {
      mentionOpen = false;
      mentionQuery = "";
      mentionTriggerAt = null;
    } else {
      mentionOpen = true;
      mentionQuery = "";
      mentionTriggerAt = null;
      mentionIndex = 0;
      slashMatch = null;
    }
  }

  async function requestSubmit(): Promise<void> {
    if (!canSend) return;
    slashMatch = null;
    historyState = { index: -1, stashedDraft: "" };
    dismissUndo();
    if (mode === "group" && broadcast) {
      confirmation = "";
      dialog.showModal();
      await tick();
      confirmInput?.focus();
      return;
    }
    await onsubmit(false);
  }

  function handleKeyDown(e: KeyboardEvent): void {
    if (mentionOpen && mentionOptions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        mentionIndex = (mentionIndex + 1) % mentionOptions.length;
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        mentionIndex = (mentionIndex - 1 + mentionOptions.length) % mentionOptions.length;
        return;
      }
      if (e.key === "Enter" || e.key === "Tab") {
        e.preventDefault();
        pickMention(mentionOptions[mentionIndex].id);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        mentionOpen = false;
        mentionQuery = "";
        mentionTriggerAt = null;
        return;
      }
    }

    if (slashOpen && slashOptions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        slashIndex = (slashIndex + 1) % slashOptions.length;
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        slashIndex = (slashIndex - 1 + slashOptions.length) % slashOptions.length;
        return;
      }
      if (e.key === "Enter" || e.key === "Tab") {
        e.preventDefault();
        runSlashCommand(slashOptions[slashIndex]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        if (slashMatch) {
          slashDismissedSignature = `${slashMatch.start}:${slashMatch.end}:${slashMatch.query}`;
        }
        slashMatch = null;
        return;
      }
    }

    if (
      (e.key === "ArrowUp" || e.key === "ArrowDown") &&
      !e.altKey &&
      !e.ctrlKey &&
      !e.metaKey &&
      !e.shiftKey &&
      !isComposing &&
      composer &&
      sentHistory.length > 0
    ) {
      const result = stepMessageHistory({
        direction: e.key === "ArrowUp" ? "up" : "down",
        draft,
        selectionStart: composer.selectionStart ?? draft.length,
        selectionEnd: composer.selectionEnd ?? draft.length,
        history: sentHistory,
        state: historyState,
      });
      if (result.handled) {
        e.preventDefault();
        historyState = result.nextState;
        draft = result.nextDraft;
        slashMatch = null;
        const placement = result.caretPlacement;
        void tick().then(() => {
          if (!composer) return;
          const pos = placement === "start" ? 0 : composer.value.length;
          composer.setSelectionRange(pos, pos);
        });
        return;
      }
    }

    if (e.key === "Enter" && (!e.shiftKey || e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      void requestSubmit();
    }
  }

  const placeholderText = $derived.by(() => {
    if (mode === "dm" && role) {
      return t("composer.placeholder.dm", { who: roleName(role) });
    }
    if (mode === "group") {
      return failedTask ? t("composer.placeholder.groupFailed") : t("composer.placeholder.group");
    }
    return failedTask ? t("composer.placeholder.assistantFailed") : t("composer.placeholder.assistant");
  });

  const draftLinks = $derived(
    extractUserConversationLinks(draft, window.location, (id) => session.conversationTitle(id)),
  );

  function handlePaste(event: ClipboardEvent): void {
    void clipboard.paste(event, busy);
    if (busy || event.defaultPrevented || !event.clipboardData) return;
    const link = pastedConversationLink(event.clipboardData, window.location);
    if (!link) return;
    event.preventDefault();
    const start = composer?.selectionStart ?? draft.length;
    const end = composer?.selectionEnd ?? start;
    draft = draft.slice(0, start) + link.href + draft.slice(end);
    const nextCaret = start + link.href.length;
    void tick().then(() => {
      composer?.focus();
      composer?.setSelectionRange(nextCaret, nextCaret);
    });
  }

  function handleFileInputChange(event: Event): void {
    const input = event.currentTarget as HTMLInputElement;
    if (input.files?.length) {
      void clipboard.addFiles(input.files, busy);
    }
    input.value = "";
  }

  function handleDragEnter(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    dragDepth += 1;
  }

  function handleDragOver(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = busy ? "none" : "copy";
    }
  }

  function handleDragLeave(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    dragDepth = Math.max(0, dragDepth - 1);
  }

  function handleDrop(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    event.stopPropagation();
    dragDepth = 0;
    void clipboard.drop(event, busy);
  }
</script>

<form
  class="chat-composer"
  ondragenter={handleDragEnter}
  ondragover={handleDragOver}
  ondragleave={handleDragLeave}
  ondrop={handleDrop}
  onsubmit={(e) => {
    e.preventDefault();
    void requestSubmit();
  }}
>
  {#if draftQuote}
    <div class="draft-quote" aria-label={t("composer.draftQuoteLabel")}>
      <div class="draft-quote-body">
        {#if quoteSender}
          <span class="draft-quote-sender">{t("composer.replyTo", { who: quoteSender })}</span>
        {/if}
        <blockquote class="message-quote">
          {formatDocumentEntitiesPlainText(draftQuote.text, window.location, {
            desktop: Boolean(window.__POLARIS_BOOTSTRAP__),
            resolveTitle: (id) => session.conversationTitle(id),
            resolveReference: (ref) => session.resolveConversationReference(ref),
            resolveGitCommit: session.activeWorkspace
              ? (hash) => session.getGitCommit(session.activeWorkspace, hash)
              : undefined,
          })}
        </blockquote>
      </div>
      <button
        type="button"
        class="sm ghost"
        aria-label={t("composer.removeQuote")}
        disabled={busy}
        onclick={() => (draftQuote = null)}
      >
        <X size={14} />
      </button>
    </div>
  {/if}

  <ImagePreviews
    images={clipboard.images}
    remove={(index) => clipboard.remove(index)}
    disabled={busy}
  />
  <PendingFiles
    files={clipboard.files}
    remove={(index) => clipboard.removeFile(index)}
    disabled={busy}
  />
  {#if clipboard.error}<div class="composer-alert" role="alert">{clipboard.error}</div>{/if}
  {#if session.updating}<div class="composer-status" role="status">{t("composer.updating")}</div>{/if}

  <input
    bind:this={fileInput}
    class="file-input-hidden"
    type="file"
    multiple
    hidden
    aria-hidden="true"
    tabindex="-1"
    onchange={handleFileInputChange}
  />

  <div class="composer-anchor">
    {#if mentionOpen && mode === "group" && mentionOptions.length > 0}
      <div class="mention-popover" role="listbox" aria-label={t("composer.mentionList")}>
        {#each mentionOptions as opt, idx (opt.id)}
          <button
            type="button"
            role="option"
            class="mention-option"
            class:selected={idx === mentionIndex}
            aria-selected={idx === mentionIndex}
            onmousedown={(e) => e.preventDefault()}
            onclick={() => pickMention(opt.id)}
          >
            <span class="mention-opt-icon" data-role={opt.role}>
              {#if opt.role === "assistant"}
                <Compass size={13} />
              {:else if opt.role === "tech_director"}
                <Layers size={13} />
              {:else if opt.role === "quality_gate"}
                <ShieldCheck size={13} />
              {:else if opt.role === "all"}
                <Megaphone size={13} />
              {:else}
                <Terminal size={13} />
              {/if}
            </span>
            <span class="mention-opt-body">
              <span class="mention-opt-top">
                <strong>@{opt.label}</strong>
                <span class="mention-opt-status">{opt.statusLabel}</span>
              </span>
              {#if opt.summary}
                <span class="mention-opt-summary">{opt.summary}</span>
              {/if}
            </span>
          </button>
        {/each}
      </div>
    {/if}

    {#if slashOpen && slashOptions.length > 0}
      <div class="slash-popover" role="listbox" aria-label={t("composer.slashMenuLabel")}>
        {#each slashOptions as cmd, idx (cmd.id)}
          <button
            type="button"
            role="option"
            class="slash-option"
            class:selected={idx === slashIndex}
            aria-selected={idx === slashIndex}
            data-slash-command={cmd.id}
            onmousedown={(e) => e.preventDefault()}
            onpointerenter={() => {
              slashIndex = idx;
            }}
            onclick={() => runSlashCommand(cmd)}
          >
            <span class="slash-opt-icon" data-cmd={cmd.id}>
              {#if cmd.id === "find"}
                <Search size={13} />
              {:else if cmd.id === "outline"}
                <ListTree size={13} />
              {:else if cmd.id === "export"}
                <Download size={13} />
              {:else if cmd.id === "memory"}
                <Brain size={13} />
              {:else if cmd.id === "todos"}
                <CheckSquare size={13} />
              {:else if cmd.id === "new"}
                <Plus size={13} />
              {:else if cmd.id === "stop"}
                <Square size={12} />
              {:else}
                <Eraser size={13} />
              {/if}
            </span>
            <span class="slash-opt-body">
              <span class="slash-opt-top">
                <code class="slash-opt-cmd">{cmd.command}</code>
                <strong class="slash-opt-label">{cmd.label}</strong>
              </span>
              <span class="slash-opt-desc">{cmd.description}</span>
            </span>
          </button>
        {/each}
      </div>
    {/if}

    <div class="composer-box" class:is-drag-over={draggingFiles} class:is-expanded={expanded}>
      {#if draggingFiles}
        <div class="drop-overlay" aria-hidden="true">
          <Paperclip size={15} />
          <span>{t("composer.dropFilesHint")}</span>
        </div>
      {/if}
      {#if mode === "group" && (broadcast || recipients.length > 0)}
        <div class="selected-mentions" aria-label={t("composer.selectedRecipients")}>
          {#if broadcast}
            <span class="selected-chip broadcast">
              <Megaphone size={11} />
              {t("composer.allMembersTag")}
              <button
                type="button"
                aria-label={t("composer.cancelAllBroadcast")}
                onclick={() => (broadcast = false)}
              >
                <X size={11} />
              </button>
            </span>
          {:else}
            {#each recipients as id (id)}
              <span class="selected-chip">
                @{roleName(id)}
                <button
                  type="button"
                  aria-label={t("composer.removeRecipient", { who: roleName(id) })}
                  onclick={() => removeRecipient(id)}
                >
                  <X size={11} />
                </button>
              </span>
            {/each}
          {/if}
        </div>
      {/if}

      {#if draftLinks.length > 0}
        <div class="draft-links" aria-label={t("composer.referencedConversations")}>
          {#each draftLinks as link (link.id)}
            <a
              class="draft-link-chip"
              href={link.href}
              title={link.href}
              onclick={(event) => followConversationLink(event, link.href)}
            >
              <Link2 size={11} />
              <span>{link.title}</span>
            </a>
          {/each}
        </div>
      {/if}

      <textarea
        use:protectComposition
        aria-label={t("composer.inputLabel")}
        rows="1"
        bind:this={composer}
        bind:value={draft}
        oncompositionstart={() => {
          isComposing = true;
          slashMatch = null;
        }}
        oncompositionend={() => {
          isComposing = false;
          void tick().then(() => {
            detectMentionTrigger();
            detectSlash();
          });
        }}
        oninput={handleComposerInput}
        onpaste={handlePaste}
        placeholder={placeholderText}
        onkeydown={handleKeyDown}
      ></textarea>

      <div class="composer-bar">
        <div class="composer-bar-left">
          <button
            type="button"
            class="icon-btn attach-btn"
            aria-label={t("composer.attachFiles")}
            title={t("composer.attachFilesTitle")}
            disabled={busy || clipboard.reading}
            onclick={() => fileInput?.click()}
          >
            <Paperclip size={14} />
          </button>
          {#if mode === "assistant" && taskId}
            <RuntimeModelMenu {session} {taskId} disabled={busy} />
          {/if}
          {#if mode === "group" && taskRoles.length > 0}
            <button
              type="button"
              class="icon-btn at-btn"
              class:active={mentionOpen}
              aria-label={t("composer.mention")}
              title={t("composer.mentionTitle")}
              aria-expanded={mentionOpen}
              onclick={toggleMentionButton}
            >
              <AtSign size={14} />
            </button>
          {/if}
          {#if mode === "group" && !broadcast && recipients.length === 0}
            <span class="target-hint">{t("composer.targetAssistant")}</span>
          {/if}
          {#if undoState}
            <div class="composer-undo-pill" role="status" data-undo-reason={undoState.reason}>
              <span>
                {undoState.reason === "replace"
                  ? t("composer.draftReplaced")
                  : t("composer.draftCleared")}
              </span>
              <button
                type="button"
                class="composer-undo-btn"
                aria-label={undoState.reason === "replace"
                  ? t("composer.undoReplace")
                  : t("composer.undoClear")}
                onclick={restoreUndoDraft}
              >
                <RotateCcw size={11} />
                <span>{t("composer.undo")}</span>
              </button>
            </div>
          {/if}
        </div>

        <div class="composer-bar-actions">
          {#if draftMetrics.showBadge}
            <span class="composer-draft-stats" data-draft-stats>
              {t("composer.draftStats", {
                chars: draftMetrics.chars,
                lines: draftMetrics.lines,
              })}
            </span>
          {/if}
          {#if draft.length > 0 && !busy}
            <button
              type="button"
              class="composer-ghost-btn"
              aria-label={t("composer.clearDraft")}
              title={t("composer.clearDraft")}
              onclick={clearDraftWithUndo}
            >
              <Eraser size={13} />
              <span>{t("composer.clear")}</span>
            </button>
          {/if}
          <button
            type="button"
            class="icon-btn expand-btn"
            class:active={expanded}
            aria-pressed={expanded}
            aria-label={expanded ? t("composer.collapseEditor") : t("composer.expandEditor")}
            title={expanded ? t("composer.collapseEditor") : t("composer.expandEditor")}
            onclick={() => {
              expanded = !expanded;
              void tick().then(() => composer?.focus());
            }}
          >
            {#if expanded}
              <Minimize2 size={13} />
            {:else}
              <Maximize2 size={13} />
            {/if}
          </button>
          {#if showStop}
            <button
              class="danger stop-btn"
              class:is-stopping={stopping}
              disabled={!session.connected || stopping}
              type="button"
              aria-label={stopping ? t("composer.stopping") : t("composer.stop")}
              title={stopping ? t("composer.stopping") : t("composer.stopTitle")}
              onclick={() => void onStop?.()}
            >
              <Square size={12} fill="currentColor" />
            </button>
          {/if}
          {#if !showStop || hasDraftContent}
            <button
              class="primary send-btn"
              disabled={!canSend}
              type="submit"
              aria-label={busy ? t("composer.sending") : t("composer.send")}
              title={t("composer.sendTitle")}
            >
              <Send size={14} />
            </button>
          {/if}
        </div>
      </div>
    </div>
  </div>
</form>

<dialog
  bind:this={dialog}
  class="modal"
  onclose={() => {
    confirmation = "";
  }}
>
  <form
    onsubmit={(e) => {
      e.preventDefault();
      if (confirmation !== "YES") return;
      dialog.close();
      void onsubmit(true);
    }}
  >
    <div class="modal-header">
      <div class="row-gap">
        <Megaphone size={16} />
        <h3>{t("composer.broadcastDialogTitle")}</h3>
      </div>
      <button
        type="button"
        class="icon-btn"
        aria-label={t("composer.cancelBroadcast")}
        onclick={() => dialog.close()}
      >
        <X size={16} />
      </button>
    </div>
    <div class="modal-body">
      <p class="secondary">
        {t("composer.broadcastConfirmBody")}<strong>YES</strong>{t("composer.broadcastConfirmSuffix")}
      </p>
      <div class="field">
        <label class="field-label" for="broadcast-confirm">{t("composer.confirmTextLabel")}</label>
        <input
          use:protectComposition
          id="broadcast-confirm"
          bind:this={confirmInput}
          bind:value={confirmation}
          aria-label={t("composer.confirmInputLabel")}
          placeholder={t("composer.confirmInputPlaceholder")}
          autocomplete="off"
        />
      </div>
    </div>
    <div class="modal-footer">
      <button type="button" onclick={() => dialog.close()}>{t("common.cancel")}</button>
      <button class="primary" type="submit" disabled={confirmation !== "YES"}>
        {t("composer.confirmSend")}
      </button>
    </div>
  </form>
</dialog>

<style>
  .chat-composer {
    padding: 10px 20px 14px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    display: flex;
    flex-direction: column;
    gap: 8px;
    flex-shrink: 0;
  }

  .draft-quote {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
  }

  .draft-quote-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .draft-quote-sender {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-secondary);
  }

  .message-quote {
    margin: 0;
    border-inline-start: 2px solid var(--border-strong);
    padding-inline-start: 8px;
    max-height: 5em;
    overflow: auto;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
    font-size: 12px;
    color: var(--text-muted);
  }

  .composer-alert {
    font-size: 12px;
    color: var(--status-danger);
  }

  .composer-status {
    font-size: 12px;
    color: var(--text-muted);
  }

  .composer-anchor {
    position: relative;
  }

  /* @ Mention Autocomplete Popover */
  .mention-popover {
    position: absolute;
    bottom: calc(100% + 6px);
    left: 0;
    width: min(360px, 100%);
    max-height: 260px;
    overflow-y: auto;
    padding: 4px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-md);
    z-index: 25;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .mention-option {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 7px 9px;
    border-radius: var(--radius-xs);
    border: 0;
    background: transparent;
    text-align: left;
    white-space: normal;
  }

  .mention-option:hover,
  .mention-option.selected {
    background: var(--bg-surface-2);
  }

  .mention-opt-icon {
    width: 24px;
    height: 24px;
    border-radius: 6px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--role-assistant-soft);
    color: var(--role-assistant);
  }

  .mention-opt-icon[data-role="tech_director"] {
    background: var(--role-director-soft);
    color: var(--role-director);
  }

  .mention-opt-icon[data-role="quality_gate"] {
    background: var(--role-qa-soft);
    color: var(--role-qa);
  }

  .mention-opt-icon[data-role="executor"] {
    background: var(--role-executor-soft);
    color: var(--role-executor);
  }

  .mention-opt-icon[data-role="all"] {
    background: var(--status-warn-soft);
    color: var(--status-warn);
  }

  .mention-opt-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .mention-opt-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    font-size: 12.5px;
  }

  .mention-opt-status {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .mention-opt-summary {
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* Composer Input Box */
  .composer-box {
    position: relative;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-input);
    overflow: visible;
    transition: border-color 0.14s ease, box-shadow 0.14s ease;
  }

  .composer-box:focus-within {
    border-color: var(--border-strong);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }

  .composer-box.is-drag-over {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }

  .file-input-hidden {
    display: none;
  }

  .drop-overlay {
    position: absolute;
    inset: 4px;
    z-index: 5;
    border-radius: calc(var(--radius-md) - 3px);
    border: 1.5px dashed var(--accent);
    background: color-mix(in srgb, var(--bg-input) 84%, var(--accent) 16%);
    backdrop-filter: blur(3px);
    color: var(--accent);
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 7px;
    font-size: 12.5px;
    font-weight: 550;
    pointer-events: none;
  }

  .selected-mentions {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    padding: 8px 11px 0;
  }

  .selected-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 7px;
    border-radius: 5px;
    font-size: 11.5px;
    font-weight: 550;
    background: var(--link-soft);
    color: var(--link-color);
    border: 1px solid color-mix(in srgb, var(--link-color) 28%, transparent);
  }

  .selected-chip.broadcast {
    background: var(--status-warn-soft);
    color: var(--status-warn);
    border-color: color-mix(in srgb, var(--status-warn) 35%, transparent);
  }

  .selected-chip button {
    border: 0;
    background: transparent;
    padding: 0;
    color: inherit;
    opacity: 0.72;
    cursor: pointer;
  }

  .selected-chip button:hover {
    opacity: 1;
    background: transparent;
  }

  .draft-links {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    padding: 8px 11px 0;
  }

  .draft-link-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    max-width: 100%;
    padding: 2px 8px;
    border-radius: 5px;
    font-size: 11.5px;
    font-weight: 500;
    background: var(--link-soft);
    color: var(--link-color);
    border: 1px solid color-mix(in srgb, var(--link-color) 28%, transparent);
    text-decoration: none;
  }

  .draft-link-chip:hover {
    text-decoration: underline;
    text-underline-offset: 2px;
  }

  .draft-link-chip span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .composer-box textarea {
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 10px 12px 4px !important;
    font-size: 13.5px;
    line-height: 1.55;
    min-height: 42px;
    max-height: 180px;
    resize: none;
  }

  .composer-box.is-expanded textarea {
    height: min(44vh, 420px);
    min-height: 220px;
    max-height: 55vh;
    overflow-y: auto;
  }

  /* Slash Command Popover */
  .slash-popover {
    position: absolute;
    bottom: calc(100% + 6px);
    left: 0;
    width: min(380px, 100%);
    max-height: 280px;
    overflow-y: auto;
    padding: 4px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-md);
    z-index: 26;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .slash-option {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 6px 9px;
    border-radius: var(--radius-xs);
    border: 0;
    background: transparent;
    text-align: left;
    white-space: normal;
    height: auto;
    min-height: 0;
  }

  .slash-option:hover,
  .slash-option.selected {
    background: var(--bg-surface-2);
  }

  .slash-opt-icon {
    width: 24px;
    height: 24px;
    border-radius: 6px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--bg-surface-2);
    color: var(--text-secondary);
  }

  .slash-opt-icon[data-cmd="stop"] {
    background: var(--status-danger-soft, color-mix(in srgb, var(--status-danger) 12%, transparent));
    color: var(--status-danger);
  }

  .slash-opt-body {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .slash-opt-top {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12.5px;
  }

  .slash-opt-cmd {
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent);
    background: var(--accent-soft);
    padding: 1px 5px;
    border-radius: 4px;
  }

  .slash-opt-label {
    font-weight: 560;
    color: var(--text-primary);
  }

  .slash-opt-desc {
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .composer-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 5px 10px 7px 10px;
    flex-wrap: wrap;
  }

  .composer-bar-left {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex-wrap: wrap;
  }

  .composer-bar-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .attach-btn,
  .at-btn,
  .expand-btn {
    width: 28px;
    height: 28px;
    padding: 0;
  }

  .at-btn.active,
  .expand-btn.active {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .composer-draft-stats {
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
    padding: 2px 6px;
    border-radius: 5px;
    background: var(--bg-surface-2);
    white-space: nowrap;
    user-select: none;
  }

  .composer-ghost-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 26px;
    padding: 0 7px;
    border-radius: 6px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    min-height: 0;
  }

  .composer-ghost-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .composer-undo-pill {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 2px 5px 2px 8px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    font-size: 11.5px;
    color: var(--text-secondary);
  }

  .composer-undo-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    min-height: 0;
    padding: 0 7px;
    border: 0;
    border-radius: var(--radius-pill);
    background: var(--accent-soft);
    color: var(--accent);
    font-size: 11px;
    font-weight: 600;
    cursor: pointer;
  }

  .composer-undo-btn:hover {
    background: color-mix(in srgb, var(--accent) 22%, transparent);
  }

  .target-hint {
    font-size: 11.5px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .send-btn,
  .stop-btn {
    width: 30px;
    height: 30px;
    padding: 0;
    border-radius: var(--radius-sm);
    flex-shrink: 0;
  }

  .stop-btn.is-stopping {
    animation: stop-pulse 1.2s ease-in-out infinite;
  }

  @keyframes stop-pulse {
    0%,
    100% {
      opacity: 0.72;
    }
    50% {
      opacity: 0.42;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .stop-btn.is-stopping {
      animation: none;
    }
  }

  @media (max-width: 720px) {
    .chat-composer {
      padding: 10px 12px 12px;
    }
  }
</style>
