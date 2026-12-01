<script lang="ts">
  import { tick } from "svelte";
  import {
    RefreshCw,
    Plus,
    Search,
    Lock,
    Archive,
    RotateCcw,
    Trash2,
    Save,
    History,
    Sparkles,
    Cpu,
    BookOpen,
    GitCompareArrows,
    CheckCircle2,
    Slash,
    AlertCircle,
    ChevronDown,
    SlidersHorizontal,
    WifiOff,
    ArrowUpRight,
  } from "@lucide/svelte";
  import type {
    AppSettings,
    Command,
    ServerEvent,
    MemorySnapshot,
    MemoryRecord,
  } from "./lib/protocol/generated";
  import type { SettingsTab } from "./lib/session.svelte";
  import {
    memoryStatuses as statuses,
    memoryKinds as kinds,
    jobStatusLabel,
  } from "./lib/i18n";
  import { formatDateTime, shortPath, formatTokens } from "./lib/format";

  let {
    snapshot,
    settings,
    connected,
    request,
    refresh,
    onOpenSettings,
  }: {
    snapshot: MemorySnapshot | null;
    settings: AppSettings | null;
    connected: boolean;
    request: (command: Command) => Promise<ServerEvent>;
    refresh: (id?: string) => Promise<void>;
    onOpenSettings?: (tab: SettingsTab) => void;
  } = $props();

  let tab = $state<"library" | "changes" | "recall" | "jobs">("library");
  let search = $state("");
  let kindFilter = $state<string>("all");
  let showArchived = $state(false);
  let selectedId = $state("");
  let draft = $state<MemoryRecord | null>(null);
  let paths = $state("");
  let relations = $state("");
  let message = $state("");
  let messageIsError = $state(false);
  let busy = $state(false);
  let feedbackNote = $state("");

  const records = $derived(
    (snapshot?.records ?? []).filter((r) => {
      if (!showArchived && ["archived", "deleted"].includes(r.status)) {
        return false;
      }
      if (kindFilter !== "all" && r.kind !== kindFilter) {
        return false;
      }
      if (!search.trim()) return true;
      return `${r.title} ${r.content} ${r.scope}`
        .toLowerCase()
        .includes(search.trim().toLowerCase());
    }),
  );

  const current = $derived(snapshot?.records.find((r) => r.id === selectedId));
  const failedJobs = $derived(
    (snapshot?.jobs ?? []).filter((j) => j.status === "failed").length,
  );

  function pick(record: MemoryRecord): void {
    selectedId = record.id;
    draft = structuredClone($state.snapshot(record));
    paths = JSON.stringify(record.paths, null, 2);
    relations = record.related_ids.join("\n");
    void refresh(record.id);
  }

  function create(): void {
    tab = "library";
    selectedId = "";
    draft = {
      id: crypto.randomUUID(),
      version: 0,
      scope: settings?.default_workspace || "global",
      kind: "fact",
      title: "",
      content: "",
      status: "active",
      confidence: 1,
      source_ids: [],
      inference: false,
      scope_reason: "用户指定",
      valid_from: null,
      valid_until: null,
      supersedes: [],
      roles: [],
      locked: false,
      created_at: "",
      updated_at: "",
      paths: [],
      related_ids: [],
      parent_id: null,
    };
    paths = "[]";
    relations = "";
  }

  async function run(
    command: Command,
    reload = true,
    okText = "已保存",
  ): Promise<void> {
    busy = true;
    message = "";
    messageIsError = false;
    try {
      await request(command);
      await refresh(selectedId || undefined);
      await tick();
      if (reload && selectedId) {
        const r = snapshot?.records.find((item) => item.id === selectedId);
        if (r) {
          draft = structuredClone($state.snapshot(r));
          paths = JSON.stringify(r.paths, null, 2);
          relations = r.related_ids.join("\n");
        }
      }
      message = okText;
    } catch (error) {
      messageIsError = true;
      message = error instanceof Error ? error.message : String(error);
    } finally {
      busy = false;
    }
  }

  async function save(): Promise<void> {
    if (!draft) return;
    try {
      const record = structuredClone($state.snapshot(draft));
      record.paths = JSON.parse(paths);
      record.related_ids = relations
        .split(/\n/)
        .map((v) => v.trim())
        .filter(Boolean);
      selectedId = record.id;
      await run({
        type: "save_memory",
        record,
        expected_version: record.version,
        reason: "用户编辑",
      });
    } catch (error) {
      messageIsError = true;
      message = error instanceof Error ? error.message : String(error);
    }
  }

  async function setRecordStatus(
    record: MemoryRecord,
    status: string,
  ): Promise<void> {
    await run(
      {
        type: "save_memory",
        record: { ...record, status },
        expected_version: record.version,
        reason: `用户${statuses[status] ?? status}`,
      },
      true,
      `已${statuses[status] ?? status}`,
    );
  }

  function statusTone(status: string): string {
    if (status === "active") return "success";
    if (status === "tentative") return "warn";
    if (status === "conflict" || status === "deleted") return "danger";
    return "";
  }
</script>

{#if !connected || !settings}
  <div class="memory-disconnected">
    <div class="empty-card">
      <div class="empty-icon"><WifiOff size={22} /></div>
      <h2>{connected ? "正在载入记忆配置…" : "未连接到工作环境"}</h2>
      <p class="secondary">连接 Polaris 服务后即可查看、编辑、撤销和锁定长期记忆。</p>
      {#if !connected && onOpenSettings}
        <button class="primary" onclick={() => onOpenSettings("connection")}>
          连接设置
          <ArrowUpRight size={15} />
        </button>
      {/if}
    </div>
  </div>
{:else}
  <div class="memory-studio">
    <header class="mem-header">
      <div class="mem-header-left">
        <h1>记忆库</h1>
        <div class="mem-badges">
          <span class="pill">
            索引：{snapshot?.index_status || "等待服务端"}
          </span>
          <button
            type="button"
            class="pill status-pill-btn"
            class:running={settings.memory.enabled &&
              !settings.memory.maintenance_paused}
            class:warn={settings.memory.enabled &&
              settings.memory.maintenance_paused}
            onclick={() => onOpenSettings?.("memory")}
            title="前往记忆策略设置"
          >
            <span
              class="status-dot"
              class:running={settings.memory.enabled &&
                !settings.memory.maintenance_paused}
              class:waiting={settings.memory.enabled &&
                settings.memory.maintenance_paused}
            ></span>
            {!settings.memory.enabled
              ? "长期记忆已关闭"
              : settings.memory.maintenance_paused
                ? "自动维护已暂停"
                : "自动维护运行中"}
          </button>
        </div>
      </div>

      <div class="row-gap">
        <button
          type="button"
          class="sm"
          disabled={!connected || busy}
          onclick={() => refresh(selectedId || undefined)}
        >
          <RefreshCw size={13} class={busy ? "spin" : ""} />
          <span>刷新</span>
        </button>
        <button
          type="button"
          class="sm primary"
          disabled={!connected}
          onclick={create}
        >
          <Plus size={13} />
          <span>新增记忆</span>
        </button>
      </div>
    </header>

    <div class="mem-subbar">
      <nav class="segmented" aria-label="记忆导航">
        <button
          type="button"
          class:active={tab === "library"}
          onclick={() => (tab = "library")}
        >
          <BookOpen size={13} />
          <span>记忆库</span>
          <span class="tab-num tabular">{snapshot?.records.length ?? 0}</span>
        </button>
        <button
          type="button"
          class:active={tab === "changes"}
          onclick={() => (tab = "changes")}
        >
          <GitCompareArrows size={13} />
          <span>变化记录</span>
          <span class="tab-num tabular">{snapshot?.changes.length ?? 0}</span>
        </button>
        <button
          type="button"
          class:active={tab === "recall"}
          onclick={() => (tab = "recall")}
        >
          <Sparkles size={13} />
          <span>召回记录</span>
          <span class="tab-num tabular">{snapshot?.usages.length ?? 0}</span>
        </button>
        <button
          type="button"
          class:active={tab === "jobs"}
          onclick={() => (tab = "jobs")}
        >
          <Cpu size={13} />
          <span>后台处理</span>
          <span class="tab-num tabular">{snapshot?.jobs.length ?? 0}</span>
          {#if failedJobs > 0}
            <span class="fail-dot" title={`${failedJobs} 个任务失败`}></span>
          {/if}
        </button>
      </nav>

      {#if message}
        <span
          role="status"
          class="inline-status"
          class:is-error={messageIsError}
        >
          {message}
        </span>
      {/if}
    </div>

    {#if tab === "library"}
      <div class="library-split">
        <aside class="lib-list-pane">
          <div class="lib-controls">
            <div class="search-box">
              <span class="search-icon"><Search size={13} /></span>
              <input
                aria-label="搜索记忆"
                placeholder="搜索标题、正文或工作区…"
                bind:value={search}
              />
            </div>

            <div class="kind-filters">
              <button
                type="button"
                class="filter-chip"
                class:active={kindFilter === "all"}
                onclick={() => (kindFilter = "all")}
              >
                全部
              </button>
              {#each Object.entries(kinds) as [k, label]}
                <button
                  type="button"
                  class="filter-chip"
                  class:active={kindFilter === k}
                  onclick={() => (kindFilter = k)}
                >
                  {label}
                </button>
              {/each}
            </div>

            <label class="switch-row compact-switch">
              <input type="checkbox" bind:checked={showArchived} />
              <span>包含归档与删除</span>
            </label>
          </div>

          <div class="lib-items">
            {#each records as r (r.id)}
              <button
                type="button"
                class="mem-card"
                class:selected={selectedId === r.id}
                onclick={() => pick(r)}
              >
                <div class="mem-card-top">
                  <strong class="mem-card-title">{r.title || "（无标题）"}</strong>
                  {#if r.locked}
                    <span class="lock-icon" title="已锁定">
                      <Lock size={12} />
                    </span>
                  {/if}
                </div>
                <div class="mem-card-tags">
                  <span class="pill sm-pill">{kinds[r.kind] ?? r.kind}</span>
                  <span class={`pill sm-pill ${statusTone(r.status)}`}>
                    {statuses[r.status] ?? r.status}
                  </span>
                  <span class="muted tabular">v{r.version}</span>
                </div>
                <div class="mem-card-scope" title={r.scope}>
                  {shortPath(r.scope)}
                </div>
              </button>
            {:else}
              <div class="lib-empty">
                <p>暂无符合条件的记忆</p>
                <button type="button" class="sm" onclick={create}>
                  <Plus size={13} />
                  新增记忆
                </button>
              </div>
            {/each}
          </div>
        </aside>

        <section class="lib-editor-pane">
          {#if draft}
            <div class="editor-scroll">
              {#if current && current.version !== draft.version}
                <div class="version-banner">
                  <span>此条记忆已有新版本（v{current.version}）。</span>
                  <button type="button" class="sm" onclick={() => pick(current!)}>
                    载入最新版本
                  </button>
                </div>
              {/if}

              <div class="editor-head">
                <input
                  class="editor-title-input"
                  aria-label="记忆标题"
                  bind:value={draft.title}
                  placeholder="输入清晰、简洁的记忆标题…"
                />
                <div class="row-gap">
                  {#if current}
                    <span class="pill tabular">v{current.version}</span>
                    {#if current.updated_at}
                      <span class="muted tabular">
                        更新于 {formatDateTime(current.updated_at)}
                      </span>
                    {/if}
                  {:else}
                    <span class="pill accent">新建草稿</span>
                  {/if}
                </div>
              </div>

              <div class="field">
                <label class="field-label" for="mem-content">正文内容</label>
                <textarea
                  id="mem-content"
                  rows="9"
                  bind:value={draft.content}
                  placeholder="记录事实、偏好、项目约定或程序经验…"
                ></textarea>
              </div>

              <div class="field-grid">
                <div class="field">
                  <label class="field-label" for="mem-kind">类型</label>
                  <select id="mem-kind" bind:value={draft.kind}>
                    {#each Object.entries(kinds) as [v, label]}
                      <option value={v}>{label}</option>
                    {/each}
                  </select>
                </div>
                <div class="field">
                  <label class="field-label" for="mem-scope">适用范围</label>
                  <input
                    id="mem-scope"
                    bind:value={draft.scope}
                    placeholder="规范化工作区路径或 global"
                  />
                </div>
                <div class="field">
                  <label class="field-label" for="mem-status">状态</label>
                  <select id="mem-status" bind:value={draft.status}>
                    {#each Object.entries(statuses) as [v, label]}
                      <option value={v}>{label}</option>
                    {/each}
                  </select>
                </div>
                <div class="field">
                  <label class="field-label" for="mem-confidence">
                    置信度
                    <span class="tabular confidence-val">
                      {Math.round(draft.confidence * 100)}%
                    </span>
                  </label>
                  <div class="confidence-control">
                    <input
                      id="mem-confidence"
                      type="range"
                      min="0"
                      max="1"
                      step="0.05"
                      bind:value={draft.confidence}
                    />
                    <input
                      aria-label="置信度数值"
                      class="confidence-num"
                      type="number"
                      min="0"
                      max="1"
                      step="0.05"
                      bind:value={draft.confidence}
                    />
                  </div>
                </div>
              </div>

              <div class="toggle-strip">
                <label class="switch-row">
                  <input type="checkbox" bind:checked={draft.locked} />
                  <span>锁定此条（禁止自动维护修改）</span>
                </label>
                <label class="switch-row">
                  <input type="checkbox" bind:checked={draft.inference} />
                  <span>推断内容</span>
                </label>
              </div>

              <details class="disclosure">
                <summary>
                  <span class="row-gap">
                    <SlidersHorizontal size={14} />
                    <span>关联、有效期与访问路径</span>
                  </span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  <div class="field-grid">
                    <div class="field">
                      <label class="field-label" for="mem-scope-reason">
                        范围依据
                      </label>
                      <input
                        id="mem-scope-reason"
                        bind:value={draft.scope_reason}
                      />
                    </div>
                    <div class="field">
                      <label class="field-label" for="mem-valid-until">
                        失效时间（RFC3339）
                      </label>
                      <input
                        id="mem-valid-until"
                        value={draft.valid_until || ""}
                        oninput={(e) => {
                          if (draft)
                            draft.valid_until = e.currentTarget.value || null;
                        }}
                        placeholder="2026-12-01T00:00:00Z"
                      />
                    </div>
                  </div>
                  <div class="field">
                    <label class="field-label" for="mem-parent">父记忆 ID</label>
                    <input
                      id="mem-parent"
                      class="mono-field"
                      value={draft.parent_id || ""}
                      oninput={(e) => {
                        if (draft)
                          draft.parent_id = e.currentTarget.value || null;
                      }}
                    />
                  </div>
                  <div class="field">
                    <label class="field-label" for="mem-relations">
                      关联 ID（每行一个）
                    </label>
                    <textarea
                      id="mem-relations"
                      class="mono-field"
                      rows="3"
                      bind:value={relations}
                    ></textarea>
                  </div>
                  <div class="field">
                    <label class="field-label" for="mem-paths">
                      访问路径 JSON（uri、disclosure、priority）
                    </label>
                    <textarea
                      id="mem-paths"
                      class="mono-field"
                      rows="5"
                      bind:value={paths}
                    ></textarea>
                    <span class="field-hint">
                      别名共享同一正文与子结构；priority 越大越优先召回，80 以上为固定入口。
                    </span>
                  </div>
                </div>
              </details>

              {#if current}
                <details class="disclosure">
                  <summary>
                    <span class="row-gap">
                      <History size={14} />
                      <span>
                        来源证据（{snapshot?.evidence.length ?? 0}）与版本历史（{snapshot
                          ?.revisions.length ?? 0}）
                      </span>
                    </span>
                    <ChevronDown size={14} />
                  </summary>
                  <div class="disclosure-body">
                    {#if (snapshot?.evidence.length ?? 0) > 0}
                      <div class="sub-list">
                        <span class="sub-heading">来源证据</span>
                        {#each snapshot?.evidence ?? [] as e}
                          <article class="sub-card">
                            <div class="row-between">
                              <strong>{e.kind}</strong>
                              <span class="muted tabular">
                                {formatDateTime(e.created_at)}
                              </span>
                            </div>
                            <code class="muted">
                              {e.id}{e.truncated ? "（已截断）" : ""}
                            </code>
                            <pre class="code-well">{e.content}</pre>
                          </article>
                        {/each}
                      </div>
                    {/if}

                    {#if (snapshot?.revisions.length ?? 0) > 0}
                      <div class="sub-list">
                        <span class="sub-heading">版本历史</span>
                        {#each snapshot?.revisions ?? [] as rev}
                          <article class="sub-card">
                            <div class="row-between">
                              <div class="row-gap">
                                <span class="pill sm-pill tabular">
                                  v{rev.version}
                                </span>
                                <strong>{rev.actor}</strong>
                                <span class="muted">{rev.reason}</span>
                              </div>
                              <button
                                type="button"
                                class="sm"
                                disabled={busy ||
                                  !current ||
                                  rev.version === current.version}
                                onclick={() =>
                                  run(
                                    {
                                      type: "restore_memory",
                                      memory_id: rev.memory_id,
                                      revision: rev.version,
                                      expected_version: current!.version,
                                    },
                                    true,
                                    `已恢复至 v${rev.version}`,
                                  )}
                              >
                                <RotateCcw size={12} />
                                恢复此版本
                              </button>
                            </div>
                            <p class="rev-content">{rev.record.content}</p>
                          </article>
                        {/each}
                      </div>
                    {/if}

                    {#if !(snapshot?.evidence.length ?? 0) && !(snapshot?.revisions.length ?? 0)}
                      <p class="muted">暂无来源证据或历史版本。</p>
                    {/if}
                  </div>
                </details>
              {/if}
            </div>

            <footer class="editor-footer">
              <div class="row-gap">
                {#if current}
                  <button
                    type="button"
                    class="sm"
                    disabled={busy}
                    onclick={() =>
                      setRecordStatus(
                        current!,
                        current!.status === "archived" ||
                          current!.status === "deleted"
                          ? "active"
                          : "archived",
                      )}
                  >
                    {#if ["archived", "deleted"].includes(current.status)}
                      <RotateCcw size={13} />
                      <span>恢复</span>
                    {:else}
                      <Archive size={13} />
                      <span>归档</span>
                    {/if}
                  </button>
                  <button
                    type="button"
                    class="sm danger"
                    disabled={busy || current.status === "deleted"}
                    onclick={() => setRecordStatus(current!, "deleted")}
                  >
                    <Trash2 size={13} />
                    <span>删除</span>
                  </button>
                {/if}
              </div>

              <button
                type="button"
                class="primary"
                disabled={busy || !connected || !draft.title.trim()}
                onclick={save}
              >
                <Save size={14} />
                <span>{busy ? "正在保存…" : "保存记忆"}</span>
              </button>
            </footer>
          {:else}
            <div class="editor-empty">
              <BookOpen size={24} />
              <h3>选择一条记忆查看或编辑</h3>
              <p class="muted">
                所有自动沉淀的长期记忆都支持随时修订、锁定、归档与版本回退。
              </p>
              <button type="button" class="sm" onclick={create}>
                <Plus size={13} />
                新建一条记忆
              </button>
            </div>
          {/if}
        </section>
      </div>
    {:else if tab === "changes"}
      <div class="mem-scroll-tab">
        <div class="mem-container">
          {#each snapshot?.changes ?? [] as c}
            <article class="change-card">
              <div class="row-between change-head">
                <div class="row-gap">
                  <strong>{c.after.title}</strong>
                  <span class="pill sm-pill tabular">v{c.after.version}</span>
                  <span class="muted">
                    {c.actor} · {formatDateTime(c.created_at)}
                  </span>
                </div>
                <button
                  type="button"
                  class="sm"
                  disabled={busy ||
                    !snapshot?.records.some(
                      (r) => r.id === c.memory_id && r.version === c.after.version,
                    )}
                  onclick={() =>
                    run(
                      {
                        type: "undo_memory_change",
                        change_id: c.id,
                        expected_version: snapshot!.records.find(
                          (r) => r.id === c.memory_id,
                        )!.version,
                      },
                      false,
                      "已撤销此变化",
                    )}
                >
                  <RotateCcw size={12} />
                  撤销此变化
                </button>
              </div>

              {#if c.reason}
                <p class="change-reason">{c.reason}</p>
              {/if}

              <div class="diff-grid">
                <div class="diff-pane before">
                  <div class="diff-pane-head">
                    <span>变化前</span>
                    {#if c.before?.status}
                      <span class="muted">
                        {statuses[c.before.status] ?? c.before.status}
                      </span>
                    {/if}
                  </div>
                  <pre>{c.before?.content || "（新增条目）"}</pre>
                </div>
                <div class="diff-pane after">
                  <div class="diff-pane-head">
                    <span>变化后</span>
                    <span class="muted">
                      {statuses[c.after.status] ?? c.after.status}
                    </span>
                  </div>
                  <pre>{c.after.content}</pre>
                </div>
              </div>

              <details class="disclosure">
                <summary>
                  <span>来源与完整变化数据</span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  <pre class="code-well">{JSON.stringify(c, null, 2)}</pre>
                </div>
              </details>
            </article>
          {:else}
            <div class="tab-empty">暂无自动或用户变化记录。</div>
          {/each}
        </div>
      </div>
    {:else if tab === "recall"}
      <div class="mem-scroll-tab">
        <div class="mem-container">
          <div class="feedback-bar surface-card">
            <div class="field">
              <label class="field-label" for="recall-note">
                反馈说明（可选，提交下方评价时附带）
              </label>
              <input
                id="recall-note"
                bind:value={feedbackNote}
                placeholder="说明哪里有误、过时或为何不适用于当前任务…"
              />
            </div>
          </div>

          {#each snapshot?.usages ?? [] as u}
            <article class="recall-card">
              <header class="row-between recall-head">
                <div class="row-gap">
                  <strong>{u.packet.role}</strong>
                  <span class="pill sm-pill mono">
                    任务 {u.task_id.slice(0, 8)}
                  </span>
                  <span class="muted tabular">
                    {formatDateTime(u.created_at)}
                  </span>
                </div>
                <span class="muted tabular">
                  {shortPath(u.packet.scope)} · 约 {u.packet.estimated_chars} 字符
                </span>
              </header>

              <div class="recall-items">
                {#each u.packet.items as item}
                  <section class="recall-item">
                    <div class="row-between">
                      <div class="row-gap">
                        <strong>{item.title}</strong>
                        <span class="pill sm-pill tabular">v{item.version}</span>
                        <span class={`pill sm-pill ${statusTone(item.status)}`}>
                          {statuses[item.status] ?? item.status}
                        </span>
                        <span class="muted tabular">
                          置信度 {Math.round(item.confidence * 100)}%
                        </span>
                      </div>
                    </div>
                    <p class="recall-content">{item.content}</p>
                    <div class="row-between recall-foot">
                      <span class="muted">
                        {item.purpose} · {item.reason}
                      </span>
                      <div class="row-gap">
                        <button
                          type="button"
                          class="sm"
                          disabled={busy || !connected}
                          onclick={() =>
                            run(
                              {
                                type: "memory_feedback",
                                usage_id: u.id,
                                memory_id: item.memory_id,
                                kind: "correct",
                                note: feedbackNote,
                              },
                              false,
                              "已记录反馈：正确",
                            )}
                        >
                          <CheckCircle2 size={12} />
                          正确
                        </button>
                        <button
                          type="button"
                          class="sm"
                          disabled={busy || !connected}
                          onclick={() =>
                            run(
                              {
                                type: "memory_feedback",
                                usage_id: u.id,
                                memory_id: item.memory_id,
                                kind: "inapplicable",
                                note: feedbackNote,
                              },
                              false,
                              "已记录反馈：不适用",
                            )}
                        >
                          <Slash size={12} />
                          不适用
                        </button>
                        <button
                          type="button"
                          class="sm danger"
                          disabled={busy || !connected}
                          onclick={() =>
                            run(
                              {
                                type: "memory_feedback",
                                usage_id: u.id,
                                memory_id: item.memory_id,
                                kind: "error",
                                note: feedbackNote,
                              },
                              false,
                              "已记录反馈：内容错误",
                            )}
                        >
                          <AlertCircle size={12} />
                          内容错误
                        </button>
                      </div>
                    </div>
                  </section>
                {:else}
                  <p class="muted">此调用未使用长期记忆。</p>
                {/each}
              </div>

              {#if u.excluded.length > 0}
                <details class="disclosure">
                  <summary>
                    <span>排除原因（{u.excluded.length}）</span>
                    <ChevronDown size={14} />
                  </summary>
                  <div class="disclosure-body">
                    {#each u.excluded as e}
                      <div class="excluded-row">
                        <code>{e.memory_id}</code>
                        <span class="secondary">{e.reason}</span>
                      </div>
                    {/each}
                  </div>
                </details>
              {/if}
            </article>
          {:else}
            <div class="tab-empty">
              角色调用后可在这里查看召回的记忆片段、置信度与排除原因。
            </div>
          {/each}
        </div>
      </div>
    {:else}
      <div class="mem-scroll-tab">
        <div class="mem-container">
          {#each snapshot?.jobs ?? [] as job}
            <article class="job-card">
              <div class="row-between">
                <div class="row-gap">
                  <span
                    class="pill sm-pill"
                    class:running={job.status === "running"}
                    class:succeeded={job.status === "succeeded" ||
                      job.status === "completed"}
                    class:failed={job.status === "failed"}
                  >
                    {jobStatusLabel(job.status)}
                  </span>
                  <strong class="mono">任务 {job.task_id.slice(0, 8)}</strong>
                  <span class="muted tabular">尝试 {job.attempts} 次</span>
                  <span class="muted tabular">
                    {formatTokens(job.tokens_used)} tokens
                  </span>
                </div>
                {#if job.status === "failed"}
                  <button
                    type="button"
                    class="sm primary"
                    disabled={busy}
                    onclick={() =>
                      run(
                        { type: "retry_memory_job", job_id: job.id },
                        false,
                        "已重新加入队列",
                      )}
                  >
                    <RotateCcw size={12} />
                    重试
                  </button>
                {/if}
              </div>
              {#if job.message}
                <p class="job-message">{job.message}</p>
              {/if}
            </article>
          {:else}
            <div class="tab-empty">暂无后台记忆维护任务。</div>
          {/each}
        </div>
      </div>
    {/if}
  </div>
{/if}

<style>
  .memory-disconnected {
    flex: 1;
    display: grid;
    place-items: center;
    padding: 32px;
  }

  .empty-card {
    max-width: 440px;
    text-align: center;
    padding: 32px 28px;
    border-radius: var(--radius-xl);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-md);
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 12px;
  }

  .empty-card p {
    text-wrap: balance;
    line-height: 1.6;
  }

  .empty-icon {
    width: 48px;
    height: 48px;
    border-radius: 14px;
    display: grid;
    place-items: center;
    background: var(--bg-surface-2);
    color: var(--text-muted);
  }

  .memory-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  .mem-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
    padding: 15px 22px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
    flex-wrap: wrap;
  }

  .mem-header-left {
    display: flex;
    align-items: center;
    gap: 14px;
    flex-wrap: wrap;
  }

  .mem-badges {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .status-pill-btn {
    cursor: pointer;
  }

  .mem-subbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 22px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    flex-shrink: 0;
    flex-wrap: wrap;
  }

  .tab-num {
    font-size: 11px;
    color: var(--text-muted);
  }

  .fail-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--status-danger);
  }

  .inline-status {
    font-size: 12.5px;
    color: var(--accent);
    font-weight: 500;
  }

  .inline-status.is-error {
    color: var(--status-danger);
  }

  /* Library Split */
  .library-split {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 330px minmax(0, 1fr);
    grid-template-rows: minmax(0, 1fr);
    overflow: hidden;
  }

  .lib-list-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
  }

  .lib-controls {
    padding: 12px;
    border-bottom: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 10px;
    flex-shrink: 0;
  }

  .kind-filters {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }

  .filter-chip {
    padding: 3px 8px;
    font-size: 11.5px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
  }

  .filter-chip.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--accent);
  }

  .compact-switch {
    font-size: 12px;
    color: var(--text-secondary);
  }

  .lib-items {
    flex: 1;
    overflow-y: auto;
    padding: 10px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .mem-card {
    width: 100%;
    display: flex;
    flex-direction: column;
    align-items: stretch;
    gap: 6px;
    padding: 11px 12px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .mem-card:hover {
    border-color: var(--border);
    background: var(--bg-surface-2);
  }

  .mem-card.selected {
    border-color: var(--accent-border);
    background: color-mix(in srgb, var(--accent) 8%, var(--bg-surface));
  }

  .mem-card-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
  }

  .mem-card-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .lock-icon {
    color: var(--status-warn);
    display: flex;
    flex-shrink: 0;
  }

  .mem-card-tags {
    display: flex;
    align-items: center;
    gap: 5px;
    flex-wrap: wrap;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
  }

  .mem-card-scope {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .lib-empty {
    padding: 36px 16px;
    text-align: center;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    color: var(--text-muted);
    font-size: 13px;
  }

  /* Editor Pane */
  .lib-editor-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
    background: var(--bg-canvas);
  }

  .editor-scroll {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 22px 26px 28px;
    display: flex;
    flex-direction: column;
    gap: 18px;
    max-width: 880px;
    width: 100%;
  }

  .editor-scroll > * {
    flex-shrink: 0;
  }

  .version-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 14px;
    border-radius: var(--radius-md);
    background: var(--status-warn-soft);
    border: 1px solid color-mix(in srgb, var(--status-warn) 36%, transparent);
    color: var(--status-warn);
    font-size: 13px;
  }

  .editor-head {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .editor-title-input {
    font-family: var(--font-display);
    font-size: 20px !important;
    font-weight: 650;
    letter-spacing: -0.02em;
    padding: 10px 12px !important;
    background: var(--bg-surface) !important;
  }

  .confidence-val {
    color: var(--accent);
    margin-left: auto;
  }

  .confidence-control {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .confidence-control input[type="range"] {
    flex: 1;
    accent-color: var(--accent);
  }

  .confidence-num {
    width: 74px !important;
    flex-shrink: 0;
    text-align: center;
  }

  .toggle-strip {
    display: flex;
    flex-wrap: wrap;
    gap: 20px;
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
  }

  .mono-field {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  .sub-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .sub-heading {
    font-size: 11.5px;
    font-weight: 600;
    color: var(--text-muted);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }

  .sub-card {
    padding: 12px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .code-well {
    padding: 10px 12px;
    border-radius: var(--radius-xs);
    background: var(--bg-code);
    border: 1px solid var(--border-subtle);
    max-height: 260px;
    overflow: auto;
  }

  .rev-content {
    font-size: 13px;
    line-height: 1.6;
    color: var(--text-secondary);
    white-space: pre-wrap;
  }

  .editor-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 26px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .editor-empty {
    margin: auto;
    text-align: center;
    padding: 36px 24px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 10px;
    color: var(--text-muted);
    max-width: 360px;
  }

  .editor-empty h3 {
    color: var(--text-primary);
    font-size: 15px;
  }

  /* Other Tabs (Changes / Recall / Jobs) */
  .mem-scroll-tab {
    flex: 1;
    overflow-y: auto;
    padding: 20px 24px 36px;
  }

  .mem-container {
    max-width: 1040px;
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .change-card,
  .recall-card,
  .job-card {
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    padding: 16px 18px;
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .change-head,
  .recall-head {
    flex-wrap: wrap;
  }

  .change-reason {
    font-size: 13px;
    color: var(--text-secondary);
  }

  .diff-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 12px;
  }

  .diff-pane {
    border-radius: var(--radius-sm);
    border: 1px solid var(--border-subtle);
    background: var(--bg-code);
    overflow: hidden;
  }

  .diff-pane-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 6px 10px;
    font-size: 11.5px;
    font-weight: 600;
    border-bottom: 1px solid var(--border-subtle);
  }

  .diff-pane.before .diff-pane-head {
    background: var(--status-danger-soft);
    color: var(--status-danger);
  }

  .diff-pane.after .diff-pane-head {
    background: var(--status-success-soft);
    color: var(--status-success);
  }

  .diff-pane pre {
    padding: 10px 12px;
    max-height: 240px;
    overflow: auto;
  }

  .feedback-bar {
    padding: 14px 16px;
  }

  .recall-items {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .recall-item {
    padding: 12px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .recall-content {
    font-size: 13px;
    line-height: 1.6;
    color: var(--text-secondary);
    white-space: pre-wrap;
  }

  .recall-foot {
    flex-wrap: wrap;
    padding-top: 4px;
  }

  .excluded-row {
    display: flex;
    align-items: baseline;
    gap: 10px;
    font-size: 12.5px;
    padding: 4px 0;
  }

  .job-message {
    font-size: 13px;
    color: var(--text-secondary);
    line-height: 1.55;
  }

  .mono {
    font-family: var(--font-mono);
  }

  .tab-empty {
    text-align: center;
    padding: 56px 20px;
    color: var(--text-muted);
    font-size: 13.5px;
    border: 1px dashed var(--border);
    border-radius: var(--radius-lg);
  }

  @media (max-width: 960px) {
    .library-split {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: minmax(0, min(40%, 300px)) minmax(0, 1fr);
    }
    .lib-list-pane {
      border-right: 0;
      border-bottom: 1px solid var(--border-subtle);
    }
    .diff-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
