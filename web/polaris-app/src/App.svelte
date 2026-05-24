<script lang="ts">
  import {
    Activity,
    Check,
    CircleAlert,
    Database,
    Folder,
    KeyRound,
    LoaderCircle,
    Plus,
    RefreshCw,
    Save,
    Settings,
    Sparkles,
    Square,
    Trash2,
    X
  } from "@lucide/svelte";
  import { onMount } from "svelte";

  import { PolarisClient } from "./lib/protocol/client";
  import type { ConnectionProfile } from "./lib/profile";
  import {
    createProfile,
    probeProfile,
    readProfiles,
    removeProfile,
    upsertProfile
  } from "./lib/profile";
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
    TaskRow
  } from "./lib/protocol/generated";

  type View = "tasks" | "providers" | "settings";
  type ConnectionState = "idle" | "connecting" | "connected" | "failed";

  const protocolOptions = [
    ["anthropic", "Anthropic"],
    ["open_ai", "OpenAI Responses"],
    ["open_ai_cc", "OpenAI Chat Completions"],
    ["gemini", "Gemini"],
    ["ollama", "Ollama"],
    ["xai", "xAI"],
    ["deep_seek", "DeepSeek"]
  ] as const;

  let view = $state<View>("tasks");
  let profiles = $state<ConnectionProfile[]>([]);
  let client = $state<PolarisClient | null>(null);
  let connectionState = $state<ConnectionState>("idle");
  let connectionDetail = $state("Not connected");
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

  let providers = $state<ProviderListItem[]>([]);
  let selectedProviderId = $state("");
  let providerDraft = $state<ProviderDraft>(emptyProviderDraft());

  let settings = $state<AppSettings>(defaultSettings());

  const selectedTask = $derived(tasks.find((task) => task.id === selectedTaskId) ?? null);
  const connected = $derived(connectionState === "connected" && client !== null);
  const canStop = $derived(Boolean(selectedTaskId && selectedStatus === "running"));
  const providerIds = $derived(providers.map((item) => item.profile.id));

  onMount(() => {
    profiles = readProfiles();
    const params = new URLSearchParams(location.search);
    if (params.get("auto") === "1" && profiles[0]) {
      void connectProfile(profiles[0]);
    }
  });

  async function saveAndConnectProfile(connectAnyway = false): Promise<void> {
    errorBanner = "";
    pendingProfile = null;
    if (!profileToken.trim()) {
      errorBanner = "Token is required.";
      return;
    }

    const profile = createProfile(profileLabel.trim(), profileUrl.trim(), profileToken.trim());
    if (!connectAnyway) {
      try {
        connectionDetail = profile.info ? "Probing server..." : "Using Polaris root...";
        await probeProfile(profile);
      } catch (error) {
        pendingProfile = profile;
        errorBanner = `Probe failed: ${messageOf(error)}`;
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
    connectionDetail = `Connecting to ${profile.label}...`;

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
            connectionDetail = reason;
          }
        },
        onStatus: (_stage, detail) => {
          connectionDetail = detail;
        }
      });
      client = next;
      connectionState = "connected";
      connectionDetail = profile.transport === "webrtc-direct" ? "Direct data channel open" : "WebSocket open";
      bootstrap();
    } catch (error) {
      connectionState = "failed";
      connectionDetail = messageOf(error);
      errorBanner = `Connect failed: ${messageOf(error)}`;
    }
  }

  function bootstrap(): void {
    send({ type: "subscribe_alerts" });
    send({ type: "list_tasks" });
    send({ type: "list_providers" });
    send({ type: "get_settings" });
  }

  function send(command: Command): void {
    if (!client) {
      errorBanner = "Not connected.";
      return;
    }
    try {
      client.send(command);
    } catch (error) {
      errorBanner = messageOf(error);
    }
  }

  function handleEvent(event: ServerEvent): void {
    switch (event.type) {
      case "hello_accepted":
      case "pong":
      case "ok":
        return;
      case "hello_rejected":
        connectionState = "failed";
        errorBanner = `Auth rejected: ${event.reason}`;
        return;
      case "err":
        errorBanner = event.message;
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
        return;
      case "settings":
        settings = event.settings;
        if (!workspace && event.settings.default_workspace) {
          workspace = event.settings.default_workspace;
        }
        return;
      case "task_snapshot":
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
        banner = `Task started: ${short(event.task_id)}`;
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
          decisions = [...decisions, event.decision];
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
            ? `Task completed: ${String(readPayload(event.payload, "status") ?? "finished")}`
            : `Alert: ${event.kind}`;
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
    if (!goal.trim()) {
      errorBanner = "Goal cannot be empty.";
      return;
    }
    send({
      type: "start_task",
      goal: goal.trim(),
      dod: {
        criteria: lines(criteria),
        checks: lines(checks)
      },
      workspace: workspace.trim()
    });
  }

  function stopTask(): void {
    if (!selectedTaskId) {
      return;
    }
    send({ type: "stop_task", task_id: selectedTaskId });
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
      errorBanner = "Provider name is required.";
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
      ...settings
    });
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
    switch (event.type) {
      case "tool_call":
        return "tool";
      case "self_report":
        return "report";
      case "anomaly_signal":
        return "anomaly";
      case "intervention_applied":
        return "intervention";
      case "checkpoint_created":
        return "checkpoint";
      case "executor_exited":
        return "exit";
    }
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
        return `decision ${kind.decision_id}`;
      case "checkpoint_created":
        return `checkpoint ${kind.checkpoint_id}`;
      case "executor_exited":
        return `exit=${kind.exit_code} ${kind.reason}`;
    }
  }

  function defaultSettings(): AppSettings {
    return {
      executor: { profile_id: "", model_override: "" },
      supervisor: { profile_id: "", model_override: "" },
      qa: { profile_id: "", model_override: "" },
      default_workspace: "",
      default_max_steps: 30,
      default_supervise_every: 5,
      default_checkpoint_every: 5,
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

  function messageOf(error: unknown): string {
    return error instanceof Error ? error.message : String(error);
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
  <title>Polaris</title>
</svelte:head>

<main class="shell">
  <aside class="sidebar" aria-label="Primary">
    <div class="brand">
      <div class="mark"><Sparkles size={17} strokeWidth={1.8} /></div>
      <div>
        <div class="name">Polaris</div>
        <div class="sub">目标守护控制台</div>
      </div>
    </div>

    <nav>
      <button class:active={view === "tasks"} type="button" onclick={() => (view = "tasks")}>
        <Activity size={16} /> Tasks
      </button>
      <button class:active={view === "providers"} type="button" onclick={() => (view = "providers")}>
        <Database size={16} /> Providers
      </button>
      <button class:active={view === "settings"} type="button" onclick={() => (view = "settings")}>
        <Settings size={16} /> Settings
      </button>
    </nav>

    <section class="connection">
      <div class="section-title">
        <span>Connection</span>
        <button class="icon" title="Refresh" type="button" onclick={() => (profiles = readProfiles())}>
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
        <span>{connectionState}</span>
      </div>
      <p>{connectionDetail}</p>

      <div class="profiles">
        {#each profiles as profile}
          <div class="profile-row">
            <button type="button" onclick={() => connectProfile(profile)}>
              <strong>{profile.label}</strong>
              <span>{profile.url}</span>
            </button>
            <button class="icon" title="Remove profile" type="button" onclick={() => removeSavedProfile(profile.id)}>
              <X size={14} />
            </button>
          </div>
        {:else}
          <div class="empty">No saved servers.</div>
        {/each}
      </div>

      <button class="secondary full" type="button" onclick={() => (addOpen = true)}>
        <Plus size={14} /> Add server
      </button>
    </section>
  </aside>

  <section class="workspace">
    <header class="topbar">
      <div>
        <p class="eyebrow">Polaris</p>
        <h1>{view === "tasks" ? "Tasks" : view === "providers" ? "Providers" : "Settings"}</h1>
      </div>
      <div class="top-actions">
        {#if connected}
          <span class="pill ok"><Check size={14} /> Connected</span>
        {:else}
          <span class="pill"><CircleAlert size={14} /> Offline</span>
        {/if}
      </div>
    </header>

    {#if banner}
      <div class="banner info">{banner}</div>
    {/if}
    {#if errorBanner}
      <div class="banner error">{errorBanner}</div>
    {/if}

    {#if view === "tasks"}
      <section class="tasks-layout">
        <section class="panel task-form">
          <div class="panel-head">
            <h2>New task</h2>
            <button class="primary" disabled={!connected} type="button" onclick={startTask}>
              <Activity size={15} /> Run
            </button>
          </div>
          <label>
            Goal
            <textarea bind:value={goal} rows="5" placeholder="实现目标，包含用户真正关心的结果"></textarea>
          </label>
          <label>
            Workspace
            <div class="input-icon">
              <Folder size={15} />
              <input bind:value={workspace} placeholder="/Users/name/project/repo" />
            </div>
          </label>
          <div class="split">
            <label>
              Criteria
              <textarea bind:value={criteria} rows="5" placeholder="每行一个验收标准"></textarea>
            </label>
            <label>
              Checks
              <textarea bind:value={checks} rows="5" placeholder="每行一个命令"></textarea>
            </label>
          </div>
        </section>

        <section class="panel history">
          <div class="panel-head">
            <h2>History</h2>
            <button class="icon" disabled={!connected} title="Refresh tasks" type="button" onclick={() => send({ type: "list_tasks" })}>
              <RefreshCw size={15} />
            </button>
          </div>
          <div class="task-list">
            {#each tasks as task}
              <button class:selected={task.id === selectedTaskId} type="button" onclick={() => openTask(task.id)}>
                <span class:running={task.status === "running"} class="status-dot"></span>
                <strong>{truncate(task.goal_text, 84)}</strong>
                <small>{task.status} · {short(task.id)} · {task.branch}</small>
              </button>
            {:else}
              <div class="empty">No tasks yet.</div>
            {/each}
          </div>
        </section>

        <section class="panel detail">
          <div class="panel-head">
            <div>
              <h2>{selectedTask ? truncate(selectedTask.goal_text, 96) : "Task detail"}</h2>
              <p>{selectedStatus || "No task selected"} {selectedBranch ? `· ${selectedBranch}` : ""}</p>
            </div>
            <button class="danger" disabled={!canStop} type="button" onclick={stopTask}>
              <Square size={14} /> Stop
            </button>
          </div>
          <div class="metrics">
            <div><span>Steps</span><strong>{progress.steps}</strong></div>
            <div><span>Tokens</span><strong>{progress.tokens_used}</strong></div>
            <div><span>Seconds</span><strong>{progress.wall_clock_secs}</strong></div>
            <div><span>Budget</span><strong>{progress.pct_used}%</strong></div>
          </div>

          <div class="detail-grid">
            <section>
              <h3>Events</h3>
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
                  <div class="empty">No events loaded.</div>
                {/each}
              </div>
            </section>

            <section>
              <h3>Decisions</h3>
              <div class="stream">
                {#each decisions as decision}
                  <article>
                    <div>
                      <span class="mono">#{decision.applies_at}</span>
                      <span>{decision.deviation}</span>
                      <span>{decision.level}</span>
                    </div>
                    <p>{decision.rationale}</p>
                    {#if decision.instruction}
                      <small>{decision.instruction}</small>
                    {/if}
                  </article>
                {:else}
                  <div class="empty">No decisions loaded.</div>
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
            <h2>Provider profiles</h2>
            <button class="secondary" type="button" onclick={newProvider}><Plus size={14} /> New</button>
          </div>
          <div class="provider-list">
            {#each providers as item}
              <button class:selected={item.profile.id === selectedProviderId} type="button" onclick={() => selectProvider(item.profile.id)}>
                <strong>{item.profile.name}</strong>
                <span>{item.profile.protocol} · {item.profile.default_model || "no model"}</span>
                <small>{item.has_key ? "key saved" : "key missing"}</small>
              </button>
            {:else}
              <div class="empty">No providers configured.</div>
            {/each}
          </div>
        </section>

        <section class="panel">
          <div class="panel-head">
            <h2>Profile</h2>
            <div class="row-actions">
              <button class="danger" disabled={!providerDraft.id} type="button" onclick={deleteProvider}>
                <Trash2 size={14} /> Delete
              </button>
              <button class="primary" disabled={!connected} type="button" onclick={saveProvider}>
                <Save size={14} /> Save
              </button>
            </div>
          </div>
          <div class="form-grid">
            <label>Name<input bind:value={providerDraft.name} /></label>
            <label>
              Protocol
              <select bind:value={providerDraft.protocol}>
                {#each protocolOptions as [value, label]}
                  <option value={value}>{label}</option>
                {/each}
              </select>
            </label>
            <label>Endpoint<input bind:value={providerDraft.endpoint} placeholder="https://api.openai.com/v1" /></label>
            <label>Default model<input bind:value={providerDraft.default_model} placeholder="gpt-5.2" /></label>
            <label class="wide">
              API key
              <div class="input-icon">
                <KeyRound size={15} />
                <input bind:value={providerDraft.api_key} type="password" placeholder="Leave blank to keep existing key" />
              </div>
            </label>
          </div>
        </section>
      </section>
    {:else}
      <section class="panel settings-panel">
        <div class="panel-head">
          <h2>Application settings</h2>
          <button class="primary" disabled={!connected} type="button" onclick={saveSettings}>
            <Save size={14} /> Save
          </button>
        </div>
        <div class="settings-grid">
          <label>
            Executor provider
            <select bind:value={settings.executor.profile_id}>
              <option value="">None</option>
              {#each providerIds as id}<option value={id}>{id}</option>{/each}
            </select>
          </label>
          <label>Executor model<input bind:value={settings.executor.model_override} /></label>
          <label>
            Supervisor provider
            <select bind:value={settings.supervisor.profile_id}>
              <option value="">None</option>
              {#each providerIds as id}<option value={id}>{id}</option>{/each}
            </select>
          </label>
          <label>Supervisor model<input bind:value={settings.supervisor.model_override} /></label>
          <label>
            QA provider
            <select bind:value={settings.qa.profile_id}>
              <option value="">None</option>
              {#each providerIds as id}<option value={id}>{id}</option>{/each}
            </select>
          </label>
          <label>QA model<input bind:value={settings.qa.model_override} /></label>
          <label class="wide">Default workspace<input bind:value={settings.default_workspace} /></label>
          <label>Max steps<input bind:value={settings.default_max_steps} type="number" min="1" /></label>
          <label>Supervise every<input bind:value={settings.default_supervise_every} type="number" min="1" /></label>
          <label>Checkpoint every<input bind:value={settings.default_checkpoint_every} type="number" min="1" /></label>
          <label>Sandbox kind<input bind:value={settings.sandbox.kind} /></label>
          <label>Docker image<input bind:value={settings.sandbox.docker_image} /></label>
          <label>Docker memory MB<input bind:value={settings.sandbox.docker_memory_mb} type="number" min="128" /></label>
          <label>Docker CPUs<input bind:value={settings.sandbox.docker_cpus} type="number" min="0.5" step="0.5" /></label>
        </div>
      </section>
    {/if}
  </section>
</main>

{#if addOpen}
  <div class="modal-backdrop">
    <button class="modal-scrim" aria-label="Close dialog" type="button" onclick={() => (addOpen = false)}></button>
    <div class="modal" role="dialog" aria-modal="true" aria-label="Add server">
      <div class="panel-head">
        <h2>Add server</h2>
        <button class="icon" title="Close" type="button" onclick={() => (addOpen = false)}><X size={16} /></button>
      </div>
      <div class="form-grid single">
        <label>Label<input bind:value={profileLabel} placeholder="my laptop" /></label>
        <label>Server URL<input bind:value={profileUrl} placeholder="leave empty for Polaris root" /></label>
        <label>Token<input bind:value={profileToken} type="password" /></label>
      </div>
      <div class="modal-actions">
        {#if pendingProfile}
          <button class="secondary" type="button" onclick={() => saveAndConnectProfile(true)}>Connect anyway</button>
        {/if}
        <button class="primary" type="button" onclick={() => saveAndConnectProfile(false)}>Save & connect</button>
      </div>
    </div>
  </div>
{/if}
