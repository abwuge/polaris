<script lang="ts">
  import { onMount, setContext, tick, untrack } from "svelte";
  import { protectComposition } from "./lib/composition";
  import {
    conversationEvent,
    conversationFromHash,
    conversationId,
    conversationReferenceContext,
    conversationTitleContext,
    conversationUrl,
    copyConversationLink,
    copyPlainText,
  } from "./lib/conversation-link";
  import { hasDraggedFiles } from "./lib/clipboard-images.svelte";
  import { gitCommitContext, type GitCommitResolverContext } from "./lib/git-commits";
  import polarisIcon from "../../../assets/branding/polaris-icon.svg";
  import {
    MessageSquare,
    Archive,
    RotateCcw,
    CheckSquare,
    BrainCircuit,
    Settings,
    Plus,
    X,
    Search,
    Menu,
    AlertCircle,
    Check,
    CheckCircle2,
    ChevronRight,
    WifiOff,
    PanelLeftClose,
  } from "@lucide/svelte";
  import { type SettingsTab, Session } from "./lib/session.svelte";
  import { compactPercent, primaryBucket, quotaTone } from "./lib/agent-usage";
  import {
    buildSidebarTaskSections,
    taskDisplayTitle,
    type SidebarStatusFilter,
  } from "./lib/sidebar-tasks";
  import {
    TaskNavigationHistory,
    chatScrollMemory,
    latestAssistantReplyText,
  } from "./lib/navigation-history";
  import { uiPreferences } from "./lib/ui-preferences.svelte";
  import {
    assistantMainMessages,
    memberLabel,
    rootAssistant,
  } from "./lib/chat";
  import {
    buildConversationJson,
    buildConversationMarkdown,
    downloadConversationFile,
    exportFilename,
    type ConversationExportFormat,
  } from "./lib/conversation-tools";
  import { t, tDynamic } from "./lib/i18n";
  import type { ProjectTodo, TaskRow } from "./lib/protocol/generated";
  import { Theme } from "./lib/theme.svelte";
  import ProjectTodos from "./components/ProjectTodos.svelte";
  import SidebarTaskList from "./components/SidebarTaskList.svelte";
  import TaskContextMenu from "./components/TaskContextMenu.svelte";
  import TaskView from "./components/TaskView.svelte";
  import AutonomousAlertHost from "./components/AutonomousAlertHost.svelte";
  import SettingsView from "./components/SettingsView.svelte";
  import MemoryPanel from "./MemoryPanel.svelte";
  import CommandPalette from "./components/CommandPalette.svelte";
  import KeyboardShortcutsModal from "./components/KeyboardShortcutsModal.svelte";

  const session = new Session();
  $effect(() => window.__POLARIS_FIND_TITLE__?.(t("find.barLabel")));
  $effect(() => window.__POLARIS_SEARCH_TITLE__?.(t("palette.menuTitle")));
  $effect(() => window.__POLARIS_SIDEBAR_TITLE__?.(t("sidebar.toggleMenuTitle")));
  const theme = new Theme();
  const isMacPlatform =
    typeof navigator !== "undefined" &&
    /mac|iphone|ipad|ipod/i.test(navigator.platform || navigator.userAgent);
  const shortcutMod = isMacPlatform ? "⌘" : "Ctrl+";
  setContext(conversationTitleContext, (id: string) => session.conversationTitle(id));
  setContext(conversationReferenceContext, (ref: string) => session.resolveConversationReference(ref));
  setContext<GitCommitResolverContext>(gitCommitContext, {
    defaultWorkspace: () => session.activeWorkspace,
    connected: () => session.connected,
    getCommit: (workspace: string, hash: string) => session.getGitCommit(workspace, hash),
    requestCommits: (workspace: string, hashes: string[]) => session.requestGitCommits(workspace, hashes),
    notifyCopied: (shortHash: string) => session.notifyCommitCopied(shortHash),
  });

  let pendingConversation = $state<string | null>(null);
  let routedConversation = false;
  let taskQuery = $state("");
  let taskStatusFilter = $state<SidebarStatusFilter | null>(null);
  let paletteOpen = $state(false);
  let paletteRef = $state<CommandPalette>();
  let shortcutsOpen = $state(false);
  let shortcutsRef = $state<KeyboardShortcutsModal>();
  const navHistory = new TaskNavigationHistory();
  let navHistoryVersion = $state(0);
  let suppressHistoryPushFor: string | null = null;
  let lastNavProfileId = "";
  let sidebarSearchInput = $state<HTMLInputElement>();
  let sidebarSearchIndex = $state(-1);
  let isMobileViewport = $state(
    typeof window !== "undefined"
      ? window.matchMedia("(max-width: 900px)").matches
      : false,
  );
  let reconnectNowMs = $state(Date.now());
  const showReconnectBanner = $derived(
    session.hasConnectedOnce && !session.connected && session.connection !== "idle",
  );
  const reconnectCountdownSecs = $derived(
    session.reconnectNextAt === null
      ? 0
      : Math.max(1, Math.ceil((session.reconnectNextAt - reconnectNowMs) / 1000)),
  );
  const reconnectBannerText = $derived.by(() => {
    if (session.connection === "connecting") {
      return session.reconnectAttempt > 0
        ? t("connection.banner.reconnecting", { attempt: session.reconnectAttempt })
        : t("connection.banner.reconnectingSimple");
    }
    if (session.reconnectPhase === "fast") {
      return t("connection.banner.fastRetry", {
        seconds: reconnectCountdownSecs,
        attempt: session.reconnectAttempt,
      });
    }
    if (session.reconnectPhase === "background") {
      return t("connection.banner.backgroundRetry", {
        seconds: reconnectCountdownSecs,
      });
    }
    return t("connection.banner.manual");
  });

  $effect(() => {
    if (session.reconnectNextAt === null) return;
    reconnectNowMs = Date.now();
    const timer = window.setInterval(() => {
      reconnectNowMs = Date.now();
    }, 500);
    return () => window.clearInterval(timer);
  });
  let mobileNavOpen = $state(false);
  let taskMenu = $state<{ task: TaskRow; x: number; y: number } | null>(null);
  let menuAnchor: HTMLElement | undefined;
  let deleteDialog: HTMLDialogElement;
  let deleting = $state<TaskRow | null>(null);
  let deleteBusy = $state(false);
  let deleteError = $state("");
  let renameDialog: HTMLDialogElement;
  let renameInput = $state<HTMLInputElement>();
  let renaming = $state<TaskRow | null>(null);
  let renameValue = $state("");
  let renameBusy = $state(false);
  let renameError = $state("");

  function openTaskMenu(task: TaskRow, event: MouseEvent): void {
    event.preventDefault();
    event.stopPropagation();
    menuAnchor = event.currentTarget as HTMLElement;
    const bounds = menuAnchor.getBoundingClientRect();
    const x = event.type === "contextmenu" && event.clientX ? event.clientX : bounds.right;
    const y = event.type === "contextmenu" && event.clientY ? event.clientY : bounds.bottom;
    taskMenu = { task, x, y };
  }

  function closeTaskMenu(restoreFocus = false): void {
    taskMenu = null;
    if (restoreFocus) menuAnchor?.focus();
    menuAnchor = undefined;
  }

  async function copyTaskLink(task: TaskRow): Promise<void> {
    closeTaskMenu(true);
    await session.perform(async () => {
      const url = conversationUrl(task.id, window.location, Boolean(window.__POLARIS_BOOTSTRAP__));
      if (!url) throw new Error(t("app.error.copyLinkFailed"));
      await copyConversationLink(url, taskDisplayTitle(task));
    }, t("app.notice.linkCopied"));
  }

  async function copyWorkspacePath(task: TaskRow): Promise<void> {
    closeTaskMenu(true);
    await session.perform(async () => {
      const workspace = task.workspace?.trim();
      if (!workspace) throw new Error(t("app.error.copyPathFailed"));
      await copyPlainText(workspace);
    }, t("app.notice.workspacePathCopied"));
  }

  function setArchived(task: TaskRow, archived: boolean): void {
    closeTaskMenu(true);
    void session.perform(() => session.request({ type: "set_task_archived", task_id: task.id, archived }));
  }

  function setPinned(task: TaskRow, pinned: boolean): void {
    closeTaskMenu(true);
    void session.perform(
      () => session.request({ type: "set_task_pinned", task_id: task.id, pinned }),
      t(pinned ? "app.notice.conversationPinned" : "app.notice.conversationUnpinned"),
    );
  }

  function clearLongTerm(task: TaskRow): void {
    closeTaskMenu(true);
    void session.perform(
      () => session.request({ type: "set_task_long_term", task_id: task.id, enabled: false }),
      t("app.notice.longTermCleared"),
    );
  }

  function markTaskRead(task: TaskRow): void {
    closeTaskMenu(true);
    const revision = task.unread?.revision;
    if (!revision) return;
    void session.perform(
      () => session.request({ type: "mark_task_read", task_id: task.id, revision }),
      t("app.notice.markedRead"),
    );
  }

  function recoverTaskFromMenu(task: TaskRow): void {
    closeTaskMenu(true);
    const isRetry = task.status === "failed";
    void session.perform(
      () =>
        session.request({
          type: isRetry ? "retry_task" : "resume_task",
          request_id: crypto.randomUUID(),
          task_id: task.id,
        }),
      t(isRetry ? "app.notice.taskRetried" : "app.notice.taskResumed"),
    );
  }

  function stopTaskFromMenu(task: TaskRow): void {
    closeTaskMenu(true);
    void session.perform(
      () => session.request({ type: "stop_task", task_id: task.id }),
      t("app.notice.stopRequested"),
    );
  }

  function ignoreTaskFromMenu(task: TaskRow): void {
    session.ignoreTask(task.id);
    closeTaskMenu(true);
  }

  function newTaskFromMenu(task: TaskRow): void {
    closeTaskMenu(false);
    if (task.workspace?.trim()) openNewTaskInWorkspace(task.workspace);
  }

  async function exportTaskFromMenu(
    task: TaskRow,
    format: ConversationExportFormat,
  ): Promise<void> {
    closeTaskMenu(true);
    let exportedFilename = "";
    await session.perform(async () => {
      let title = taskDisplayTitle(task);
      let goal = task.goal_text;
      let status = task.status;
      let agents = session.agents;
      let messages = session.messages;
      let initialImages = session.initialImages;
      let initialArtifacts = session.initialArtifacts;

      if (session.selected !== task.id) {
        const snapshot = await session.request({
          type: "get_task_snapshot",
          task_id: task.id,
        });
        if (snapshot.type !== "task_snapshot" || snapshot.task_id !== task.id) {
          throw new Error(t("export.errorFailed"));
        }
        title = (snapshot.title?.trim() ? tDynamic(snapshot.title.trim()) : "") || title;
        goal = snapshot.goal_text;
        status = snapshot.status;
        agents = snapshot.agents;
        messages = snapshot.messages;
        initialImages = snapshot.initial_images ?? [];
        initialArtifacts = snapshot.initial_artifacts ?? [];
      } else if (session.taskTitle?.trim()) {
        title = tDynamic(session.taskTitle.trim());
      }

      const assistant = rootAssistant(agents);
      const result = assistant?.status === "succeeded" ? assistant.result : "";
      const deliveredMessage =
        result && assistant && !messages.some((m) => m.kind === "delivery")
          ? messages
              .filter(
                (m) =>
                  m.sender.type === "role" &&
                  m.sender.role === assistant.id &&
                  m.kind === "reply" &&
                  m.reply_to === null &&
                  m.content === result,
              )
              .at(-1)
          : undefined;
      const mainMessages = assistantMainMessages(messages, assistant?.id, deliveredMessage?.id);
      const fallbackResult =
        !messages.some((m) => m.kind === "delivery") && !deliveredMessage ? result : "";
      const exportInput = {
        taskId: task.id,
        title,
        status,
        workspace: task.workspace,
        scope: "current" as const,
        channel: "assistant",
        channelLabel: assistant ? memberLabel(agents, assistant.id) : t("ws.channel.assistant"),
        includeTools: false,
        initialMessage: goal,
        initialImages,
        initialArtifacts,
        showInitialGoal: true,
        fallbackResult,
        messages: mainMessages,
        allMessages: messages,
        agents,
        assistantId: assistant?.id,
        deliveredMessageId: deliveredMessage?.id,
        resolveConversationTitle: (id: string) => session.conversationTitle(id),
      };
      const content =
        format === "markdown"
          ? buildConversationMarkdown(exportInput)
          : buildConversationJson(exportInput);
      const filename = exportFilename(title, format);
      if (await downloadConversationFile(filename, content, format)) exportedFilename = filename;
    });
    if (exportedFilename) {
      session.notice = t("export.noticeExported", { filename: exportedFilename });
    }
  }

  async function openRenameDialog(task: TaskRow): Promise<void> {
    closeTaskMenu(true);
    renameError = "";
    renaming = task;
    renameValue = taskDisplayTitle(task);
    await tick();
    renameDialog.showModal();
    await tick();
    renameInput?.focus();
    renameInput?.select();
  }

  async function submitRename(): Promise<void> {
    if (!renaming || renameBusy) return;
    const normalized = renameValue.trim().replace(/\s+/g, " ");
    if (!normalized) return;
    const id = renaming.id;
    renameBusy = true;
    renameError = "";
    const ok = await session.perform(async () => {
      await session.request({ type: "rename_task", task_id: id, title: normalized });
      if (session.selected === id) session.taskTitle = normalized;
    }, t("app.notice.conversationRenamed"));
    renameBusy = false;
    if (ok) renameDialog.close();
    else renameError = session.error;
  }

  async function openRemoveDialog(task: TaskRow): Promise<void> {
    closeTaskMenu(true);
    deleteError = "";
    deleting = task;
    await tick();
    deleteDialog.showModal();
  }

  async function removeConversation(): Promise<void> {
    if (!deleting || deleteBusy) return;
    const id = deleting.id;
    deleteBusy = true;
    deleteError = "";
    const ok = await session.perform(async () => {
      await session.request({ type: "delete_task", task_id: id });
    }, t("app.notice.conversationRemoved"));
    deleteBusy = false;
    if (ok) deleteDialog.close();
    else deleteError = session.error;
  }

  const isFullStage = $derived(
    session.view === "memory" || session.view === "settings",
  );

  let returnView = $state<"tasks" | "todos">("tasks");

  $effect(() => {
    if (session.view === "tasks" || session.view === "todos") {
      returnView = session.view;
    }
  });

  function closeFullStage(): void {
    session.view = returnView;
  }

  const runningCount = $derived(
    session.tasks.filter((t) => t.status === "running" && !t.autonomous_background).length,
  );

  const memoryNeedsAttention = $derived(
    Boolean(
      session.memory?.records.some((r) => r.status === "conflict") ||
        session.memory?.jobs.some((j) => j.status === "failed"),
    ),
  );

  const todosFocused = $derived(session.view === "todos");
  const envName = $derived(session.connectionName ? tDynamic(session.connectionName) : t("common.local"));

  const activeTodoWorkspace = $derived(session.projectWorkspace);

  $effect(() => {
    const workspace = activeTodoWorkspace;
    const visible = todosFocused;
    if (!session.connected) return;
    untrack(() => {
      if (visible || session.todoList?.workspace !== workspace) {
        void session.refreshTodos(workspace);
      }
    });
  });

  const archiveFocused = $derived(!todosFocused && session.archiveOpen);
  const tasksFocused = $derived(!todosFocused && !session.archiveOpen);
  const rootTasks = $derived(
    session.tasks.filter((task) => !task.owner && !task.archived_at && !task.autonomous_background),
  );
  const sidebarAgentQuotas = $derived(
    session.connected
      ? session.providers
          .filter((provider) => {
            if (!provider.ready || !session.isAgent(provider.profile.protocol)) return false;
            const usage = session.agentUsage[provider.profile.id];
            return Boolean(usage && usage.groups.length > 0);
          })
          .map((provider) => ({
            provider,
            groups: session.agentUsage[provider.profile.id].groups,
          }))
      : [],
  );

  const desktopSidebarCollapsed = $derived(
    !isFullStage && !isMobileViewport && uiPreferences.sidebarCollapsed,
  );

  const sidebarStatusCounts = $derived(
    session.archiveOpen
      ? { running: 0, unread: 0, attention: 0, pinned: 0 }
      : buildSidebarTaskSections(
          session.tasks,
          "",
          false,
          session.settings?.tuning.recent_tasks_limit,
        ).statusCounts,
  );

  const visibleStatusFilterChips = $derived.by(() => {
    if (session.archiveOpen) return [];
    const order: { key: SidebarStatusFilter; label: string }[] = [
      { key: "running", label: t("sidebar.filter.running") },
      { key: "unread", label: t("sidebar.filter.unread") },
      { key: "attention", label: t("sidebar.filter.attention") },
      { key: "pinned", label: t("sidebar.filter.pinned") },
    ];
    return order
      .map((item) => ({ ...item, count: sidebarStatusCounts[item.key] }))
      .filter((item) => item.count > 0 || taskStatusFilter === item.key);
  });

  const sidebarFilteredEntries = $derived(
    taskQuery.trim() || (!session.archiveOpen && taskStatusFilter !== null)
      ? buildSidebarTaskSections(
          session.tasks,
          taskQuery,
          session.archiveOpen,
          session.settings?.tuning.recent_tasks_limit,
          session.archiveOpen ? null : taskStatusFilter,
        ).all
      : [],
  );

  const sidebarHighlightedTaskId = $derived(
    sidebarSearchIndex >= 0 && sidebarSearchIndex < sidebarFilteredEntries.length
      ? sidebarFilteredEntries[sidebarSearchIndex].task.id
      : null,
  );

  const validTaskIdSet = $derived(
    session.tasks.length > 0 ? new Set(session.tasks.map((task) => task.id)) : null,
  );

  const navBackId = $derived.by(() => {
    navHistoryVersion;
    return navHistory.peekBack(validTaskIdSet, session.selected);
  });

  const navForwardId = $derived.by(() => {
    navHistoryVersion;
    return navHistory.peekForward(validTaskIdSet, session.selected);
  });

  const navBackTitle = $derived(navBackId ? (session.conversationTitle(navBackId) ?? null) : null);
  const navForwardTitle = $derived(
    navForwardId ? (session.conversationTitle(navForwardId) ?? null) : null,
  );

  const latestReplyText = $derived(
    session.selected && session.view === "tasks"
      ? latestAssistantReplyText(session.messages, session.agents)
      : null,
  );

  $effect(() => {
    taskQuery;
    taskStatusFilter;
    session.archiveOpen;
    sidebarSearchIndex = -1;
  });

  $effect(() => {
    if (session.archiveOpen && taskStatusFilter !== null) {
      taskStatusFilter = null;
    }
  });

  $effect(() => {
    const profileId = session.connectionProfileId;
    if (!profileId) return;
    if (lastNavProfileId && lastNavProfileId !== profileId) {
      navHistory.clear();
      chatScrollMemory.clear();
      navHistoryVersion++;
    }
    lastNavProfileId = profileId;
  });

  $effect(() => {
    const id = session.selected;
    if (!id) return;
    untrack(() => {
      if (suppressHistoryPushFor === id) {
        suppressHistoryPushFor = null;
        return;
      }
      suppressHistoryPushFor = null;
      navHistory.visit(id);
      navHistoryVersion++;
    });
  });

  $effect(() => {
    if (!validTaskIdSet) return;
    untrack(() => {
      const before = navHistory.snapshot().entries;
      if (navHistory.prune(validTaskIdSet)) {
        for (const id of before) {
          if (!validTaskIdSet.has(id)) chatScrollMemory.deleteTask(id);
        }
        navHistoryVersion++;
      }
    });
  });

  function toggleSidebarStatusFilter(filter: SidebarStatusFilter | null): void {
    if (filter === null || taskStatusFilter === filter) {
      taskStatusFilter = null;
    } else {
      taskStatusFilter = filter;
    }
  }

  function clearSidebarFilters(): void {
    taskStatusFilter = null;
    taskQuery = "";
    sidebarSearchIndex = -1;
  }

  function navigateHistory(direction: "back" | "forward"): boolean {
    const targetId =
      direction === "back"
        ? navHistory.back(validTaskIdSet, session.selected)
        : navHistory.forward(validTaskIdSet, session.selected);
    if (!targetId) return false;
    navHistoryVersion++;
    suppressHistoryPushFor = targetId;
    selectTask(targetId);
    return true;
  }

  async function copyLatestAssistantReply(): Promise<void> {
    if (!session.selected || session.view !== "tasks") return;
    const text = latestReplyText;
    if (!text) {
      session.notice = t("app.notice.noReplyToCopy");
      return;
    }
    await session.perform(
      () => copyPlainText(text),
      t("app.notice.latestReplyCopied"),
    );
  }

  function showConversations(archive: boolean): void {
    const switching = archive !== session.archiveOpen;
    session.view = "tasks";
    session.archiveOpen = archive;
    if (archive) taskStatusFilter = null;
    if (!switching) mobileNavOpen = false;
  }

  function handleSidebarSearchKeydown(event: KeyboardEvent): void {
    if (event.isComposing) return;
    if (event.key === "Escape") {
      event.preventDefault();
      if (taskQuery) {
        taskQuery = "";
        sidebarSearchIndex = -1;
      } else if (taskStatusFilter) {
        taskStatusFilter = null;
        sidebarSearchIndex = -1;
      } else {
        sidebarSearchInput?.blur();
      }
      return;
    }
    if ((!taskQuery.trim() && !taskStatusFilter) || sidebarFilteredEntries.length === 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      sidebarSearchIndex = (sidebarSearchIndex + 1) % sidebarFilteredEntries.length;
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      sidebarSearchIndex =
        sidebarSearchIndex <= 0
          ? sidebarFilteredEntries.length - 1
          : sidebarSearchIndex - 1;
      return;
    }
    if (event.key === "Enter") {
      const target =
        sidebarFilteredEntries[sidebarSearchIndex >= 0 ? sidebarSearchIndex : 0];
      if (!target) return;
      event.preventDefault();
      selectTask(target.task.id);
    }
  }

  function toggleThemeMode(): void {
    const active = document.documentElement.dataset.theme === "dark" ? "dark" : "light";
    theme.setMode(active === "dark" ? "light" : "dark");
  }

  $effect(() => {
    const currentNotice = session.notice;
    if (!currentNotice) return;
    const timer = window.setTimeout(() => {
      if (session.notice === currentNotice) session.notice = "";
    }, 5000);
    return () => window.clearTimeout(timer);
  });

  $effect(() => {
    const id = pendingConversation;
    if (id && session.connected) {
      pendingConversation = null;
      untrack(() => session.openTask(id));
    }
  });

  function readConversationRoute(): void {
    if (window.__POLARIS_BOOTSTRAP__) return;
    const id = conversationFromHash(window.location.hash);
    if (id) {
      routedConversation = true;
      pendingConversation = id;
      mobileNavOpen = false;
    } else if (routedConversation) {
      routedConversation = false;
      pendingConversation = null;
      session.newTask();
    }
  }

  function recordConversationRoute(id: string): void {
    if (window.__POLARIS_BOOTSTRAP__) return;
    const url = conversationUrl(id, window.location, false);
    if (!url) return;
    if (window.location.href !== url) window.history.pushState(null, "", url);
    routedConversation = true;
  }

  onMount(() => {
    const stopTheme = theme.listen();
    const openLinkedConversation = (event: Event) => {
      const id = conversationId((event as CustomEvent<unknown>).detail);
      if (!id) return;
      recordConversationRoute(id);
      pendingConversation = id;
      mobileNavOpen = false;
    };
    window.addEventListener(conversationEvent, openLinkedConversation);
    window.addEventListener("hashchange", readConversationRoute);
    window.addEventListener("popstate", readConversationRoute);
    readConversationRoute();
    window.__POLARIS_CONVERSATION_READY__?.();
    void session.init();

    const isEditableTarget = (target: EventTarget | null): boolean => {
      if (!(target instanceof Element)) return false;
      if ((target as HTMLElement).isContentEditable) return true;
      return Boolean(
        target.closest(
          "input, textarea, select, [contenteditable=''], [contenteditable='true'], [contenteditable='plaintext-only']",
        ),
      );
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && taskMenu) {
        e.preventDefault();
        closeTaskMenu(true);
        return;
      }
      if (e.isComposing) return;
      if (e.key === "Escape" && shortcutsOpen) {
        e.preventDefault();
        if (shortcutsRef) shortcutsRef.close(true);
        else shortcutsOpen = false;
        return;
      }
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.altKey &&
        !e.shiftKey &&
        (e.key === "/" || e.code === "Slash")
      ) {
        if (document.querySelector("dialog[open]") || paletteOpen) return;
        e.preventDefault();
        closeTaskMenu();
        if (shortcutsOpen) {
          if (shortcutsRef) shortcutsRef.close(true);
          else shortcutsOpen = false;
        } else {
          shortcutsOpen = true;
        }
        return;
      }
      if (
        !e.metaKey &&
        !e.ctrlKey &&
        !e.altKey &&
        e.key === "?"
      ) {
        if (
          document.querySelector("dialog[open]") ||
          paletteOpen ||
          shortcutsOpen ||
          taskMenu ||
          isEditableTarget(e.target)
        ) {
          return;
        }
        e.preventDefault();
        shortcutsOpen = true;
        return;
      }
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.altKey &&
        !e.shiftKey &&
        (e.key === "[" ||
          e.key === "]" ||
          e.code === "BracketLeft" ||
          e.code === "BracketRight")
      ) {
        if (document.querySelector("dialog[open]") || paletteOpen || shortcutsOpen) return;
        const direction = e.key === "[" || e.code === "BracketLeft" ? "back" : "forward";
        e.preventDefault();
        navigateHistory(direction);
        return;
      }
      if (
        (e.metaKey || e.ctrlKey) &&
        e.shiftKey &&
        !e.altKey &&
        e.key.toLowerCase() === "c"
      ) {
        if (document.querySelector("dialog[open]") || paletteOpen || shortcutsOpen) return;
        if (session.view === "tasks" && session.selected) {
          e.preventDefault();
          void copyLatestAssistantReply();
        }
        return;
      }
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === "k"
      ) {
        if (document.querySelector("dialog[open]") || shortcutsOpen) return;
        e.preventDefault();
        closeTaskMenu();
        if (paletteOpen) {
          if (paletteRef) paletteRef.close(true);
          else paletteOpen = false;
        } else {
          paletteOpen = true;
        }
        return;
      }
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === "b"
      ) {
        if (
          document.querySelector("dialog[open]") ||
          paletteOpen ||
          shortcutsOpen ||
          isFullStage
        ) {
          return;
        }
        e.preventDefault();
        if (isMobileViewport) {
          mobileNavOpen = !mobileNavOpen;
        } else {
          uiPreferences.toggleSidebarCollapsed();
        }
        return;
      }
      if (e.key === "Escape" && paletteOpen) {
        e.preventDefault();
        if (paletteRef) paletteRef.close(true);
        else paletteOpen = false;
        return;
      }
      if (e.key === "Escape" && isFullStage && !e.defaultPrevented) {
        if (document.querySelector("dialog[open]")) return;
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return;
        e.preventDefault();
        closeFullStage();
        return;
      }
      if (e.key === "Escape" && taskStatusFilter && !e.defaultPrevented) {
        if (
          document.querySelector("dialog[open], .find-bar, .export-popover") ||
          isEditableTarget(e.target)
        ) {
          return;
        }
        e.preventDefault();
        taskStatusFilter = null;
        return;
      }
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.altKey &&
        !e.shiftKey &&
        e.key.toLowerCase() === "n"
      ) {
        if (document.querySelector("dialog[open]") || shortcutsOpen) return;
        e.preventDefault();
        if (paletteOpen) {
          if (paletteRef) paletteRef.close(false);
          else paletteOpen = false;
        }
        openNewTask();
      }
    };
    const onDesktopCommandPalette = () => {
      if (document.querySelector("dialog[open]")) return;
      closeTaskMenu();
      if (paletteOpen) {
        if (paletteRef) paletteRef.close(true);
        else paletteOpen = false;
      } else {
        paletteOpen = true;
      }
    };
    const onDesktopToggleSidebar = () => {
      if (document.querySelector("dialog[open]") || isFullStage) return;
      if (isMobileViewport) {
        mobileNavOpen = !mobileNavOpen;
      } else {
        uiPreferences.toggleSidebarCollapsed();
      }
    };
    const mediaQuery = window.matchMedia("(max-width: 900px)");
    const onMediaChange = (event: MediaQueryListEvent) => {
      isMobileViewport = event.matches;
    };
    isMobileViewport = mediaQuery.matches;
    mediaQuery.addEventListener("change", onMediaChange);
    const onContextMenu = (event: MouseEvent) => {
      if (event.defaultPrevented) return;
      const target = event.target;
      if (target instanceof Element && target.closest("input, textarea, a[href], [contenteditable=true]")) return;
      const selection = window.getSelection();
      if (
        selection &&
        !selection.isCollapsed &&
        target instanceof Node &&
        selection.containsNode(target, true)
      ) {
        return;
      }
      event.preventDefault();
    };
    const closeOutsideMenu = (event: PointerEvent) => {
      if (taskMenu && event.target instanceof Element && !event.target.closest(".task-context-menu")) {
        closeTaskMenu();
      }
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        session.handleForegroundResume();
      }
    };
    const onOnline = () => {
      session.handleForegroundResume();
    };
    const onServiceWorkerMessage = (event: MessageEvent) => {
      const data = event.data as {
        type?: string;
        itemId?: string | null;
        taskId?: string | null;
      } | null;
      if (data?.type === "polaris-open-task" && data.taskId) {
        selectTask(data.taskId);
      } else if (data?.type === "polaris-open-autonomous-item") {
        session.openAutonomousItem(data.itemId ?? null);
      }
    };
    const onDesktopNotificationClick = (event: Event) => {
      const detail = (event as CustomEvent<{ taskId?: string; itemId?: string } | null>).detail;
      if (detail?.taskId) {
        selectTask(detail.taskId);
      } else if (detail?.itemId) {
        session.openAutonomousItem(detail.itemId);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("online", onOnline);
    window.addEventListener("polaris-desktop-notification-click", onDesktopNotificationClick);
    window.addEventListener("polaris-command-palette", onDesktopCommandPalette);
    window.addEventListener("polaris-toggle-sidebar", onDesktopToggleSidebar);
    document.addEventListener("visibilitychange", onVisibilityChange);
    document.addEventListener("contextmenu", onContextMenu);
    document.addEventListener("pointerdown", closeOutsideMenu);
    navigator.serviceWorker?.addEventListener?.("message", onServiceWorkerMessage);
    return () => {
      stopTheme();
      mediaQuery.removeEventListener("change", onMediaChange);
      window.removeEventListener(conversationEvent, openLinkedConversation);
      window.removeEventListener("hashchange", readConversationRoute);
      window.removeEventListener("popstate", readConversationRoute);
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("online", onOnline);
      window.removeEventListener("polaris-desktop-notification-click", onDesktopNotificationClick);
      window.removeEventListener("polaris-command-palette", onDesktopCommandPalette);
      window.removeEventListener("polaris-toggle-sidebar", onDesktopToggleSidebar);
      document.removeEventListener("visibilitychange", onVisibilityChange);
      document.removeEventListener("contextmenu", onContextMenu);
      document.removeEventListener("pointerdown", closeOutsideMenu);
      navigator.serviceWorker?.removeEventListener?.("message", onServiceWorkerMessage);
      session.close();
    };
  });

  function openMemory(): void {
    session.view = "memory";
    mobileNavOpen = false;
    if (session.connected) {
      void session.perform(() => session.refreshMemory());
    }
  }

  function openNewTask(): void {
    pendingConversation = null;
    if (routedConversation) {
      routedConversation = false;
      window.history.pushState(null, "", window.location.pathname + window.location.search);
    }
    session.newTask();
    taskQuery = "";
    mobileNavOpen = false;
  }

  function openNewTaskInWorkspace(workspace: string): void {
    session.chooseProjectWorkspace(workspace);
    openNewTask();
  }

  function draftTodo(todo: ProjectTodo): void {
    if (session.taskDraft.busy) return;
    const title = todo.title.trim();
    const description = todo.description.trim();
    session.taskDraft.goal = description ? `${title}\n\n${description}` : title;
    session.focusTaskGoal = true;
    openNewTaskInWorkspace(todo.workspace);
  }

  function selectTask(
    id: string,
    message: string | null = null,
    findQuery: string | null = null,
  ): void {
    recordConversationRoute(id);
    if (session.connected) {
      pendingConversation = null;
      session.openTask(id, message, findQuery);
    } else {
      pendingConversation = conversationId(id);
    }
    mobileNavOpen = false;
  }

  function openSettings(tab?: SettingsTab): void {
    session.openSettings(tab);
    mobileNavOpen = false;
  }

  function handleWindowDragOver(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = "none";
    }
  }

  function handleWindowDrop(event: DragEvent): void {
    if (!hasDraggedFiles(event)) return;
    event.preventDefault();
  }
</script>

<svelte:window ondragover={handleWindowDragOver} ondrop={handleWindowDrop} />

<svelte:head>
  <title>{session.autonomousUnreadCount > 0 ? `(${session.autonomousUnreadCount}) Polaris` : "Polaris"}</title>
</svelte:head>

<div
  class="app-shell"
  class:full-stage={isFullStage}
  class:compact-sidebar={session.view === "todos"}
  class:sidebar-collapsed={desktopSidebarCollapsed}
>
  {#if mobileNavOpen}
    <div
      class="sidebar-backdrop open"
      role="presentation"
      onclick={() => (mobileNavOpen = false)}
    ></div>
  {/if}

  <aside
    class="sidebar"
    class:open={mobileNavOpen}
    aria-hidden={desktopSidebarCollapsed ? "true" : undefined}
    inert={desktopSidebarCollapsed ? true : undefined}
  >
    <div class="sidebar-top">
      <div class="brand-row">
        <button class="brand-link" onclick={openNewTask} title={t("app.brandHome")}>
          <span class="brand-mark-wrap">
            <img class="brand-mark" src={polarisIcon} alt="" />
          </span>
          <span class="brand-name">Polaris</span>
        </button>
        <div class="brand-actions">
          <button
            type="button"
            class="brand-icon-btn"
            onclick={() => (paletteOpen = true)}
            title={t("sidebar.openSearch", { shortcut: `${shortcutMod}K` })}
            aria-label={t("sidebar.openSearch", { shortcut: `${shortcutMod}K` })}
          >
            <Search size={15} />
          </button>
          <button
            type="button"
            class="brand-memory-btn"
            class:active={session.view === "memory"}
            onclick={openMemory}
            title={memoryNeedsAttention ? t("app.nav.memoryAttention") : t("app.nav.memoryTitle")}
            aria-label={t("app.nav.memory")}
          >
            <BrainCircuit size={15} />
            {#if memoryNeedsAttention}
              <span class="nav-alert-dot" aria-hidden="true"></span>
            {/if}
          </button>
          {#if !isMobileViewport}
            <button
              type="button"
              class="brand-icon-btn"
              onclick={() => uiPreferences.setSidebarCollapsed(true)}
              title={t("sidebar.collapseRail", { shortcut: `${shortcutMod}B` })}
              aria-label={t("sidebar.collapseRail", { shortcut: `${shortcutMod}B` })}
            >
              <PanelLeftClose size={15} />
            </button>
          {/if}
        </div>
      </div>

      <button
        class="new-task-cta"
        class:has-autonomous-unread={session.autonomousUnreadCount > 0}
        aria-label={t("app.newTask")}
        title={session.autonomousUnreadCount > 0
          ? t("autonomous.unreadBadge", { count: session.autonomousUnreadCount })
          : undefined}
        onclick={openNewTask}
      >
        <span class="new-task-cta-left">
          <Plus size={15} />
          <span>{t("app.newTask")}</span>
        </span>
        {#if session.autonomousUnreadCount > 0}
          <span
            class="autonomous-unread-badge tabular"
            data-autonomous-unread-badge
            aria-label={t("autonomous.unreadBadge", { count: session.autonomousUnreadCount })}
          >
            {session.autonomousUnreadCount > 99 ? "99+" : session.autonomousUnreadCount}
          </span>
        {:else}
          <span class="kbd" aria-hidden="true">⌘N</span>
        {/if}
      </button>

      <nav class="nav-tabs adaptive-nav" aria-label={t("app.navLabel")}>
        <button
          type="button"
          class:active={tasksFocused}
          class:expanded={tasksFocused}
          class:compact={!tasksFocused}
          aria-label={t("app.nav.tasks")}
          title={t("app.nav.tasks")}
          onclick={() => showConversations(false)}
        >
          <MessageSquare size={14} />
          {#if tasksFocused}
            <span class="nav-label">{t("app.nav.tasks")}</span>
          {/if}
          {#if runningCount > 0}
            <span class={tasksFocused ? "nav-badge" : "nav-corner-badge"}>
              {runningCount > 99 ? "99+" : runningCount}
            </span>
          {/if}
        </button>
        <button
          type="button"
          class:active={todosFocused}
          class:expanded={todosFocused}
          class:compact={!todosFocused}
          aria-label={t("app.nav.todos")}
          title={session.openTodoCount > 0 ? t("app.nav.todosCount", { count: session.openTodoCount }) : t("app.nav.todos")}
          onclick={() => {
            session.view = "todos";
            mobileNavOpen = false;
          }}
        >
          <CheckSquare size={14} />
          {#if todosFocused}
            <span class="nav-label">{t("app.nav.todos")}</span>
          {/if}
          {#if session.openTodoCount > 0}
            <span
              class={todosFocused ? "nav-badge todo-badge" : "nav-corner-badge todo-badge"}
              aria-hidden="true"
            >
              {session.openTodoCount > 99 ? "99+" : session.openTodoCount}
            </span>
          {/if}
        </button>
        <button
          type="button"
          class:active={archiveFocused}
          class:expanded={archiveFocused}
          class:compact={!archiveFocused}
          aria-label={t("app.nav.archive")}
          aria-pressed={archiveFocused}
          title={t("app.nav.archive")}
          onclick={() => showConversations(true)}
        >
          <Archive size={14} />
          {#if archiveFocused}<span class="nav-label">{t("app.nav.archive")}</span>{/if}
        </button>
      </nav>
    </div>

    {#if session.archiveOpen || rootTasks.length > 4 || taskQuery}
      <div class="sidebar-search">
        <div class="search-box">
          <span class="search-icon"><Search size={13} /></span>
          <input
            bind:this={sidebarSearchInput}
            use:protectComposition
            aria-label={t("app.filterTasks")}
            placeholder={t(session.archiveOpen ? "sidebar.archiveFilter" : "app.filterTasksPlaceholder")}
            bind:value={taskQuery}
            onkeydown={handleSidebarSearchKeydown}
          />
          {#if taskQuery}
            <button
              type="button"
              class="icon-btn search-clear-btn"
              aria-label={t("sidebar.clearFilter")}
              title={t("sidebar.clearFilter")}
              onclick={() => {
                taskQuery = "";
                sidebarSearchIndex = -1;
                sidebarSearchInput?.focus();
              }}
            >
              <X size={12} />
            </button>
          {/if}
        </div>
      </div>
    {/if}

    {#if !session.archiveOpen && visibleStatusFilterChips.length > 0}
      <div
        class="sidebar-status-filters"
        role="group"
        aria-label={t("sidebar.filter.label")}
        data-sidebar-status-filters
      >
        <button
          type="button"
          class="status-filter-chip"
          class:active={taskStatusFilter === null}
          aria-pressed={taskStatusFilter === null}
          data-status-filter="all"
          onclick={() => toggleSidebarStatusFilter(null)}
        >
          <span class="status-filter-label">{t("sidebar.filter.all")}</span>
        </button>
        {#each visibleStatusFilterChips as chip (chip.key)}
          <button
            type="button"
            class="status-filter-chip"
            class:active={taskStatusFilter === chip.key}
            class:tone-running={chip.key === "running"}
            class:tone-unread={chip.key === "unread"}
            class:tone-attention={chip.key === "attention"}
            class:tone-pinned={chip.key === "pinned"}
            aria-pressed={taskStatusFilter === chip.key}
            data-status-filter={chip.key}
            onclick={() => toggleSidebarStatusFilter(chip.key)}
          >
            <span class="status-filter-label">{chip.label}</span>
            <span class="status-filter-count tabular">{chip.count}</span>
          </button>
        {/each}
      </div>
    {/if}

    <SidebarTaskList
      tasks={session.tasks}
      archived={session.archiveOpen}
      recentRows={session.settings?.tuning.recent_tasks_limit}
      groupRows={session.settings?.tuning.task_group_rows}
      query={taskQuery}
      statusFilter={session.archiveOpen ? null : taskStatusFilter}
      selectedTaskId={session.selected}
      selectedRootId={session.selectedRoot?.id}
      tasksViewActive={session.view === "tasks"}
      activeMenuTaskId={taskMenu?.task.id ?? null}
      highlightedTaskId={sidebarHighlightedTaskId}
      onSelectTask={(id) => selectTask(id)}
      onOpenTaskMenu={(task, event) => void openTaskMenu(task, event)}
      onNewTaskInWorkspace={openNewTaskInWorkspace}
      onClearFilter={clearSidebarFilters}
    />

    {#if sidebarAgentQuotas.length > 0}
      <div class="sidebar-quota-wrap">
        {#each sidebarAgentQuotas as entry (entry.provider.profile.id)}
          <button
            type="button"
            class="sidebar-quota"
            onclick={() => openSettings("models")}
            aria-label={t("usage.sidebarLabel", { name: entry.provider.profile.name })}
            title={t("usage.sidebarLabel", { name: entry.provider.profile.name })}
          >
            <span class="sidebar-quota-name">{entry.provider.profile.name}</span>
            <span class="sidebar-quota-bars">
              {#each entry.groups as group (group.name)}
                {@const bucket = primaryBucket(group)}
                {#if bucket}
                  {@const remaining = bucket.remaining_fraction}
                  {@const tone = quotaTone(remaining)}
                  <span class="sidebar-quota-group">
                    <span class="sidebar-quota-track" aria-hidden="true">
                      <span
                        class="sidebar-quota-fill tone-{tone}"
                        style:width={`${remaining === null ? 0 : Math.max(0, Math.min(100, remaining * 100))}%`}
                      ></span>
                    </span>
                    <span class="sidebar-quota-pct tabular tone-{tone}">
                      {compactPercent(remaining)}
                    </span>
                  </span>
                {/if}
              {/each}
            </span>
          </button>
        {/each}
      </div>
    {/if}

    <div class="sidebar-footer">
      <button
        class="connection-chip"
        onclick={() => openSettings("connection")}
        title={session.connected
          ? t("app.envConnected", { name: envName })
          : session.connection === "connecting"
            ? t("app.envConnecting", { name: envName })
            : t("app.envDisconnected", { name: envName })}
      >
        <span class="connection-chip-left">
          <span
            class="status-dot"
            class:online={session.connected}
            class:connecting={session.connection === "connecting"}
            class:failed={session.connection === "failed"}
          ></span>
          <span class="connection-chip-name">{envName}</span>
        </span>
        <span class="connection-chip-state">
          <ChevronRight size={14} />
        </span>
      </button>
      <button
        type="button"
        class="footer-settings-btn"
        class:active={session.view === "settings"}
        onclick={() => openSettings()}
        title={t("app.nav.settings")}
        aria-label={t("app.nav.settings")}
      >
        <Settings size={15} />
      </button>
    </div>
  </aside>

  <main class="main-stage">
    <header class="mobile-topbar">
      <div class="row-gap">
        <button
          class="icon-btn"
          aria-label={t("app.openSidebar")}
          onclick={() => (mobileNavOpen = true)}
        >
          <Menu size={18} />
        </button>
        <span class="brand-name">Polaris</span>
      </div>
      <div class="row-gap">
        <button
          type="button"
          class="icon-btn"
          aria-label={t("sidebar.openSearch", { shortcut: `${shortcutMod}K` })}
          title={t("sidebar.openSearch", { shortcut: `${shortcutMod}K` })}
          onclick={() => (paletteOpen = true)}
        >
          <Search size={16} />
        </button>
        <button
          class="sm primary mobile-new-task-btn"
          aria-label={t("app.newTask")}
          title={session.autonomousUnreadCount > 0
            ? t("autonomous.unreadBadge", { count: session.autonomousUnreadCount })
            : undefined}
          onclick={openNewTask}
        >
          <Plus size={14} />
          {t("app.newTask")}
          {#if session.autonomousUnreadCount > 0}
            <span class="autonomous-unread-badge mobile-badge tabular" data-autonomous-unread-badge>
              {session.autonomousUnreadCount > 99 ? "99+" : session.autonomousUnreadCount}
            </span>
          {/if}
        </button>
      </div>
    </header>

    {#if showReconnectBanner}
      <div
        class="connection-banner"
        class:manual={session.reconnectPhase === "manual"}
        role="status"
        aria-live="polite"
        data-connection-banner
      >
        <div class="connection-banner-main">
          <span class="connection-banner-icon" aria-hidden="true">
            <WifiOff size={14} />
          </span>
          <span class="connection-banner-text">{reconnectBannerText}</span>
        </div>
        <div class="connection-banner-actions">
          {#if session.reconnectPhase === "manual"}
            <button
              type="button"
              class="sm ghost"
              onclick={() => openSettings("connection")}
            >
              {t("connection.banner.settings")}
            </button>
          {/if}
          <button
            type="button"
            class="sm primary"
            disabled={session.connection === "connecting"}
            onclick={() => session.reconnectNow()}
          >
            <RotateCcw size={12} />
            <span>{t("connection.banner.reconnectNow")}</span>
          </button>
        </div>
      </div>
    {/if}

    {#if session.error || session.notice}
      <div class="toast-stack" aria-live="polite">
        {#if session.error}
          <div role="alert" class="toast error">
            <span class="toast-icon"><AlertCircle size={16} /></span>
            <span class="toast-body">{tDynamic(session.error)}</span>
            <button
              class="icon-btn"
              aria-label={t("app.dismissError")}
              onclick={() => (session.error = "")}
            >
              <X size={14} />
            </button>
          </div>
        {/if}
        {#if session.notice}
          <div role="status" class="toast notice">
            <span class="toast-icon"><CheckCircle2 size={16} /></span>
            <span class="toast-body">{tDynamic(session.notice)}</span>
            <button
              class="icon-btn"
              aria-label={t("app.dismissNotice")}
              onclick={() => (session.notice = "")}
            >
              <X size={14} />
            </button>
          </div>
        {/if}
      </div>
    {/if}

    {#if session.view === "settings"}
      <SettingsView {session} {theme} onBack={closeFullStage} />
    {:else if session.view === "todos"}
      <ProjectTodos
        {session}
        onOpen={selectTask}
        onRun={draftTodo}
        sidebarCollapsed={desktopSidebarCollapsed}
        {shortcutMod}
        onExpandSidebar={() => uiPreferences.setSidebarCollapsed(false)}
      />
    {:else if session.view === "memory"}
      <MemoryPanel
        snapshot={session.memory}
        settings={session.settings}
        connected={session.connected}
        request={(c) => session.request(c)}
        refresh={(more) => session.perform(() => session.refreshMemory(more))}
        historyRows={session.memoryHistoryRows}
        pageRows={session.memoryPageRows()}
        onOpenSettings={(tab) => openSettings(tab)}
        onBack={closeFullStage}
      />
    {:else}
      <TaskView
        {session}
        onOpen={selectTask}
        onNewTask={openNewTask}
        onNewTaskInWorkspace={openNewTaskInWorkspace}
        sidebarCollapsed={desktopSidebarCollapsed}
        {shortcutMod}
        onExpandSidebar={() => uiPreferences.setSidebarCollapsed(false)}
        onOpenPalette={() => (paletteOpen = true)}
        canGoBack={Boolean(navBackId)}
        canGoForward={Boolean(navForwardId)}
        backTitle={navBackTitle}
        forwardTitle={navForwardTitle}
        onNavigateBack={() => navigateHistory("back")}
        onNavigateForward={() => navigateHistory("forward")}
      />
    {/if}

    <AutonomousAlertHost {session} />
  </main>
</div>

<CommandPalette
  bind:this={paletteRef}
  open={paletteOpen}
  {session}
  {shortcutMod}
  canCopyLatestReply={Boolean(latestReplyText)}
  onClose={() => (paletteOpen = false)}
  onSelectHit={(taskId, messageId, findQuery) => selectTask(taskId, messageId, findQuery)}
  onNewTask={openNewTask}
  onFindInConversation={() => window.dispatchEvent(new CustomEvent("polaris-find"))}
  onCopyLatestReply={() => void copyLatestAssistantReply()}
  onToggleSidebar={() => {
    if (isMobileViewport) mobileNavOpen = !mobileNavOpen;
    else uiPreferences.toggleSidebarCollapsed();
  }}
  onOpenMemory={openMemory}
  onOpenTodos={() => {
    session.view = "todos";
    mobileNavOpen = false;
  }}
  onOpenSettings={() => openSettings()}
  onToggleTheme={toggleThemeMode}
  onOpenShortcuts={() => (shortcutsOpen = true)}
/>

<KeyboardShortcutsModal
  bind:this={shortcutsRef}
  open={shortcutsOpen}
  {shortcutMod}
  onClose={() => (shortcutsOpen = false)}
/>


{#if taskMenu}
  <TaskContextMenu
    task={taskMenu.task}
    x={taskMenu.x}
    y={taskMenu.y}
    canIgnore={session.canIgnore(taskMenu.task.status)}
    onClose={closeTaskMenu}
    onStop={stopTaskFromMenu}
    onRecover={recoverTaskFromMenu}
    onMarkRead={markTaskRead}
    onIgnore={ignoreTaskFromMenu}
    onRename={(task) => void openRenameDialog(task)}
    onTogglePin={setPinned}
    onClearLongTerm={clearLongTerm}
    onKeepTemporary={(task) => setArchived(task, false)}
    onToggleArchive={setArchived}
    onNewTaskInWorkspace={newTaskFromMenu}
    onCopyLink={(task) => void copyTaskLink(task)}
    onCopyWorkspacePath={(task) => void copyWorkspacePath(task)}
    onExport={(task, format) => void exportTaskFromMenu(task, format)}
    onRemove={(task) => void openRemoveDialog(task)}
  />
{/if}

<dialog class="rename-dialog" bind:this={renameDialog} onclose={() => (renaming = null)}
  oncancel={(event) => { if (renameBusy) event.preventDefault(); }}>
  {#if renaming}
    <form onsubmit={(event) => { event.preventDefault(); void submitRename(); }}>
      <h2>{t("app.renameConversation")}</h2>
      <label class="rename-field">
        <span>{t("app.renameTitleLabel")}</span>
        <input
          bind:this={renameInput}
          bind:value={renameValue}
          maxlength={120}
          placeholder={t("app.renamePlaceholder")}
          disabled={renameBusy}
        />
      </label>
      {#if renameError}<p role="alert">{tDynamic(renameError)}</p>{/if}
      <div class="row-gap delete-actions">
        <button type="button" disabled={renameBusy} onclick={() => renameDialog.close()}>{t("common.cancel")}</button>
        <button type="submit" class="primary" disabled={renameBusy || !renameValue.trim()}>{t("common.save")}</button>
      </div>
    </form>
  {/if}
</dialog>

<dialog class="delete-dialog" bind:this={deleteDialog} onclose={() => (deleting = null)}
  oncancel={(event) => { if (deleteBusy) event.preventDefault(); }}>
  {#if deleting}
    <form onsubmit={(event) => { event.preventDefault(); void removeConversation(); }}>
      <h2>{t("app.removeConversation")}</h2>
      <p class="delete-title">{taskDisplayTitle(deleting)}</p>
      <div class="confirm-impact-list">
        <div class="confirm-impact-item loss">
          <X size={13} aria-hidden="true" />
          <span>{t("app.deleteConfirmChat")}</span>
        </div>
        <div class="confirm-impact-item keep">
          <Check size={13} aria-hidden="true" />
          <span>{t("app.deleteKeepMemory")}</span>
        </div>
      </div>
      {#if deleteError}<p role="alert">{tDynamic(deleteError)}</p>{/if}
      <div class="row-gap delete-actions">
        <button type="button" disabled={deleteBusy} onclick={() => deleteDialog.close()}>{t("common.cancel")}</button>
        <button type="submit" class="danger" disabled={deleteBusy}>{t("app.removeConversation")}</button>
      </div>
    </form>
  {/if}
</dialog>

<style>
  .new-task-cta.has-autonomous-unread {
    border-color: color-mix(in srgb, var(--link-color) 42%, var(--border));
  }

  .autonomous-unread-badge {
    min-width: 18px;
    height: 18px;
    padding: 0 5px;
    border-radius: var(--radius-pill);
    background: var(--link-color);
    color: #ffffff;
    font-size: 10.5px;
    font-weight: 700;
    line-height: 1;
    display: inline-grid;
    place-items: center;
    flex-shrink: 0;
  }

  .autonomous-unread-badge.mobile-badge {
    background: var(--bg-canvas);
    color: var(--text-primary);
    border: 1px solid var(--border);
  }

  .sidebar-quota-wrap {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 0 12px 8px;
    flex-shrink: 0;
    min-width: 0;
  }

  .sidebar-quota {
    width: 100%;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 5px;
    padding: 7px 10px;
    border-radius: 9px;
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    text-align: left;
  }

  .sidebar-quota:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border);
  }

  .sidebar-quota-name {
    font-size: 11px;
    font-weight: 550;
    color: var(--text-secondary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sidebar-quota-bars {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px 8px;
    min-width: 0;
  }

  .sidebar-quota-group {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex: 1 1 68px;
    min-width: 0;
  }

  .sidebar-quota-track {
    flex: 1;
    min-width: 16px;
    height: 3px;
    border-radius: 999px;
    background: var(--border);
    overflow: hidden;
  }

  .sidebar-quota-fill {
    display: block;
    height: 100%;
    border-radius: 999px;
    background: var(--text-muted);
  }

  .sidebar-quota-fill.tone-ok {
    background: var(--status-success);
  }

  .sidebar-quota-fill.tone-warn {
    background: var(--status-warn);
  }

  .sidebar-quota-fill.tone-danger {
    background: var(--status-danger);
  }

  .sidebar-quota-pct {
    font-family: var(--font-mono);
    font-size: 10.5px;
    font-weight: 600;
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .sidebar-quota-pct.tone-ok {
    color: var(--status-success);
  }

  .sidebar-quota-pct.tone-warn {
    color: var(--status-warn);
  }

  .sidebar-quota-pct.tone-danger {
    color: var(--status-danger);
  }

  .delete-dialog,
  .rename-dialog {
    width: min(420px, calc(100vw - 32px));
    padding: 20px;
    border: 1px solid var(--border);
    border-radius: 12px;
    color: var(--text-primary);
    background: var(--bg-surface);
  }
  .delete-dialog::backdrop,
  .rename-dialog::backdrop { background: rgb(0 0 0 / 45%); }
  .delete-dialog form,
  .rename-dialog form { display: grid; gap: 12px; }
  .rename-field { display: grid; gap: 6px; font-size: 12.5px; color: var(--text-secondary); }
  .rename-field input { width: 100%; }
  .delete-title { overflow-wrap: anywhere; }
  .delete-actions { justify-content: flex-end; }

  .connection-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 16px;
    background: var(--status-warn-soft);
    border-bottom: 1px solid color-mix(in srgb, var(--status-warn) 34%, var(--border));
    color: var(--text-primary);
    font-size: 12.5px;
    flex-shrink: 0;
  }

  .connection-banner.manual {
    background: var(--status-danger-soft);
    border-bottom-color: color-mix(in srgb, var(--status-danger) 36%, var(--border));
  }

  .connection-banner-main {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .connection-banner-icon {
    display: inline-flex;
    color: var(--status-warn);
    flex-shrink: 0;
  }

  .connection-banner.manual .connection-banner-icon {
    color: var(--status-danger);
  }

  .connection-banner-text {
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .connection-banner-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .sidebar-status-filters {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 5px;
    padding: 0 14px 8px;
    flex-shrink: 0;
  }

  .status-filter-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 8px;
    height: 22px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: 11px;
    font-weight: 520;
    line-height: 1;
    cursor: pointer;
    transition: background 0.12s ease, border-color 0.12s ease, color 0.12s ease;
  }

  .status-filter-chip:hover:not(:disabled) {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
  }

  .status-filter-chip.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .status-filter-count {
    font-size: 10px;
    font-weight: 620;
    color: var(--text-muted);
  }

  .status-filter-chip.active .status-filter-count {
    color: var(--text-primary);
  }

  .status-filter-chip.tone-running:not(.active) .status-filter-count {
    color: var(--accent);
  }

  .status-filter-chip.tone-unread:not(.active) .status-filter-count {
    color: var(--link-color);
  }

  .status-filter-chip.tone-attention:not(.active) .status-filter-count {
    color: var(--status-danger);
  }

  @media (max-width: 640px) {
    .connection-banner {
      flex-wrap: wrap;
      padding: 8px 12px;
    }
  }
</style>
