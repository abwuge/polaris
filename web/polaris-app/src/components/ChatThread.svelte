<script lang="ts">
  import ImagePreviews from "./ImagePreviews.svelte";
  import ArtifactAttachment from "./ArtifactAttachment.svelte";
  import { ClipboardImages } from "../lib/clipboard-images.svelte";
  import Markdown from "./Markdown.svelte";
  import { conversationTextParts, followConversationLink } from "../lib/conversation-link";
  import { tick } from "svelte";
  import {
    Send,
    X,
    Terminal,
    ChevronDown,
    ArrowDown,
    Compass,
    Layers,
    ShieldCheck,
    Users,
    Check,
    Clock,
    AlertCircle,
    Info,
    Copy,
    Reply,
    Megaphone,
    RotateCcw,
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
  import { memberLabel } from "../lib/chat";
  import { roleLabel as roleTypeLabel, agentStatusLabel } from "../lib/i18n";
  import { formatShortTime } from "../lib/format";

  let {
    session,
    messages,
    title,
    role = null,
    initialMessage = "",
    initialImages = [],
    result = "",
    failedTask = false,
    failure = "",
    retrying,
    retryError,
    onretry,
  }: {
    session: Session;
    messages: ChatMessage[];
    title: string;
    role?: AgentId | null;
    initialMessage?: string;
    initialImages?: ImageAttachment[];
    result?: string;
    failedTask?: boolean;
    failure?: string;
    retrying: boolean;
    retryError: string;
    onretry: () => Promise<void>;
  } = $props();

  $effect(() => {
    const id = session.sourceMessage;
    if (!id || !messages.some((message) => message.id === id)) return;
    void tick().then(() => {
      if (session.sourceMessage !== id) return;
      const target = document.getElementById(`chat-message-${id}`);
      if (!target) return;
      target.focus({ preventScroll: true });
      target.scrollIntoView({ block: "center" });
      session.sourceMessage = null;
    });
  });

  const agentNode = $derived<AgentNode | null>(
    role ? (session.agents.find((n) => n.id === role) ?? null) : null,
  );
  const roleName = (id: AgentId) => memberLabel(session.agents, id);
  const roleType = (id: AgentId) =>
    session.agents.find((n) => n.id === id)?.role ?? "executor";
  const taskRoles = $derived(session.agents.map((n) => n.id));

  let draft = $state("");
  const clipboard = new ClipboardImages();
  let draftQuote = $state<ChatQuote | null>(null);
  let composer: HTMLTextAreaElement;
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

  let dialog: HTMLDialogElement;
  let confirmInput: HTMLInputElement;
  let confirmation = $state("");
  let viewport: HTMLDivElement;
  let follow = $state(true);

  const targets = $derived(
    role
      ? [role]
      : broadcast
        ? taskRoles
        : recipients.length
          ? recipients
          : session.agents
              .filter((n) => n.role === "assistant" && n.parent_id === null)
              .map((n) => n.id),
  );

  const activity = $derived(
    role
      ? session.events
          .filter((e) => e.agent_id === role)
          .map((e) => e.kind)
          .filter((k) => k.type === "role_activity")
          .at(-1)
      : null,
  );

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

  function scrollToBottom(): void {
    follow = true;
    if (viewport) {
      viewport.scrollTo({ top: viewport.scrollHeight, behavior: "smooth" });
    }
  }

  function toggleRecipient(id: AgentId): void {
    broadcast = false;
    recipients = recipients.includes(id)
      ? recipients.filter((r) => r !== id)
      : [...recipients, id];
    if (recipients.length === taskRoles.length && taskRoles.length > 0) {
      recipients = [];
      broadcast = true;
    }
  }

  async function submit(confirmed = false): Promise<void> {
    if (session.updating || (!draft.trim() && !clipboard.images.length) || clipboard.reading || busy || resending) return;
    if (broadcast && !confirmed) {
      confirmation = "";
      dialog.showModal();
      await tick();
      confirmInput?.focus();
      return;
    }
    const trimmed = draft.trim();
    const message =
      failed &&
      failed.content === trimmed &&
      failed.broadcast === broadcast &&
      JSON.stringify(failed.images) === JSON.stringify(clipboard.images) &&
      JSON.stringify(failed.quote) === JSON.stringify(draftQuote) &&
      JSON.stringify(failed.recipients) === JSON.stringify(targets)
        ? failed
        : {
            id: crypto.randomUUID(),
            content: trimmed,
            recipients: [...targets],
            broadcast,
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
    if (!taskId || !session.connected || session.updating || busy || resending || resendAttempts[key]?.sent) return;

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

  function quoteMessage(button: HTMLButtonElement, source: ChatQuoteSource, text: string): void {
    const selection = window.getSelection();
    if (selection && !selection.isCollapsed && selection.rangeCount === 1) {
      const range = selection.getRangeAt(0);
      const content = button.closest("article")?.querySelectorAll("[data-quote-content]");
      const selected = selection.toString();
      if (selected.trim() && Array.from(content ?? []).some((element) =>
        element.contains(range.startContainer) && element.contains(range.endContainer),
      )) {
        text = selected;
      }
    }
    draftQuote = { source, text };
    selection?.removeAllRanges();
    composer?.focus();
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

{#snippet messageActions(id: string, text: string, source: ChatQuoteSource)}
  <div class="msg-actions">
    <button type="button" class="sm ghost" onclick={() => void copyText(id, text)}>
      {#if copiedId === id}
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
      onclick={(event) => quoteMessage(event.currentTarget, source, text)}
    >
      <Reply size={12} /> 回复
    </button>
  </div>
{/snippet}

{#snippet quotePreview(quote: ChatQuote)}
  <blockquote class="message-quote">{quote.text}</blockquote>
{/snippet}

<section class="chat-studio" aria-label={title}>
  <header class="chat-top">
    <div class="chat-top-left">
      <span class="chat-avatar" data-role={agentNode?.role ?? "group"}>
        {#if agentNode?.role === "assistant"}
          <Compass size={15} />
        {:else if agentNode?.role === "tech_director"}
          <Layers size={15} />
        {:else if agentNode?.role === "quality_gate"}
          <ShieldCheck size={15} />
        {:else if agentNode}
          <Terminal size={15} />
        {:else}
          <Users size={15} />
        {/if}
      </span>
      <div class="chat-title-group">
        <div class="chat-title-row">
          <h3>{title}</h3>
          {#if agentNode}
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
          {/if}
        </div>
        {#if activity?.type === "role_activity"}
          <span class="chat-subtitle">
            {#if activity.model}
              <code>{activity.model}</code> ·
            {/if}
            {activity.summary}
          </span>
        {/if}
      </div>
    </div>

    <div class="chat-top-right">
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
  </header>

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
            {#each (agentNode.verification?.criteria ?? []) as item}
              <li>{item}</li>
            {/each}
          </ul>
        </div>
      {/if}
      {#if (agentNode.verification?.checks.length ?? 0) > 0}
        <div class="brief-item">
          <span class="brief-label">检查命令</span>
          <div class="brief-checks">
            {#each (agentNode.verification?.checks ?? []) as cmd}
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
        <article class="msg from-user">
          <div class="msg-header"><strong class="msg-sender">你</strong></div>
          <div class="msg-bubble">
            {#if initialMessage}<p class="msg-text" data-quote-content>{initialMessage}</p>{/if}
            <ImagePreviews images={initialImages} />
          </div>
          {#if initialMessage}{@render messageActions("initial", initialMessage, { type: "goal" })}{/if}
        </article>
      {/if}

      {#each messages as message (message.id)}
        {@const isUser = message.sender.type === "user"}
        {@const senderRole =
          message.sender.type === "role" ? roleType(message.sender.role) : message.sender.type}
        <article
          class="msg"
          id={`chat-message-${message.id}`}
          tabindex="-1"
          class:from-user={isUser}
          class:is-tool={message.kind === "tool"}
          class:is-handoff={message.kind === "handoff"}
        >
          <div class="msg-header">
            {#if !isUser}
              <span class="msg-dot" data-role={senderRole}></span>
            {/if}
            <strong class="msg-sender">
              {#if message.sender.type === "conversation"}
                <span title={message.sender.role.task_id}>
                  来自对话 {message.sender.role.task_id.slice(0, 8)}
                </span>
              {:else}
                {message.sender.type === "user" ? "你" : roleName(message.sender.role)}
              {/if}
            </strong>
            {#if message.kind === "handoff"}
              <span class="kind-tag handoff">工作指令</span>
            {:else if message.kind === "tool"}
              <span class="kind-tag tool">工具调用</span>
            {/if}
            <time class="msg-time tabular" datetime={message.timestamp}>
              {formatShortTime(message.timestamp)}
            </time>
          </div>

          {#if message.kind === "tool"}
            <details class="tool-card">
              <summary class="tool-card-head">
                <span class="tool-card-left">
                  <Terminal size={13} />
                  <span class="tool-card-title" data-quote-content>
                    {message.content.split("\n")[0] || "工具输出"}
                  </span>
                </span>
                <span class="tool-card-chevron"><ChevronDown size={14} /></span>
              </summary>
              <div class="tool-card-body">
                <pre data-quote-content>{message.content}</pre>
              </div>
            </details>
          {:else}
            <div class="msg-bubble">
              {#if message.recipients.length > 0}
                <div class="msg-mentions">
                  {#each message.recipients as target}
                    <span class="mention-chip">@{roleName(target)}</span>
                  {/each}
                </div>
              {/if}
              {#if message.quote}
                {@render quotePreview(message.quote)}
              {/if}
              <div data-quote-content>
                {#if isUser}
                  {#if message.content}<p class="msg-text">{#each conversationTextParts(message.content, window.location) as part}{#if part.href}<a href={part.href} onclick={(event) => followConversationLink(event, part.href!)}>{part.text}</a>{:else}{part.text}{/if}{/each}</p>{/if}
                  <ImagePreviews images={message.images ?? []} />
                {:else}
                  <Markdown text={message.content} />
                  <ImagePreviews images={message.images ?? []} />
                {/if}
                {#each message.artifacts ?? [] as artifact (artifact.id)}
                  <ArtifactAttachment {session} taskId={message.task_id} {artifact} />
                {/each}
              </div>
            </div>
          {/if}

          {@render messageActions(message.id, message.content, { type: "message", message_id: message.id })}

          {#if message.deliveries.length > 0}
            <div class="msg-deliveries">
              {#each message.deliveries as d}
                {@const key = `${message.id}:${d.role}`}
                <span
                  class="delivery-chip"
                  class:delivered={d.status === "delivered"}
                  class:pending={d.status === "pending" || d.status === "processing" || d.status === "interrupted"}
                  class:failed={d.status === "failed"}
                >
                  {#if d.status === "delivered"}
                    <Check size={11} />
                  {:else if d.status === "pending" || d.status === "processing" || d.status === "interrupted"}
                    <Clock size={11} />
                  {:else}
                    <AlertCircle size={11} />
                  {/if}
                  <span>
                    {roleName(d.role)}
                    {#if d.status === "pending"}
                      · 等待接收
                    {:else if d.status === "processing"}
                      · 已读，处理中
                    {:else if d.status === "interrupted"}
                      · 已中断，继续时恢复
                    {:else if d.status === "delivered"}
                      · 已回复
                    {:else}
                      · {d.error || "回复失败"}
                    {/if}
                  </span>
                  {#if isUser && d.status === "failed" && (!role || role === d.role)}
                    {#if resendAttempts[key]?.sent}
                      <span class="resend-status" role="status">已重发</span>
                    {:else}
                      <button
                        type="button"
                        class="sm ghost resend-message"
                        aria-label={`重发给${roleName(d.role)}`}
                        disabled={!session.connected || session.updating || busy || !!resending}
                        onclick={() => void resend(message, d.role)}
                      >
                        <RotateCcw size={11} />
                        {resending === key ? "重发中…" : "重发"}
                      </button>
                    {/if}
                  {/if}
                </span>
                {#if resendError?.key === key}
                  <span class="delivery-chip failed" role="alert">重发失败 · {resendError.message}</span>
                {/if}
              {/each}
            </div>
          {/if}
        </article>
      {/each}

      {#if result}
        <article class="msg">
          <div class="msg-header"><strong class="msg-sender">助理</strong></div>
          <div class="msg-bubble" data-quote-content><Markdown text={result} /></div>
          {@render messageActions("result", result, { type: "result" })}
        </article>
      {/if}

      {#if failedTask}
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
              <button type="button" class="sm primary" disabled={retrying} onclick={onretry}>
                <RotateCcw size={13} /> {retrying ? "正在重试…" : "重试失败任务"}
              </button>
            {/if}
            <button type="button" class="sm" disabled={!!retrying}
              onclick={() => session.openSettings(session.connected ? "models" : "connection")}>
              {session.connected ? "模型设置" : "连接设置"}
            </button>
          </div>
          {#if retryError}
            <p role="alert">无法恢复任务：{retryError}</p>
          {/if}
        </section>
      {/if}

      {#if failed}
        <article class="msg from-user">
          <div class="msg-bubble failed-bubble">
            {#if failed.quote}{@render quotePreview(failed.quote)}{/if}
            {#if failed.content}<p class="msg-text">{failed.content}</p>{/if}
            <ImagePreviews images={failed.images} />
          </div>
          <div class="msg-deliveries">
            <span class="delivery-chip failed">
              <AlertCircle size={11} />
              发送失败 · {error} · 点击发送即可重试
            </span>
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

  <form
    class="chat-composer"
    onsubmit={(e) => {
      e.preventDefault();
      void submit();
    }}
  >
    {#if !role && taskRoles.length > 0}
      <div class="recipient-bar" aria-label="消息接收对象">
        {#each taskRoles as id}
          <button
            type="button"
            class="recipient-pill"
            class:selected={recipients.includes(id) && !broadcast}
            aria-pressed={recipients.includes(id) && !broadcast}
            onclick={() => toggleRecipient(id)}
          >
            @{roleName(id)}
          </button>
        {/each}
        <button
          type="button"
          class="recipient-pill broadcast-pill"
          class:selected={broadcast}
          aria-pressed={broadcast}
          onclick={() => {
            broadcast = !broadcast;
            recipients = [];
          }}
        >
          <Megaphone size={11} />
          @全体成员
        </button>
      </div>
    {/if}

    {#if draftQuote}
      <div class="draft-quote" aria-label="待发送的引用">
        {@render quotePreview(draftQuote)}
        <button type="button" class="sm ghost" aria-label="移除引用" disabled={busy} onclick={() => draftQuote = null}>
          <X size={14} />
        </button>
      </div>
    {/if}
    <ImagePreviews images={clipboard.images} remove={(index) => clipboard.remove(index)} disabled={busy} />
    {#if clipboard.error}<div role="alert">{clipboard.error}</div>{/if}
    {#if session.updating}<div role="status">Polaris 正在更新，暂时无法发送消息。</div>{/if}
    <div class="composer-box">
      <textarea
        aria-label="聊天消息"
        rows="2"
        bind:this={composer}
        bind:value={draft}
        onpaste={(event) => void clipboard.paste(event, busy)}
        placeholder={role
          ? `给 ${roleName(role)} 发送${failedTask ? "消息" : "补充指令或提问"}…`
          : failedTask ? "询问本次任务…" : "发送消息调整方向；未选择 @ 对象时默认发给助理…"}
        onkeydown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            void submit();
          }
        }}
      ></textarea>
      <div class="composer-bar">
        <span class="target-hint">
          发送给
          <strong>
            {broadcast
              ? "全体成员"
              : targets.length
                ? targets.map(roleName).join("、")
                : "助理"}
          </strong>
        </span>
        <div class="row-gap">
          <span class="kbd-hint">⌘↵</span>
          <button
            class="primary sm"
            disabled={!session.connected || session.updating || (!draft.trim() && !clipboard.images.length) || clipboard.reading || busy || !!resending}
            type="submit"
          >
            <Send size={13} />
            <span>{busy ? "发送中…" : "发送"}</span>
          </button>
        </div>
      </div>
    </div>
  </form>
</section>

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
      void submit(true);
    }}
  >
    <div class="modal-header">
      <div class="row-gap">
        <Megaphone size={16} />
        <h3>广播给全体成员</h3>
      </div>
      <button
        type="button"
        class="icon-btn"
        aria-label="取消广播"
        onclick={() => dialog.close()}
      >
        <X size={16} />
      </button>
    </div>
    <div class="modal-body">
      <p class="secondary">
        当前任务中的所有角色都会同时收到这条消息并据此调整行为。请输入
        <strong>YES</strong> 确认发送。
      </p>
      <div class="field">
        <label class="field-label" for="broadcast-confirm">确认文字</label>
        <input
          id="broadcast-confirm"
          bind:this={confirmInput}
          bind:value={confirmation}
          aria-label="输入 YES 确认广播"
          placeholder="输入 YES"
          autocomplete="off"
        />
      </div>
    </div>
    <div class="modal-footer">
      <button type="button" onclick={() => dialog.close()}>取消</button>
      <button class="primary" type="submit" disabled={confirmation !== "YES"}>
        确认发送
      </button>
    </div>
  </form>
</dialog>

<style>
  .draft-quote {
    display: flex;
    align-items: start;
    gap: 0.5rem;
    min-width: 0;
  }
  .draft-quote .message-quote { flex: 1; }
  .message-quote {
    margin: 0 0 0.35rem;
    border-inline-start: 2px solid currentColor;
    padding-inline-start: 0.6rem;
    max-height: 8em;
    overflow: auto;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
    font-size: 0.9em;
    opacity: 0.8;
  }

  .composer-bar > .row-gap { margin-inline-start: auto; }

  .chat-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-canvas);
  }

  .chat-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 12px 18px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .chat-top-left {
    display: flex;
    align-items: center;
    gap: 11px;
    min-width: 0;
  }

  .chat-avatar {
    width: 32px;
    height: 32px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    flex-shrink: 0;
    background: var(--accent-soft);
    color: var(--accent);
  }

  .chat-avatar[data-role="tech_director"] {
    background: var(--status-director-soft);
    color: var(--status-director);
  }

  .chat-avatar[data-role="quality_gate"] {
    background: var(--status-info-soft);
    color: var(--status-info);
  }

  .chat-avatar[data-role="executor"] {
    background: var(--status-running-soft);
    color: var(--status-running);
  }

  .chat-title-group {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .chat-title-row {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
  }

  .chat-title-row h3 {
    font-size: 14px;
    font-weight: 620;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
  }

  .chat-subtitle {
    font-size: 12px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .chat-top-right {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-shrink: 0;
  }

  .brief-active {
    background: var(--accent-soft) !important;
    color: var(--accent) !important;
  }


  /* Agent Brief Drawer */
  .agent-brief {
    padding: 12px 18px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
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

  /* Message Stream */
  .chat-body-wrap {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }

  .task-failure {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 8px;
    font-size: 13px;
    overflow-wrap: anywhere;
  }

  .task-failure > p {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--status-danger);
  }

  .chat-stream {
    flex: 1;
    overflow-y: auto;
    padding: 20px 22px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .msg {
    display: flex;
    flex-direction: column;
    gap: 5px;
    max-width: min(84%, 720px);
    align-self: flex-start;
    min-width: 0;
  }

  .msg.from-user {
    align-self: flex-end;
    align-items: flex-end;
  }

  .msg.is-tool {
    width: min(100%, 720px);
    max-width: min(94%, 760px);
  }

  .msg-header {
    display: flex;
    align-items: center;
    gap: 7px;
    font-size: 12px;
    padding: 0 2px;
  }

  .msg-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
  }

  .msg-dot[data-role="tech_director"] {
    background: var(--status-director);
  }

  .msg-dot[data-role="quality_gate"] {
    background: var(--status-info);
  }

  .msg-dot[data-role="executor"] {
    background: var(--status-running);
  }

  .msg-sender {
    font-weight: 600;
    color: var(--text-primary);
  }

  .kind-tag {
    font-size: 10.5px;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    font-weight: 550;
  }

  .kind-tag.handoff {
    background: var(--status-director-soft);
    color: var(--status-director);
  }

  .kind-tag.tool {
    background: var(--status-info-soft);
    color: var(--status-info);
  }

  .msg-time {
    font-size: 11px;
    color: var(--text-muted);
  }

  .msg-bubble {
    padding: 11px 15px;
    border-radius: 4px 14px 14px 14px;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
    overflow-wrap: anywhere;
  }

  .msg.from-user .msg-bubble {
    border-radius: 14px 4px 14px 14px;
    background: color-mix(in srgb, var(--accent) 13%, var(--bg-surface));
    border-color: var(--accent-border);
  }

  .msg.is-handoff .msg-bubble {
    border-left: 3px solid var(--status-director);
  }

  .failed-bubble {
    border-color: color-mix(in srgb, var(--status-danger) 55%, transparent) !important;
  }

  .msg-mentions {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    margin-bottom: 6px;
  }

  .mention-chip {
    font-size: 11.5px;
    font-weight: 550;
    color: var(--accent);
    background: var(--accent-soft);
    padding: 1px 7px;
    border-radius: var(--radius-pill);
  }

  .msg-text {
    white-space: pre-wrap;
    font-size: 13.5px;
    line-height: 1.65;
    color: var(--text-primary);
  }

  /* Tool Accordion Card */
  .tool-card {
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    overflow: hidden;
    width: 100%;
  }

  .tool-card-head {
    list-style: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 12px;
    cursor: pointer;
    user-select: none;
    color: var(--text-secondary);
    transition: background 0.14s ease;
  }

  .tool-card-head::-webkit-details-marker {
    display: none;
  }

  .tool-card-head:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .tool-card-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .tool-card-title {
    font-family: var(--font-mono);
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .tool-card-chevron {
    display: flex;
    flex-shrink: 0;
    transition: transform 0.16s ease;
  }

  .tool-card[open] .tool-card-chevron {
    transform: rotate(180deg);
  }

  .tool-card-body {
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-code);
    padding: 8px 12px 12px;
  }

  .msg-actions {
    display: flex;
    gap: 4px;
  }

  .tool-card-body pre {
    max-height: 320px;
    overflow-y: auto;
    font-size: 12px;
    line-height: 1.6;
  }

  /* Deliveries */
  .msg-deliveries {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding: 0 2px;
  }

  .delivery-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .delivery-chip.delivered {
    color: var(--status-success);
  }

  .delivery-chip.failed {
    color: var(--status-danger);
  }

  .resend-message,
  .resend-status {
    white-space: nowrap;
  }

  /* Empty State */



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

  /* Composer */
  .chat-composer {
    padding: 12px 18px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    display: flex;
    flex-direction: column;
    gap: 9px;
    flex-shrink: 0;
  }

  .recipient-bar {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }

  .recipient-pill {
    padding: 3px 9px;
    font-size: 11.5px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
  }

  .recipient-pill.selected {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--accent);
  }

  .recipient-pill.broadcast-pill.selected {
    background: var(--status-warn-soft);
    border-color: color-mix(in srgb, var(--status-warn) 40%, transparent);
    color: var(--status-warn);
  }

  .composer-box {
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-input);
    overflow: hidden;
    transition: border-color 0.15s ease, box-shadow 0.15s ease;
  }

  .composer-box:focus-within {
    border-color: var(--accent-border);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }

  .composer-box textarea {
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 10px 12px 6px !important;
    font-size: 13.5px;
    min-height: 54px;
    max-height: 160px;
    resize: none;
  }

  .composer-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 10px 8px 12px;
  }

  .target-hint {
    font-size: 11.5px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .target-hint strong {
    color: var(--text-secondary);
    font-weight: 600;
  }

  .kbd-hint {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-muted);
  }

  @media (max-width: 600px) {
    .chat-stream {
      padding: 14px 12px;
    }
    .msg {
      max-width: 94%;
    }
    .chat-top,
    .chat-composer {
      padding-left: 12px;
      padding-right: 12px;
    }
    .kbd-hint {
      display: none;
    }
  }
</style>
