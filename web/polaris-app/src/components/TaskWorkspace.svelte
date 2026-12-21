<script lang="ts">
  import { onMount, setContext, tick, untrack } from "svelte";
  import {
    Square,
    Archive,
    Radar,
    Timer,
    Clock,
    Cpu,
    Footprints,
    Users,
    Activity,
    Files,
    Hash,
    Download,
    GitCompare,
    X,
    Search,
    ListTree,
    PanelLeftOpen,
    ChevronLeft,
    ChevronRight,
  } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import type { SlashCommandId } from "../lib/chat-interaction";
  import { DEFAULT_SETTINGS, type AgentId, type ArtifactRef } from "../lib/protocol/generated";
  import { observeRead } from "../lib/read-receipt";
  import { connectionDetailLabel, t, tDynamic, taskStatusLabel } from "../lib/i18n";
  import { formatDuration, formatTokens } from "../lib/format";
  import { sanitizeTaskGoal, taskDisplayTitle } from "../lib/sidebar-tasks";
  import {
    assistantMainMessages,
    conversationKey,
    findMessageChannel,
    memberLabel,
    memberMessages,
    publicGroupMessages,
    rootAssistant,
  } from "../lib/chat";
  import {
    artifactWorkbenchContext,
    collectTaskArtifacts,
    type DockedCardItem,
    type TaskArtifactIndex,
    type TaskArtifactWorkbenchController,
  } from "../lib/artifact-workbench";
  import {
    downloadArtifactBytes,
    formatArtifactSize,
    getCachedArtifactBytes,
    isDiffableArtifact,
    readArtifactBytes,
  } from "../lib/artifacts";
  import { activeTheme } from "../lib/active-theme.svelte";
  import {
    findPreviewPlugin,
    type ArtifactPreviewPlugin,
  } from "../lib/preview-plugins.svelte";
  import {
    MAX_ARTIFACT_PANEL_WIDTH,
    MIN_ARTIFACT_PANEL_WIDTH,
    uiPreferences,
  } from "../lib/ui-preferences.svelte";
  import {
    buildConversationJson,
    buildConversationMarkdown,
    downloadConversationFile,
    exportFilename,
    revealToolStepForSearch,
    searchConversation,
    visibleConversationChannels,
    type ConversationExportFormat,
    type ConversationExportScope,
    type ConversationSearchScope,
  } from "../lib/conversation-tools";
  import RoleTree from "./RoleTree.svelte";
  import ActivityFeed from "./ActivityFeed.svelte";
  import ModelUsage from "./ModelUsage.svelte";
  import ChatThread from "./ChatThread.svelte";
  import ConversationFindBar from "./ConversationFindBar.svelte";
  import ConversationExportMenu from "./ConversationExportMenu.svelte";
  import TaskAssignments from "./TaskAssignments.svelte";
  import TaskMemoryToggle from "./TaskMemoryToggle.svelte";
  import ArtifactWorkbench from "./ArtifactWorkbench.svelte";
  import ArtifactImageLightbox from "./ArtifactImageLightbox.svelte";
  import ArtifactDiffView from "./ArtifactDiffView.svelte";
  import Markdown from "./Markdown.svelte";
  import { parsePauseReason } from "../lib/pause-reason";

  let {
    session,
    onOpen,
    onNewTask,
    onNewTaskInWorkspace,
    sidebarCollapsed = false,
    shortcutMod = "⌘",
    onExpandSidebar,
    canGoBack = false,
    canGoForward = false,
    backTitle = null,
    forwardTitle = null,
    onNavigateBack,
    onNavigateForward,
  }: {
    session: Session;
    onOpen: (id: string) => void;
    onNewTask?: () => void;
    onNewTaskInWorkspace?: (workspace: string) => void;
    sidebarCollapsed?: boolean;
    shortcutMod?: string;
    onExpandSidebar?: () => void;
    canGoBack?: boolean;
    canGoForward?: boolean;
    backTitle?: string | null;
    forwardTitle?: string | null;
    onNavigateBack?: () => void;
    onNavigateForward?: () => void;
  } = $props();
  const navBackLabel = $derived(
    backTitle
      ? t("ws.nav.backTo", { title: backTitle, shortcut: `${shortcutMod}[` })
      : t("ws.nav.back", { shortcut: `${shortcutMod}[` }),
  );
  const navForwardLabel = $derived(
    forwardTitle
      ? t("ws.nav.forwardTo", { title: forwardTitle, shortcut: `${shortcutMod}]` })
      : t("ws.nav.forward", { shortcut: `${shortcutMod}]` }),
  );
  const ownTask = $derived(session.tasks.find((task) => task.id === session.selected));
  const parentTask = $derived(session.tasks.find((task) => task.id === ownTask?.owner?.task_id));
  const ownedTasks = $derived(session.tasks.filter((task) => task.owner?.task_id === session.selected));
  let showTreeUsage = $state(true);
  let usagePinned = $state(false);
  let usageHovered = $state(false);
  const displayedUsage = $derived(showTreeUsage ? session.progress.subtree_usage : session.progress.recorded_usage);
  const uncachedInputTokens = $derived(
    Math.max(
      0,
      displayedUsage.input_tokens -
        displayedUsage.cached_input_tokens -
        displayedUsage.input_tokens_without_cache_breakdown,
    ),
  );
  const hasCacheBreakdown = $derived(
    displayedUsage.cached_input_tokens > 0 || uncachedInputTokens > 0,
  );
  const isTaskActive = $derived(
    session.status === "running" || session.status === "pending",
  );
  // An agent may finish many tools before its first turn reports usage.
  const missingUsage = $derived(isTaskActive ? t("ws.usagePending") : t("ws.usageUnrecorded"));
  const isAbnormalTaskStatus = $derived(
    session.status === "failed" ||
      session.status === "halted" ||
      session.status === "aborted",
  );
  const tokenSummaryLabel = $derived(
    displayedUsage.metered_events
      ? `${formatTokens(displayedUsage.input_tokens + displayedUsage.output_tokens)} tok`
      : session.progress.tokens_used
        ? `${formatTokens(session.progress.tokens_used)} tok`
        : missingUsage,
  );
  const hasUsageDetail = $derived(
    Boolean(displayedUsage.metered_events || session.progress.tokens_used || ownedTasks.length),
  );
  const showUsageDetail = $derived(hasUsageDetail && (usagePinned || usageHovered));

  function toggleUsageDetail(): void {
    if (!hasUsageDetail) return;
    if (usagePinned) {
      usagePinned = false;
      usageHovered = false;
    } else {
      usagePinned = true;
    }
  }

  let activeChannel = $state("assistant");
  let panel = $state<"team" | "activity" | "artifacts" | null>(null);
  let artifactViewMode = $state<"list" | "preview" | "card">("list");
  let selectedArtifactId = $state<string | null>(null);
  let diffMode = $state(false);
  let diffBaseId = $state<string | null>(null);
  let dockedCard = $state<DockedCardItem | null>(null);
  let lightboxArtifactId = $state<string | null>(null);
  let modalArtifactId = $state<string | null>(null);
  let modalDialog = $state<HTMLDialogElement>();
  let modalHost = $state<HTMLElement>();
  let modalBytes = $state<Uint8Array | null>(null);
  let modalBaseBytes = $state<Uint8Array | null>(null);
  let modalLoading = $state(false);
  let modalError = $state("");
  let mountedModalPlugin: ArtifactPreviewPlugin | null = null;
  let mountedModalHost: HTMLElement | null = null;

  let splitContainer = $state<HTMLDivElement>();
  let resizing = $state(false);
  let viewportWidth = $state(typeof window !== "undefined" ? window.innerWidth : 1280);
  const canSplitPanel = $derived(viewportWidth >= 960);

  let retrying = $state(false);
  let retryError = $state("");
  let stopTaskRequestedFor = $state<string | null>(null);
  let stopRequestedFor = $state<AgentId | null>(null);

  const artifactIndex = $derived<TaskArtifactIndex>(
    session.selected
      ? collectTaskArtifacts(session.selected, session.initialArtifacts, session.messages)
      : {
          entries: [],
          groups: [],
          byId: new Map(),
          groupsByKey: new Map(),
          images: [],
        },
  );
  const artifactBadgeCount = $derived(artifactIndex.groups.length + (dockedCard ? 1 : 0));

  const effectiveArtifactPanelWidth = $derived.by(() => {
    const maxAllowed = Math.max(
      MIN_ARTIFACT_PANEL_WIDTH,
      Math.min(MAX_ARTIFACT_PANEL_WIDTH, Math.floor(viewportWidth * 0.62)),
    );
    return Math.min(maxAllowed, Math.max(MIN_ARTIFACT_PANEL_WIDTH, uiPreferences.artifactPanelWidth));
  });

  // Reset artifact workbench state when switching to a different task
  let prevTaskSelection = "";
  $effect(() => {
    const currentTaskId = session.selected ?? "";
    if (currentTaskId === prevTaskSelection) return;
    prevTaskSelection = currentTaskId;
    untrack(() => {
      selectedArtifactId = null;
      diffMode = false;
      diffBaseId = null;
      dockedCard = null;
      lightboxArtifactId = null;
      modalArtifactId = null;
      artifactViewMode = "list";
      if (panel === "artifacts") panel = null;
    });
  });

  onMount(() => {
    const updateWidth = () => {
      viewportWidth = window.innerWidth;
    };
    window.addEventListener("resize", updateWidth);
    return () => window.removeEventListener("resize", updateWidth);
  });

  function locateSourceMessage(messageId: string | null): void {
    if (messageId === null) {
      activeChannel = "assistant";
      closePanelOnCompact();
      void tick().then(() => {
        const goal = document.getElementById("chat-message-goal");
        goal?.scrollIntoView({ behavior: "smooth", block: "center" });
        goal?.focus({ preventScroll: true });
      });
      return;
    }
    if (session.messages.some((m) => m.id === messageId)) {
      activeChannel = findMessageChannel(
        session.messages,
        messageId,
        assistant?.id,
        deliveredMessage?.id,
      );
    }
    closePanelOnCompact();
    if (session.sourceMessage === messageId) {
      session.sourceMessage = null;
      queueMicrotask(() => {
        session.sourceMessage = messageId;
      });
    } else {
      session.sourceMessage = messageId;
    }
  }

  function selectArtifactForWorkbench(artifactId: string, opts?: { diff?: boolean }): void {
    selectedArtifactId = artifactId;
    diffBaseId = null;
    diffMode = Boolean(opts?.diff);
    artifactViewMode = "preview";
    panel = "artifacts";
  }

  function openArtifactModal(artifactId: string): void {
    selectedArtifactId = artifactId;
    modalArtifactId = artifactId;
    queueMicrotask(() => {
      if (modalDialog && !modalDialog.open) modalDialog.showModal();
    });
  }

  function closeArtifactModal(): void {
    modalArtifactId = null;
    if (modalDialog?.open) modalDialog.close();
  }

  const workbenchController: TaskArtifactWorkbenchController = {
    openArtifact(artifact: ArtifactRef, options?: { preferModal?: boolean; diff?: boolean }) {
      if (options?.preferModal || !canSplitPanel) {
        if (options?.diff !== undefined) diffMode = options.diff;
        openArtifactModal(artifact.id);
        return;
      }
      selectArtifactForWorkbench(artifact.id, { diff: options?.diff });
    },
    openImageLightbox(artifactId: string) {
      lightboxArtifactId = artifactId;
    },
    dockCard(card: DockedCardItem) {
      dockedCard = card;
      artifactViewMode = "card";
      panel = "artifacts";
    },
    undockCard(cardId: string) {
      if (dockedCard?.id !== cardId) return;
      dockedCard = null;
      if (artifactViewMode === "card") {
        artifactViewMode = selectedArtifactId ? "preview" : "list";
      }
    },
    locateMessage: locateSourceMessage,
    isDockedCard(cardId: string) {
      return dockedCard?.id === cardId;
    },
    activeArtifactId() {
      return panel === "artifacts" && artifactViewMode === "preview" ? selectedArtifactId : null;
    },
    canSplitPanel() {
      return canSplitPanel;
    },
    entryFor(artifactId: string) {
      return artifactIndex.byId.get(artifactId);
    },
  };

  setContext(artifactWorkbenchContext, workbenchController);

  // Drag resize handler for artifact workbench split
  function startResize(event: PointerEvent): void {
    if (!canSplitPanel || !splitContainer) return;
    event.preventDefault();
    const target = event.currentTarget as HTMLElement;
    target.setPointerCapture(event.pointerId);
    resizing = true;
    const containerRect = splitContainer.getBoundingClientRect();
    const maxWidth = Math.max(
      MIN_ARTIFACT_PANEL_WIDTH,
      Math.min(MAX_ARTIFACT_PANEL_WIDTH, Math.floor(containerRect.width - 340)),
    );

    const onMove = (moveEvent: PointerEvent) => {
      const nextWidth = Math.round(containerRect.right - moveEvent.clientX);
      uiPreferences.setArtifactPanelWidth(
        Math.min(maxWidth, Math.max(MIN_ARTIFACT_PANEL_WIDTH, nextWidth)),
      );
    };
    const onUp = () => {
      resizing = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  }

  function handleResizerKeydown(event: KeyboardEvent): void {
    if (event.key === "ArrowLeft") {
      event.preventDefault();
      uiPreferences.setArtifactPanelWidth(uiPreferences.artifactPanelWidth + 24);
    } else if (event.key === "ArrowRight") {
      event.preventDefault();
      uiPreferences.setArtifactPanelWidth(uiPreferences.artifactPanelWidth - 24);
    } else if (event.key === "Home") {
      event.preventDefault();
      uiPreferences.resetArtifactPanelWidth();
    }
  }

  // Fullscreen modal preview state (triggered from workbench expand or compact fallback)
  const modalEntry = $derived(
    modalArtifactId ? (artifactIndex.byId.get(modalArtifactId) ?? null) : null,
  );
  const modalGroup = $derived(
    modalEntry ? (artifactIndex.groupsByKey.get(modalEntry.groupKey) ?? null) : null,
  );
  const modalVersions = $derived(modalGroup?.versions ?? []);
  const modalCanCompare = $derived(
    Boolean(modalEntry && modalVersions.length > 1 && isDiffableArtifact(modalEntry.artifact)),
  );
  const modalBaseEntry = $derived.by(() => {
    if (!modalEntry || modalVersions.length <= 1) return null;
    if (diffBaseId && diffBaseId !== modalEntry.artifact.id) {
      const explicit = modalVersions.find((v) => v.artifact.id === diffBaseId);
      if (explicit) return explicit;
    }
    const idx = modalVersions.findIndex((v) => v.artifact.id === modalEntry.artifact.id);
    if (idx > 0) return modalVersions[idx - 1];
    return modalVersions[modalVersions.length - 1] ?? null;
  });
  const modalPreviewMatch = $derived(
    modalEntry && !modalEntry.isImage
      ? findPreviewPlugin(modalEntry.artifact, session.plugins)
      : null,
  );

  $effect(() => {
    const entry = modalEntry;
    if (!entry) {
      untrack(() => {
        modalBytes = null;
        modalBaseBytes = null;
        modalLoading = false;
        modalError = "";
      });
      return;
    }

    const controller = new AbortController();
    const needDiff = diffMode && modalCanCompare && modalBaseEntry;
    const base = needDiff ? modalBaseEntry : null;

    const cachedMain = getCachedArtifactBytes(entry.taskId, entry.artifact);
    const cachedBase = base ? getCachedArtifactBytes(base.taskId, base.artifact) : null;

    if (cachedMain && (!base || cachedBase)) {
      untrack(() => {
        modalBytes = cachedMain;
        modalBaseBytes = cachedBase;
        modalLoading = false;
        modalError = "";
      });
      return;
    }

    untrack(() => {
      modalLoading = true;
      modalError = "";
    });
    const tasks: Array<Promise<Uint8Array>> = [
      cachedMain ? Promise.resolve(cachedMain) : readArtifactBytes(session, entry.taskId, entry.artifact, controller.signal),
    ];
    if (base) {
      tasks.push(
        cachedBase ? Promise.resolve(cachedBase) : readArtifactBytes(session, base.taskId, base.artifact, controller.signal),
      );
    }
    void Promise.all(tasks)
      .then(([mainB, baseB]) => {
        if (controller.signal.aborted) return;
        untrack(() => {
          modalBytes = mainB;
          modalBaseBytes = baseB ?? null;
          modalLoading = false;
          modalError = "";
        });
      })
      .catch((cause) => {
        if (controller.signal.aborted) return;
        untrack(() => {
          modalLoading = false;
          modalError = cause instanceof Error ? cause.message : String(cause);
        });
      });

    return () => controller.abort();
  });

  $effect(() => {
    if (!modalEntry || diffMode || !modalHost || !modalBytes || !modalPreviewMatch) return;
    const { plugin, info } = modalPreviewMatch;
    const host = modalHost;
    const bytes = modalBytes;
    const initialTheme = untrack(() => activeTheme.current);
    host.replaceChildren();
    let cleanup: (() => void) | void;
    try {
      cleanup = plugin.mount(host, {
        artifact: modalEntry.artifact,
        bytes,
        config: info.config,
        theme: initialTheme,
        mode: "modal",
        onDownload: () => downloadArtifactBytes(bytes, modalEntry.artifact.name),
      });
      mountedModalPlugin = plugin;
      mountedModalHost = host;
    } catch (cause) {
      modalError = cause instanceof Error ? cause.message : String(cause);
    }
    return () => {
      if (mountedModalHost === host) {
        mountedModalPlugin = null;
        mountedModalHost = null;
      }
      try {
        cleanup?.();
      } catch {}
      host.replaceChildren();
    };
  });

  $effect(() => {
    const nextTheme = activeTheme.current;
    if (mountedModalPlugin && mountedModalHost && typeof mountedModalPlugin.setTheme === "function") {
      mountedModalPlugin.setTheme(mountedModalHost, nextTheme);
    }
  });

  const assistant = $derived(rootAssistant(session.agents));
  const latestAssistantReply = $derived(
    assistant
      ? session.messages
          .filter(
            (message) =>
              message.sender.type === "role" &&
              message.sender.role === assistant.id &&
              (message.kind === "reply" || message.kind === "delivery"),
          )
          .at(-1)?.content
      : undefined,
  );
  const pauseReason = $derived.by(() => {
    if (session.status !== "halted" || assistant?.status !== "failed") return null;
    return parsePauseReason(assistant.result, tDynamic, latestAssistantReply);
  });
  const hasTeam = $derived(session.agents.length > 1 || ownedTasks.length > 0);
  const result = $derived(assistant?.status === "succeeded" ? assistant.result : "");
  const deliveredMessage = $derived(
    result && assistant && !session.messages.some((message) => message.kind === "delivery")
      ? session.messages
          .filter(
            (message) =>
              message.sender.type === "role" &&
              message.sender.role === assistant.id &&
              message.kind === "reply" &&
              message.reply_to === null &&
              message.content === result,
          )
          .at(-1)
      : undefined,
  );
  const roleName = (id: AgentId) => memberLabel(session.agents, id);

  const selectedDmAgent = $derived<AgentId | null>(
    activeChannel.startsWith("role:") ? (activeChannel.slice(5) as AgentId) : null,
  );

  const activeAgentId = $derived<AgentId | null>(
    activeChannel === "assistant"
      ? (assistant?.id ?? null)
      : selectedDmAgent,
  );

  const activeAgentNode = $derived(
    activeAgentId ? (session.agents.find((n) => n.id === activeAgentId) ?? null) : null,
  );

  const selectedChild = $derived(
    session.agents.find(
      (node) =>
        node.id === selectedDmAgent &&
        node.parent_id !== null &&
        (node.status === "running" || node.status === "waiting"),
    ),
  );

  $effect(() => {
    if (
      stopTaskRequestedFor &&
      (session.selected !== stopTaskRequestedFor || !isTaskActive)
    ) {
      stopTaskRequestedFor = null;
    }
  });

  const stoppingTask = $derived(
    Boolean(
      session.selected &&
        stopTaskRequestedFor === session.selected &&
        isTaskActive,
    ),
  );

  async function stopCurrentTask(): Promise<void> {
    const taskId = session.selected;
    if (!taskId || !isTaskActive || !session.connected || stopTaskRequestedFor === taskId) {
      return;
    }
    stopTaskRequestedFor = taskId;
    const requested = await session.perform(
      () => session.request({ type: "stop_task", task_id: taskId }),
      t("app.notice.stopRequested"),
    );
    if (!requested && stopTaskRequestedFor === taskId) {
      stopTaskRequestedFor = null;
    }
  }

  $effect(() => {
    if (
      stopRequestedFor &&
      !session.agents.some(
        (node) =>
          node.id === stopRequestedFor &&
          (node.status === "running" || node.status === "waiting"),
      )
    ) {
      stopRequestedFor = null;
    }
  });

  async function stopSelectedChild(): Promise<void> {
    const taskId = session.selected;
    const agentId = selectedChild?.id;
    if (!taskId || !agentId || stopRequestedFor === agentId) return;
    stopRequestedFor = agentId;
    const requested = await session.perform(
      () => session.request({ type: "stop_agent", task_id: taskId, agent_id: agentId }),
      t("ws.notice.stopMemberRequested"),
    );
    if (!requested && stopRequestedFor === agentId) stopRequestedFor = null;
  }

  $effect(() => {
    if (selectedDmAgent && !session.agents.some((n) => n.id === selectedDmAgent)) {
      activeChannel = "assistant";
    }
  });

  // A direct link can receive the snapshot before its task list row. Choose
  // the initial channel once both arrive, without following later replies.
  let initialChannel = true;
  $effect(() => {
    let sourceId = session.sourceMessage;
    if (initialChannel && ownTask && session.taskMemory !== null) {
      initialChannel = false;
      if (activeChannel === "assistant") sourceId ??= ownTask.unread?.message_id ?? null;
    }
    if (!sourceId) return;
    if (session.messages.some((m) => m.id === sourceId)) {
      activeChannel = findMessageChannel(
        session.messages,
        sourceId,
        assistant?.id,
        deliveredMessage?.id,
      );
    }
  });

  const chatMode = $derived<"assistant" | "group" | "dm">(
    activeChannel === "assistant"
      ? "assistant"
      : selectedDmAgent
        ? "dm"
        : "group",
  );

  const groupMessages = $derived(
    publicGroupMessages(session.messages, deliveredMessage?.id),
  );

  const groupMessagesById = $derived(
    new Map(groupMessages.map((message) => [message.id, message])),
  );

  const groupChannels = $derived([
    ...new Set(groupMessages.map(conversationKey).filter((key) => key.includes(","))),
  ]);

  const activeMessages = $derived.by(() => {
    if (activeChannel === "assistant") {
      return assistantMainMessages(
        session.messages,
        assistant?.id,
        deliveredMessage?.id,
      );
    }
    if (activeChannel === "all") return groupMessages;
    if (selectedDmAgent) {
      return memberMessages(session.messages, selectedDmAgent, deliveredMessage?.id);
    }
    return groupMessages.filter(
      (message) =>
        conversationKey(message) === activeChannel ||
        (message.reply_to &&
          conversationKey(
            groupMessagesById.get(message.reply_to) ?? message,
          ) === activeChannel),
    );
  });

  let workspace: HTMLDivElement;
  $effect(() => {
    const task = ownTask;
    const outcome = task?.unread;
    if (!task || !outcome || !session.connected || session.view !== "tasks" ||
        session.taskMemory === null || session.status !== task.status ||
        task.status === "pending" || task.status === "running") return;
    let target: Element | null;
    if (outcome.message_id) {
      // The list and the selected task stream can arrive in either order.
      const message = activeMessages.find((item) => item.id === outcome.message_id);
      if (!message) return;
      // A failed follow-up keeps its error on the original sent message.
      // The request itself may already be visible before the error arrives.
      const selector = message.kind === "message" ? ".delivery-chip.failed" : ".msg-content";
      target = document.getElementById(`chat-message-${message.id}`)?.querySelector(selector) ?? null;
    } else {
      if (activeChannel !== "assistant") return;
      target = workspace.querySelector(task.status === "failed" ? ".task-failure" : ".ws-header [data-status]");
    }
    if (target) return observeRead(target, () => session.markTaskRead(task.id, outcome.revision));
  });

  const activeTitle = $derived.by(() => {
    if (activeChannel === "assistant") return assistant ? roleName(assistant.id) : t("role.assistant");
    if (activeChannel === "all") return t("ws.allMembersChat");
    return selectedDmAgent ? roleName(selectedDmAgent) : channelLabel(activeChannel);
  });

  const activeSubtitle = $derived.by(() => {
    if (activeChannel === "all") {
      return t("ws.allMembersCount", { count: session.agents.length });
    }
    if (activeAgentNode) {
      let latestModel = "";
      let latestSummary = "";
      for (let i = session.events.length - 1; i >= 0; i--) {
        const event = session.events[i];
        if (event.agent_id === activeAgentNode.id && event.kind.type === "role_activity") {
          latestModel = event.kind.model;
          latestSummary = event.kind.summary;
          break;
        }
      }
      const parts: string[] = [];
      if (latestModel) parts.push(latestModel);
      if (latestSummary && !session.generations.has(activeAgentNode.id)) parts.push(tDynamic(latestSummary));
      return parts.join(" · ");
    }
    return "";
  });

  const showInitialGoal = $derived(
    activeChannel === "assistant" || activeChannel === "all",
  );

  const visibleInitialGoal = $derived(
    showInitialGoal ? sanitizeTaskGoal(session.goal) : "",
  );

  const headerTitle = $derived(
    (session.taskTitle?.trim() ? tDynamic(session.taskTitle.trim()) : "") ||
      sanitizeTaskGoal(session.goal) ||
      (ownTask ? taskDisplayTitle(ownTask) : "") ||
      (session.initialArtifacts.length
        ? session.initialArtifacts[0].name || t("app.attachmentConversation")
        : session.initialImages.length
          ? t("app.imageConversation")
          : t("ws.loadingTask")),
  );

  const taskFallback = $derived(
      !session.messages.some((message) => message.kind === "delivery") &&
      !deliveredMessage
      ? result
      : "",
  );

  const fallbackResult = $derived(showInitialGoal ? taskFallback : "");

  function channelLabel(key: string): string {
    const roles = key.split(",") as AgentId[];
    if (roles.length === session.agents.length && roles.length > 0) {
      return t("ws.allCommunication");
    }
    if (roles.length === 2) {
      return `${roles.map(roleName).join(" ↔ ")}`;
    }
    return t("ws.workGroup", { roles: roles.map(roleName).join(t("common.listSeparator")) });
  }

  function closePanelOnCompact(): void {
    if (typeof window !== "undefined" && window.innerWidth < 1024) {
      panel = null;
    }
  }

  function selectAgent(id: AgentId): void {
    if (assistant && id === assistant.id) {
      activeChannel = "assistant";
    } else {
      activeChannel = `role:${id}`;
    }
    closePanelOnCompact();
  }

  function selectChannel(ch: string): void {
    activeChannel = ch;
    closePanelOnCompact();
  }

  // ---- In-conversation Find, Outline & Export ----
  const findShortcut =
    typeof navigator !== "undefined" &&
    /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent)
      ? "⌘F"
      : "Ctrl+F";

  let findBarRef = $state<ConversationFindBar>();
  let findOpen = $state(false);
  let findQuery = $state("");
  let findIncludeTools = $state(true);
  let findScope = $state<ConversationSearchScope>("current");
  let findActiveIndex = $state(0);
  let searchNavigationNonce = $state(0);
  let outlineOpen = $state(false);
  let exportOpen = $state(false);

  const canToggleTaskMemory = $derived(
    Boolean(session.settings?.memory.enabled && session.taskMemory !== null && session.selected),
  );

  function handleSlashCommand(command: Exclude<SlashCommandId, "clear" | "stop">): void {
    if (command === "find") {
      openFindBar();
      return;
    }
    if (command === "outline") {
      outlineOpen = !outlineOpen;
      return;
    }
    if (command === "export") {
      exportOpen = true;
      return;
    }
    if (command === "memory") {
      if (canToggleTaskMemory && session.selected && session.connected && session.taskMemory !== null) {
        void session.setTaskMemory(session.selected, !session.taskMemory);
      }
      return;
    }
    if (command === "todos") {
      session.view = "todos";
      return;
    }
    if (command === "new") {
      if (onNewTask) {
        onNewTask();
      } else {
        session.newTask();
      }
    }
  }

  const hasMultipleChannels = $derived(hasTeam || activeChannel !== "assistant");

  function displayChannelLabel(channel: string): string {
    if (channel === "assistant") {
      return assistant ? roleName(assistant.id) : t("ws.channel.assistant");
    }
    if (channel === "all") return t("ws.channel.group");
    if (channel.startsWith("role:")) {
      return roleName(channel.slice(5) as AgentId);
    }
    return channelLabel(channel);
  }

  const taskMessages = $derived(session.messages.filter(m => m.task_id === session.selected));
  const channels = $derived(visibleConversationChannels(
    taskMessages, session.agents, assistant?.id, deliveredMessage?.id,
  ));
  const visibleMessages = $derived(taskMessages.filter(m => channels.has(m.id)));
  function buildConversationSearchInput(
    query: string,
    scope: ConversationSearchScope,
  ) {
    return {
      query,
      scope: hasMultipleChannels ? scope : ("current" as ConversationSearchScope),
      includeTools: findIncludeTools,
      activeChannel,
      activeMessages: activeMessages.filter((m) => m.task_id === session.selected),
      allMessages: visibleMessages,
      channels,
      agents: session.agents,
      assistantId: assistant?.id,
      deliveredMessageId: deliveredMessage?.id,
      initialMessage: session.goal,
      showInitialGoal,
      fallbackResult: taskFallback,
      groupSeconds: session.settings?.tuning.chat_group_secs,
      channelLabel: displayChannelLabel,
    };
  }

  function resolvePendingFindQuery(
    rawQuery: string,
    preferredMessageId: string | null,
    scope: ConversationSearchScope,
  ): string {
    const exact = searchConversation(buildConversationSearchInput(rawQuery, scope));
    if (exact.total > 0) {
      return rawQuery;
    }

    const terms: string[] = [];
    const seen = new Set<string>();
    for (const part of rawQuery.trim().split(/\s+/)) {
      const cleaned = part.trim();
      if (!cleaned) continue;
      const lower = cleaned.toLowerCase();
      if (!seen.has(lower)) {
        seen.add(lower);
        terms.push(cleaned);
      }
    }
    if (terms.length <= 1) {
      return rawQuery;
    }

    const preferredDomId = preferredMessageId
      ? `chat-message-${preferredMessageId}`
      : null;
    let bestTerm: string | null = null;
    let bestPreferredHits = -1;
    let bestTotalHits = -1;
    let bestTermLength = -1;

    for (const term of terms) {
      const result = searchConversation(buildConversationSearchInput(term, scope));
      if (result.total === 0) continue;
      const preferredHits = preferredDomId
        ? result.occurrences.filter((occ) => occ.domId === preferredDomId).length
        : 0;
      const better =
        preferredHits > bestPreferredHits ||
        (preferredHits === bestPreferredHits && result.total > bestTotalHits) ||
        (preferredHits === bestPreferredHits &&
          result.total === bestTotalHits &&
          term.length > bestTermLength);
      if (better) {
        bestTerm = term;
        bestPreferredHits = preferredHits;
        bestTotalHits = result.total;
        bestTermLength = term.length;
      }
    }

    return bestTerm ?? rawQuery;
  }

  const searchResult = $derived(
    findOpen && findQuery.trim()
      ? searchConversation(buildConversationSearchInput(findQuery, findScope))
      : { query: "", hits: [], occurrences: [], total: 0, channelCount: 0 },
  );

  const activeSearchMatch = $derived(
    searchResult.occurrences[findActiveIndex] ?? null,
  );

  function activateSearchMatch(index: number): void {
    const match = searchResult.occurrences[index];
    if (!match) return;
    if (match.toolLocation) {
      revealToolStepForSearch(session, match.toolLocation);
    }
    if (match.channel !== activeChannel) {
      activeChannel = match.channel;
    }
    searchNavigationNonce += 1;
  }

  let lastSearchSignature = "";
  $effect(() => {
    const sig = findOpen
      ? `${findQuery.trim().toLowerCase()}\0${hasMultipleChannels ? findScope : "current"}\0${findIncludeTools}`
      : "";
    if (sig === lastSearchSignature) return;
    lastSearchSignature = sig;
    if (!sig) {
      findActiveIndex = 0;
      return;
    }
    findActiveIndex = 0;
    const first = untrack(() => searchResult.occurrences[0]);
    if (first) {
      untrack(() => activateSearchMatch(0));
    }
  });

  $effect(() => {
    if (searchResult.total > 0 && findActiveIndex >= searchResult.total) {
      findActiveIndex = searchResult.total - 1;
    }
  });

  function openFindBar(): void {
    exportOpen = false;
    findOpen = true;
    void tick().then(() => findBarRef?.focusInput(true));
  }

  $effect(() => {
    const pending = session.pendingFindQuery;
    if (!pending || !session.selected) return;
    // Wait until the task snapshot has loaded before activating search matches.
    if (session.taskMemory === null && session.messages.length === 0) return;
    untrack(() => {
      // Capture sourceMessage synchronously before tick() so ChatThread clearing
      // session.sourceMessage = null cannot race with target-match selection.
      const preferred = session.sourceMessage;
      const targetScope: ConversationSearchScope = hasMultipleChannels
        ? "all"
        : findScope;
      const resolvedQuery = resolvePendingFindQuery(
        pending,
        preferred,
        targetScope,
      );
      session.pendingFindQuery = null;
      exportOpen = false;
      findOpen = true;
      findQuery = resolvedQuery;
      if (hasMultipleChannels) {
        findScope = "all";
      }
      void tick().then(() => {
        findBarRef?.focusInput(false);
        if (preferred && searchResult.occurrences.length > 0) {
          const idx = searchResult.occurrences.findIndex(
            (occ) => occ.domId === `chat-message-${preferred}`,
          );
          if (idx >= 0) {
            findActiveIndex = idx;
            activateSearchMatch(idx);
          }
        }
      });
    });
  });

  function closeFindBar(): void {
    findOpen = false;
    findQuery = "";
    findActiveIndex = 0;
  }

  function stepSearch(delta: 1 | -1): void {
    const total = searchResult.total;
    if (total === 0) return;
    const next = (findActiveIndex + delta + total) % total;
    findActiveIndex = next;
    activateSearchMatch(next);
  }

  function buildExportPayload(opts: {
    format: ConversationExportFormat;
    scope: ConversationExportScope;
    includeTools: boolean;
  }): { filename: string; content: string } {
    const input = {
      taskId: session.selected ?? "",
      title: headerTitle,
      status: session.status,
      workspace: ownTask?.workspace ?? "",
      scope: opts.scope,
      channel: activeChannel,
      channelLabel: activeTitle,
      includeTools: opts.includeTools,
      initialMessage: session.goal,
      initialImages: session.initialImages,
      initialArtifacts: session.initialArtifacts,
      showInitialGoal: opts.scope === "all" || showInitialGoal,
      fallbackResult: opts.scope === "all" ? taskFallback : fallbackResult,
      messages: activeMessages,
      allMessages: visibleMessages,
      channels,
      agents: session.agents,
      assistantId: assistant?.id,
      deliveredMessageId: deliveredMessage?.id,
      resolveChannelLabel: displayChannelLabel,
      resolveConversationTitle: (id: string) => session.conversationTitle(id),
    };
    const content =
      opts.format === "markdown"
        ? buildConversationMarkdown(input)
        : buildConversationJson(input);
    return {
      filename: exportFilename(headerTitle, opts.format),
      content,
    };
  }

  function handleExportDownload(opts: {
    format: ConversationExportFormat;
    scope: ConversationExportScope;
    includeTools: boolean;
  }): void {
    const { filename, content } = buildExportPayload(opts);
    void session.perform(async () => {
      if (await downloadConversationFile(filename, content, opts.format)) {
        session.notice = t("export.noticeExported", { filename });
      }
    });
  }

  async function handleExportCopy(opts: {
    format: ConversationExportFormat;
    scope: ConversationExportScope;
    includeTools: boolean;
  }): Promise<boolean> {
    const { content } = buildExportPayload(opts);
    try {
      await navigator.clipboard.writeText(content);
      session.notice = t("export.noticeCopied");
      return true;
    } catch {
      session.notice = t("export.errorFailed");
      return false;
    }
  }

  const currentExportMessageCount = $derived(
    activeMessages.filter((m) => m.kind !== "tool").length +
      (showInitialGoal && visibleInitialGoal ? 1 : 0),
  );
  const currentExportToolCount = $derived(
    activeMessages.filter((m) => m.kind === "tool").length,
  );
  const allExportMessageCount = $derived(
    visibleMessages.filter((m) => m.kind !== "tool").length +
      (sanitizeTaskGoal(session.goal) ? 1 : 0),
  );
  const allExportToolCount = $derived(
    visibleMessages.filter((m) => m.kind === "tool").length,
  );

  onMount(() => {
    const onDesktopFind = () => {
      if (session.view !== "tasks" || !session.selected) return;
      openFindBar();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (session.view !== "tasks" || !session.selected) return;
      if (
        (event.metaKey || event.ctrlKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key.toLowerCase() === "f"
      ) {
        if (document.querySelector("dialog[open]")) return;
        event.preventDefault();
        openFindBar();
        return;
      }
      if (event.key === "Escape") {
        if (exportOpen) {
          event.preventDefault();
          exportOpen = false;
        } else if (findOpen) {
          event.preventDefault();
          closeFindBar();
        }
      }
    };
    const onPointerDown = (event: PointerEvent) => {
      if (
        exportOpen &&
        event.target instanceof Element &&
        !event.target.closest(".ws-export-wrap")
      ) {
        exportOpen = false;
      }
    };
    window.addEventListener("polaris-find", onDesktopFind);
    window.addEventListener("keydown", onKeyDown);
    document.addEventListener("pointerdown", onPointerDown);
    return () => {
      window.removeEventListener("polaris-find", onDesktopFind);
      window.removeEventListener("keydown", onKeyDown);
      document.removeEventListener("pointerdown", onPointerDown);
    };
  });

  async function recoverTask(): Promise<void> {
    const taskId = session.selected;
    if (!taskId || !session.ready || retrying) return;
    retrying = true;
    retryError = "";
    const nav = session.navigationRevision;
    try {
      const result = await session.request({
        type: session.status === "failed" ? "retry_task" : "resume_task",
        request_id: crypto.randomUUID(),
        task_id: taskId,
      });
      if (
        result.type === "task_started" &&
        result.task_id !== taskId &&
        session.navigationRevision === nav &&
        session.selected === taskId
      ) {
        onOpen(result.task_id);
      }
    } catch (error) {
      retryError = connectionDetailLabel(
        error instanceof Error ? error.message : String(error),
      );
    } finally {
      retrying = false;
    }
  }
</script>

<div class="workspace" bind:this={workspace}>
  <header class="ws-header">
    <div class="ws-header-main">
      <div class="ws-title-row">
        {#if sidebarCollapsed && onExpandSidebar}
          <button
            type="button"
            class="icon-btn desktop-sidebar-expand-btn"
            aria-label={t("sidebar.expandRail", { shortcut: `${shortcutMod}B` })}
            title={t("sidebar.expandRail", { shortcut: `${shortcutMod}B` })}
            onclick={onExpandSidebar}
          >
            <PanelLeftOpen size={15} />
          </button>
        {/if}
        {#if (canGoBack || canGoForward) && (onNavigateBack || onNavigateForward)}
          <div
            class="ws-nav-history"
            role="group"
            aria-label={t("ws.nav.group")}
            data-nav-history
          >
            <button
              type="button"
              class="icon-btn ws-nav-btn"
              disabled={!canGoBack}
              aria-label={navBackLabel}
              title={navBackLabel}
              data-nav-back
              onclick={() => onNavigateBack?.()}
            >
              <ChevronLeft size={14} />
            </button>
            <button
              type="button"
              class="icon-btn ws-nav-btn"
              disabled={!canGoForward}
              aria-label={navForwardLabel}
              title={navForwardLabel}
              data-nav-forward
              onclick={() => onNavigateForward?.()}
            >
              <ChevronRight size={14} />
            </button>
          </div>
        {/if}
        {#if isAbnormalTaskStatus}
          <span
            class="pill ws-status-pill"
            class:failed={session.status === "failed"}
            class:halted={session.status === "halted"}
            class:aborted={session.status === "aborted"}
            data-status={session.status}
          >
            <span
              class="status-dot"
              class:failed={session.status === "failed"}
              class:halted={session.status === "halted"}
            ></span>
            {taskStatusLabel(session.status)}
          </span>
        {:else}
          <span
            class="status-dot ws-status-dot"
            class:running={isTaskActive}
            class:succeeded={session.status === "succeeded"}
            role="img"
            title={taskStatusLabel(session.status)}
            aria-label={taskStatusLabel(session.status)}
            data-status={session.status}
          ></span>
        {/if}
        {#if session.selectedRoot?.archived_at}
          <span class="lifetime-icon" role="img" aria-label={t("app.nav.archive")} title={t("app.archivedHint")}>
            <Archive size={14} />
          </span>
        {:else if session.selectedRoot?.temporary}
          <span class="lifetime-icon" role="img" aria-label={t("app.temporaryTask")} title={session.temporaryHint}>
            <Timer size={14} />
          </span>
        {/if}
        {#if !ownTask?.archived_at && ownTask?.long_term}
          {@const ltLabel = ownTask.long_term.focus.trim()
            ? t("sidebar.longTermTooltip", { focus: ownTask.long_term.focus.trim() })
            : t("sidebar.longTermBadge")}
          <span class="lifetime-icon long-term-icon" role="img" aria-label={ltLabel} title={ltLabel}>
            <Radar size={14} />
          </span>
        {/if}
        {#if parentTask}
          <button type="button" class="sm ghost" title={taskDisplayTitle(parentTask)}
            onclick={() => onOpen(parentTask.id)}>{t("ws.parentTask")}</button>
        {/if}
        <h2 class="ws-goal" title={headerTitle}>
          {headerTitle}
        </h2>
      </div>
      {#if activeSubtitle}
        <div class="ws-subline" title={activeSubtitle}>{activeSubtitle}</div>
      {/if}
    </div>

    <div class="ws-header-actions">
      {#if hasTeam || activeChannel !== "assistant"}
        <div class="segmented channel-switcher" role="tablist" aria-label={t("ws.channelSwitcher")}>
          <button
            type="button"
            role="tab"
            class:active={activeChannel === "assistant"}
            aria-selected={activeChannel === "assistant"}
            onclick={() => selectChannel("assistant")}
          >
            {t("ws.channel.assistant")}
          </button>
          <button
            type="button"
            role="tab"
            class:active={activeChannel === "all"}
            aria-selected={activeChannel === "all"}
            onclick={() => selectChannel("all")}
          >
            <Hash size={12} />
            {t("ws.channel.group")}
            {#if session.agents.length > 1}
              <span class="tab-count tabular">{session.agents.length}</span>
            {/if}
          </button>
          {#if selectedDmAgent}
            <button
              type="button"
              role="tab"
              class="active dm-tab"
              aria-selected="true"
              onclick={() => {}}
            >
              {roleName(selectedDmAgent)}
            </button>
          {/if}
        </div>
      {/if}

      {#if artifactBadgeCount > 0 || panel === "artifacts"}
        <button
          type="button"
          class="icon-btn ws-tool-btn"
          class:toolbar-active={panel === "artifacts"}
          aria-label={t("ws.artifacts")}
          title={t("ws.artifactsPanel")}
          aria-pressed={panel === "artifacts"}
          onclick={() => {
            if (panel === "artifacts") {
              panel = null;
            } else {
              panel = "artifacts";
              if (!selectedArtifactId && !dockedCard) {
                artifactViewMode = "list";
              }
            }
          }}
        >
          <Files size={14} />
          {#if artifactBadgeCount > 0}
            <span class="ws-tool-badge tabular" data-artifact-badge aria-hidden="true">{artifactBadgeCount}</span>
          {/if}
        </button>
      {/if}

      <button
        type="button"
        class="icon-btn ws-tool-btn"
        class:toolbar-active={findOpen}
        aria-label={t("find.openTitle", { shortcut: findShortcut })}
        title={t("find.openTitle", { shortcut: findShortcut })}
        aria-pressed={findOpen}
        onclick={() => (findOpen ? closeFindBar() : openFindBar())}
      >
        <Search size={14} />
      </button>

      <button
        type="button"
        class="icon-btn ws-tool-btn"
        class:toolbar-active={outlineOpen}
        aria-label={t("outline.openTitle")}
        title={t("outline.openTitle")}
        aria-pressed={outlineOpen}
        onclick={() => (outlineOpen = !outlineOpen)}
      >
        <ListTree size={14} />
      </button>

      <div class="ws-export-wrap">
        <button
          type="button"
          class="icon-btn ws-tool-btn"
          class:toolbar-active={exportOpen}
          aria-label={t("export.openTitle")}
          title={t("export.openTitle")}
          aria-expanded={exportOpen}
          aria-haspopup="dialog"
          onclick={() => (exportOpen = !exportOpen)}
        >
          <Download size={14} />
        </button>
        {#if exportOpen}
          <ConversationExportMenu
            {hasTeam}
            currentMessageCount={currentExportMessageCount}
            currentToolCount={currentExportToolCount}
            allMessageCount={allExportMessageCount}
            allToolCount={allExportToolCount}
            onExport={handleExportDownload}
            onCopy={handleExportCopy}
            onClose={() => (exportOpen = false)}
          />
        {/if}
      </div>

      <button
        type="button"
        class="icon-btn ws-tool-btn"
        class:toolbar-active={panel === "team"}
        aria-label={t("ws.members")}
        title={t("ws.teamMembers")}
        aria-pressed={panel === "team"}
        onclick={() => (panel = panel === "team" ? null : "team")}
      >
        <Users size={14} />
        {#if session.agents.length > 1}
          <span class="ws-tool-badge tabular" aria-hidden="true">{session.agents.length}</span>
        {/if}
      </button>

      <button
        type="button"
        class="icon-btn ws-tool-btn"
        class:toolbar-active={panel === "activity"}
        aria-label={t("ws.runDetails")}
        title={t("ws.runDetails")}
        aria-pressed={panel === "activity"}
        onclick={() => (panel = panel === "activity" ? null : "activity")}
      >
        <Activity size={14} />
      </button>

      {#if session.settings?.memory.enabled && session.taskMemory !== null}
        <TaskMemoryToggle
          compact
          enabled={session.taskMemory}
          disabled={!session.connected}
          ontoggle={(enabled) => session.setTaskMemory(session.selected!, enabled)}
        />
      {/if}

      {#if isTaskActive}
        <button
          type="button"
          class="danger sm"
          disabled={!session.connected || stoppingTask}
          onclick={stopCurrentTask}
        >
          <Square size={12} />
          <span>{stoppingTask ? t("chat.stopping") : t("ws.stopTask")}</span>
        </button>
      {:else if (session.status === "aborted" || session.status === "halted") && session.ready}
        <button type="button" class="sm primary" disabled={retrying} onclick={recoverTask}>
          {retrying ? t("ws.resuming") : t("ws.resumeTask")}
        </button>
      {/if}
    </div>

  </header>
  {#if (session.status === "aborted" || session.status === "halted") && retryError}
    <p class="ws-notice ws-retry-error" role="alert">{t("ws.resumeError", { error: retryError })}</p>
  {:else if pauseReason}
    {#key pauseReason.reason}
      <aside
        class="ws-notice ws-pause-reason"
        class:is-auto-waiting={pauseReason.autoWaiting}
        role="status"
      >
        {#if pauseReason.details}
          <details>
            <summary>{pauseReason.reason}</summary>
            {#if pauseReason.detailsFormat === "markdown"}
              <div class="ws-pause-markdown">
                <Markdown
                  text={pauseReason.details}
                  rich
                  workspace={session.selectedRoot?.workspace}
                />
              </div>
            {:else}
              <pre>{pauseReason.details}</pre>
            {/if}
          </details>
        {:else}
          {pauseReason.reason}
        {/if}
      </aside>
    {/key}
  {/if}

  <div
    class="ws-split"
    class:with-panel={panel !== null}
    class:with-artifacts={panel === "artifacts"}
    class:resizing
    bind:this={splitContainer}
    style={panel === "artifacts" ? `--artifact-panel-width: ${effectiveArtifactPanelWidth}px` : undefined}
  >
    <section class="ws-stage">
      {#if findOpen}
        <ConversationFindBar
          bind:this={findBarRef}
          bind:query={findQuery}
          bind:includeTools={findIncludeTools}
          bind:scope={findScope}
          {hasMultipleChannels}
          activeIndex={findActiveIndex}
          total={searchResult.total}
          activeMatch={activeSearchMatch}
          onPrev={() => stepSearch(-1)}
          onNext={() => stepSearch(1)}
          onClose={closeFindBar}
        />
      {/if}
      <div class="ws-chat-host">
        {#key activeChannel}
          <ChatThread
            {session}
            taskId={session.selected!}
            channel={activeChannel}
            mode={chatMode}
            role={activeAgentId}
            title={activeTitle}
            initialMessage={visibleInitialGoal}
            initialImages={showInitialGoal ? session.initialImages : []}
            initialArtifacts={showInitialGoal ? session.initialArtifacts : []}
            result={fallbackResult}
            failedTask={session.status === "failed"}
            failure={assistant?.result || ""}
            {retrying}
            {retryError}
            onretry={recoverTask}
            onIgnore={session.canIgnore(session.status) && ownTask
              ? () => ownTask && session.ignoreTask(ownTask.id)
              : undefined}
            canStopTask={isTaskActive}
            {stoppingTask}
            onStopTask={stopCurrentTask}
            canStopMember={isTaskActive && Boolean(selectedChild)}
            stoppingMember={Boolean(selectedChild && stopRequestedFor === selectedChild.id)}
            onStopMember={stopSelectedChild}
            onselectAgent={selectAgent}
            messages={activeMessages}
            searchQuery={findOpen ? findQuery : ""}
            {activeSearchMatch}
            {searchNavigationNonce}
            {outlineOpen}
            deliveredMessageId={deliveredMessage?.id}
            taskCreatedAt={session.messages[0]?.timestamp ?? ""}
            onCloseOutline={() => (outlineOpen = false)}
            canToggleMemory={canToggleTaskMemory}
            onSlashCommand={handleSlashCommand}
            {onNewTaskInWorkspace}
          />
        {/key}
      </div>
    </section>

    {#if session.selected && panel === "artifacts" && canSplitPanel}
      <button
        type="button"
        class="ws-resizer"
        role="slider"
        aria-orientation="vertical"
        aria-label={t("ws.resizeArtifacts")}
        aria-valuemin={MIN_ARTIFACT_PANEL_WIDTH}
        aria-valuemax={MAX_ARTIFACT_PANEL_WIDTH}
        aria-valuenow={effectiveArtifactPanelWidth}
        onpointerdown={startResize}
        onkeydown={handleResizerKeydown}
        ondblclick={() => uiPreferences.resetArtifactPanelWidth()}
      ></button>
    {/if}

    {#if session.selected}
      <aside
        class="ws-inspector"
        class:artifacts-mode={panel === "artifacts"}
        hidden={!panel}
        aria-label={panel === "artifacts"
          ? t("ws.artifactsPanel")
          : panel === "team"
            ? t("ws.teamMembers")
            : t("ws.runDetails")}
      >
        <div class="inspector-head">
          <div class="segmented" role="tablist" aria-label={t("ws.sidebarView")}>
            <button
              type="button"
              role="tab"
              aria-selected={panel === "artifacts"}
              class:active={panel === "artifacts"}
              onclick={() => (panel = "artifacts")}
            >
              {t("ws.tab.artifacts")}
              {#if artifactBadgeCount > 0}
                <span class="tab-count tabular">{artifactBadgeCount}</span>
              {/if}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={panel === "team"}
              class:active={panel === "team"}
              onclick={() => (panel = "team")}
            >
              {t("ws.tab.team")}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={panel === "activity"}
              class:active={panel === "activity"}
              onclick={() => (panel = "activity")}
            >
              {t("ws.tab.activity")}
            </button>
          </div>
          <button
            type="button"
            class="icon-btn"
            aria-label={t("ws.collapseSidebar")}
            onclick={() => (panel = null)}
          >
            <X size={15} />
          </button>
        </div>

        {#if panel === "artifacts"}
          <div class="inspector-workbench">
            <ArtifactWorkbench
              {session}
              index={artifactIndex}
              {selectedArtifactId}
              {dockedCard}
              viewMode={artifactViewMode}
              {diffMode}
              {diffBaseId}
              onSelectArtifact={(id) => {
                if (!canSplitPanel) {
                  const target = artifactIndex.byId.get(id);
                  if (target?.isImage) {
                    lightboxArtifactId = id;
                  } else {
                    openArtifactModal(id);
                  }
                  return;
                }
                selectArtifactForWorkbench(id);
              }}
              onOpenList={() => {
                artifactViewMode = "list";
                diffMode = false;
              }}
              onToggleDiff={(enabled) => {
                diffMode = enabled;
                if (enabled) diffBaseId = null;
              }}
              onSelectDiffBase={(id) => {
                diffBaseId = id;
              }}
              onExpandModal={(id) => openArtifactModal(id)}
              onOpenLightbox={(id) => {
                lightboxArtifactId = id;
              }}
              onLocateMessage={locateSourceMessage}
              onSelectCard={() => {
                artifactViewMode = "card";
              }}
              onUndockCard={() => {
                dockedCard = null;
                artifactViewMode = selectedArtifactId ? "preview" : "list";
              }}
            />
          </div>
        {:else}
        <div class="inspector-scroll">
          {#if panel === "team"}
            <RoleTree
              nodes={session.agents}
              generations={session.generations}
              tasks={ownedTasks}
              onOpenTask={onOpen}
              events={session.events}
              messages={session.messages}
              selected={activeAgentId}
              {activeChannel}
              groupMessageCount={groupMessages.length}
              onselect={selectAgent}
              onselectGroup={() => selectChannel("all")}
            />
            {#if groupChannels.length > 0}
              <div class="subchannels">
                <span class="subchannels-title">{t("ws.subchannels")}</span>
                <div class="subchannels-list">
                  {#each groupChannels as key}
                    <button
                      type="button"
                      class="sm ghost subchannel-btn"
                      class:active={activeChannel === key}
                      onclick={() => selectChannel(key)}
                    >
                      {channelLabel(key)}
                    </button>
                  {/each}
                </div>
              </div>
            {/if}
          {:else if panel === "activity"}
            <div class="kpi-panel" role="group" aria-label={t("ws.kpi.label")} onpointerleave={() => (usageHovered = false)}>
              <div class="kpi-bar">
                <span class="kpi-item" title={t("ws.kpi.steps")}>
                  <Footprints size={12} />
                  <span class="kpi-value tabular">{t("ws.kpi.stepsValue", { count: session.progress.steps })}</span>
                </span>
                <span class="kpi-sep" aria-hidden="true"></span>
                <span class="kpi-item" title={t("ws.kpi.duration")}>
                  <Clock size={12} />
                  <span class="kpi-value tabular">{formatDuration(session.progress.wall_clock_secs)}</span>
                </span>
                <span class="kpi-sep" aria-hidden="true"></span>
                <button
                  type="button"
                  class="kpi-item kpi-token"
                  class:active={showUsageDetail}
                  aria-expanded={showUsageDetail}
                  title={hasUsageDetail ? t("ws.kpi.tokensDetail") : t("ws.kpi.tokens")}
                  onpointerenter={(e) => { if (e.pointerType === "mouse" && hasUsageDetail) usageHovered = true; }}
                  onclick={toggleUsageDetail}
                >
                  <Cpu size={12} />
                  <span class="kpi-value tabular">{tokenSummaryLabel}</span>
                </button>
              </div>
              {#if showUsageDetail}
                <div class="kpi-detail">
                  <div class="kpi-detail-row" title={t("ws.kpi.thisRunTitle")}>
                    <span class="muted">{t("ws.kpi.thisRun")}</span>
                    <span class="kpi-detail-val tabular">
                      {session.progress.tokens_used ? `${formatTokens(session.progress.tokens_used)} tok` : missingUsage}
                    </span>
                  </div>
                  {#if ownedTasks.length}
                    <div class="kpi-detail-row">
                      <span class="muted">{showTreeUsage ? t("ws.kpi.subtreeTotal") : t("ws.kpi.taskTotal")}</span>
                      <button type="button" class="sm ghost kpi-scope-btn" aria-pressed={showTreeUsage}
                        onclick={() => (showTreeUsage = !showTreeUsage)}>
                        {showTreeUsage ? t("ws.kpi.taskOnly") : t("ws.kpi.includeSubtasks")}
                      </button>
                    </div>
                  {/if}
                  {#if displayedUsage.metered_events}
                    <div class="ws-metrics" aria-label={t("ws.kpi.cumulativeLabel")} title={t("ws.kpi.cumulativeTitle")}>
                      <span class="metric-chip tabular">{t("ws.kpi.input", { count: formatTokens(displayedUsage.input_tokens) })}</span>
                      <span class="metric-chip tabular">{t("ws.kpi.output", { count: formatTokens(displayedUsage.output_tokens) })}</span>
                      {#if hasCacheBreakdown}
                        <span class="metric-chip tabular">{t("ws.kpi.cached", { count: formatTokens(displayedUsage.cached_input_tokens) })}</span>
                        <span class="metric-chip tabular" title={t("ws.kpi.uncachedTitle")}>
                          {t("ws.kpi.uncached", { count: formatTokens(uncachedInputTokens) })}
                        </span>
                      {/if}
                      {#if displayedUsage.input_tokens_without_cache_breakdown > 0}
                        <span class="metric-chip tabular" title={t("ws.kpi.cacheUnknownTitle")}>
                          {t("ws.kpi.cacheUnknown", { count: formatTokens(displayedUsage.input_tokens_without_cache_breakdown) })}
                        </span>
                      {/if}
                    </div>
                  {/if}
                </div>
              {/if}
            </div>

            {#if session.progress.pct_used > 0}
              <div class="budget-row" title={t("ws.kpi.budgetUsed", { pct: Math.round(session.progress.pct_used) })}>
                <span class="budget-bar">
                  <span
                    class="budget-fill"
                    style={`width: ${Math.min(100, Math.max(2, session.progress.pct_used))}%`}
                  ></span>
                </span>
                <span class="tabular muted">{Math.round(session.progress.pct_used)}%</span>
              </div>
            {/if}

            <TaskAssignments {session} />
          {/if}

          <ModelUsage {session} active={panel === "activity"} />

          {#if panel === "activity"}
            <ActivityFeed
              limit={(session.settings ?? DEFAULT_SETTINGS).tuning.activity_events_limit}
              nodes={session.agents}
              events={session.events}
              decisions={session.decisions}
            />
          {/if}
        </div>
        {/if}
      </aside>
    {/if}
  </div>
</div>

{#if session.selected}
  <ArtifactImageLightbox
    {session}
    items={artifactIndex.images.map((item) => ({
      artifact: item.artifact,
      taskId: item.taskId,
      messageId: item.messageId,
      version: item.version,
      totalVersions: item.totalVersions,
    }))}
    activeId={lightboxArtifactId}
    onClose={() => (lightboxArtifactId = null)}
    onSelect={(id) => (lightboxArtifactId = id)}
    onLocate={locateSourceMessage}
  />
{/if}

{#if modalEntry}
  <dialog
    bind:this={modalDialog}
    aria-label={modalEntry.artifact.name}
    class="ws-preview-modal"
    onclose={() => {
      modalArtifactId = null;
    }}
  >
    <div class="ws-preview-header">
      <div class="ws-preview-title">
        <strong>{modalEntry.artifact.name}</strong>
        <small class="tabular">{formatArtifactSize(modalEntry.artifact.size_bytes)}</small>
        {#if modalVersions.length > 1}
          <select
            class="ws-modal-version"
            aria-label={t("artifact.versionSelect")}
            value={modalEntry.artifact.id}
            onchange={(event) => {
              const nextId = (event.currentTarget as HTMLSelectElement).value;
              modalArtifactId = nextId;
              selectedArtifactId = nextId;
              diffBaseId = null;
            }}
          >
            {#each modalVersions as ver (ver.artifact.id)}
              <option value={ver.artifact.id}>
                {ver.isLatest
                  ? t("artifact.versionLatest", { version: ver.version })
                  : t("artifact.versionBadge", { version: ver.version })}
              </option>
            {/each}
          </select>
        {/if}
      </div>
      <div class="ws-preview-actions">
        {#if modalCanCompare}
          <button
            type="button"
            class="sm ghost"
            class:toolbar-active={diffMode}
            aria-pressed={diffMode}
            title={diffMode ? t("artifact.exitCompare") : t("artifact.compareTitle")}
            onclick={() => (diffMode = !diffMode)}
          >
            <GitCompare size={15} />
            <span>{t("artifact.compare")}</span>
          </button>
        {/if}
        <button
          type="button"
          class="sm ghost"
          aria-label={t("artifact.download", { name: modalEntry.artifact.name })}
          title={t("artifact.downloadTitle")}
          disabled={!modalBytes}
          onclick={() => modalBytes && downloadArtifactBytes(modalBytes, modalEntry.artifact.name)}
        >
          <Download size={16} />
        </button>
        <button
          type="button"
          class="sm ghost"
          aria-label={t("artifact.closePreview")}
          title={t("artifact.closePreviewTitle")}
          onclick={closeArtifactModal}
        >
          <X size={18} />
        </button>
      </div>
    </div>
    <div class="ws-preview-body">
      {#if modalLoading}
        <div class="ws-modal-state" role="status">{t("artifact.loading")}</div>
      {:else if modalError}
        <div class="ws-modal-state error" role="alert">
          {t("artifact.loadFailed", { error: tDynamic(modalError) })}
        </div>
      {:else if diffMode && modalCanCompare && modalBaseEntry && modalBytes && modalBaseBytes}
        <ArtifactDiffView
          beforeEntry={modalBaseEntry}
          afterEntry={modalEntry}
          beforeBytes={modalBaseBytes}
          afterBytes={modalBytes}
          allVersions={modalVersions}
          onSelectBase={(id) => (diffBaseId = id)}
        />
      {:else if modalPreviewMatch && modalBytes}
        <div class="ws-modal-plugin" bind:this={modalHost}></div>
      {/if}
    </div>
  </dialog>
{/if}

<style>
  .lifetime-icon { display: inline-flex; color: var(--text-muted); flex: none; }

  .workspace {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  /* Unified Single-Row Top Header */
  .ws-header {
    position: relative;
    z-index: 5;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    min-height: 54px;
    padding: 9px 18px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .ws-export-wrap {
    position: relative;
    display: inline-flex;
  }

  .ws-header-main {
    min-width: 0;
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .ws-title-row {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .ws-nav-history {
    display: inline-flex;
    align-items: center;
    gap: 1px;
    padding: 1px;
    border-radius: 7px;
    background: var(--bg-rail);
    border: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .ws-nav-btn {
    width: 22px;
    height: 22px;
    padding: 0;
    border-radius: 5px;
    color: var(--text-secondary);
  }

  .ws-nav-btn:hover:not(:disabled) {
    color: var(--text-primary);
    background: var(--bg-surface);
  }

  .ws-nav-btn:disabled {
    opacity: 0.34;
    cursor: default;
  }

  .ws-status-pill {
    padding: 2px 8px;
    font-size: 11px;
    flex-shrink: 0;
  }

  .ws-status-dot {
    width: 8px;
    height: 8px;
    margin: 0 2px;
  }

  .ws-tool-btn {
    position: relative;
  }

  .ws-tool-badge {
    position: absolute;
    top: 1px;
    right: 1px;
    min-width: 14px;
    height: 14px;
    padding: 0 3px;
    border-radius: var(--radius-pill);
    background: var(--bg-elevated);
    color: var(--text-primary);
    border: 1px solid var(--border);
    font-size: 9.5px;
    font-weight: 650;
    line-height: 1;
    display: inline-grid;
    place-items: center;
  }

  .ws-goal {
    font-size: 14.5px;
    font-weight: 620;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-primary);
  }

  .ws-subline {
    font-size: 11.5px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ws-header-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .channel-switcher {
    padding: 2px;
  }

  .channel-switcher button {
    padding: 4px 9px;
    font-size: 12px;
    gap: 4px;
  }

  .dm-tab {
    max-width: 112px;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .tab-count {
    font-size: 10.5px;
    color: var(--text-muted);
  }

  .toolbar-active {
    background: var(--bg-surface-2) !important;
    border-color: var(--border) !important;
    color: var(--text-primary) !important;
  }

  .ws-notice {
    margin: 0;
    padding: 7px 14px;
    flex: none;
    max-height: min(25vh, 160px);
    overflow: auto;
    overflow-wrap: anywhere;
    border-bottom: 1px solid var(--border-subtle);
    font-size: 12px;
    line-height: 1.5;
  }

  .ws-pause-reason {
    background: var(--status-warn-soft);
    color: var(--text-primary);
  }

  .ws-pause-reason.is-auto-waiting {
    background: var(--surface-subtle, var(--bg-subtle));
  }

  .ws-pause-reason:has(details[open]) {
    max-height: min(38vh, 280px);
  }

  .ws-pause-reason summary {
    cursor: pointer;
  }

  .ws-pause-reason pre {
    margin: 5px 0 0;
    white-space: pre-wrap;
  }

  .ws-pause-markdown {
    margin-top: 6px;
    font-size: 12.5px;
    line-height: 1.55;
  }

  .ws-retry-error {
    color: var(--status-danger);
  }

  /* Split: Main Stage + Optional Right Inspector */
  .ws-split {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    overflow: hidden;
  }

  .ws-split.with-panel {
    grid-template-columns: minmax(0, 1fr) minmax(276px, 312px);
  }

  .ws-split.with-panel.with-artifacts {
    grid-template-columns: minmax(320px, 1fr) 6px var(--artifact-panel-width, 520px);
  }

  .ws-split.resizing {
    user-select: none;
    cursor: col-resize;
  }

  .ws-split.resizing :global(iframe) {
    pointer-events: none;
  }

  .ws-resizer {
    position: relative;
    padding: 0;
    margin: 0;
    border: 0;
    border-radius: 0;
    cursor: col-resize;
    background: transparent;
    border-left: 1px solid var(--border-subtle);
    transition: background-color 0.14s ease;
    touch-action: none;
  }

  .ws-resizer::after {
    content: "";
    position: absolute;
    inset: 0 -2px;
  }

  .ws-resizer:hover,
  .ws-resizer:focus-visible,
  .ws-split.resizing .ws-resizer {
    background: color-mix(in srgb, var(--accent, #60a5fa) 32%, transparent);
    outline: none;
  }

  .ws-stage {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .ws-chat-host {
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .ws-inspector[hidden] { display: none; }

  .ws-inspector {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    border-left: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .ws-inspector.artifacts-mode {
    border-left: 0;
  }

  .inspector-workbench {
    flex: 1;
    min-height: 0;
    min-width: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .ws-preview-modal {
    margin: auto;
    width: min(95vw, 1520px);
    height: min(92vh, 980px);
    max-width: 96vw;
    max-height: 94vh;
    padding: 0;
    color: var(--text-primary);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: 10px;
    overflow: hidden;
  }

  .ws-preview-modal[open] {
    display: flex;
    flex-direction: column;
  }

  .ws-preview-modal::backdrop {
    background: rgba(0, 0, 0, 0.65);
  }

  .ws-preview-header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
  }

  .ws-preview-title {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .ws-preview-title strong {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 13px;
  }

  .ws-preview-title small {
    font-size: 11.5px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .ws-modal-version {
    height: 24px;
    padding: 0 22px 0 7px;
    font-size: 11.5px;
    border-radius: 6px;
    border: 1px solid var(--border);
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .ws-preview-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .ws-preview-body {
    flex: 1;
    min-height: 0;
    width: 100%;
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }

  .ws-modal-plugin {
    flex: 1;
    min-height: 0;
    width: 100%;
    height: 100%;
    overflow: hidden;
  }

  .ws-modal-state {
    margin: auto;
    padding: 20px;
    font-size: 13px;
    color: var(--text-muted);
  }

  .ws-modal-state.error {
    color: var(--status-danger);
  }

  .inspector-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 12px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .inspector-head .segmented {
    padding: 2px;
  }

  .inspector-head .segmented button {
    padding: 4px 10px;
    font-size: 12px;
  }

  .inspector-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 12px 12px 24px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .subchannels {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: 10px;
    border-top: 1px solid var(--border-subtle);
  }

  .subchannels-title {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    padding: 0 4px;
  }

  .subchannels-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .subchannel-btn {
    justify-content: flex-start;
    width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .subchannel-btn.active {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  /* Compact KPI Strip in Activity Tab */
  .kpi-panel {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .kpi-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 4px;
    padding: 6px 8px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .kpi-item {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    min-width: 0;
    color: var(--text-muted);
    font-size: 11.5px;
    white-space: nowrap;
  }

  .kpi-value {
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .kpi-sep {
    width: 1px;
    height: 12px;
    background: var(--border-subtle);
    flex-shrink: 0;
  }

  .kpi-token {
    border: 0;
    background: transparent;
    padding: 2px 5px;
    border-radius: var(--radius-xs);
    cursor: pointer;
    color: var(--text-muted);
  }

  .kpi-token:hover,
  .kpi-token.active {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .kpi-detail {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 8px 10px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    font-size: 11.5px;
  }

  .kpi-detail-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .kpi-detail-val {
    font-weight: 600;
    color: var(--text-primary);
  }

  .kpi-scope-btn {
    padding: 2px 6px;
    font-size: 11px;
  }

  .budget-row {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 11.5px;
  }

  .budget-bar {
    flex: 1;
    height: 5px;
    border-radius: 99px;
    background: var(--bg-elevated);
    overflow: hidden;
  }

  .budget-fill {
    display: block;
    height: 100%;
    background: var(--accent);
    border-radius: 99px;
  }

  .ws-metrics {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 10px;
    font-size: 11.5px;
    color: var(--text-muted);
  }

  .metric-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  @media (max-width: 959px) {
    .ws-split.with-panel.with-artifacts {
      grid-template-columns: minmax(0, 1fr);
    }
    .with-panel.with-artifacts .ws-stage {
      display: none;
    }
    .ws-resizer {
      display: none;
    }
    .ws-inspector.artifacts-mode {
      border-left: 0;
    }
  }

  @media (max-width: 900px) {
    .ws-split.with-panel {
      grid-template-columns: minmax(0, 1fr);
    }
    .with-panel .ws-stage {
      display: none;
    }
    .ws-inspector {
      border-left: 0;
    }
  }

  @media (max-width: 700px) {
    .ws-header {
      flex-direction: column;
      align-items: stretch;
      gap: 8px;
      padding: 10px 12px;
    }
    .ws-header-actions {
      flex-wrap: wrap;
      justify-content: flex-start;
    }
  }
</style>
