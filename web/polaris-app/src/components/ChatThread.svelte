<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import {
    ArrowDown,
    AlertCircle,
    CheckCircle2,
    Info,
    Copy,
    FileText,
    Pencil,
    Quote,
    Reply,
    RotateCcw,
    Compass,
    Square,
    Trash2,
    User,
    MessageSquare,
  } from "@lucide/svelte";
  import type {
    AgentId,
    AgentNode,
    ArtifactRef,
    ChatMessage,
    ChatQuoteSource,
    Command,
    ImageAttachment,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { buildTimeline, memberLabel, senderLabel } from "../lib/chat";
  import {
    buildFollowUpTaskGoal,
    extractUserMessageHistory,
    stripMarkdownToPlainText,
    type SlashCommandId,
  } from "../lib/chat-interaction";
  import { copyPlainText } from "../lib/conversation-link";
  import { chatScrollMemory } from "../lib/navigation-history";
  import {
    applyDomSearchHighlight,
    buildConversationOutline,
    buildToolLocationIndex,
    clearDomSearchHighlight,
    revealToolStepForSearch,
    scrollSearchMatchIntoView,
    type ConversationSearchOccurrence,
  } from "../lib/conversation-tools";
  import {
    computeSelectionToolbarPosition,
    extractArticleSelection,
    findSelectedArticle,
  } from "../lib/selection-toolbar";
  import {
    agentStatusDetail,
    agentStatusLabel,
    roleLabel as roleTypeLabel,
    t,
    tDynamic,
  } from "../lib/i18n";
  import ArtifactAttachment from "./ArtifactAttachment.svelte";
  import EntityText from "./EntityText.svelte";
  import ImagePreviews from "./ImagePreviews.svelte";
  import PendingFiles from "./PendingFiles.svelte";
  import Markdown from "./Markdown.svelte";
  import MessageQuickActions from "./MessageQuickActions.svelte";
  import ToolStepGroup from "./ToolStepGroup.svelte";
  import ChatMessageRow from "./ChatMessageRow.svelte";
  import ChatComposer from "./ChatComposer.svelte";
  import ConversationOutline from "./ConversationOutline.svelte";
  import QualityHistory from "./QualityHistory.svelte";

  let {
    session,
    taskId,
    channel,
    messages,
    title,
    mode = "assistant",
    role = null,
    initialMessage = "",
    initialImages = [],
    initialArtifacts = [],
    result = "",
    failedTask = false,
    failure = "",
    retrying,
    retryError,
    onretry,
    onIgnore,
    canStopTask = false,
    stoppingTask = false,
    onStopTask,
    canStopMember = false,
    stoppingMember = false,
    onStopMember,
    onselectAgent,
    searchQuery = "",
    activeSearchMatch = null,
    searchNavigationNonce = 0,
    outlineOpen = false,
    deliveredMessageId,
    taskCreatedAt = "",
    onCloseOutline,
    canToggleMemory = false,
    onSlashCommand,
    onNewTaskInWorkspace,
  }: {
    session: Session;
    taskId: string;
    channel: string;
    messages: ChatMessage[];
    title: string;
    mode?: "assistant" | "group" | "dm";
    role?: AgentId | null;
    initialMessage?: string;
    initialImages?: ImageAttachment[];
    initialArtifacts?: ArtifactRef[];
    result?: string;
    failedTask?: boolean;
    failure?: string;
    retrying: boolean;
    retryError: string;
    onretry: () => Promise<void>;
    onIgnore?: () => void;
    canStopTask?: boolean;
    stoppingTask?: boolean;
    onStopTask?: () => Promise<void> | void;
    canStopMember?: boolean;
    stoppingMember?: boolean;
    onStopMember?: () => Promise<void> | void;
    onselectAgent?: (id: AgentId) => void;
    searchQuery?: string;
    activeSearchMatch?: ConversationSearchOccurrence | null;
    searchNavigationNonce?: number;
    outlineOpen?: boolean;
    deliveredMessageId?: string;
    taskCreatedAt?: string;
    onCloseOutline?: () => void;
    canToggleMemory?: boolean;
    onSlashCommand?: (command: Exclude<SlashCommandId, "clear" | "stop">) => void;
    onNewTaskInWorkspace?: (workspace: string) => void;
  } = $props();

  const draft = $derived(session.chatDraft(taskId, channel));
  const sentHistory = $derived(extractUserMessageHistory(messages, initialMessage));

  const agentNode = $derived<AgentNode | null>(
    role ? (session.agents.find((n) => n.id === role) ?? null) : null,
  );
  const taskRoles = $derived(session.agents.map((n) => n.id));
  const timeline = $derived(buildTimeline(messages, session.settings?.tuning.chat_group_secs));
  const isTaskActive = $derived(
    session.status === "running" || session.status === "pending",
  );
  const generation = $derived(
    mode !== "group" && agentNode ? session.generations.get(agentNode.id) : undefined,
  );
  const isStreaming = $derived(Boolean(generation));
  const liveAgentSummary = $derived.by(() => {
    if (generation || !agentNode || agentNode.status !== "running" || session.status !== "running") {
      return null;
    }
    if ((mode === "assistant" && stoppingTask) || (mode === "dm" && stoppingMember)) {
      return t("chat.stoppingPlaceholder");
    }
    for (let i = session.events.length - 1; i >= 0; i--) {
      const event = session.events[i];
      if (event.agent_id === agentNode.id && event.kind.type === "role_activity") {
        return event.kind.status === "running"
          ? (event.kind.summary ? tDynamic(event.kind.summary) : t("chat.nextStep"))
          : null;
      }
    }
    return null;
  });
  const trailingLiveToolGroup = $derived.by(() => {
    const last = timeline.at(-1);
    return Boolean(
      last &&
        last.type === "tool_group" &&
        liveAgentSummary &&
        last.sender.type === "role" &&
        last.sender.role === agentNode?.id,
    );
  });
  const thinkingPlaceholder = $derived.by((): string | null => {
    if (
      mode === "group" ||
      generation ||
      !session.connected ||
      !isTaskActive ||
      trailingLiveToolGroup
    ) {
      return null;
    }
    if (mode === "dm") {
      if (!agentNode) return null;
      if (stoppingMember) return t("chat.stoppingPlaceholder");
      if (agentNode.status === "running" || agentNode.status === "pending") {
        return liveAgentSummary || t("chat.thinkingPlaceholder");
      }
      return null;
    }
    if (stoppingTask) return t("chat.stoppingPlaceholder");
    if (session.status === "pending") return t("chat.startingTask");
    if (!agentNode || agentNode.status === "running" || agentNode.status === "pending") {
      return liveAgentSummary || t("chat.thinkingPlaceholder");
    }
    if (agentNode.status === "waiting") {
      return agentStatusDetail(
        agentNode.status,
        agentNode.wait_reason,
        agentNode.wait_target,
      );
    }
    return null;
  });

  let composerRef = $state<ChatComposer>();
  let resending = $state("");
  let resendAttempts = $state<Record<string, { id: string; sent: boolean }>>({});
  let resendError = $state<{ key: string; message: string } | null>(null);
  let showBrief = $state(false);
  let viewport: HTMLDivElement;
  let messageList: HTMLDivElement;
  let detailViewport = $state<HTMLPreElement>();
  const qualityDM = $derived(mode === "dm" && agentNode?.role === "quality_gate");
  const initialSavedScroll = untrack(() => chatScrollMemory.get(taskId, channel));
  const shouldRestoreSavedScroll = Boolean(
    initialSavedScroll &&
      !initialSavedScroll.follow &&
      initialSavedScroll.scrollTop > 0 &&
      !untrack(() => session.sourceMessage) &&
      !untrack(() => session.pendingFindQuery) &&
      !untrack(() => activeSearchMatch),
  );
  // A new channel mounts a new thread. Start quality DMs at the report until
  // the reader scrolls to the conversation or sends a follow-up.
  let follow = $state<boolean | undefined>(shouldRestoreSavedScroll ? false : undefined);
  const following = $derived(follow ?? !qualityDM);
  const followDistance = 90;
  let moreBelow = $state(false);
  let unreadNewCount = $state(0);
  let trackedUnreadChannel = "";
  let seenMessageIds = new Set<string>();
  let sourceAnchor = $state<HTMLElement | null>(null);
  let lastScrollTop = 0;
  let lastScrollEnd = 0;
  let autoScrollingToBottom = false;
  let autoScrollGuardTimer: number | null = null;
  let autoScrollLastTop = 0;
  let pendingScrollRestore: number | null = shouldRestoreSavedScroll
    ? initialSavedScroll!.scrollTop
    : null;
  let restoreSettleTimer: number | null = null;

  function clearAutoScrollToBottom(): void {
    autoScrollingToBottom = false;
    if (autoScrollGuardTimer !== null) {
      window.clearTimeout(autoScrollGuardTimer);
      autoScrollGuardTimer = null;
    }
  }

  function clearPendingScrollRestore(): void {
    pendingScrollRestore = null;
    if (restoreSettleTimer !== null) {
      window.clearTimeout(restoreSettleTimer);
      restoreSettleTimer = null;
    }
  }

  function persistScrollPosition(): void {
    if (!viewport || pendingScrollRestore !== null) return;
    const maxScroll = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
    if (maxScroll === 0 && !following) return;
    chatScrollMemory.set(taskId, channel, {
      scrollTop: viewport.scrollTop,
      follow: following,
    });
  }

  function tryRestoreScrollPosition(): void {
    if (pendingScrollRestore === null || !viewport) return;
    if (
      session.sourceMessage ||
      session.pendingFindQuery ||
      activeSearchMatch ||
      sourceAnchor
    ) {
      clearPendingScrollRestore();
      return;
    }
    const maxScroll = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
    if (maxScroll <= 0) return;
    const desired = pendingScrollRestore;
    const target = Math.min(desired, maxScroll);
    clearAutoScrollToBottom();
    follow = false;
    viewport.scrollTop = target;
    updateScrollPosition();
    if (maxScroll >= desired) {
      clearPendingScrollRestore();
      persistScrollPosition();
    } else if (restoreSettleTimer === null) {
      restoreSettleTimer = window.setTimeout(() => {
        restoreSettleTimer = null;
        if (pendingScrollRestore === null || !viewport) return;
        const settledMax = Math.max(0, viewport.scrollHeight - viewport.clientHeight);
        if (settledMax > 0) {
          viewport.scrollTop = Math.min(pendingScrollRestore, settledMax);
          updateScrollPosition();
        }
        pendingScrollRestore = null;
        persistScrollPosition();
      }, 300);
    }
  }

  let contextMenu = $state<{
    x: number;
    y: number;
    scrollTop: number;
    scrollLeft: number;
    id: string;
    fullText: string;
    selectedText: string;
    selectedQuote: string;
    source: ChatQuoteSource;
    targetAgent?: AgentId;
  } | null>(null);
  let menuFirstItem = $state<HTMLButtonElement>();
  let jumpBottomEl = $state<HTMLButtonElement>();
  let selectionToolbarEl = $state<HTMLDivElement>();
  let selectionToolbar = $state.raw<{
    x: number;
    y: number;
    placement: "above" | "below";
    scrollTop: number;
    scrollLeft: number;
    selectedText: string;
    selectedQuote: string;
    source: ChatQuoteSource;
  } | null>(null);
  let isPointerSelecting = false;
  let selectionFrame = 0;

  const targets = $derived(
    mode === "dm" && role
      ? [role]
      : mode === "assistant"
        ? role
          ? [role]
          : []
        : draft.broadcast
          ? taskRoles
          : draft.recipients.length
            ? draft.recipients
            : session.agents
                .filter((n) => n.role === "assistant" && n.parent_id === null)
                .map((n) => n.id),
  );

  $effect(() => {
    const id = session.sourceMessage;
    const matched = id ? messages.find((message) => message.id === id) : undefined;
    if (!id || !matched) return;
    if (matched.kind === "tool") {
      const toolLoc = untrack(() =>
        buildToolLocationIndex(messages, session.settings?.tuning.chat_group_secs).get(id),
      );
      if (toolLoc) {
        untrack(() => revealToolStepForSearch(session, toolLoc));
      }
    }
    void tick().then(() => {
      if (session.sourceMessage !== id) return;
      const target = document.getElementById(`chat-message-${id}`);
      if (!target || !viewport?.contains(target)) return;
      clearAutoScrollToBottom();
      clearPendingScrollRestore();
      follow = false;
      sourceAnchor = target;
      target.focus({ preventScroll: true });
      revealSource(target);
      flashElement(target);
      session.sourceMessage = null;
      persistScrollPosition();
    });
  });

  function updateScrollPosition(): void {
    lastScrollTop = viewport.scrollTop;
    lastScrollEnd = viewport.scrollHeight - viewport.clientHeight;
    moreBelow = lastScrollEnd - lastScrollTop >= followDistance;
    if (!moreBelow) {
      unreadNewCount = 0;
    }
  }

  function revealSource(target: HTMLElement, behavior: ScrollBehavior = "auto"): void {
    const block = target.offsetHeight > viewport.clientHeight ? "start" : "center";
    target.scrollIntoView({ block, behavior });
    updateScrollPosition();
  }

  function pinLatest(): void {
    clearAutoScrollToBottom();
    sourceAnchor = null;
    unreadNewCount = 0;
    viewport.scrollTop = viewport.scrollHeight;
    updateScrollPosition();
  }

  function stickToBottom(): void {
    void tick().then(() => {
      // A source link can take priority during the same render as a new snapshot.
      if (!viewport || !following) return;
      pinLatest();
      if (detailViewport) detailViewport.scrollTop = detailViewport.scrollHeight;
    });
  }

  onMount(() => {
    if (pendingScrollRestore !== null) {
      void tick().then(() => tryRestoreScrollPosition());
    }
    const observer = new ResizeObserver((entries) => {
      if (!viewport) return;
      if (pendingScrollRestore !== null) {
        tryRestoreScrollPosition();
        return;
      }
      if (!contextMenu && !selectionToolbar && !isPointerSelecting) {
        if (sourceAnchor && document.activeElement === sourceAnchor && viewport.scrollTop === lastScrollTop) {
          revealSource(sourceAnchor);
          return;
        }
        // Follow late images, cards and commit subjects. Changing just the
        // composer or keyboard height must not move the reader's current line.
        if (following && entries.some(({ target }) => target === messageList)) {
          pinLatest();
          return;
        }
      }
      updateScrollPosition();
      if (!moreBelow && !sourceAnchor && follow === false) follow = true;
    });
    observer.observe(messageList);
    observer.observe(viewport);
    const onWheel = (event: WheelEvent) => {
      if (pendingScrollRestore !== null) {
        clearPendingScrollRestore();
      }
      if (autoScrollingToBottom && event.deltaY < 0) {
        clearAutoScrollToBottom();
      }
    };
    const onTouchStart = () => {
      if (pendingScrollRestore !== null) {
        clearPendingScrollRestore();
      }
      if (autoScrollingToBottom) {
        clearAutoScrollToBottom();
      }
    };
    const onScrollEnd = () => {
      if (!autoScrollingToBottom) return;
      clearAutoScrollToBottom();
      if (following && viewport) {
        pinLatest();
        persistScrollPosition();
      }
    };
    viewport.addEventListener("wheel", onWheel, { passive: true });
    viewport.addEventListener("touchstart", onTouchStart, { passive: true });
    viewport.addEventListener("scrollend", onScrollEnd, { passive: true });
    return () => {
      persistScrollPosition();
      clearPendingScrollRestore();
      observer.disconnect();
      viewport?.removeEventListener("wheel", onWheel);
      viewport?.removeEventListener("touchstart", onTouchStart);
      viewport?.removeEventListener("scrollend", onScrollEnd);
      clearAutoScrollToBottom();
    };
  });

  function onDisclosure(event: Event): void {
    if (event.target instanceof Element && event.target.closest("summary, [aria-expanded]")) {
      // Opening a section is an explicit request to read it from the start.
      clearAutoScrollToBottom();
      clearPendingScrollRestore();
      sourceAnchor = null;
      follow = false;
    }
  }

  $effect(() => {
    const channelKey = `${taskId}:${channel}`;
    const currentMessages = messages;
    if (channelKey !== trackedUnreadChannel) {
      trackedUnreadChannel = channelKey;
      seenMessageIds = new Set(currentMessages.map((m) => m.id));
      unreadNewCount = 0;
      return;
    }
    let arrived = 0;
    for (const msg of currentMessages) {
      if (!seenMessageIds.has(msg.id)) {
        seenMessageIds.add(msg.id);
        arrived += 1;
      }
    }
    if (arrived > 0) {
      if (untrack(() => !following && moreBelow)) {
        unreadNewCount += arrived;
      } else {
        unreadNewCount = 0;
      }
    }
  });

  $effect(() => {
    initialMessage;
    initialImages;
    messages.length;
    generation?.status;
    generation?.text;
    generation?.detail;
    thinkingPlaceholder;
    draft.failed;
    result;
    failedTask;
    failure;
    retryError;
    if (pendingScrollRestore !== null) {
      void tick().then(() => tryRestoreScrollPosition());
    } else if (untrack(() => following)) {
      stickToBottom();
    }
  });

  function flashElement(el: HTMLElement): void {
    el.classList.remove("msg-flash");
    void el.offsetWidth;
    el.classList.add("msg-flash");
  }

  const outlineNodes = $derived(
    outlineOpen
      ? buildConversationOutline({
          timeline,
          agents: session.agents,
          initialMessage,
          initialImages,
          initialArtifacts,
          showInitialGoal: Boolean(
            initialMessage || initialImages.length || initialArtifacts.length,
          ),
          fallbackResult: result,
          deliveredMessageId,
          createdAt: taskCreatedAt,
          resolveConversationTitle: (id) => session.conversationTitle(id),
        })
      : [],
  );

  let activeOutlineDomId = $state<string | null>(null);
  let outlineSyncFrame = 0;

  function syncActiveOutlineNode(): void {
    if (!outlineOpen || !viewport || outlineNodes.length === 0) {
      activeOutlineDomId = null;
      return;
    }
    const vpTop = viewport.getBoundingClientRect().top + 88;
    let current = outlineNodes[0].domId;
    for (const node of outlineNodes) {
      const el = document.getElementById(node.domId);
      if (!el || !viewport.contains(el)) continue;
      if (el.getBoundingClientRect().top <= vpTop) {
        current = node.domId;
      } else {
        break;
      }
    }
    activeOutlineDomId = current;
  }

  function scheduleOutlineSync(): void {
    if (!outlineOpen || outlineSyncFrame) return;
    outlineSyncFrame = window.requestAnimationFrame(() => {
      outlineSyncFrame = 0;
      syncActiveOutlineNode();
    });
  }

  $effect(() => {
    if (!outlineOpen) {
      activeOutlineDomId = null;
      return;
    }
    outlineNodes.length;
    void tick().then(() => syncActiveOutlineNode());
    return () => {
      if (outlineSyncFrame) {
        window.cancelAnimationFrame(outlineSyncFrame);
        outlineSyncFrame = 0;
      }
    };
  });

  function jumpToOutlineNode(domId: string): void {
    const el = document.getElementById(domId);
    if (!el || !viewport?.contains(el)) return;
    clearAutoScrollToBottom();
    sourceAnchor = null;
    follow = false;
    activeOutlineDomId = domId;
    revealSource(el, "smooth");
    flashElement(el);
    if (typeof window !== "undefined" && window.innerWidth <= 960) {
      onCloseOutline?.();
    }
  }

  let lastAppliedNavNonce = -1;
  $effect(() => {
    const q = searchQuery.trim();
    const match = activeSearchMatch && activeSearchMatch.channel === channel ? activeSearchMatch : null;
    const navNonce = searchNavigationNonce;
    messages.length;

    if (!q) {
      clearDomSearchHighlight(messageList);
      lastAppliedNavNonce = -1;
      return;
    }

    let cancelled = false;
    if (match?.toolLocation) {
      untrack(() => revealToolStepForSearch(session, match.toolLocation!));
    }

    void tick().then(() => {
      if (cancelled || !messageList || !viewport) return;
      const shouldScroll = Boolean(match && navNonce !== lastAppliedNavNonce);
      const applied = applyDomSearchHighlight(
        messageList,
        q,
        match?.domId ?? null,
        match?.occurrenceInTarget ?? 0,
      );
      if (shouldScroll && (applied.article || applied.range)) {
        lastAppliedNavNonce = navNonce;
        clearAutoScrollToBottom();
        clearPendingScrollRestore();
        follow = false;
        sourceAnchor = null;
        scrollSearchMatchIntoView(viewport, applied.article, applied.range, "auto");
        if (applied.article) {
          flashElement(applied.article);
        }
        updateScrollPosition();
        persistScrollPosition();
      }
    });

    return () => {
      cancelled = true;
      clearDomSearchHighlight(messageList);
    };
  });

  function scrollToBottom(): void {
    clearPendingScrollRestore();
    sourceAnchor = null;
    unreadNewCount = 0;
    follow = true;
    if (!viewport) return;
    const end = viewport.scrollHeight - viewport.clientHeight;
    if (end - viewport.scrollTop < followDistance) {
      pinLatest();
      persistScrollPosition();
      return;
    }
    autoScrollingToBottom = true;
    autoScrollLastTop = viewport.scrollTop;
    if (autoScrollGuardTimer !== null) window.clearTimeout(autoScrollGuardTimer);
    autoScrollGuardTimer = window.setTimeout(() => {
      autoScrollGuardTimer = null;
      if (!autoScrollingToBottom || !viewport) return;
      autoScrollingToBottom = false;
      if (following) {
        pinLatest();
        persistScrollPosition();
      }
    }, 1200);
    viewport.scrollTo({ top: viewport.scrollHeight, behavior: "smooth" });
  }

  function resolveQuoteSender(source: ChatQuoteSource): string {
    if (source.type === "goal") return t("common.you");
    if (source.type === "result") return t("role.assistant");
    if (source.type === "autonomous_item") return t("msg.launchpadCard");
    const found = session.messages.find((m) => m.id === source.message_id);
    return found ? senderLabel(found.sender, session.agents, (id) => session.conversationTitle(id)) : "";
  }

  function jumpToQuote(source: Exclude<ChatQuoteSource, { type: "autonomous_item" }>): void {
    const domId =
      source.type === "goal"
        ? "chat-message-goal"
        : source.type === "result"
          ? "chat-message-result"
          : `chat-message-${source.message_id}`;
    const el = document.getElementById(domId);
    if (!el) return;
    clearAutoScrollToBottom();
    sourceAnchor = null;
    follow = false;
    revealSource(el, "smooth");
    flashElement(el);
  }

  async function submit(confirmed = false): Promise<void> {
    const target = draft;
    if (
      session.updating ||
      (!target.text.trim() && !target.clipboard.hasAny) ||
      target.clipboard.reading ||
      target.busy ||
      resending
    ) {
      return;
    }
    // Images, files, quotes and recipient lists are replaced on edit. Keep those
    // references for the acknowledgement, including across channel switches.
    const { text, quote, recipients, broadcast, failed } = target;
    const images = target.clipboard.images;
    const files = target.clipboard.files;
    const content = text.trim();
    const isBroadcast = mode === "group" && broadcast;
    const samePayload = (
      candidate: Extract<Command, { type: "send_message" }> | null,
    ): candidate is Extract<Command, { type: "send_message" }> =>
      Boolean(
        candidate &&
          candidate.content === content &&
          candidate.broadcast === isBroadcast &&
          candidate.recipients.length === targets.length &&
          candidate.recipients.every((id, i) => id === targets[i]) &&
          (candidate.images?.length ?? 0) === images.length &&
          images.every(({ mime, data }, i) => {
            const sent = candidate.images?.[i];
            return sent?.mime === mime && sent.data === data;
          }) &&
          (candidate.files?.length ?? 0) === files.length &&
          files.every(({ name, data }, i) => {
            const sent = candidate.files?.[i];
            return sent?.name === name && sent.data === data;
          }) &&
          ((candidate.quote ?? null) === quote ||
            JSON.stringify(candidate.quote) === JSON.stringify(quote)),
      );
    const retry = samePayload(failed)
      ? failed
      : samePayload(target.editingFailed)
        ? target.editingFailed
        : null;
    const message = {
      type: "send_message" as const,
      task_id: taskId,
      message_id: retry ? retry.message_id : crypto.randomUUID(),
      content,
      recipients: targets,
      broadcast: isBroadcast,
      confirmation: confirmed ? "YES" : null,
      ...(mode === "dm" ? { private: true } : {}),
      ...(quote ? { quote } : {}),
      ...(images.length ? { images } : {}),
      ...(files.length ? { files } : {}),
    };
    const matchesSubmittedDraft = () =>
      target.text === text &&
      target.broadcast === broadcast &&
      target.recipients === recipients &&
      target.quote === quote &&
      target.clipboard.images === images &&
      target.clipboard.files === files;
    target.busy = true;
    target.error = "";
    try {
      await session.request(message);
      target.clearFailed();
      target.editingFailed = null;
      if (matchesSubmittedDraft()) {
        target.clearComposer();
      }
      if (session.selected === message.task_id) {
        if (viewport?.isConnected && draft === target) {
          follow = true;
          stickToBottom();
        }
        if (!session.messages.some((m) => m.id === message.message_id)) {
          void session.refreshTaskChat(message.task_id);
        }
      }
    } catch (e) {
      target.error = e instanceof Error ? e.message : String(e);
      target.failed = message;
      target.failedRecipients = [...recipients];
      target.editingFailed = null;
      if (matchesSubmittedDraft()) {
        target.clearComposer();
      }
      if (
        session.selected === message.task_id &&
        viewport?.isConnected &&
        draft === target
      ) {
        follow = true;
        stickToBottom();
      }
    } finally {
      target.busy = false;
    }
  }

  async function retryFailed(): Promise<void> {
    const target = draft;
    const failed = target.failed;
    if (
      !failed ||
      !session.connected ||
      session.updating ||
      target.busy ||
      resending
    ) {
      return;
    }
    target.busy = true;
    target.error = "";
    try {
      await session.request(failed);
      if (target.failed === failed) {
        target.clearFailed();
      }
      if (session.selected === failed.task_id) {
        if (viewport?.isConnected && draft === target) {
          follow = true;
          stickToBottom();
        }
        if (!session.messages.some((m) => m.id === failed.message_id)) {
          void session.refreshTaskChat(failed.task_id);
        }
      }
    } catch (e) {
      if (target.failed === failed) {
        target.error = e instanceof Error ? e.message : String(e);
      }
    } finally {
      target.busy = false;
    }
  }

  function editFailed(): void {
    const target = draft;
    const failed = target.failed;
    if (!failed || target.busy || resending) return;
    const existing = target.text.trim();
    target.text =
      existing && failed.content
        ? `${failed.content}\n${existing}`
        : failed.content || target.text;
    if (failed.quote && !target.quote) {
      target.quote = failed.quote;
    }
    if ((failed.images?.length || failed.files?.length) && !target.clipboard.hasAny) {
      target.clipboard.replace(failed.images ?? [], failed.files ?? []);
    }
    if (mode === "group") {
      target.broadcast = failed.broadcast;
      target.recipients = failed.broadcast ? [] : [...target.failedRecipients];
    }
    target.editingFailed = failed;
    target.clearFailed();
    void tick().then(() => composerRef?.focus());
  }

  function discardFailed(): void {
    const target = draft;
    if (!target.failed || target.busy) return;
    target.clearFailed();
    target.editingFailed = null;
  }

  async function resend(message: ChatMessage, recipient: AgentId): Promise<void> {
    const targetTaskId = taskId;
    const key = `${message.id}:${recipient}`;
    if (
      !targetTaskId ||
      !session.connected ||
      session.updating ||
      draft.busy ||
      resending ||
      resendAttempts[key]?.sent
    ) {
      return;
    }

    const id = resendAttempts[key]?.id ?? crypto.randomUUID();
    resendAttempts[key] = { id, sent: false };
    resending = key;
    resendError = null;
    try {
      await session.request({
        type: "send_message",
        task_id: targetTaskId,
        message_id: id,
        content: message.content,
        recipients: [recipient],
        broadcast: false,
        confirmation: null,
        ...(mode === "dm" ? { private: true } : {}),
        ...(message.quote ? { quote: message.quote } : {}),
        ...(message.images?.length ? { images: message.images } : {}),
      });
      resendAttempts[key] = { id, sent: true };
      if (session.selected === targetTaskId) {
        follow = true;
        stickToBottom();
        if (!session.messages.some((m) => m.id === id)) {
          void session.refreshTaskChat(targetTaskId);
        }
      }
    } catch (e) {
      resendError = { key, message: e instanceof Error ? e.message : String(e) };
    } finally {
      resending = "";
    }
  }

  const DEFAULT_TOOLBAR_WIDTH = 152;
  const DEFAULT_TOOLBAR_HEIGHT = 36;

  function cancelSelectionSync(): void {
    if (selectionFrame) {
      window.cancelAnimationFrame(selectionFrame);
      selectionFrame = 0;
    }
  }

  function closeSelectionToolbar(): void {
    cancelSelectionSync();
    selectionToolbar = null;
  }

  function resolveArticleQuoteMeta(
    article: HTMLElement,
  ): { fullText: string; source: ChatQuoteSource } | null {
    if (article.id === "chat-message-goal") {
      return initialMessage
        ? { fullText: initialMessage, source: { type: "goal" } }
        : null;
    }
    if (article.id === "chat-message-result") {
      return result ? { fullText: result, source: { type: "result" } } : null;
    }
    const msgId =
      article.dataset.quoteMessageId ??
      (article.id.startsWith("chat-message-")
        ? article.id.slice("chat-message-".length)
        : "");
    if (!msgId) return null;
    const found =
      messages.find((m) => m.id === msgId) ??
      session.messages.find((m) => m.id === msgId);
    if (!found) return null;
    return {
      fullText: found.content,
      source: { type: "message", message_id: found.id },
    };
  }

  function syncSelectionToolbar(): void {
    selectionFrame = 0;
    if (!viewport || contextMenu || isPointerSelecting) {
      selectionToolbar = null;
      return;
    }
    const selection = window.getSelection();
    const article = findSelectedArticle(viewport, selection);
    if (!article) {
      selectionToolbar = null;
      return;
    }
    const meta = resolveArticleQuoteMeta(article);
    if (!meta) {
      selectionToolbar = null;
      return;
    }
    const extracted = extractArticleSelection(article, meta.fullText, selection);
    if (!extracted) {
      selectionToolbar = null;
      return;
    }

    const rangeRect = extracted.range.getBoundingClientRect();
    const viewportRect = viewport.getBoundingClientRect();
    const avoidRect = jumpBottomEl?.getBoundingClientRect() ?? null;
    const pos = computeSelectionToolbarPosition({
      rangeRect,
      viewportRect,
      windowWidth: window.innerWidth,
      windowHeight: window.innerHeight,
      toolbarWidth: selectionToolbarEl?.offsetWidth || DEFAULT_TOOLBAR_WIDTH,
      toolbarHeight: selectionToolbarEl?.offsetHeight || DEFAULT_TOOLBAR_HEIGHT,
      avoidRect,
    });
    if (!pos) {
      selectionToolbar = null;
      return;
    }

    const next = {
      x: pos.x,
      y: pos.y,
      placement: pos.placement,
      scrollTop: viewport.scrollTop,
      scrollLeft: viewport.scrollLeft,
      selectedText: extracted.selectedText,
      selectedQuote: extracted.selectedQuote,
      source: meta.source,
    };
    selectionToolbar = next;

    void tick().then(() => {
      if (selectionToolbar !== next || !selectionToolbarEl || !viewport || contextMenu) {
        return;
      }
      const measuredWidth = selectionToolbarEl.offsetWidth;
      const measuredHeight = selectionToolbarEl.offsetHeight;
      if (!measuredWidth || !measuredHeight) return;
      const currentSelection = window.getSelection();
      if (!currentSelection || currentSelection.isCollapsed || currentSelection.rangeCount !== 1) {
        return;
      }
      const refined = computeSelectionToolbarPosition({
        rangeRect: currentSelection.getRangeAt(0).getBoundingClientRect(),
        viewportRect: viewport.getBoundingClientRect(),
        windowWidth: window.innerWidth,
        windowHeight: window.innerHeight,
        toolbarWidth: measuredWidth,
        toolbarHeight: measuredHeight,
        avoidRect: jumpBottomEl?.getBoundingClientRect() ?? null,
      });
      if (!refined) {
        selectionToolbar = null;
        return;
      }
      if (
        Math.abs(refined.x - next.x) >= 1 ||
        Math.abs(refined.y - next.y) >= 1 ||
        refined.placement !== next.placement
      ) {
        selectionToolbar = {
          ...next,
          x: refined.x,
          y: refined.y,
          placement: refined.placement,
        };
      }
    });
  }

  function scheduleSelectionSync(): void {
    cancelSelectionSync();
    selectionFrame = window.requestAnimationFrame(() => {
      syncSelectionToolbar();
    });
  }

  function handleSelectionChange(): void {
    if (contextMenu || isPointerSelecting || !viewport) {
      closeSelectionToolbar();
      return;
    }
    const selection = window.getSelection();
    const article = findSelectedArticle(viewport, selection);
    if (!article) {
      closeSelectionToolbar();
      return;
    }
    scheduleSelectionSync();
  }

  $effect(() => {
    taskId;
    channel;
    untrack(() => {
      isPointerSelecting = false;
      closeSelectionToolbar();
      closeMessageMenu();
    });
  });

  $effect(() => {
    return () => {
      cancelSelectionSync();
    };
  });

  function openMessageMenu(
    event: MouseEvent,
    opts: {
      id: string;
      text: string;
      source: ChatQuoteSource;
      targetAgent?: AgentId;
    },
  ): void {
    event.preventDefault();
    event.stopPropagation();
    closeSelectionToolbar();
    const article = (event.currentTarget as HTMLElement | null)?.closest("article") ?? null;
    const extracted = extractArticleSelection(article, opts.text, window.getSelection());
    const selectedText = extracted?.selectedText ?? "";
    const selectedQuote = extracted?.selectedQuote ?? "";
    const anchorRect = (event.currentTarget as HTMLElement | null)?.getBoundingClientRect();
    const rawX =
      Number.isFinite(event.clientX) && event.clientX > 0
        ? event.clientX
        : (anchorRect?.left ?? 16) + 16;
    const rawY =
      Number.isFinite(event.clientY) && event.clientY > 0
        ? event.clientY
        : (anchorRect?.top ?? 16) + 16;
    const x = Math.max(8, Math.min(rawX, window.innerWidth - 208));
    const y = Math.max(8, Math.min(rawY, window.innerHeight - 196));
    contextMenu = {
      x,
      y,
      scrollTop: viewport?.scrollTop ?? 0,
      scrollLeft: viewport?.scrollLeft ?? 0,
      id: opts.id,
      fullText: opts.text,
      selectedText,
      selectedQuote,
      source: opts.source,
      targetAgent: opts.targetAgent,
    };
    void tick().then(() => menuFirstItem?.focus({ preventScroll: true }));
  }

  function closeMessageMenu(): void {
    contextMenu = null;
  }

  function applyQuote(source: ChatQuoteSource, text: string): void {
    draft.quote = { source, text };
    window.getSelection()?.removeAllRanges();
    closeSelectionToolbar();
    closeMessageMenu();
    composerRef?.focus();
  }

  function handleCardChoice(choice: string, detail?: string): void {
    const line = detail && detail !== choice ? `${choice} — ${detail}` : choice;
    const existing = draft.text.trim();
    draft.text = existing ? `${existing}\n${line}` : line;
    composerRef?.focus();
  }

  async function copyText(text: string): Promise<boolean> {
    closeSelectionToolbar();
    closeMessageMenu();
    try {
      await copyPlainText(text);
      session.notice = t("common.copiedToClipboard");
      return true;
    } catch {
      // Clipboard may be unavailable in restricted contexts.
      return false;
    }
  }

  async function copyStrippedPlainText(text: string): Promise<boolean> {
    return copyText(stripMarkdownToPlainText(text));
  }

  function editInComposer(text: string): void {
    closeSelectionToolbar();
    closeMessageMenu();
    composerRef?.loadTextForEdit(text);
  }

  function createFollowUpTask(text: string): void {
    if (session.taskDraft.busy) return;
    closeSelectionToolbar();
    closeMessageMenu();
    const workspace =
      session.selectedRoot?.workspace ||
      session.activeWorkspace ||
      session.projectWorkspace;
    const link = `polaris://conversation/${taskId}`;
    session.taskDraft.goal = buildFollowUpTaskGoal({
      taskId,
      messageText: text,
      prefix: t("chat.followUpGoalPrefix", { link }),
    });
    session.focusTaskGoal = true;
    if (onNewTaskInWorkspace && workspace) {
      onNewTaskInWorkspace(workspace);
    } else {
      if (workspace) session.chooseProjectWorkspace(workspace);
      session.newTask();
    }
  }

  const hasBrief = $derived(
    Boolean(
      agentNode &&
        (agentNode.instruction ||
          agentNode.result ||
          agentNode.verification?.criteria.length ||
          agentNode.verification?.checks.length),
    ),
  );
</script>

<svelte:document onselectionchange={handleSelectionChange} />

<svelte:window
  onpointerdown={(event) => {
    const targetEl = event.target instanceof Element ? event.target : null;
    if (
      contextMenu &&
      (!targetEl || !targetEl.closest(".msg-context-menu"))
    ) {
      closeMessageMenu();
    }
    if (targetEl?.closest(".selection-quote-bar")) {
      return;
    }
    if (selectionToolbar) {
      closeSelectionToolbar();
    }
    if (
      event.button === 0 &&
      !event.ctrlKey &&
      event.target instanceof Node &&
      viewport?.contains(event.target)
    ) {
      isPointerSelecting = true;
    }
  }}
  onpointerup={() => {
    if (!isPointerSelecting) return;
    isPointerSelecting = false;
    scheduleSelectionSync();
  }}
  onpointercancel={() => {
    if (!isPointerSelecting) return;
    isPointerSelecting = false;
    closeSelectionToolbar();
  }}
  onresize={() => {
    if (selectionToolbar) closeSelectionToolbar();
  }}
  onkeydown={(event) => {
    if (event.key === "Escape") {
      if (contextMenu) {
        event.preventDefault();
        closeMessageMenu();
      } else if (selectionToolbar) {
        event.preventDefault();
        closeSelectionToolbar();
      }
    }
  }}
/>

<section class="chat-studio" aria-label={title}>
  {#if mode === "dm" && agentNode}
    {@const isNotableAgentStatus =
      agentNode.status === "failed" ||
      agentNode.status === "waiting" ||
      agentNode.status === "cancelled"}
    <div class="dm-strip">
      <div class="dm-strip-left">
        <span class="dm-role-icon" data-role={agentNode.role} title={roleTypeLabel(agentNode.role)}>
          <User size={13} />
        </span>
        <strong>{memberLabel(session.agents, agentNode.id)}</strong>
        {#if isNotableAgentStatus}
          <span
            class="pill sm-pill"
            class:failed={agentNode.status === "failed"}
            class:waiting={agentNode.status === "waiting"}
            title={agentStatusDetail(agentNode.status, agentNode.wait_reason, agentNode.wait_target)}
            aria-label={agentStatusDetail(agentNode.status, agentNode.wait_reason, agentNode.wait_target)}
            data-status={agentNode.status}
          >
            <span
              class="status-dot"
              class:failed={agentNode.status === "failed"}
              class:waiting={agentNode.status === "waiting"}
            ></span>
            {agentStatusLabel(agentNode.status, agentNode.wait_reason)}
          </span>
        {:else}
          <span
            class="status-dot"
            class:running={agentNode.status === "running"}
            class:succeeded={agentNode.status === "succeeded"}
            role="img"
            title={agentStatusDetail(agentNode.status, agentNode.wait_reason, agentNode.wait_target)}
            aria-label={agentStatusDetail(agentNode.status, agentNode.wait_reason, agentNode.wait_target)}
            data-status={agentNode.status}
          ></span>
        {/if}
      </div>
      <div class="dm-strip-actions">
        {#if hasBrief}
          <button
            type="button"
            class="icon-btn dm-icon-btn"
            class:brief-active={showBrief}
            aria-label={t("chat.briefAndResult")}
            title={t("chat.briefAndResult")}
            aria-pressed={showBrief}
            onclick={() => (showBrief = !showBrief)}
          >
            <Info size={14} />
          </button>
        {/if}
        {#if canStopMember && onStopMember}
          <button
            type="button"
            class="danger sm dm-stop-btn"
            aria-label={stoppingMember ? t("chat.stopping") : t("chat.stopMember")}
            title={stoppingMember ? t("chat.stopping") : t("chat.stopMember")}
            disabled={!session.connected || stoppingMember}
            onclick={() => void onStopMember()}
          >
            <Square size={11} />
            <span>{stoppingMember ? t("chat.stopping") : t("chat.stop")}</span>
          </button>
        {/if}
      </div>
    </div>
  {/if}

  {#if showBrief && agentNode}
    <div class="agent-brief">
      {#if agentNode.instruction}
        <div class="brief-item">
          <span class="brief-label">{t("chat.instruction")}</span>
          <Markdown text={agentNode.instruction} />
        </div>
      {/if}
      {#if (agentNode.verification?.criteria.length ?? 0) > 0}
        <div class="brief-item">
          <span class="brief-label">{t("chat.criteria")}</span>
          <ul>
            {#each agentNode.verification?.criteria ?? [] as item}
              <li>{item}</li>
            {/each}
          </ul>
        </div>
      {/if}
      {#if (agentNode.verification?.checks.length ?? 0) > 0}
        <div class="brief-item">
          <span class="brief-label">{t("chat.checks")}</span>
          <div class="brief-checks">
            {#each agentNode.verification?.checks ?? [] as cmd}
              <code>{cmd}</code>
            {/each}
          </div>
        </div>
      {/if}
      {#if agentNode.result}
        <div class="brief-item">
          <span class="brief-label">{t("chat.result")}</span>
          <Markdown text={agentNode.result} />
        </div>
      {/if}
    </div>
  {/if}

  <div class="chat-body-wrap">
    {#snippet threadContent()}
      {#if qualityDM && agentNode}
        <QualityHistory {session} reviewer={agentNode} />
      {/if}

      {#if initialMessage || initialImages.length || initialArtifacts.length}
        <article
          class="msg static-msg from-user"
          id="chat-message-goal"
          tabindex="-1"
          oncontextmenu={(event) => {
            if (initialMessage) {
              openMessageMenu(event, {
                id: "initial",
                text: initialMessage,
                source: { type: "goal" },
              });
            }
          }}
        >
          <div class="msg-gutter">
            <span class="msg-avatar" data-role="user" aria-label={t("common.you")}><User size={14} /></span>
          </div>
          <div class="msg-main">
            <div class="msg-content">
              {#if initialMessage}
                <Markdown text={initialMessage} mode="user" />
              {/if}
              <ImagePreviews images={initialImages} />
              {#each initialArtifacts as artifact (artifact.id)}
                <ArtifactAttachment {session} {taskId} {artifact} />
              {/each}
            </div>
            {#if initialMessage.trim()}
              <MessageQuickActions
                text={initialMessage}
                busy={draft.busy}
                oncopy={copyText}
                onquote={() => applyQuote({ type: "goal" }, initialMessage)}
                onedit={() => editInComposer(initialMessage)}
              />
            {/if}
          </div>
        </article>
      {/if}

      {#each timeline as item, idx (item.id)}
        {#if item.type === "date"}
          <div class="date-divider"><span>{item.label}</span></div>
        {:else if item.type === "tool_group"}
          {@const isTrailingLive =
            idx === timeline.length - 1 &&
            Boolean(liveAgentSummary) &&
            item.sender.type === "role" &&
            item.sender.role === agentNode?.id}
          <ToolStepGroup
            expansion={session.toolGroup(item.messages[0])}
            messages={item.messages}
            liveSummary={isTrailingLive ? liveAgentSummary : null}
            recentRuns={session.recentRuns}
            oncontextmenu={openMessageMenu}
          />
        {:else}
          <ChatMessageRow
            {session}
            message={item.message}
            {mode}
            {role}
            grouped={item.grouped}
            busy={draft.busy}
            {resending}
            {resendAttempts}
            {resendError}
            {resolveQuoteSender}
            oncontextmenu={openMessageMenu}
            oncopy={copyText}
            onquote={applyQuote}
            onedit={editInComposer}
            onnewtask={createFollowUpTask}
            onresend={(msg, rec) => void resend(msg, rec)}
            onjumpQuote={jumpToQuote}
            {onselectAgent}
            onSelectChoice={mode === "assistant" ? handleCardChoice : undefined}
          />
        {/if}
      {/each}

      {#if generation}
        <div class="generation">
          <div class="generation-status" aria-live="polite" aria-busy="true">
            <span class="status-dot running" aria-hidden="true"></span>
            {generation.status ? tDynamic(generation.status) : t("chat.generating")}
          </div>
          {#if generation.text}
            <div class="generation-text">
              <Markdown text={generation.text} rich={mode === "assistant"} />
            </div>
          {/if}
          {#if generation.detail}
            <pre class="generation-detail" bind:this={detailViewport}>{generation.detail}</pre>
          {/if}
        </div>
      {:else if thinkingPlaceholder}
        <div class="thinking-placeholder" aria-live="polite">
          <span
            class="status-dot"
            class:running={!(
              (mode === "assistant" && stoppingTask) ||
              (mode === "dm" && stoppingMember)
            )}
            class:connecting={Boolean(
              (mode === "assistant" && stoppingTask) ||
                (mode === "dm" && stoppingMember),
            )}
            aria-hidden="true"
          ></span>
          <span class="thinking-placeholder-text">
            <EntityText text={thinkingPlaceholder} compact />
          </span>
        </div>
      {/if}

      {#if result}
        <article
          class="msg static-msg"
          id="chat-message-result"
          tabindex="-1"
          oncontextmenu={(event) =>
            openMessageMenu(event, {
              id: "result",
              text: result,
              source: { type: "result" },
            })}
        >
          <div class="msg-gutter">
            <span class="msg-avatar" data-role="assistant"><Compass size={15} /></span>
          </div>
          <div class="msg-main">
            <div class="msg-header">
              <strong class="msg-sender">{t("role.assistant")}</strong>
              <span class="delivery-mark" role="img" aria-label={t("chat.delivered")} title={t("chat.delivered")}>
                <CheckCircle2 size={13} />
              </span>
            </div>
            <div class="msg-content delivery-box" data-quote-content>
              <Markdown
                text={result}
                rich={mode === "assistant"}
                onSelectChoice={mode === "assistant" ? handleCardChoice : undefined}
              />
            </div>
            {#if result.trim()}
              <MessageQuickActions
                text={result}
                busy={draft.busy}
                oncopy={copyText}
                onquote={() => applyQuote({ type: "result" }, result)}
                onnewtask={() => createFollowUpTask(result)}
              />
            {/if}
          </div>
        </article>
      {/if}

      {#if failedTask}
        <div class="failure-wrap">
          <section class="task-failure">
            <p role="status"><AlertCircle size={14} /> {t("chat.taskIncomplete")}</p>
            {#if failure}
              <details>
                <summary>{t("chat.errorDetails")}</summary>
                <p>{tDynamic(failure)}</p>
              </details>
            {/if}
            <div class="row-gap">
              {#if session.ready}
                <button
                  type="button"
                  class="sm primary"
                  disabled={retrying}
                  onclick={onretry}
                >
                  <RotateCcw size={13} />
                  {retrying ? t("common.retrying") : t("chat.retryFailedTask")}
                </button>
              {/if}
              <button
                type="button"
                class="sm"
                disabled={!!retrying}
                onclick={() =>
                  session.openSettings(session.connected ? "models" : "connection")}
              >
                {session.connected ? t("chat.modelSettings") : t("launch.connectionSettings")}
              </button>
              {#if onIgnore}
                <button
                  type="button"
                  class="sm ghost"
                  disabled={retrying}
                  title={t("chat.ignoreTitle")}
                  onclick={onIgnore}
                >
                  {t("app.ignoreTask")}
                </button>
              {/if}
            </div>
            {#if retryError}
              <p role="alert">{t("chat.unableToRecover", { error: tDynamic(retryError) })}</p>
            {/if}
          </section>
        </div>
      {/if}

      {#if draft.failed}
        <article class="msg static-msg from-user failed-row">
          <div class="msg-gutter">
            <span class="msg-avatar" data-role="user" aria-label={t("common.you")}><User size={14} /></span>
          </div>
          <div class="msg-main">
            <div class="msg-content failed-box">
              {#if draft.failed.quote}
                <blockquote class="inline-quote">{draft.failed.quote.text}</blockquote>
              {/if}
              {#if draft.failed.content}<p class="msg-text">{draft.failed.content}</p>{/if}
              <ImagePreviews images={draft.failed.images ?? []} />
              <PendingFiles files={draft.failed.files ?? []} />
            </div>
            <div class="failed-footer">
              <div class="failed-hint" role="alert">
                <AlertCircle size={12} />
                <span>
                  {draft.busy
                    ? t("common.retrying")
                    : t("chat.sendFailed", { error: tDynamic(draft.error) })}
                </span>
              </div>
              <div class="failed-actions">
                <button
                  type="button"
                  class="sm primary failed-action-btn"
                  disabled={!session.connected || session.updating || draft.busy || Boolean(resending)}
                  onclick={() => void retryFailed()}
                >
                  <RotateCcw size={12} />
                  <span>{draft.busy ? t("common.retrying") : t("common.retry")}</span>
                </button>
                <button
                  type="button"
                  class="sm ghost failed-action-btn"
                  disabled={draft.busy || Boolean(resending)}
                  onclick={editFailed}
                >
                  <Pencil size={12} />
                  <span>{t("common.edit")}</span>
                </button>
                <button
                  type="button"
                  class="sm ghost failed-action-btn"
                  disabled={draft.busy}
                  onclick={discardFailed}
                >
                  <Trash2 size={12} />
                  <span>{t("chat.discardFailed")}</span>
                </button>
              </div>
            </div>
          </div>
        </article>
      {/if}
    {/snippet}

    <div class="chat-stream-stage">
      <div
        class="chat-stream"
        class:locating={sourceAnchor !== null}
        bind:this={viewport}
        onfocusout={(event) => {
          if (event.target === sourceAnchor) sourceAnchor = null;
        }}
        onclickcapture={onDisclosure}
        onkeydowncapture={(event) => {
          if (event.key === "Enter" || event.key === " ") onDisclosure(event);
        }}
        onscrollcapture={(event) => {
          if (!selectionToolbar) return;
          if (event.target === viewport) {
            if (
              viewport.scrollTop !== selectionToolbar.scrollTop ||
              viewport.scrollLeft !== selectionToolbar.scrollLeft
            ) {
              closeSelectionToolbar();
            }
          } else {
            closeSelectionToolbar();
          }
        }}
        onscroll={() => {
          if (!viewport) return;
          scheduleOutlineSync();
          // The browser may deliver a scroll event already queued before the menu opened.
          if (contextMenu && (viewport.scrollTop !== contextMenu.scrollTop ||
            viewport.scrollLeft !== contextMenu.scrollLeft)) closeMessageMenu();
          if (viewport.scrollTop === lastScrollTop) return;
          if (pendingScrollRestore !== null) {
            clearPendingScrollRestore();
          }
          if (autoScrollingToBottom) {
            // Release guard if the reader scrolls back upward mid-animation.
            if (viewport.scrollTop < autoScrollLastTop - 2) {
              clearAutoScrollToBottom();
              sourceAnchor = null;
              updateScrollPosition();
              follow = !moreBelow;
              persistScrollPosition();
              return;
            }
            autoScrollLastTop = Math.max(autoScrollLastTop, viewport.scrollTop);
            sourceAnchor = null;
            updateScrollPosition();
            follow = true;
            if (!moreBelow) {
              clearAutoScrollToBottom();
            }
            persistScrollPosition();
            return;
          }
          // A loading placeholder can disappear and clamp scrollTop, then an
          // image can grow before that scroll event reaches us. Measure how far
          // the reader moved against the previous end as well as the new one.
          const stayedNearEnd = following && lastScrollEnd - viewport.scrollTop < followDistance;
          sourceAnchor = null;
          updateScrollPosition();
          follow = stayedNearEnd || !moreBelow;
          persistScrollPosition();
        }}
      >
        <div class="chat-content" bind:this={messageList}>{@render threadContent()}</div>
      </div>

      {#if moreBelow}
        <button
          type="button"
          class="jump-bottom"
          class:is-streaming={isStreaming}
          class:has-unread={unreadNewCount > 0}
          data-streaming={isStreaming ? "true" : undefined}
          data-unread-count={unreadNewCount > 0 ? String(unreadNewCount) : undefined}
          bind:this={jumpBottomEl}
          onclick={scrollToBottom}
          aria-label={t("chat.scrollToLatest")}
        >
          {#if isStreaming}
            <span class="status-dot running jump-live-dot" aria-hidden="true"></span>
          {/if}
          <ArrowDown size={13} />
          {#if unreadNewCount > 0}
            <span class="jump-unread-badge">
              {t("chat.unreadNewCount", { count: unreadNewCount })}
            </span>
          {:else}
            <span>{isStreaming ? t("chat.latestStreaming") : t("chat.latestMessages")}</span>
          {/if}
        </button>
      {/if}
    </div>

    {#if outlineOpen}
      <ConversationOutline
        nodes={outlineNodes}
        activeDomId={activeOutlineDomId}
        onJump={jumpToOutlineNode}
        onClose={() => onCloseOutline?.()}
      />
    {/if}
  </div>

  <ChatComposer
    bind:this={composerRef}
    {session}
    {taskId}
    {mode}
    {role}
    {failedTask}
    busy={draft.busy}
    {resending}
    canStop={mode !== "dm" && canStopTask}
    stopping={stoppingTask}
    onStop={onStopTask}
    {canToggleMemory}
    {sentHistory}
    {onSlashCommand}
    bind:draft={draft.text}
    bind:draftQuote={draft.quote}
    quoteSender={draft.quote ? resolveQuoteSender(draft.quote.source) : ""}
    bind:recipients={draft.recipients}
    bind:broadcast={draft.broadcast}
    clipboard={draft.clipboard}
    onsubmit={submit}
  />
</section>

{#if selectionToolbar && !contextMenu}
  <div
    class="selection-quote-bar"
    role="toolbar"
    tabindex="-1"
    aria-label={t("chat.selectionActions")}
    data-placement={selectionToolbar.placement}
    bind:this={selectionToolbarEl}
    style:left={`${selectionToolbar.x}px`}
    style:top={`${selectionToolbar.y}px`}
    onpointerdown={(event) => event.preventDefault()}
    oncontextmenu={(event) => event.preventDefault()}
  >
    <button
      type="button"
      class="selection-bar-btn is-primary"
      disabled={draft.busy}
      onclick={() =>
        selectionToolbar &&
        applyQuote(selectionToolbar.source, selectionToolbar.selectedQuote)}
    >
      <Quote size={12} />
      <span>{t("chat.quote")}</span>
    </button>
    <button
      type="button"
      class="selection-bar-btn"
      onclick={() => selectionToolbar && void copyText(selectionToolbar.selectedText)}
    >
      <Copy size={12} />
      <span>{t("chat.copy")}</span>
    </button>
  </div>
{/if}

{#if contextMenu}
  <div
    class="msg-context-menu"
    role="menu"
    aria-label={t("chat.messageActions")}
    style:left={`${contextMenu.x}px`}
    style:top={`${contextMenu.y}px`}
  >
    {#if contextMenu.selectedText}
      <button
        type="button"
        role="menuitem"
        bind:this={menuFirstItem}
        onclick={() => contextMenu && void copyText(contextMenu.selectedText)}
      >
        <Copy size={13} />
        <span>{t("chat.copySelection")}</span>
      </button>
      <button
        type="button"
        role="menuitem"
        onclick={() => contextMenu && void copyText(contextMenu.fullText)}
      >
        <Copy size={13} />
        <span>{t("chat.copyMessage")}</span>
      </button>
    {:else}
      <button
        type="button"
        role="menuitem"
        bind:this={menuFirstItem}
        onclick={() => contextMenu && void copyText(contextMenu.fullText)}
      >
        <Copy size={13} />
        <span>{t("chat.copyMessage")}</span>
      </button>
    {/if}
    <button
      type="button"
      role="menuitem"
      onclick={() =>
        contextMenu &&
        void copyStrippedPlainText(contextMenu.selectedText || contextMenu.fullText)}
    >
      <FileText size={13} />
      <span>{t("chat.copyPlainText")}</span>
    </button>
    <button
      type="button"
      role="menuitem"
      disabled={draft.busy}
      onclick={() =>
        contextMenu &&
        applyQuote(
          contextMenu.source,
          contextMenu.selectedQuote || contextMenu.fullText,
        )}
    >
      <Reply size={13} />
      <span>{contextMenu.selectedQuote ? t("chat.quoteSelection") : t("chat.quoteReply")}</span>
    </button>
    {#if contextMenu.targetAgent && onselectAgent}
      <button
        type="button"
        role="menuitem"
        onclick={() => {
          const target = contextMenu?.targetAgent;
          closeMessageMenu();
          if (target) onselectAgent?.(target);
        }}
      >
        <MessageSquare size={13} />
        <span>{t("chat.viewMemberThread")}</span>
      </button>
    {/if}
  </div>
{/if}

<style>
  .chat-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-canvas);
  }

  .dm-strip {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 20px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    font-size: 12px;
    flex-shrink: 0;
  }

  .dm-strip-left {
    display: flex;
    align-items: center;
    gap: 7px;
    color: var(--text-secondary);
    min-width: 0;
    flex-wrap: nowrap;
    overflow: hidden;
  }

  .dm-strip-left strong {
    color: var(--text-primary);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .dm-role-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    color: var(--role-assistant);
  }

  .dm-role-icon[data-role="tech_director"] {
    color: var(--role-director);
  }

  .dm-role-icon[data-role="quality_gate"] {
    color: var(--role-qa);
  }

  .dm-role-icon[data-role="executor"] {
    color: var(--role-executor);
  }

  .dm-strip-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .dm-icon-btn {
    width: 26px;
    height: 26px;
  }

  .dm-stop-btn {
    padding: 3px 8px;
    font-size: 11.5px;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
    flex-shrink: 0;
  }

  .brief-active {
    background: var(--accent-soft) !important;
    color: var(--text-primary) !important;
  }

  .agent-brief {
    padding: 12px 20px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    display: flex;
    flex-direction: column;
    gap: 10px;
    max-height: 220px;
    overflow-y: auto;
    flex-shrink: 0;
  }

  .brief-item {
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .brief-label {
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--text-muted);
  }

  .brief-item ul {
    margin: 0;
    padding-left: 18px;
    font-size: 12.5px;
    color: var(--text-secondary);
    line-height: 1.55;
  }

  .brief-checks {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .brief-checks code {
    padding: 2px 7px;
    border-radius: 5px;
    background: var(--bg-code);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
  }

  .chat-body-wrap {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: row;
  }

  .chat-stream-stage {
    position: relative;
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }

  .chat-stream {
    flex: 1;
    overflow-y: auto;
    padding: 14px 0 22px;
  }

  /* Native anchoring emits a scroll on reflow, just like a reader scrolling
     away. While locating a source, let the observer keep that row in view. */
  .chat-stream.locating {
    overflow-anchor: none;
  }

  .chat-content {
    display: flex;
    flex-direction: column;
  }

  .generation {
    padding: 12px 24px 8px 70px;
    overflow-wrap: anywhere;
  }

  .thinking-placeholder {
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 10px 24px 8px 70px;
    color: var(--text-secondary);
    font-size: 12.5px;
    line-height: 1.45;
  }

  .thinking-placeholder-text {
    animation: thinking-breathe 2.2s ease-in-out infinite;
  }

  @keyframes thinking-breathe {
    0%,
    100% {
      opacity: 0.95;
    }
    50% {
      opacity: 0.56;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .thinking-placeholder-text {
      animation: none;
    }
  }

  .generation-status {
    display: flex;
    align-items: center;
    gap: 9px;
    color: var(--text-secondary);
    font-size: 12px;
  }

  .generation-text {
    margin: 6px 0 0;
    max-width: 860px;
    font-size: 14px;
    line-height: 1.62;
    color: var(--text-primary);
  }

  .generation-detail {
    margin: 8px 0 0;
    max-width: 860px;
    max-height: 240px;
    overflow: auto;
    padding: 9px 11px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--border-subtle);
    background: var(--bg-code);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.54;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .date-divider {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 24px 6px;
    color: var(--text-muted);
    font-size: 11px;
  }

  .date-divider::before,
  .date-divider::after {
    content: "";
    flex: 1;
    height: 1px;
    background: var(--border-subtle);
  }

  /* Static Goal / Result / Failed Message Rows (matching ChatMessageRow layout) */
  .static-msg {
    position: relative;
    display: grid;
    grid-template-columns: 34px minmax(0, 1fr);
    gap: 12px;
    padding: 8px 24px;
    transition: background 0.12s ease;
  }

  .static-msg.from-user {
    background: var(--msg-user-bg);
  }

  .static-msg:hover {
    background: var(--msg-hover-bg);
  }

  .static-msg:focus {
    outline: none;
  }

  .static-msg:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -3px;
  }

  .static-msg:global(.msg-flash) {
    animation: static-flash 1.4s ease;
  }

  @keyframes static-flash {
    0% {
      background: var(--accent-soft);
    }
    100% {
      background: transparent;
    }
  }

  .selection-quote-bar {
    position: fixed;
    z-index: 50;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    padding: 4px;
    border-radius: var(--radius-pill);
    background: var(--bg-glass);
    backdrop-filter: blur(12px);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-lg);
    animation: selection-bar-in-above 0.14s cubic-bezier(0.22, 1, 0.36, 1);
  }

  .selection-quote-bar:focus {
    outline: none;
  }

  .selection-quote-bar[data-placement="below"] {
    animation-name: selection-bar-in-below;
  }

  @keyframes selection-bar-in-above {
    from {
      opacity: 0;
      transform: translateY(4px) scale(0.97);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }

  @keyframes selection-bar-in-below {
    from {
      opacity: 0;
      transform: translateY(-4px) scale(0.97);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }

  .selection-bar-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 4px 10px;
    border: 0;
    border-radius: var(--radius-pill);
    background: transparent;
    color: var(--text-primary);
    font-size: 12px;
    font-weight: 500;
    line-height: 1.3;
  }

  .selection-bar-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: transparent;
  }

  .selection-bar-btn.is-primary {
    background: var(--accent);
    color: var(--accent-ink);
    font-weight: 600;
  }

  .selection-bar-btn.is-primary:hover:not(:disabled) {
    background: var(--accent-hover);
  }

  .msg-context-menu {
    position: fixed;
    z-index: 120;
    min-width: 176px;
    padding: 4px;
    border-radius: 10px;
    background: var(--bg-surface);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-lg);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .msg-context-menu button {
    width: 100%;
    justify-content: flex-start;
    gap: 8px;
    padding: 7px 10px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--text-primary);
    font-size: 12.5px;
    font-weight: 500;
  }

  .msg-context-menu button:hover:not(:disabled) {
    background: var(--bg-surface-2);
  }

  .static-msg .msg-gutter {
    display: flex;
    justify-content: center;
    padding-top: 1px;
  }

  .static-msg .msg-avatar {
    width: 34px;
    height: 34px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    font-size: 12px;
    font-weight: 650;
    background: var(--role-assistant-soft);
    color: var(--role-assistant);
    border: 1px solid color-mix(in srgb, var(--role-assistant) 24%, transparent);
  }

  .static-msg .msg-avatar[data-role="user"] {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .static-msg .msg-main {
    min-width: 0;
    max-width: 860px;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .static-msg.from-user .msg-main {
    padding-top: 4px;
  }

  .static-msg .msg-header {
    display: flex;
    align-items: center;
    gap: 7px;
  }

  .static-msg .msg-sender {
    font-size: 13.5px;
    font-weight: 620;
    color: var(--text-primary);
  }

  .static-msg .delivery-mark {
    display: inline-flex;
    align-items: center;
    color: var(--status-success);
  }

  .static-msg .msg-text {
    white-space: pre-wrap;
    font-size: 14px;
    line-height: 1.62;
    color: var(--text-primary);
  }

  .static-msg .delivery-box {
    padding: 11px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid color-mix(in srgb, var(--status-success) 28%, var(--border));
  }

  .failed-box {
    padding: 8px 12px;
    border-radius: var(--radius-sm);
    border: 1px solid color-mix(in srgb, var(--status-danger) 45%, transparent);
    background: var(--status-danger-soft);
  }

  .inline-quote {
    margin: 0 0 6px;
    padding-left: 8px;
    border-left: 2px solid var(--border-strong);
    font-size: 12px;
    color: var(--text-muted);
  }

  .failed-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 3px;
  }

  .failed-hint {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 11.5px;
    color: var(--status-danger);
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .failed-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .failed-action-btn {
    padding: 3px 9px;
    font-size: 11.5px;
  }

  /* Task Failure Recovery Block */
  .failure-wrap {
    padding: 10px 24px 6px 70px;
    max-width: 930px;
  }

  .task-failure {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 8px;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--status-danger-soft);
    border: 1px solid color-mix(in srgb, var(--status-danger) 30%, transparent);
    font-size: 13px;
    overflow-wrap: anywhere;
  }

  .task-failure > p {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--status-danger);
    font-weight: 550;
  }

  .jump-bottom {
    position: absolute;
    bottom: 14px;
    inset-inline: 0;
    margin-inline: auto;
    width: fit-content;
    padding: 6px 12px;
    border-radius: var(--radius-pill);
    background: var(--bg-glass);
    backdrop-filter: blur(10px);
    box-shadow: var(--shadow-md);
    font-size: 12px;
  }

  .jump-bottom.is-streaming {
    border-color: var(--border-strong);
    color: var(--text-primary);
  }

  .jump-bottom.has-unread {
    border-color: var(--accent-border);
    color: var(--accent);
    font-weight: 560;
  }

  .jump-unread-badge {
    font-variant-numeric: tabular-nums;
  }

  .jump-live-dot {
    width: 6px;
    height: 6px;
    flex-shrink: 0;
  }

  @media (max-width: 600px) {
    .static-msg {
      padding: 7px 12px;
      gap: 9px;
      grid-template-columns: 28px minmax(0, 1fr);
    }
    .static-msg .msg-avatar {
      width: 28px;
      height: 28px;
      border-radius: 7px;
      font-size: 11px;
    }
    .dm-strip {
      padding: 7px 12px;
    }
    .failure-wrap {
      padding: 8px 12px;
    }
    .thinking-placeholder,
    .generation {
      padding-left: 49px;
      padding-right: 12px;
    }
    .date-divider {
      padding: 8px 12px 4px;
    }
  }
</style>
