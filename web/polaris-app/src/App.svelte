<script lang="ts">
  import {
    Activity,
    Bot,
    BrainCircuit,
    BriefcaseBusiness,
    Building2,
    Check,
    CircleAlert,
    Database,
    Folder,
    GitBranch,
    KeyRound,
    LoaderCircle,
    MessageSquare,
    MessagesSquare,
    Network,
    Plus,
    RefreshCw,
    Save,
    Send,
    Settings,
    ShieldCheck,
    SlidersHorizontal,
    Sparkles,
    Square,
    Moon,
    Sun,
    Trash2,
    UserCheck,
    Workflow,
    X
  } from "@lucide/svelte";
  import MemoryPanel from "./MemoryPanel.svelte";
  import { onMount, tick } from "svelte";

  import { PolarisClient } from "./lib/protocol/client";
  import type { ConnectionProfile } from "./lib/profile";
  import {
    createProfile,
    probeProfile,
    readProfiles,
    removeProfile,
    upsertProfile
  } from "./lib/profile";
  import {
    alertKindLabel,
    connectionDetailLabel,
    connectionStateLabel,
    deviationLabel,
    eventKindLabel,
    interventionLabel,
    protocolLabel,
    serverErrorLabel,
    taskStatusLabel,
    zhCN as t
  } from "./lib/i18n";
  import type {
    AppSettings,
    Command,
    Decision,
    Event,
    EventKind,
    ProgressView,
    ProviderListItem,
    ProviderProfile,
    ServerEvent,
    TaskId,
    TaskRow,
    MemorySnapshot
  } from "./lib/protocol/generated";

  type View = "company" | "tasks" | "providers" | "settings" | "memory";
  type ConnectionState = "idle" | "connecting" | "connected" | "failed";
  type ThemeMode = "dark" | "light";
  type AgentRoleId =
    | "assistant"
    | "company"
    | "goal_keeper"
    | "quality_gate"
    | "tech_director"
    | "executor"
    | "telemetry";
  type AgentRole = {
    id: AgentRoleId;
    title: string;
    handle: string;
    layer: string;
    status: string;
    context: string;
    work: string;
    visible: boolean;
    active: boolean;
    skeleton?: boolean;
    accent: "blue" | "green" | "amber" | "red" | "violet" | "gray";
  };
  type FlowKey =
    | "assistantCompany"
    | "companyQuality"
    | "companyGoal"
    | "companyTech"
    | "companyExecutor"
    | "companyTelemetry";

  const protocolOptions = [
    "anthropic",
    "open_ai",
    "open_ai_cc",
    "gemini",
    "ollama",
    "xai",
    "deep_seek"
  ] as const;

  let view = $state<View>("company");
  let theme = $state<ThemeMode>("dark");
  let profiles = $state<ConnectionProfile[]>([]);
  let client = $state<PolarisClient | null>(null);
  let connectionState = $state<ConnectionState>("idle");
  let connectionDetail = $state<string>(t.connection.notConnected);
  let banner = $state("");
  let errorBanner = $state("");

  let addOpen = $state(false);
  let profileLabel = $state("");
  let profileUrl = $state("");
  let profileToken = $state("");
  let pendingProfile = $state<ConnectionProfile | null>(null);

  let tasks = $state<TaskRow[]>([]);
  let selectedTaskId = $state<TaskId | null>(null);
  let events = $state<Event[]>([]);
  let decisions = $state<Decision[]>([]);
  let progress = $state<ProgressView>({
    steps: 0,
    tokens_used: 0,
    wall_clock_secs: 0,
    pct_used: 0
  });
  let selectedStatus = $state("");
  let selectedBranch = $state("");
  let selectedGoal = $state("");
  let lastSeen = new Map<TaskId, number>();

  let goal = $state("");
  let criteria = $state("");
  let checks = $state("");
  let workspace = $state("");
  let selectedRoleId = $state<AgentRoleId>("assistant");
  let guidanceDraft = $state("");
  let agentMapEl = $state<HTMLDivElement | null>(null);
  let flowBox = $state({ width: 100, height: 100 });
  let flowPaths = $state<Record<FlowKey, string>>({
    assistantCompany: "M 0 0 L 0 0",
    companyQuality: "M 0 0 L 0 0",
    companyGoal: "M 0 0 L 0 0",
    companyTech: "M 0 0 L 0 0",
    companyExecutor: "M 0 0 L 0 0",
    companyTelemetry: "M 0 0 L 0 0"
  });

  let providers = $state<ProviderListItem[]>([]);
  let selectedProviderId = $state("");
  let providerDraft = $state<ProviderDraft>(emptyProviderDraft());

  let settings = $state<AppSettings>(defaultSettings());
  let advancedSettingsOpen = $state(false);
  let memorySnapshot = $state<MemorySnapshot | null>(null);
  let memoryDetailId = $state<string | undefined>(undefined);
  let useMemory = $state(true);
  let taskMemoryEnabled = $state(true);
  async function refreshMemory(id?: string): Promise<void> {
    memoryDetailId = id;
    await request({type:"get_memories",workspace:null,memory_id:id ?? null});
  }
  async function saveMemorySettings(next: AppSettings): Promise<void> {
    await request({type:"save_settings",...next});
    settings=next;
  }

  const selectedTask = $derived(tasks.find((task) => task.id === selectedTaskId) ?? null);
  const connected = $derived(connectionState === "connected" && client !== null);
  const canStop = $derived(Boolean(selectedTaskId && selectedStatus === "running"));
  const providerIds = $derived(providers.map((item) => item.profile.id));
  const agentRoles = $derived(buildAgentRoles());
  const visibleAgentRoles = $derived(agentRoles.filter((role) => role.visible));
  const selectedRole = $derived(agentRoles.find((role) => role.id === selectedRoleId) ?? agentRoles[0]);
  const visibleOperationsRoles = $derived(
    visibleAgentRoles.filter((role) => role.id === "executor" || role.id === "telemetry")
  );

  onMount(() => {
    const savedTheme = readThemePreference();
    theme = savedTheme;
    applyTheme(savedTheme);
    profiles = readProfiles();
    const params = new URLSearchParams(location.search);
    if (params.get("auto") === "1" && profiles[0]) {
      void connectProfile(profiles[0]);
    }
    const handleResize = () => void measureFlowPaths();
    window.addEventListener("resize", handleResize);
    void measureFlowPaths();
    return () => window.removeEventListener("resize", handleResize);
  });

  $effect(() => {
    view;
    visibleAgentRoles.length;
    selectedTaskId;
    selectedStatus;
    events.length;
    decisions.length;
    void measureFlowPaths();
  });

  async function saveAndConnectProfile(connectAnyway = false): Promise<void> {
    errorBanner = "";
    pendingProfile = null;
    if (!profileToken.trim()) {
      errorBanner = t.connection.tokenRequired;
      return;
    }

    const profile = createProfile(profileLabel.trim(), profileUrl.trim(), profileToken.trim());
    if (!connectAnyway) {
      try {
        connectionDetail = profile.info ? t.connection.probing : t.connection.usingRoot;
        await probeProfile(profile);
      } catch (error) {
        pendingProfile = profile;
        errorBanner = t.connection.probeFailed(messageOf(error, true));
        return;
      }
    }

    upsertProfile(profile);
    profiles = readProfiles();
    addOpen = false;
    await connectProfile(profile);
  }

  async function connectProfile(profile: ConnectionProfile): Promise<void> {
    errorBanner = "";
    banner = "";
    client?.close();
    client = null;
    connectionState = "connecting";
    connectionDetail = t.connection.connectingTo(profile.label);

    try {
      const next = await PolarisClient.connect({
        url: profile.ws,
        token: profile.token,
        clientKind: "web",
        transport: profile.transport,
        onEvent: handleEvent,
        onClose: (reason) => {
          if (connectionState !== "failed") {
            connectionState = "failed";
            connectionDetail = connectionDetailLabel(reason);
          }
        },
        onStatus: (_stage, detail) => {
          connectionDetail = connectionDetailLabel(detail);
        }
      });
      client = next;
      connectionState = "connected";
      connectionDetail = profile.transport === "webrtc-direct" ? t.connection.directOpen : t.connection.websocketOpen;
      bootstrap();
    } catch (error) {
      connectionState = "failed";
      connectionDetail = messageOf(error, true);
      errorBanner = t.connection.connectFailed(messageOf(error, true));
    }
  }

  function bootstrap(): void {
    send({ type: "subscribe_alerts" });
    send({ type: "list_tasks" });
    send({ type: "list_providers" });
    send({ type: "get_settings" });
    send({ type:"get_memories",workspace:null,memory_id:null });
  }

  function send(command: Command): void {
    if (!client) {
      errorBanner = t.connection.notConnected;
      return;
    }
    try {
      client.send(command);
    } catch (error) {
      errorBanner = messageOf(error, true);
    }
  }

  async function request(command: Command): Promise<ServerEvent> {
    if (!client) {
      throw new Error(t.connection.notConnected);
    }
    return client.request(command);
  }

  function setTheme(next: ThemeMode): void {
    theme = next;
    applyTheme(next);
    try {
      localStorage.setItem("polaris.theme", next);
    } catch {
      // Ignore storage failures; the visual switch should still work.
    }
  }

  function readThemePreference(): ThemeMode {
    try {
      const stored = localStorage.getItem("polaris.theme");
      if (stored === "dark" || stored === "light") {
        return stored;
      }
    } catch {
      return currentDocumentTheme();
    }
    return currentDocumentTheme();
  }

  function applyTheme(next: ThemeMode): void {
    document.documentElement.dataset.theme = next;
  }

  function currentDocumentTheme(): ThemeMode {
    return document.documentElement.dataset.theme === "light" ? "light" : "dark";
  }

  function handleEvent(event: ServerEvent): void {
    switch (event.type) {
      case "hello_accepted":
      case "pong":
      case "ok":
        return;
      case "hello_rejected":
        connectionState = "failed";
        errorBanner = t.connection.authRejected(event.reason);
        return;
      case "err":
        banner = "";
        errorBanner = serverErrorLabel(event.message);
        return;
      case "task_list":
        tasks = event.tasks;
        if (!selectedTaskId && event.tasks[0]) {
          openTask(event.tasks[0].id);
        }
        return;
      case "provider_list":
        providers = event.providers;
        if (!selectedProviderId && event.providers[0]) {
          selectProvider(event.providers[0].profile.id);
        }
        applyAssistantDefaults(event.providers);
        return;
      case "settings":
        settings = event.settings;
        if (!workspace && event.settings.default_workspace) {
          workspace = event.settings.default_workspace;
        }
        return;
      case "memory_snapshot":
        memorySnapshot=event.snapshot;
        return;
      case "memory_changed":
        send({type:"get_memories",workspace:null,memory_id:memoryDetailId ?? null});
        return;
      case "task_snapshot":
        taskMemoryEnabled = event.use_memory;
        selectedTaskId = event.task_id;
        events = event.recent_events;
        decisions = event.decisions;
        selectedStatus = event.status;
        selectedBranch = event.branch;
        selectedGoal = event.goal_text;
        progress = event.progress;
        goal = event.goal_text;
        setLastSeen(event.task_id, event.recent_events);
        return;
      case "task_started":
        selectedTaskId = event.task_id;
        selectedBranch = event.branch;
        selectedStatus = "running";
        errorBanner = "";
        banner = t.tasks.taskStarted(short(event.task_id));
        openTask(event.task_id);
        send({ type: "list_tasks" });
        return;
      case "task_event":
        lastSeen.set(event.task_id, event.event.seq);
        if (selectedTaskId === event.task_id) {
          events = [...events, event.event].slice(-500);
        }
        return;
      case "task_decision":
        if (selectedTaskId === event.task_id) {
          decisions = decisions.some((decision) => decision.id === event.decision.id)
            ? decisions.map((decision) => decision.id === event.decision.id ? event.decision : decision)
            : [...decisions, event.decision];
        }
        return;
      case "task_status_changed":
        if (selectedTaskId === event.task_id) {
          selectedStatus = event.status;
        }
        tasks = tasks.map((task) =>
          task.id === event.task_id ? { ...task, status: event.status } : task
        );
        return;
      case "task_progress":
        if (selectedTaskId === event.task_id) {
          progress = event.progress;
        }
        return;
      case "alert":
        banner =
          event.kind === "task_completed"
            ? t.tasks.taskCompleted(taskStatusLabel(String(readPayload(event.payload, "status") ?? "finished")))
            : t.tasks.alert(alertKindLabel(event.kind));
        send({ type: "list_tasks" });
        return;
      case "alert_resolved":
        return;
      case "providers_changed":
        send({ type: "list_providers" });
        return;
      case "settings_changed":
        send({ type: "get_settings" });
        return;
      case "tasks_changed":
        send({ type: "list_tasks" });
        return;
    }
  }

  function startTask(): void {
    void submitTask(goal, "tasks");
  }

  async function submitTask(goalText: string, source: "tasks" | "assistant"): Promise<void> {
    const nextGoal = goalText.trim();
    if (!nextGoal) {
      errorBanner = t.tasks.goalRequired;
      return;
    }
    errorBanner = "";
    banner = "";
    goal = nextGoal;
    if (source === "assistant") {
      banner = t.company.guidanceAccepted;
      view = "company";
    }
    try {
      await ensureRunnableSettings();
      await request({
        type: "start_task",
        goal: nextGoal,
        dod: {
          criteria: lines(criteria),
          checks: lines(checks)
        },
        use_memory: useMemory,
        workspace: workspace.trim() || settings.default_workspace.trim()
      });
    } catch (error) {
      banner = "";
      errorBanner = serverErrorLabel(messageOf(error));
    }
  }

  function stopTask(): void {
    if (!selectedTaskId) {
      return;
    }
    send({ type: "stop_task", task_id: selectedTaskId });
  }

  function sendGuidance(): void {
    const note = guidanceDraft.trim();
    if (!note) {
      return;
    }
    errorBanner = "";
    if (!connected) {
      goal = note;
      guidanceDraft = "";
      banner = t.company.guidanceDrafted;
      view = "tasks";
      return;
    }
    if (!shouldSendGuidanceToRole()) {
      guidanceDraft = "";
      void submitTask(note, "assistant");
      return;
    }
    const taskId = selectedTaskId;
    if (!taskId) {
      return;
    }
    send({
      type: "give_feedback",
      task_id: taskId,
      kind: `role:${selectedRole.id}`,
      note
    });
    guidanceDraft = "";
    banner = t.company.guidanceSent(selectedRole.title);
  }

  function shouldSendGuidanceToRole(): boolean {
    return Boolean(connected && selectedTaskId && selectedStatus === "running");
  }

  function guidanceButtonText(): string {
    if (!connected) {
      return t.company.draftTask;
    }
    return shouldSendGuidanceToRole() ? t.company.send : t.company.submitToAssistant;
  }

  function openTask(taskId: TaskId): void {
    selectedTaskId = taskId;
    events = [];
    decisions = [];
    send({
      type: "subscribe_task",
      task_id: taskId,
      since_seq: lastSeen.get(taskId) ?? null
    });
    send({ type: "get_task_snapshot", task_id: taskId });
  }

  function selectProvider(id: string): void {
    selectedProviderId = id;
    const found = providers.find((item) => item.profile.id === id);
    providerDraft = found
      ? {
          ...found.profile,
          api_key: ""
        }
      : emptyProviderDraft();
  }

  function newProvider(): void {
    selectedProviderId = "";
    providerDraft = emptyProviderDraft();
  }

  function saveProvider(): void {
    if (!providerDraft.name.trim()) {
      errorBanner = t.providers.providerNameRequired;
      return;
    }
    if (!providerDraft.endpoint.trim()) {
      errorBanner = t.providers.endpointRequired;
      return;
    }
    if (!providerDraft.default_model.trim()) {
      errorBanner = t.providers.modelRequired;
      return;
    }
    const id = providerDraft.id || slug(providerDraft.name);
    const profile: ProviderProfile = {
      id,
      name: providerDraft.name.trim(),
      protocol: providerDraft.protocol,
      endpoint: providerDraft.endpoint.trim(),
      default_model: providerDraft.default_model.trim()
    };
    send({ type: "upsert_provider", ...profile });
    if (providerDraft.api_key.trim()) {
      send({ type: "set_api_key", provider_id: id, key: providerDraft.api_key.trim() });
    }
    settings = ensureAssistantSettings(settings, id);
    send({ type: "save_settings", ...settings });
    banner = t.providers.saved;
  }

  function deleteProvider(): void {
    if (!providerDraft.id) {
      return;
    }
    send({ type: "delete_provider", id: providerDraft.id });
    providerDraft = emptyProviderDraft();
    selectedProviderId = "";
  }

  function saveSettings(): void {
    send({
      type: "save_settings",
      ...normalizeSettingsForSave(settings)
    });
  }

  function saveAssistantSettings(): void {
    settings = normalizeSettingsForSave(settings);
    saveSettings();
    banner = t.settings.saved;
  }

  function removeSavedProfile(id: string): void {
    removeProfile(id);
    profiles = readProfiles();
  }

  function setLastSeen(taskId: TaskId, nextEvents: Event[]): void {
    const seq = nextEvents.reduce<number | null>((max, event) => {
      return max === null || event.seq > max ? event.seq : max;
    }, null);
    if (seq !== null) {
      lastSeen.set(taskId, seq);
    }
  }

  function eventKind(event: EventKind): string {
    return eventKindLabel(event.type);
  }

  function roleIsActive(roleId: AgentRoleId): boolean {
    return agentRoles.find((role) => role.id === roleId)?.active ?? false;
  }

  function roleIsVisible(roleId: AgentRoleId): boolean {
    return agentRoles.find((role) => role.id === roleId)?.visible ?? false;
  }

  async function measureFlowPaths(): Promise<void> {
    if (view !== "company") {
      return;
    }
    await tick();
    const map = agentMapEl;
    if (!map) {
      return;
    }
    const mapRect = map.getBoundingClientRect();
    if (!mapRect.width || !mapRect.height) {
      return;
    }

    const edge = (roleId: AgentRoleId) => {
      const node = map.querySelector<HTMLElement>(`.node-${roleId}`);
      if (!node) {
        return null;
      }
      const rect = node.getBoundingClientRect();
      return {
        left: rect.left - mapRect.left,
        right: rect.right - mapRect.left,
        top: rect.top - mapRect.top,
        bottom: rect.bottom - mapRect.top,
        centerX: rect.left - mapRect.left + rect.width / 2,
        centerY: rect.top - mapRect.top + rect.height / 2
      };
    };

    const assistant = edge("assistant");
    const company = edge("company");
    const goalKeeper = edge("goal_keeper");
    const qualityGate = edge("quality_gate");
    const techDirector = edge("tech_director");
    const executor = edge("executor");
    const telemetry = edge("telemetry");
    if (!assistant || !company || !goalKeeper || !qualityGate || !techDirector) {
      return;
    }

    const curve = (from: ReturnType<typeof edge>, to: ReturnType<typeof edge>) => {
      if (!from || !to) {
        return "M 0 0 L 0 0";
      }
      const startX = from.right;
      const startY = from.centerY;
      const endX = to.left;
      const endY = to.centerY;
      const midX = startX + (endX - startX) * 0.58;
      return `M ${startX} ${startY} C ${midX} ${startY} ${midX} ${endY} ${endX} ${endY}`;
    };

    flowBox = { width: mapRect.width, height: mapRect.height };
    flowPaths = {
      assistantCompany: `M ${assistant.right} ${assistant.centerY} L ${company.left} ${company.centerY}`,
      companyQuality: `M ${company.right} ${company.centerY} L ${qualityGate.left} ${qualityGate.centerY}`,
      companyGoal: curve(company, goalKeeper),
      companyTech: curve(company, techDirector),
      companyExecutor: executor
        ? `M ${company.centerX} ${company.bottom} C ${company.centerX} ${company.bottom + 46} ${executor.centerX} ${executor.top - 46} ${executor.centerX} ${executor.top}`
        : flowPaths.companyExecutor,
      companyTelemetry: telemetry
        ? curve(company, telemetry)
        : flowPaths.companyTelemetry
    };
  }

  function eventSummary(event: Event): string {
    const kind = event.kind;
    switch (kind.type) {
      case "tool_call":
        return [kind.tool, kind.file, kind.command ? `\`${truncate(kind.command, 72)}\`` : "", kind.error]
          .filter(Boolean)
          .join(" ");
      case "self_report":
        return [kind.current_action, kind.self_assessment].filter(Boolean).join(" | ");
      case "anomaly_signal":
        return `${kind.rule}: ${truncate(kind.details, 120)}`;
      case "intervention_applied":
        return t.tasks.decision(kind.decision_id);
      case "role_activity":
        return `${roleTitle(kind.role)} · ${t.company.roleStatus[kind.status]} · ${kind.model}: ${kind.summary}`;
      case "checkpoint_created":
        return t.tasks.checkpoint(kind.checkpoint_id);
      case "executor_exited":
        return t.tasks.exitCode(kind.exit_code, kind.reason);
    }
  }

  function applyAssistantDefaults(items: ProviderListItem[]): void {
    if (!settings.executor.profile_id && !settings.goal_keeper.profile_id && !settings.quality_gate.profile_id && !settings.tech_director.profile_id && items[0]) {
      settings = ensureAssistantSettings(settings, items[0].profile.id);
    }
  }

  function ensureAssistantSettings(current: AppSettings, providerId: string): AppSettings {
    if (!providerId) {
      return current;
    }
    return settingsWithProvider(current, providerId, new Set(providerIds));
  }

  function normalizeSettingsForSave(current: AppSettings): AppSettings {
    const ids = new Set(providerIds);
    const fallback =
      [current.executor.profile_id, current.goal_keeper.profile_id, current.quality_gate.profile_id, current.tech_director.profile_id].find((id) => ids.has(id)) ??
      providers[0]?.profile.id ??
      "";
    return ensureAssistantSettings(current, fallback);
  }

  async function ensureRunnableSettings(): Promise<void> {
    let currentProviders = providers;
    let currentSettings = settings;
    try {
      const providerEvent = await request({ type: "list_providers" });
      if (providerEvent.type === "provider_list") {
        currentProviders = providerEvent.providers;
        providers = currentProviders;
      }
      const settingsEvent = await request({ type: "get_settings" });
      if (settingsEvent.type === "settings") {
        currentSettings = settingsEvent.settings;
        settings = currentSettings;
      }
    } catch {
      // If an older connection cannot answer a refresh fast enough, continue with the latest local cache.
    }

    const next = runnableSettings(currentSettings, currentProviders);
    settings = next;
    await request({ type: "save_settings", ...next });
  }

  function runnableSettings(current: AppSettings, items: ProviderListItem[]): AppSettings {
    const ids = new Set(items.map((item) => item.profile.id));
    const fallback =
      [current.executor.profile_id, current.goal_keeper.profile_id, current.quality_gate.profile_id, current.tech_director.profile_id].find((id) => ids.has(id)) ??
      items[0]?.profile.id ??
      "";
    return fallback ? settingsWithProvider(current, fallback, ids) : current;
  }

  function settingsWithProvider(current: AppSettings, providerId: string, ids: Set<string>): AppSettings {
    const roleOrProvider = (role: AppSettings["executor"]) =>
      role.profile_id && ids.has(role.profile_id) ? role : { ...role, profile_id: providerId };
    return {
      ...current,
      executor: roleOrProvider(current.executor),
      goal_keeper: roleOrProvider(current.goal_keeper),
      quality_gate: roleOrProvider(current.quality_gate),
      tech_director: roleOrProvider(current.tech_director)
    };
  }

  function buildAgentRoles(): AgentRole[] {
    const hasTask = Boolean(selectedTaskId);
    const running = selectedStatus === "running";
    const hasEvents = events.length > 0;
    const hasDecisions = decisions.length > 0;
    const hasInstruction = decisions.some((decision) => Boolean(decision.instruction));
    const latestEvent = events.at(-1);
    const latestDecision = decisions.at(-1);
    const eventWork = latestEvent ? eventSummary(latestEvent) : t.company.waitingForSignals;
    const decisionWork = latestDecision
      ? `${deviationLabel(latestDecision.deviation)} / ${interventionLabel(latestDecision.level)}: ${truncate(latestDecision.rationale, 120)}`
      : t.company.waitingForReview;

    const roles: AgentRole[] = [
      {
        id: "assistant",
        title: t.roles.assistant.title,
        handle: t.roles.assistant.handle,
        layer: t.roles.assistant.layer,
        status: connected ? t.roles.assistant.statuses.active : t.roles.assistant.statuses.offlineReady,
        context: selectedGoal || goal || t.roles.assistant.context,
        work: running ? t.roles.assistant.workRunning : t.roles.assistant.workIdle,
        visible: true,
        active: true,
        accent: "blue"
      },
      {
        id: "company",
        title: t.roles.company.title,
        handle: t.roles.company.handle,
        layer: t.roles.company.layer,
        status: running ? t.roles.company.statuses.engaged : t.roles.company.statuses.standingBy,
        context: t.roles.company.context,
        work: hasTask ? t.company.currentTaskStatus(short(selectedTaskId ?? ""), taskStatusLabel(selectedStatus)) : t.roles.company.workIdle,
        visible: true,
        active: running,
        skeleton: !running,
        accent: "gray"
      },
      {
        id: "goal_keeper",
        title: t.roles.goalKeeper.title,
        handle: t.roles.goalKeeper.handle,
        layer: t.roles.goalKeeper.layer,
        status: hasDecisions ? t.roles.goalKeeper.statuses.reviewed : t.roles.goalKeeper.statuses.idle,
        context: selectedGoal || t.roles.goalKeeper.context,
        work: hasDecisions ? decisionWork : t.roles.goalKeeper.workIdle,
        visible: true,
        active: hasDecisions,
        skeleton: !hasDecisions,
        accent: "amber"
      },
      {
        id: "quality_gate",
        title: t.roles.qualityGate.title,
        handle: t.roles.qualityGate.handle,
        layer: t.roles.qualityGate.layer,
        status: hasDecisions
          ? t.roles.qualityGate.statuses.reported
          : running
            ? t.roles.qualityGate.statuses.watching
            : t.roles.qualityGate.statuses.idle,
        context: t.roles.qualityGate.context,
        work: hasDecisions ? decisionWork : running ? t.roles.qualityGate.workWatching : t.roles.qualityGate.workIdle,
        visible: true,
        active: hasDecisions || running,
        skeleton: !hasDecisions && !running,
        accent: "green"
      },
      {
        id: "tech_director",
        title: t.roles.techDirector.title,
        handle: t.roles.techDirector.handle,
        layer: t.roles.techDirector.layer,
        status: hasInstruction ? t.roles.techDirector.statuses.directing : t.roles.techDirector.statuses.idle,
        context: t.roles.techDirector.context,
        work: hasInstruction ? latestDecision?.instruction ?? t.roles.techDirector.workDirecting : t.roles.techDirector.workIdle,
        visible: true,
        active: hasInstruction,
        skeleton: !hasInstruction,
        accent: "violet"
      },
      {
        id: "executor",
        title: t.roles.executor.title,
        handle: t.roles.executor.handle,
        layer: t.roles.executor.layer,
        status: running ? t.roles.executor.statuses.running : hasTask ? taskStatusLabel(selectedStatus) : t.roles.executor.statuses.hidden,
        context: selectedGoal || t.roles.executor.context,
        work: hasEvents ? eventWork : running ? t.roles.executor.workRunning : t.roles.executor.workIdle,
        visible: running || hasEvents,
        active: running,
        accent: "blue"
      },
      {
        id: "telemetry",
        title: t.roles.telemetry.title,
        handle: t.roles.telemetry.handle,
        layer: t.roles.telemetry.layer,
        status: hasEvents
          ? t.roles.telemetry.statuses.streaming
          : running
            ? t.roles.telemetry.statuses.armed
            : t.roles.telemetry.statuses.hidden,
        context: t.roles.telemetry.context,
        work: hasEvents
          ? t.company.telemetrySummary(events.length, latestEvent ? eventKind(latestEvent.kind) : t.common.none)
          : running
            ? t.roles.telemetry.workArmed
            : t.roles.telemetry.workIdle,
        visible: running || hasEvents,
        active: running || hasEvents,
        accent: "red"
      }
    ];
    return roles.map((role) => {
      if (!["executor", "quality_gate", "goal_keeper", "tech_director"].includes(role.id)) return role;
      const latest = [...events].reverse().find((event) => event.kind.type === "role_activity" && event.kind.role === role.id);
      const activity = latest?.kind;
      if (!activity || activity.type !== "role_activity") {
        return { ...role, active: false, skeleton: role.id !== "executor", status: t.company.roleWaiting,
          work: t.company.waitingForSignals };
      }
      return { ...role, active: running && activity.status === "running", skeleton: false,
        status: activity.status === "running" && !running ? t.company.roleInterrupted : t.company.roleStatus[activity.status],
        work: `${activity.model}: ${activity.summary}` };
    });
  }

  function roleTitle(role: string): string {
    return ({ executor: t.roles.executor.title, quality_gate: t.roles.qualityGate.title,
      goal_keeper: t.roles.goalKeeper.title, tech_director: t.roles.techDirector.title } as Record<string, string>)[role] ?? role;
  }

  function titleForView(next: View): string {
    switch (next) {
      case "memory":
        return "记忆";
      case "company":
        return t.nav.company;
      case "tasks":
        return t.nav.tasks;
      case "providers":
        return t.nav.providers;
      case "settings":
        return t.nav.settings;
    }
  }

  function defaultSettings(): AppSettings {
    return {
      executor: { profile_id: "", model_override: "" },
      goal_keeper: { profile_id: "", model_override: "" },
      quality_gate: { profile_id: "", model_override: "" },
      tech_director: { profile_id: "", model_override: "" },
      memory: { enabled:true,maintenance_paused:false,reflection:{profile_id:"",model_override:""},max_items:8,context_tokens:1500,reflection_max_tokens:6000,reflection_budget_tokens:20000,reflection_daily_tokens:100000,reflection_timeout_secs:90,embedding:{backend:"local",local_model_dir:"",provider_id:"",endpoint:"",model:""} },
      default_workspace: "",
      default_max_steps: 30,
      default_supervise_every: 5,
      default_checkpoint_every: 5,
      default_max_revisions: 2,
      sandbox: {
        kind: "local",
        docker_image: "alpine:3.20",
        docker_memory_mb: 4096,
        docker_cpus: 2
      }
    };
  }

  function emptyProviderDraft(): ProviderDraft {
    return {
      id: "",
      name: "",
      protocol: "anthropic",
      endpoint: "",
      default_model: "",
      api_key: ""
    };
  }

  function lines(value: string): string[] {
    return value
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
  }

  function short(value: string): string {
    return value.slice(0, 8);
  }

  function truncate(value: string, max: number): string {
    return value.length > max ? `${value.slice(0, max)}...` : value;
  }

  function messageOf(error: unknown, localize = false): string {
    const message = error instanceof Error ? error.message : String(error);
    return localize ? connectionDetailLabel(message) : message;
  }

  function readPayload(payload: unknown, key: string): unknown {
    return typeof payload === "object" && payload !== null ? (payload as Record<string, unknown>)[key] : null;
  }

  function slug(value: string): string {
    const base = value
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "");
    return `${base || "provider"}-${crypto.randomUUID().slice(0, 6)}`;
  }

  type ProviderDraft = ProviderProfile & { api_key: string };
</script>

<svelte:head>
  <title>{t.app.title}</title>
</svelte:head>

<main class="shell">
  <aside class="sidebar" aria-label={t.nav.main}>
    <div class="brand">
      <div class="mark"><Sparkles size={17} strokeWidth={1.8} /></div>
      <div>
        <div class="name">{t.app.title}</div>
        <div class="sub">{t.app.subtitle}</div>
      </div>
    </div>

    <nav>
      <button class:active={view === "company"} type="button" onclick={() => (view = "company")}>
        <Building2 size={16} /> {t.nav.company}
      </button>
      <button class:active={view === "tasks"} type="button" onclick={() => (view = "tasks")}>
        <Activity size={16} /> {t.nav.tasks}
      </button>
      <button class:active={view === "memory"} type="button" onclick={() => {view="memory";void refreshMemory();}}><BrainCircuit size={16}/> 记忆</button>
      <button class:active={view === "providers"} type="button" onclick={() => (view = "providers")}>
        <Database size={16} /> {t.nav.providers}
      </button>
      <button class:active={view === "settings"} type="button" onclick={() => (view = "settings")}>
        <Settings size={16} /> {t.nav.settings}
      </button>
    </nav>

    <section class="connection">
      <div class="section-title">
        <span>{t.connection.title}</span>
        <button class="icon" title={t.common.refresh} type="button" onclick={() => (profiles = readProfiles())}>
          <RefreshCw size={14} />
        </button>
      </div>

      <div class:connected class:failed={connectionState === "failed"} class="connection-state">
        {#if connectionState === "connecting"}
          <LoaderCircle class="spin" size={14} />
        {:else if connectionState === "connected"}
          <Check size={14} />
        {:else if connectionState === "failed"}
          <CircleAlert size={14} />
        {:else}
          <Square size={12} />
        {/if}
        <span>{connectionStateLabel(connectionState)}</span>
      </div>
      <p>{connectionDetail}</p>

      <div class="profiles">
        {#each profiles as profile}
          <div class="profile-row">
            <button type="button" onclick={() => connectProfile(profile)}>
              <strong>{profile.label}</strong>
              <span>{profile.url}</span>
            </button>
            <button class="icon" title={t.connection.removeProfile} type="button" onclick={() => removeSavedProfile(profile.id)}>
              <X size={14} />
            </button>
          </div>
        {:else}
          <div class="empty">{t.connection.noSavedServers}</div>
        {/each}
      </div>

      <button class="secondary full" type="button" onclick={() => (addOpen = true)}>
        <Plus size={14} /> {t.common.addServer}
      </button>
    </section>
  </aside>

  <section class="workspace">
    <header class="topbar">
      <div>
        <p class="eyebrow">{t.app.eyebrow}</p>
        <h1>{titleForView(view)}</h1>
      </div>
      <div class="top-actions">
        <div class="theme-toggle" aria-label={t.common.theme} role="group">
          <button aria-pressed={theme === "light"} class:active={theme === "light"} title={t.common.dayMode} type="button" onclick={() => setTheme("light")}>
            <Sun size={14} />
          </button>
          <button aria-pressed={theme === "dark"} class:active={theme === "dark"} title={t.common.nightMode} type="button" onclick={() => setTheme("dark")}>
            <Moon size={14} />
          </button>
        </div>
        <span class="pill assistant-pill"><Bot size={14} /> {t.common.assistantFirst}</span>
        {#if connected}
          <span class="pill ok"><Check size={14} /> {connectionStateLabel("connected")}</span>
        {:else}
          <span class="pill"><CircleAlert size={14} /> {t.common.offline}</span>
        {/if}
      </div>
    </header>

    {#if banner}
      <div class="banner info">{banner}</div>
    {/if}
    {#if errorBanner}
      <div class="banner error">{errorBanner}</div>
    {/if}

    {#if view === "company"}
      <section class="company-layout">
        <section class="panel company-map-panel">
          <div class="panel-head">
            <div>
              <h2>{t.company.title}</h2>
              <p>{t.company.subtitle}</p>
            </div>
            <span class="signal-chip"><Sparkles size={14} /> {t.company.lightFlow}</span>
          </div>

          <div bind:this={agentMapEl} class="agent-map" aria-label={t.company.topologyLabel}>
            <svg class="flow-layer" viewBox={`0 0 ${flowBox.width} ${flowBox.height}`} aria-hidden="true">
              <defs>
                <linearGradient id="flow-beam" x1="0%" x2="100%" y1="0%" y2="0%">
                  <stop offset="0%" stop-color="rgba(106, 167, 255, 0)" />
                  <stop offset="46%" stop-color="rgba(130, 196, 255, 0.96)" />
                  <stop offset="100%" stop-color="rgba(86, 220, 184, 0)" />
                </linearGradient>
              </defs>
              <path class="flow-path base" d={flowPaths.assistantCompany} />
              <path class:active={roleIsActive("assistant")} class="flow-path active-rail" d={flowPaths.assistantCompany} />
              <path class:active={roleIsActive("assistant")} class="flow-path beam" d={flowPaths.assistantCompany} />
              <path class="flow-path base" d={flowPaths.companyQuality} />
              <path class:active={roleIsActive("quality_gate")} class="flow-path active-rail" d={flowPaths.companyQuality} />
              <path class:active={roleIsActive("quality_gate")} class="flow-path beam" d={flowPaths.companyQuality} />
              <path class="flow-path base" d={flowPaths.companyGoal} />
              <path class:active={roleIsActive("goal_keeper")} class="flow-path active-rail" d={flowPaths.companyGoal} />
              <path class:active={roleIsActive("goal_keeper")} class="flow-path beam" d={flowPaths.companyGoal} />
              <path class="flow-path base" d={flowPaths.companyTech} />
              <path class:active={roleIsActive("tech_director")} class="flow-path active-rail" d={flowPaths.companyTech} />
              <path class:active={roleIsActive("tech_director")} class="flow-path beam" d={flowPaths.companyTech} />
              {#if roleIsVisible("executor")}
                <path class="flow-path base" d={flowPaths.companyExecutor} />
                <path class:active={roleIsActive("executor")} class="flow-path active-rail" d={flowPaths.companyExecutor} />
                <path class:active={roleIsActive("executor")} class="flow-path beam" d={flowPaths.companyExecutor} />
              {/if}
              {#if roleIsVisible("telemetry")}
                <path class="flow-path base" d={flowPaths.companyTelemetry} />
                <path class:active={roleIsActive("telemetry")} class="flow-path active-rail" d={flowPaths.companyTelemetry} />
                <path class:active={roleIsActive("telemetry")} class="flow-path beam" d={flowPaths.companyTelemetry} />
              {/if}
            </svg>
            <div class="map-glow"></div>
            <div class="map-grid"></div>

            {#each visibleAgentRoles as role}
              <button
                class={`agent-node node-${role.id} accent-${role.accent}`}
                class:active={role.active}
                class:selected={role.id === selectedRoleId}
                class:skeleton={role.skeleton}
                type="button"
                onclick={() => (selectedRoleId = role.id)}
              >
                <span class="node-icon">
                  {#if role.id === "assistant"}
                    <Bot size={19} />
                  {:else if role.id === "company"}
                    <Building2 size={19} />
                  {:else if role.id === "goal_keeper"}
                    <UserCheck size={19} />
                  {:else if role.id === "quality_gate"}
                    <ShieldCheck size={19} />
                  {:else if role.id === "tech_director"}
                    <BrainCircuit size={19} />
                  {:else if role.id === "executor"}
                    <BriefcaseBusiness size={19} />
                  {:else}
                    <Network size={19} />
                  {/if}
                </span>
                <span class="node-copy">
                  <strong>{role.title}</strong>
                  <small>{role.handle}</small>
                </span>
                <span class="node-state">{role.status}</span>
              </button>
            {/each}
          </div>
        </section>

        <section class="panel role-inspector">
          <div class="panel-head">
            <div>
              <h2>{selectedRole.title}</h2>
              <p>{selectedRole.handle} · {selectedRole.layer}</p>
            </div>
            <span class={`role-status accent-${selectedRole.accent}`}>{selectedRole.status}</span>
          </div>

          <div class="inspector-body">
            <div class="inspector-metrics">
              <div>
                <span>{t.company.task}</span>
                <strong>{selectedTaskId ? short(selectedTaskId) : t.common.none}</strong>
              </div>
              <div>
                <span>{t.company.status}</span>
                <strong>{selectedStatus ? taskStatusLabel(selectedStatus) : t.roles.goalKeeper.statuses.idle}</strong>
              </div>
              <div>
                <span>{t.company.events}</span>
                <strong>{events.length}</strong>
              </div>
            </div>

            <section class="role-section">
              <h3><MessagesSquare size={13} /> {t.company.context}</h3>
              <p>{selectedRole.context}</p>
            </section>

            <section class="role-section">
              <h3><Workflow size={13} /> {t.company.currentWork}</h3>
              <p>{selectedRole.work}</p>
            </section>

            <section class="role-section guidance-box">
              <h3><MessageSquare size={13} /> {t.company.guidance}</h3>
              <textarea
                bind:value={guidanceDraft}
                rows="4"
                placeholder={t.company.guidancePlaceholder}
              ></textarea>
              <div class="guidance-actions">
                <button class="secondary" type="button" onclick={() => (view = "tasks")}>
                  <GitBranch size={14} /> {t.company.taskDetail}
                </button>
                <button class="primary" disabled={!guidanceDraft.trim()} type="button" onclick={sendGuidance}>
                  <Send size={14} /> {guidanceButtonText()}
                </button>
              </div>
            </section>
          </div>
        </section>

        <section class="panel company-feed">
          <div class="panel-head">
            <div>
              <h2>{t.company.activation}</h2>
              <p>{t.company.activationSubtitle}</p>
            </div>
            <span class="pill compact"><SlidersHorizontal size={14} /> {t.company.adaptive}</span>
          </div>
          <div class="activation-list">
            {#each agentRoles as role}
              <button
                class={`activation-row accent-${role.accent}`}
                class:active={role.active}
                class:hidden-role={!role.visible}
                type="button"
                onclick={() => (selectedRoleId = role.id)}
              >
                <span>{role.title}</span>
                <strong>{role.visible ? role.status : t.roles.executor.statuses.hidden}</strong>
              </button>
            {/each}
          </div>
        </section>

        <section class="panel live-panel">
          <div class="panel-head">
            <div>
              <h2>{t.company.liveStream}</h2>
              <p>{selectedTask ? truncate(selectedTask.goal_text, 92) : t.company.noLiveTask}</p>
            </div>
            <button class="icon" disabled={!connected} title={t.common.refresh} type="button" onclick={() => send({ type: "list_tasks" })}>
              <RefreshCw size={15} />
            </button>
          </div>
          <div class="live-grid">
            {#each visibleOperationsRoles as role}
              <article class={`live-card accent-${role.accent}`}>
                <span>{role.title}</span>
                <p>{role.work}</p>
              </article>
            {:else}
              <div class="empty">{t.company.noOperations}</div>
            {/each}
          </div>
        </section>
      </section>
    {:else if view === "memory"}
      <MemoryPanel snapshot={memorySnapshot} {settings} {providers} {connected} {request} refresh={refreshMemory} saveSettings={saveMemorySettings}/>
    {:else if view === "tasks"}
      <section class="tasks-layout">
        <section class="panel task-form">
          <div class="panel-head">
            <h2>{t.tasks.newTask}</h2>
            <button class="primary" disabled={!connected} type="button" onclick={startTask}>
              <Activity size={15} /> {t.tasks.run}
            </button>
          </div>
          <label>
            {t.tasks.goal}
            <textarea bind:value={goal} rows="5" placeholder={t.tasks.placeholders.goal}></textarea>
          </label>
          <label>
            {t.tasks.workspace}
            <div class="input-icon">
              <Folder size={15} />
              <input bind:value={workspace} placeholder={t.tasks.placeholders.workspace} />
            </div>
          </label>
          <label><input type="checkbox" bind:checked={useMemory}/> 本任务使用长期记忆（默认开启；关闭后不参与自动学习）</label>
          <div class="split">
            <label>
              {t.tasks.criteria}
              <textarea bind:value={criteria} rows="5" placeholder={t.tasks.placeholders.criteria}></textarea>
            </label>
            <label>
              {t.tasks.checks}
              <textarea bind:value={checks} rows="5" placeholder={t.tasks.placeholders.checks}></textarea>
            </label>
          </div>
        </section>

        <section class="panel history">
          <div class="panel-head">
            <h2>{t.tasks.history}</h2>
            <button class="icon" disabled={!connected} title={t.common.refresh} type="button" onclick={() => send({ type: "list_tasks" })}>
              <RefreshCw size={15} />
            </button>
          </div>
          <div class="task-list">
            {#each tasks as task}
              <button class:selected={task.id === selectedTaskId} type="button" onclick={() => openTask(task.id)}>
                <span class:running={task.status === "running"} class="status-dot"></span>
                <strong>{truncate(task.goal_text, 84)}</strong>
                <small>{taskStatusLabel(task.status)} · {short(task.id)} · {task.branch}</small>
              </button>
            {:else}
              <div class="empty">{t.tasks.noTasks}</div>
            {/each}
          </div>
        </section>

        <section class="panel detail">
          <div class="panel-head">
            <div>
              <h2>{selectedTask ? truncate(selectedTask.goal_text, 96) : t.tasks.detail}</h2>
              <p>{taskStatusLabel(selectedStatus)} {selectedBranch ? `· ${selectedBranch}` : ""}</p>
            </div>
            <button class="danger" disabled={!canStop} type="button" onclick={stopTask}>
              <Square size={14} /> {t.common.stop}
            </button>
          </div>
          {#if selectedTaskId}<label><input type="checkbox" bind:checked={taskMemoryEnabled} onchange={()=>send({type:"set_task_memory",task_id:selectedTaskId!,enabled:taskMemoryEnabled})}/> 本任务使用长期记忆（可在运行中切换）</label>{/if}
          <div class="metrics">
            <div><span>{t.tasks.steps}</span><strong>{progress.steps}</strong></div>
            <div><span>{t.tasks.tokens}</span><strong>{progress.tokens_used}</strong></div>
            <div><span>{t.tasks.seconds}</span><strong>{progress.wall_clock_secs}</strong></div>
            <div><span>{t.tasks.budget}</span><strong>{progress.pct_used}%</strong></div>
          </div>

          <div class="detail-grid">
            <section>
              <h3>{t.tasks.events}</h3>
              <div class="stream">
                {#each events as event}
                  <article>
                    <div>
                      <span class="mono">#{event.seq}</span>
                      <span>{eventKind(event.kind)}</span>
                      <time>{new Date(event.timestamp).toLocaleTimeString()}</time>
                    </div>
                    <p>{eventSummary(event)}</p>
                    {#if event.executor_intent}
                      <small>{event.executor_intent}</small>
                    {/if}
                  </article>
                {:else}
                  <div class="empty">{t.tasks.noEvents}</div>
                {/each}
              </div>
            </section>

            <section>
              <h3>{t.tasks.decisions}</h3>
              <div class="stream">
                {#each decisions as decision}
                  <article>
                    <div>
                      <span class="mono">#{decision.applies_at}</span>
                      <span>{deviationLabel(decision.deviation)}</span>
                      <span>{interventionLabel(decision.level)}</span>
                    </div>
                    <p>{decision.rationale}</p>
                    {#if decision.instruction}
                      <small>{decision.instruction}</small>
                    {/if}
                  </article>
                {:else}
                  <div class="empty">{t.tasks.noDecisions}</div>
                {/each}
              </div>
            </section>
          </div>
        </section>
      </section>
    {:else if view === "providers"}
      <section class="providers-layout">
        <section class="panel">
          <div class="panel-head">
            <h2>{t.providers.profiles}</h2>
            <button class="secondary" type="button" onclick={newProvider}><Plus size={14} /> {t.common.new}</button>
          </div>
          <div class="provider-list">
            {#each providers as item}
              <button class:selected={item.profile.id === selectedProviderId} type="button" onclick={() => selectProvider(item.profile.id)}>
                <strong>{item.profile.name}</strong>
                <span>{protocolLabel(item.profile.protocol)} · {item.profile.default_model || t.providers.noModel}</span>
                <small>{item.has_key ? t.providers.keySaved : t.providers.keyMissing}</small>
              </button>
            {:else}
              <div class="empty">{t.providers.noProviders}</div>
            {/each}
          </div>
        </section>

        <section class="panel">
          <div class="panel-head">
            <div>
              <h2>{t.providers.assistantProvider}</h2>
              <p>{t.providers.assistantProviderSubtitle}</p>
            </div>
            <div class="row-actions">
              <button class="danger" disabled={!providerDraft.id} type="button" onclick={deleteProvider}>
                <Trash2 size={14} /> {t.common.delete}
              </button>
              <button class="primary" disabled={!connected} type="button" onclick={saveProvider}>
                <Save size={14} /> {t.common.save}
              </button>
            </div>
          </div>
          <div class="form-grid">
            <label>{t.providers.fields.name}<input bind:value={providerDraft.name} placeholder={t.providers.placeholders.name} /></label>
            <label>{t.providers.fields.endpoint}<input bind:value={providerDraft.endpoint} placeholder={t.providers.placeholders.endpoint} /></label>
            <label class="wide">
              {t.providers.fields.apiKey}
              <div class="input-icon">
                <KeyRound size={15} />
                <input bind:value={providerDraft.api_key} type="password" placeholder={t.providers.placeholders.apiKey} />
              </div>
            </label>
            <label>{t.providers.fields.model}<input bind:value={providerDraft.default_model} placeholder={t.providers.placeholders.model} /></label>
            <label>
              {t.providers.fields.protocol}
              <select bind:value={providerDraft.protocol}>
                {#each protocolOptions as value}
                  <option value={value}>{protocolLabel(value)}</option>
                {/each}
              </select>
            </label>
          </div>
        </section>
      </section>
    {:else}
      <section class="panel settings-panel">
        <div class="panel-head">
          <div>
            <h2>{t.settings.assistantSettings}</h2>
            <p>{t.settings.assistantSettingsSubtitle}</p>
          </div>
          <div class="row-actions">
            <button class="secondary" type="button" onclick={() => (advancedSettingsOpen = !advancedSettingsOpen)}>
              <SlidersHorizontal size={14} /> {advancedSettingsOpen ? t.common.basic : t.common.advanced}
            </button>
            <button class="primary" disabled={!connected} type="button" onclick={saveAssistantSettings}>
              <Save size={14} /> {t.common.save}
            </button>
          </div>
        </div>
        <div class="settings-grid">
          <label class="wide">
            {t.settings.assistantProvider}
            <select bind:value={settings.executor.profile_id}>
              <option value="">{t.settings.autoFirstProvider}</option>
              {#each providerIds as id}<option value={id}>{id}</option>{/each}
            </select>
          </label>
          <label class="wide">{t.settings.defaultWorkspace}<input bind:value={settings.default_workspace} /></label>
          <label>{t.settings.maxSteps}<input bind:value={settings.default_max_steps} type="number" min="1" /></label>
          <label>{t.settings.superviseEvery}<input bind:value={settings.default_supervise_every} type="number" min="1" /></label>
          <label>{t.settings.checkpointEvery}<input bind:value={settings.default_checkpoint_every} type="number" min="1" /></label>
          <label>
            {t.settings.sandbox}
            <select bind:value={settings.sandbox.kind}>
              <option value="local">{t.settings.local}</option>
              <option value="docker">{t.settings.docker}</option>
            </select>
          </label>

          {#if advancedSettingsOpen}
            <label>
              {t.settings.executorProvider}
              <select bind:value={settings.executor.profile_id}>
                <option value="">{t.common.auto}</option>
                {#each providerIds as id}<option value={id}>{id}</option>{/each}
              </select>
            </label>
            <label>{t.settings.executorModel}<input bind:value={settings.executor.model_override} placeholder={t.settings.providerDefault} /></label>
            <label>
              {t.settings.goalKeeperProvider}
              <select bind:value={settings.goal_keeper.profile_id}>
                <option value="">{t.common.auto}</option>
                {#each providerIds as id}<option value={id}>{id}</option>{/each}
              </select>
            </label>
            <label>{t.settings.goalKeeperModel}<input bind:value={settings.goal_keeper.model_override} placeholder={t.settings.providerDefault} /></label>
            <label>
              {t.settings.qualityGateProvider}
              <select bind:value={settings.quality_gate.profile_id}>
                <option value="">{t.common.auto}</option>
                {#each providerIds as id}<option value={id}>{id}</option>{/each}
              </select>
            </label>
            <label>{t.settings.qualityGateModel}<input bind:value={settings.quality_gate.model_override} placeholder={t.settings.providerDefault} /></label>
            <label>
              {t.settings.techDirectorProvider}
              <select bind:value={settings.tech_director.profile_id}>
                <option value="">{t.common.auto}</option>
                {#each providerIds as id}<option value={id}>{id}</option>{/each}
              </select>
            </label>
            <label>{t.settings.techDirectorModel}<input bind:value={settings.tech_director.model_override} placeholder={t.settings.providerDefault} /></label>
            <label>{t.settings.maxRevisions}<input bind:value={settings.default_max_revisions} type="number" min="0" /></label>
            <label>{t.settings.dockerImage}<input bind:value={settings.sandbox.docker_image} /></label>
            <label>{t.settings.dockerMemory}<input bind:value={settings.sandbox.docker_memory_mb} type="number" min="128" /></label>
            <label>{t.settings.dockerCpus}<input bind:value={settings.sandbox.docker_cpus} type="number" min="0.5" step="0.5" /></label>
          {/if}
        </div>
      </section>
    {/if}
  </section>
</main>

{#if addOpen}
  <div class="modal-backdrop">
    <button class="modal-scrim" aria-label={t.common.close} type="button" onclick={() => (addOpen = false)}></button>
    <div class="modal" role="dialog" aria-modal="true" aria-label={t.connection.modalTitle}>
      <div class="panel-head">
        <h2>{t.connection.modalTitle}</h2>
        <button class="icon" title={t.common.close} type="button" onclick={() => (addOpen = false)}><X size={16} /></button>
      </div>
      <div class="form-grid single">
        <label>{t.connection.fields.label}<input bind:value={profileLabel} placeholder={t.connection.placeholders.label} /></label>
        <label>{t.connection.fields.serverUrl}<input bind:value={profileUrl} placeholder={t.connection.placeholders.serverUrl} /></label>
        <label>{t.connection.fields.token}<input bind:value={profileToken} type="password" /></label>
      </div>
      <div class="modal-actions">
        {#if pendingProfile}
          <button class="secondary" type="button" onclick={() => saveAndConnectProfile(true)}>{t.connection.connectAnyway}</button>
        {/if}
        <button class="primary" type="button" onclick={() => saveAndConnectProfile(false)}>{t.connection.saveAndConnect}</button>
      </div>
    </div>
  </div>
{/if}
