<script lang="ts">
  import { tick } from "svelte";
  import type {
    AppSettings,
    Command,
    ServerEvent,
    MemorySnapshot,
    MemoryRecord,
  } from "./lib/protocol/generated";
  let {
    snapshot,
    settings,
    connected,
    request,
    refresh,
  }: {
    snapshot: MemorySnapshot | null;
    settings: AppSettings;
    connected: boolean;
    request: (command: Command) => Promise<ServerEvent>;
    refresh: (id?: string) => Promise<void>;
  } = $props();
  let tab = $state<"library" | "changes" | "recall">("library");
  let search = $state("");
  let showArchived = $state(false);
  let selectedId = $state("");
  let draft = $state<MemoryRecord | null>(null);
  let paths = $state("");
  let relations = $state("");
  let message = $state("");
  let busy = $state(false);
  let feedbackNote = $state("");
  const records = $derived(
    (snapshot?.records ?? []).filter(
      (r) =>
        (showArchived || !["archived", "deleted"].includes(r.status)) &&
        `${r.title} ${r.content} ${r.scope}`
          .toLowerCase()
          .includes(search.toLowerCase()),
    ),
  );
  const current = $derived(snapshot?.records.find((r) => r.id === selectedId));
  const statuses: Record<string, string> = {
    active: "有效",
    tentative: "暂定",
    conflict: "存在冲突",
    archived: "已归档",
    deleted: "已删除",
  };
  const kinds: Record<string, string> = {
    episode: "情景",
    fact: "事实",
    preference: "偏好",
    procedure: "程序经验",
    project_state: "项目状态",
    identity: "身份约定",
  };
  function pick(record: MemoryRecord): void {
    selectedId = record.id;
    draft = structuredClone($state.snapshot(record));
    paths = JSON.stringify(record.paths, null, 2);
    relations = record.related_ids.join("\n");
    void refresh(record.id);
  }
  function create(): void {
    selectedId = "";
    draft = {
      id: crypto.randomUUID(),
      version: 0,
      scope: settings.default_workspace || "global",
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
  async function run(command: Command, reload = true): Promise<void> {
    busy = true;
    message = "";
    try {
      await request(command);
      await refresh(selectedId || undefined);
      await tick();
      if (reload && selectedId) {
        const r = snapshot?.records.find((r) => r.id === selectedId);
        if (r) {
          draft = structuredClone($state.snapshot(r));
          paths = JSON.stringify(r.paths, null, 2);
          relations = r.related_ids.join("\n");
        }
      }
      message = "已保存";
    } catch (error) {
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
      message = error instanceof Error ? error.message : String(error);
    }
  }
  async function setRecordStatus(
    record: MemoryRecord,
    status: string,
  ): Promise<void> {
    await run({
      type: "save_memory",
      record: { ...record, status },
      expected_version: record.version,
      reason: `用户${statuses[status] ?? status}`,
    });
  }
</script>

<div class="page memory-view">
  <header>
    <div><h1>记忆</h1></div>
    <button
      disabled={!connected || busy}
      onclick={() => refresh(selectedId || undefined)}>刷新</button
    >
  </header>
  <nav aria-label="记忆导航">
    <button class:active={tab === "library"} onclick={() => (tab = "library")}
      >记忆库</button
    >
    <button class:active={tab === "changes"} onclick={() => (tab = "changes")}
      >变化记录</button
    >
    <button class:active={tab === "recall"} onclick={() => (tab = "recall")}
      >召回记录</button
    >
  </nav>
  {#if message}<p role="status" class="notice">{message}</p>{/if}
  <p class="status">
    索引：{snapshot?.index_status || "等待服务端"} · {!settings.memory.enabled
      ? "长期记忆已关闭"
      : settings.memory.maintenance_paused
        ? "自动维护已暂停"
        : "自动维护运行中"}
  </p>
  {#if tab === "library"}
    <div class="toolbar">
      <input
        aria-label="搜索记忆"
        placeholder="搜索正文、标题或工作区"
        bind:value={search}
      /><label
        ><input type="checkbox" bind:checked={showArchived} /> 包含归档和删除</label
      ><button disabled={!connected} onclick={create}>新增记忆</button>
    </div>
    <div class="library">
      <div class="list">
        {#each records as r (r.id)}<button
            class:selected={selectedId === r.id}
            onclick={() => pick(r)}
            ><strong>{r.title}</strong><span
              >{kinds[r.kind]} · {statuses[r.status]} · v{r.version}
              {r.locked ? "· 已锁定" : ""}</span
            ><small>{r.scope}</small></button
          >{:else}<p>暂无记忆</p>{/each}
      </div>
      <section class="editor">
        {#if draft}
          {#if current && current.version !== draft.version}<p class="notice">
              此条已有更新。<button onclick={() => pick(current!)}
                >载入最新版本</button
              >
            </p>{/if}
          <label>标题<input bind:value={draft.title} /></label>
          <label
            >正文<textarea rows="10" bind:value={draft.content}
            ></textarea></label
          >
          <div class="columns">
            <label
              >类型<select bind:value={draft.kind}
                >{#each Object.entries(kinds) as [v, label]}<option value={v}
                    >{label}</option
                  >{/each}</select
              ></label
            ><label
              >范围<input
                bind:value={draft.scope}
                placeholder="规范化工作区路径或 global"
              /></label
            >
          </div>
          <div class="columns">
            <label
              >状态<select bind:value={draft.status}
                >{#each Object.entries(statuses) as [v, label]}<option value={v}
                    >{label}</option
                  >{/each}</select
              ></label
            ><label
              >置信度<input
                type="number"
                min="0"
                max="1"
                step="0.05"
                bind:value={draft.confidence}
              /></label
            >
          </div>
          <div class="toolbar">
            <label
              ><input type="checkbox" bind:checked={draft.locked} /> 锁定此条，停止自动修改</label
            ><label
              ><input type="checkbox" bind:checked={draft.inference} /> 推断内容</label
            >
          </div>
          <details>
            <summary>关联、有效期与访问路径</summary>
            <label>范围依据<input bind:value={draft.scope_reason} /></label>
            <label
              >失效时间（RFC3339）<input
                value={draft.valid_until || ""}
                oninput={(e) => {
                  if (draft) draft.valid_until = e.currentTarget.value || null;
                }}
                placeholder="2026-12-01T00:00:00Z"
              /></label
            >
            <label
              >父记忆 ID<input
                value={draft.parent_id || ""}
                oninput={(e) => {
                  if (draft) draft.parent_id = e.currentTarget.value || null;
                }}
              /></label
            >
            <label
              >关联 ID（每行一个）<textarea rows="3" bind:value={relations}
              ></textarea></label
            >
            <label
              >访问路径 JSON（uri、disclosure、priority）<textarea
                rows="5"
                bind:value={paths}></textarea></label
            >
            <p>
              别名共享同一正文和子结构；priority 越大越优先召回，80
              以上为固定入口。
            </p>
          </details>
          <div class="toolbar">
            <button
              class="primary"
              disabled={busy || !connected || !draft.title.trim()}
              onclick={save}>保存</button
            >
            {#if current}<button
                disabled={busy}
                onclick={() =>
                  setRecordStatus(
                    current!,
                    current!.status === "archived" ||
                      current!.status === "deleted"
                      ? "active"
                      : "archived",
                  )}
                >{["archived", "deleted"].includes(current.status)
                  ? "恢复"
                  : "归档"}</button
              ><button
                disabled={busy || current.status === "deleted"}
                onclick={() => setRecordStatus(current!, "deleted")}
                >删除</button
              >{/if}
          </div>
          <details>
            <summary>来源证据与版本历史</summary>
            {#each snapshot?.evidence ?? [] as e}<article>
                <strong>{e.kind} · {e.created_at}</strong><small
                  >{e.id} {e.truncated ? "（已截断）" : ""}</small
                >
                <pre>{e.content}</pre>
              </article>{/each}
            {#each snapshot?.revisions ?? [] as rev}<article>
                <strong>v{rev.version} · {rev.actor} · {rev.reason}</strong>
                <p>{rev.record.content}</p>
                <button
                  disabled={busy || !current || rev.version === current.version}
                  onclick={() =>
                    run({
                      type: "restore_memory",
                      memory_id: rev.memory_id,
                      revision: rev.version,
                      expected_version: current!.version,
                    })}>恢复此版本</button
                >
              </article>{/each}
          </details>
        {:else}<p>选择一条记忆</p>{/if}
      </section>
    </div>
  {:else if tab === "changes"}
    {#each snapshot?.changes ?? [] as c}<article>
        <div class="toolbar">
          <strong>{c.after.title} · v{c.after.version}</strong><span
            >{c.actor} · {c.created_at}</span
          ><button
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
              )}>撤销此变化</button
          >
        </div>
        <p>{c.reason}</p>
        <div class="columns">
          <div>
            <small>变化前</small>
            <pre>{c.before?.content || "（新增）"}</pre>
            <span>{c.before?.status || ""}</span>
          </div>
          <div>
            <small>变化后</small>
            <pre>{c.after.content}</pre>
            <span>{statuses[c.after.status]}</span>
          </div>
        </div>
        <details>
          <summary>来源与完整变化</summary>
          <pre>{JSON.stringify(c, null, 2)}</pre>
        </details>
      </article>{:else}<p>暂无自动或用户变化。</p>{/each}
  {:else if tab === "recall"}
    <label
      >反馈说明（可选）<input
        bind:value={feedbackNote}
        placeholder="说明哪里错误或为何不适用"
      /></label
    >
    {#each snapshot?.usages ?? [] as u}<article>
        <strong
          >{u.packet.role} · 任务 {u.task_id.slice(0, 8)} · {u.created_at}</strong
        >
        <p>{u.packet.scope} · 约 {u.packet.estimated_tokens} tokens</p>
        {#each u.packet.items as item}<section class="recall-item">
            <strong
              >{item.title} · v{item.version} · {statuses[item.status]} · {item.confidence}</strong
            >
            <p>{item.content}</p>
            <small>{item.purpose} · {item.reason}</small>
            <div class="toolbar">
              {#each [["correct", "正确"], ["inapplicable", "不适用"], ["error", "内容错误"]] as [kind, label]}<button
                  disabled={busy || !connected}
                  onclick={() =>
                    run(
                      {
                        type: "memory_feedback",
                        usage_id: u.id,
                        memory_id: item.memory_id,
                        kind,
                        note: feedbackNote,
                      },
                      false,
                    )}>{label}</button
                >{/each}
            </div>
          </section>{:else}<p>此调用未使用长期记忆。</p>{/each}
        <details>
          <summary>排除原因（{u.excluded.length}）</summary
          >{#each u.excluded as e}<p>{e.memory_id}：{e.reason}</p>{/each}
        </details>
      </article>{:else}<p>
        角色调用后可在这里查看使用的记忆及排除原因。
      </p>{/each}
  {/if}
  <details>
    <summary>后台处理（{snapshot?.jobs.length ?? 0}）</summary
    >{#each snapshot?.jobs ?? [] as job}<article>
        <strong
          >{job.task_id.slice(0, 8)} · {job.status} · 尝试 {job.attempts}</strong
        >
        <p>{job.message} · {job.tokens_used} tokens</p>
        {#if job.status === "failed"}<button
            disabled={busy}
            onclick={() =>
              run({ type: "retry_memory_job", job_id: job.id }, false)}
            >重试</button
          >{/if}
      </article>{/each}
  </details>
</div>

<style>
  .memory-view {
    padding: 28px;
    max-width: 1400px;
    margin: auto;
    color: var(--text-primary, inherit);
  }
  header,
  .toolbar,
  nav {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  header {
    justify-content: space-between;
  }
  .status,
  small {
    opacity: 0.7;
  }
  nav {
    margin: 20px 0;
  }
  nav .active,
  .primary {
    background: var(--accent);
    color: var(--accent-text);
  }
  button {
    cursor: pointer;
  }
  button:disabled {
    cursor: default;
    opacity: 0.45;
  }
  button,
  input,
  select,
  textarea {
    font: inherit;
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 9px 12px;
    background: var(--surface-2, transparent);
    color: inherit;
  }
  input:not([type="checkbox"]),
  textarea,
  select {
    width: 100%;
    box-sizing: border-box;
  }
  textarea {
    resize: vertical;
  }
  .toolbar > input {
    flex: 1;
    min-width: 200px;
  }
  label {
    display: block;
    margin: 12px 0;
  }
  .toolbar label {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  input[type="checkbox"] {
    width: auto;
  }
  .library {
    display: grid;
    grid-template-columns: minmax(230px, 1fr) minmax(350px, 2fr);
    gap: 24px;
    margin: 20px 0;
  }
  .list {
    max-height: 900px;
    overflow: auto;
  }
  .list button {
    display: block;
    text-align: left;
    width: 100%;
    margin: 8px 0;
  }
  .list button.selected {
    border-color: var(--accent);
  }
  .list span,
  .list small {
    display: block;
    margin-top: 6px;
    word-break: break-all;
  }
  .columns {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 18px;
  }
  .editor {
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 20px;
  }
  article {
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 16px;
    margin: 14px 0;
  }
  article small {
    display: block;
    word-break: break-all;
  }
  pre {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    max-height: 350px;
    overflow: auto;
    font-size: 12px;
  }
  details {
    margin: 18px 0;
  }
  summary {
    cursor: pointer;
  }
  .notice {
    border-left: 3px solid #869cff;
    padding: 12px;
    background: #7386df15;
  }
  .recall-item {
    padding: 15px 0;
    border-top: 1px solid var(--border);
  }
  @media (max-width: 850px) {
    .library,
    .columns {
      grid-template-columns: 1fr;
    }
    .memory-view {
      padding: 16px;
    }
    .list {
      max-height: 300px;
    }
  }
</style>
