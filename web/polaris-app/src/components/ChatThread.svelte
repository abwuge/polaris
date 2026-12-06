<script lang="ts">
  import { tick } from "svelte";
  import {
    ArrowDown,
    AlertCircle,
    Info,
    Copy,
    Check,
    Reply,
    RotateCcw,
    Compass,
    Lock,
  } from "@lucide/svelte";
  import type {
    AgentId,
    AgentNode,
    ChatMessage,
    ChatQuote,
    ChatQuoteSource,
    ImageAttachment,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { buildTimeline, memberLabel, senderLabel } from "../lib/chat";
  import { agentStatusLabel, roleLabel as roleTypeLabel } from "../lib/i18n";
  import { ClipboardImages } from "../lib/clipboard-images.svelte";
  import ImagePreviews from "./ImagePreviews.svelte";
  import Markdown from "./Markdown.svelte";
  import ToolStepGroup from "./ToolStepGroup.svelte";
  import ChatMessageRow from "./ChatMessageRow.svelte";
  import ChatComposer from "./ChatComposer.svelte";

  let {
    session,
    messages,
    title,
    mode = "assistant",
    role = null,
    initialMessage = "",
    initialImages = [],
    result = "",
    failedTask = false,
    failure = "",
    retrying,
    retryError,
    onretry,
    onselectAgent,
  }: {
    session: Session;
    messages: ChatMessage[];
    title: string;
    mode?: "assistant" | "group" | "dm";
    role?: AgentId | null;
    initialMessage?: string;
    initialImages?: ImageAttachment[];
    result?: string;
    failedTask?: boolean;
    failure?: string;
    retrying: boolean;
    retryError: string;
    onretry: () => Promise<void>;
    onselectAgent?: (id: AgentId) => void;
  } = $props();

  const agentNode = $derived<AgentNode | null>(
    role ? (session.agents.find((n) => n.id === role) ?? null) : null,
  );
  const taskRoles = $derived(session.agents.map((n) => n.id));
  const timeline = $derived(buildTimeline(messages));

  let draft = $state("");
  const clipboard = new ClipboardImages();
  let draftQuote = $state<ChatQuote | null>(null);
  let composerRef = $state<ChatComposer>();
  let recipients = $state<AgentId[]>([]);
  let broadcast = $state(false);
  let busy = $state(false);
  let error = $state("");
  let failed = $state<{
    id: string;
    content: string;
    recipients: AgentId[];
    broadcast: boolean;
    quote: ChatQuote | null;
    images: ImageAttachment[];
  } | null>(null);
  let resending = $state("");
  let resendAttempts = $state<Record<string, { id: string; sent: boolean }>>({});
  let resendError = $state<{ key: string; message: string } | null>(null);
  let showBrief = $state(false);
  let copiedId = $state("");
  let viewport: HTMLDivElement;
  let follow = $state(true);

  const targets = $derived(
    mode === "dm" && role
      ? [role]
      : mode === "assistant"
        ? role
          ? [role]
          : []
        : broadcast
          ? taskRoles
          : recipients.length
            ? recipients
            : session.agents
                .filter((n) => n.role === "assistant" && n.parent_id === null)
                .map((n) => n.id),
  );

  $effect(() => {
    const id = session.sourceMessage;
    if (!id || !messages.some((message) => message.id === id)) return;
    void tick().then(() => {
      if (session.sourceMessage !== id) return;
      const target = document.getElementById(`chat-message-${id}`);
      if (!target) return;
      target.focus({ preventScroll: true });
      target.scrollIntoView({ block: "center" });
      flashElement(target);
      session.sourceMessage = null;
    });
  });

  $effect(() => {
    initialMessage;
    initialImages;
    messages.length;
    result;
    failedTask;
    failure;
    retryError;
    if (follow) {
      void tick().then(() => {
        if (viewport) viewport.scrollTop = viewport.scrollHeight;
      });
    }
  });

  function flashElement(el: HTMLElement): void {
    el.classList.remove("msg-flash");
    void el.offsetWidth;
    el.classList.add("msg-flash");
  }

  function scrollToBottom(): void {
    follow = true;
    if (viewport) {
      viewport.scrollTo({ top: viewport.scrollHeight, behavior: "smooth" });
    }
  }

  function resolveQuoteSender(source: ChatQuoteSource): string {
    if (source.type === "goal") return "你";
    if (source.type === "result") return "助理";
    const found = session.messages.find((m) => m.id === source.message_id);
    return found ? senderLabel(found.sender, session.agents) : "";
  }

  function jumpToQuote(source: ChatQuoteSource): void {
    const domId =
      source.type === "goal"
        ? "chat-message-goal"
        : source.type === "result"
          ? "chat-message-result"
          : `chat-message-${source.message_id}`;
    const el = document.getElementById(domId);
    if (!el) return;
    el.scrollIntoView({ behavior: "smooth", block: "center" });
    flashElement(el);
  }

  async function submit(confirmed = false): Promise<void> {
    if (
      session.updating ||
      (!draft.trim() && !clipboard.images.length) ||
      clipboard.reading ||
      busy ||
      resending
    ) {
      return;
    }
    const trimmed = draft.trim();
    const isBroadcast = mode === "group" && broadcast;
    const message =
      failed &&
      failed.content === trimmed &&
      failed.broadcast === isBroadcast &&
      JSON.stringify(failed.images) === JSON.stringify(clipboard.images) &&
      JSON.stringify(failed.quote) === JSON.stringify(draftQuote) &&
      JSON.stringify(failed.recipients) === JSON.stringify(targets)
        ? failed
        : {
            id: crypto.randomUUID(),
            content: trimmed,
            recipients: [...targets],
            broadcast: isBroadcast,
            quote: draftQuote,
            images: [...clipboard.images],
          };
    busy = true;
    error = "";
    try {
      await session.request({
        type: "send_message",
        task_id: session.selected!,
        message_id: message.id,
        content: message.content,
        recipients: message.recipients,
        broadcast: message.broadcast,
        confirmation: confirmed ? "YES" : null,
        ...(message.quote ? { quote: message.quote } : {}),
        ...(message.images?.length ? { images: message.images } : {}),
      });
      draft = "";
      clipboard.clear();
      draftQuote = null;
      failed = null;
      recipients = [];
      broadcast = false;
      follow = true;
      void session.refreshTaskChat(session.selected!);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
      failed = message;
    } finally {
      busy = false;
    }
  }

  async function resend(message: ChatMessage, recipient: AgentId): Promise<void> {
    const taskId = session.selected;
    const key = `${message.id}:${recipient}`;
    if (
      !taskId ||
      !session.connected ||
      session.updating ||
      busy ||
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
        task_id: taskId,
        message_id: id,
        content: message.content,
        recipients: [recipient],
        broadcast: false,
        confirmation: null,
        ...(message.quote ? { quote: message.quote } : {}),
        ...(message.images?.length ? { images: message.images } : {}),
      });
      resendAttempts[key] = { id, sent: true };
      follow = true;
      void session.refreshTaskChat(taskId);
    } catch (e) {
      resendError = { key, message: e instanceof Error ? e.message : String(e) };
    } finally {
      resending = "";
    }
  }

  function quoteMessage(
    button: HTMLButtonElement,
    source: ChatQuoteSource,
    text: string,
  ): void {
    const selection = window.getSelection();
    if (selection && !selection.isCollapsed && selection.rangeCount === 1) {
      const range = selection.getRangeAt(0);
      const content = button
        .closest("article")
        ?.querySelectorAll("[data-quote-content]");
      const selected = selection.toString();
      if (
        selected.trim() &&
        Array.from(content ?? []).some(
          (element) =>
            element.contains(range.startContainer) &&
            element.contains(range.endContainer),
        )
      ) {
        text = selected;
      }
    }
    draftQuote = { source, text };
    selection?.removeAllRanges();
    composerRef?.focus();
  }

  async function copyText(id: string, text: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(text);
      copiedId = id;
      window.setTimeout(() => {
        if (copiedId === id) copiedId = "";
      }, 1500);
    } catch {
      // Clipboard may be unavailable in restricted contexts.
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

<section class="chat-studio" aria-label={title}>
  {#if mode === "dm" && agentNode}
    <div class="dm-strip">
      <div class="dm-strip-left">
        <Lock size={12} />
        <strong>{memberLabel(session.agents, agentNode.id)}</strong>
        <span class="pill sm-pill">{roleTypeLabel(agentNode.role)}</span>
        <span
          class="pill sm-pill"
          class:running={agentNode.status === "running"}
          class:succeeded={agentNode.status === "succeeded"}
          class:failed={agentNode.status === "failed"}
          class:waiting={agentNode.status === "waiting"}
        >
          {agentStatusLabel(agentNode.status)}
        </span>
      </div>
      {#if hasBrief}
        <button
          type="button"
          class="sm ghost"
          class:brief-active={showBrief}
          onclick={() => (showBrief = !showBrief)}
        >
          <Info size={13} />
          <span>职责与结果</span>
        </button>
      {/if}
    </div>
  {/if}

  {#if showBrief && agentNode}
    <div class="agent-brief">
      {#if agentNode.instruction}
        <div class="brief-item">
          <span class="brief-label">分配指令</span>
          <Markdown text={agentNode.instruction} />
        </div>
      {/if}
      {#if (agentNode.verification?.criteria.length ?? 0) > 0}
        <div class="brief-item">
          <span class="brief-label">验收标准</span>
          <ul>
            {#each agentNode.verification?.criteria ?? [] as item}
              <li>{item}</li>
            {/each}
          </ul>
        </div>
      {/if}
      {#if (agentNode.verification?.checks.length ?? 0) > 0}
        <div class="brief-item">
          <span class="brief-label">检查命令</span>
          <div class="brief-checks">
            {#each agentNode.verification?.checks ?? [] as cmd}
              <code>{cmd}</code>
            {/each}
          </div>
        </div>
      {/if}
      {#if agentNode.result}
        <div class="brief-item">
          <span class="brief-label">执行结果</span>
          <Markdown text={agentNode.result} />
        </div>
      {/if}
    </div>
  {/if}

  <div class="chat-body-wrap">
    <div
      class="chat-stream"
      bind:this={viewport}
      onscroll={() => {
        if (!viewport) return;
        follow =
          viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight < 90;
      }}
    >
      {#if initialMessage || initialImages.length}
        <article class="msg static-msg from-user" id="chat-message-goal" tabindex="-1">
          {#if initialMessage}
            <div class="msg-hover-actions">
              <button
                type="button"
                class="sm ghost"
                onclick={() => void copyText("initial", initialMessage)}
              >
                {#if copiedId === "initial"}
                  <Check size={12} /> 已复制
                {:else}
                  <Copy size={12} /> 复制
                {/if}
              </button>
              <button
                type="button"
                class="sm ghost"
                disabled={busy}
                onmousedown={(event) => event.preventDefault()}
                onclick={(event) =>
                  quoteMessage(event.currentTarget, { type: "goal" }, initialMessage)}
              >
                <Reply size={12} /> 回复
              </button>
            </div>
          {/if}
          <div class="msg-gutter">
            <span class="msg-avatar" data-role="user">你</span>
          </div>
          <div class="msg-main">
            <div class="msg-header">
              <strong class="msg-sender">你</strong>
              <span class="meta-tag">任务目标</span>
            </div>
            <div class="msg-content">
              {#if initialMessage}
                <p class="msg-text" data-quote-content>{initialMessage}</p>
              {/if}
              <ImagePreviews images={initialImages} />
            </div>
          </div>
        </article>
      {/if}

      {#each timeline as item (item.id)}
        {#if item.type === "date"}
          <div class="date-divider"><span>{item.label}</span></div>
        {:else if item.type === "tool_group"}
          <ToolStepGroup
            messages={item.messages}
            {copiedId}
            {busy}
            oncopy={(id, text) => void copyText(id, text)}
            onquote={quoteMessage}
          />
        {:else}
          <ChatMessageRow
            {session}
            message={item.message}
            {mode}
            {role}
            grouped={item.grouped}
            {copiedId}
            {busy}
            {resending}
            {resendAttempts}
            {resendError}
            {resolveQuoteSender}
            oncopy={(id, text) => void copyText(id, text)}
            onquote={quoteMessage}
            onresend={(msg, rec) => void resend(msg, rec)}
            onjumpQuote={jumpToQuote}
            {onselectAgent}
          />
        {/if}
      {/each}

      {#if result}
        <article class="msg static-msg" id="chat-message-result" tabindex="-1">
          <div class="msg-hover-actions">
            <button
              type="button"
              class="sm ghost"
              onclick={() => void copyText("result", result)}
            >
              {#if copiedId === "result"}
                <Check size={12} /> 已复制
              {:else}
                <Copy size={12} /> 复制
              {/if}
            </button>
            <button
              type="button"
              class="sm ghost"
              disabled={busy}
              onmousedown={(event) => event.preventDefault()}
              onclick={(event) =>
                quoteMessage(event.currentTarget, { type: "result" }, result)}
            >
              <Reply size={12} /> 回复
            </button>
          </div>
          <div class="msg-gutter">
            <span class="msg-avatar" data-role="assistant"><Compass size={15} /></span>
          </div>
          <div class="msg-main">
            <div class="msg-header">
              <strong class="msg-sender">助理</strong>
              <span class="meta-tag delivery">已交付</span>
            </div>
            <div class="msg-content delivery-box" data-quote-content>
              <Markdown text={result} />
            </div>
          </div>
        </article>
      {/if}

      {#if failedTask}
        <div class="failure-wrap">
          <section class="task-failure">
            <p role="status"><AlertCircle size={14} /> 任务未完成</p>
            {#if failure}
              <details>
                <summary>错误详情</summary>
                <p>{failure}</p>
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
                  {retrying ? "正在重试…" : "重试失败任务"}
                </button>
              {/if}
              <button
                type="button"
                class="sm"
                disabled={!!retrying}
                onclick={() =>
                  session.openSettings(session.connected ? "models" : "connection")}
              >
                {session.connected ? "模型设置" : "连接设置"}
              </button>
            </div>
            {#if retryError}
              <p role="alert">无法恢复任务：{retryError}</p>
            {/if}
          </section>
        </div>
      {/if}

      {#if failed}
        <article class="msg static-msg from-user failed-row">
          <div class="msg-gutter">
            <span class="msg-avatar" data-role="user">你</span>
          </div>
          <div class="msg-main">
            <div class="msg-header">
              <strong class="msg-sender">你</strong>
            </div>
            <div class="msg-content failed-box">
              {#if failed.quote}
                <blockquote class="inline-quote">{failed.quote.text}</blockquote>
              {/if}
              {#if failed.content}<p class="msg-text">{failed.content}</p>{/if}
              <ImagePreviews images={failed.images} />
            </div>
            <div class="failed-hint">
              <AlertCircle size={11} />
              <span>发送失败 · {error} · 点击发送即可重试</span>
            </div>
          </div>
        </article>
      {/if}
    </div>

    {#if !follow && messages.length > 3}
      <button
        type="button"
        class="jump-bottom"
        onclick={scrollToBottom}
        aria-label="滚动到最新消息"
      >
        <ArrowDown size={13} />
        <span>最新消息</span>
      </button>
    {/if}
  </div>

  <ChatComposer
    bind:this={composerRef}
    {session}
    {mode}
    {role}
    {failedTask}
    {busy}
    {resending}
    bind:draft
    bind:draftQuote
    quoteSender={draftQuote ? resolveQuoteSender(draftQuote.source) : ""}
    bind:recipients
    bind:broadcast
    {clipboard}
    onsubmit={submit}
  />
</section>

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
    padding: 7px 20px;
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
    flex-wrap: wrap;
  }

  .dm-strip-left strong {
    color: var(--text-primary);
    font-weight: 600;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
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
    flex-direction: column;
  }

  .chat-stream {
    flex: 1;
    overflow-y: auto;
    padding: 14px 0 22px;
    display: flex;
    flex-direction: column;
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

  .static-msg .msg-hover-actions {
    position: absolute;
    top: -11px;
    right: 24px;
    display: none;
    align-items: center;
    gap: 2px;
    padding: 2px 3px;
    border-radius: 8px;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
    z-index: 6;
  }

  .static-msg:hover .msg-hover-actions,
  .static-msg:focus-within .msg-hover-actions {
    display: inline-flex;
  }

  @media (hover: none) {
    .static-msg .msg-hover-actions {
      position: static;
      display: inline-flex;
      grid-column: 2;
      justify-self: start;
      order: 10;
      margin-top: 4px;
      border: 0;
      box-shadow: none;
      background: transparent;
      padding: 0;
    }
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

  .static-msg .msg-header {
    display: flex;
    align-items: baseline;
    gap: 7px;
  }

  .static-msg .msg-sender {
    font-size: 13.5px;
    font-weight: 620;
    color: var(--text-primary);
  }

  .static-msg .meta-tag {
    font-size: 10.5px;
    font-weight: 550;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    color: var(--text-muted);
    border: 1px solid var(--border-subtle);
  }

  .static-msg .meta-tag.delivery {
    background: var(--status-success-soft);
    color: var(--status-success);
    border-color: color-mix(in srgb, var(--status-success) 26%, transparent);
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
    border: 1px solid var(--border);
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

  .failed-hint {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: 11.5px;
    color: var(--status-danger);
    margin-top: 2px;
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
    left: 50%;
    transform: translateX(-50%);
    padding: 6px 12px;
    border-radius: var(--radius-pill);
    background: var(--bg-glass);
    backdrop-filter: blur(10px);
    box-shadow: var(--shadow-md);
    font-size: 12px;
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
    .date-divider {
      padding: 8px 12px 4px;
    }
  }
</style>
