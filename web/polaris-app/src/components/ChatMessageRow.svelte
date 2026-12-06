<script lang="ts">
  import {
    Compass,
    Layers,
    ShieldCheck,
    Terminal,
    Link,
    Copy,
    Check,
    Reply,
    Clock,
    AlertCircle,
    RotateCcw,
    ArrowRight,
    CheckCircle2,
  } from "@lucide/svelte";
  import type {
    AgentId,
    AgentNode,
    ChatMessage,
    ChatQuote,
    ChatQuoteSource,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { memberLabel, senderLabel } from "../lib/chat";
  import { agentStatusLabel } from "../lib/i18n";
  import { formatShortTime } from "../lib/format";
  import { conversationTextParts, followConversationLink } from "../lib/conversation-link";
  import Markdown from "./Markdown.svelte";
  import ImagePreviews from "./ImagePreviews.svelte";
  import ArtifactAttachment from "./ArtifactAttachment.svelte";

  let {
    session,
    message,
    mode,
    role = null,
    grouped = false,
    copiedId = "",
    busy = false,
    resending = "",
    resendAttempts = {},
    resendError = null,
    resolveQuoteSender,
    oncopy,
    onquote,
    onresend,
    onjumpQuote,
    onselectAgent,
  }: {
    session: Session;
    message: ChatMessage;
    mode: "assistant" | "group" | "dm";
    role?: AgentId | null;
    grouped?: boolean;
    copiedId?: string;
    busy?: boolean;
    resending?: string;
    resendAttempts?: Record<string, { id: string; sent: boolean }>;
    resendError?: { key: string; message: string } | null;
    resolveQuoteSender: (source: ChatQuoteSource) => string;
    oncopy: (id: string, text: string) => void;
    onquote: (button: HTMLButtonElement, source: ChatQuoteSource, text: string) => void;
    onresend: (message: ChatMessage, recipient: AgentId) => void;
    onjumpQuote: (source: ChatQuoteSource) => void;
    onselectAgent?: (id: AgentId) => void;
  } = $props();

  const isUser = $derived(message.sender.type === "user");
  const senderRole = $derived.by(() => {
    const sender = message.sender;
    if (sender.type === "role") {
      return session.agents.find((n) => n.id === sender.role)?.role ?? "executor";
    }
    return sender.type;
  });
  const name = $derived(senderLabel(message.sender, session.agents));
  const roleName = (id: AgentId) => memberLabel(session.agents, id);

  const isCompactDelegation = $derived(
    mode === "assistant" &&
      message.kind === "handoff" &&
      message.recipients.length === 1 &&
      Boolean(role && message.sender.type === "role" && message.sender.role === role),
  );

  const delegationTarget = $derived<AgentNode | null>(
    isCompactDelegation
      ? (session.agents.find((n) => n.id === message.recipients[0]) ?? null)
      : null,
  );

  const deliveries = $derived(message.deliveries);
  const failedDeliveries = $derived(deliveries.filter((d) => d.status === "failed"));
  const deliveredCount = $derived(deliveries.filter((d) => d.status === "delivered").length);
  const useCompactSummary = $derived(deliveries.length > 2 && failedDeliveries.length === 0);
</script>

{#snippet quoteBlock(quote: ChatQuote)}
  {@const quoteSender = resolveQuoteSender(quote.source)}
  <button
    type="button"
    class="quote-jump"
    onclick={() => onjumpQuote(quote.source)}
    title="点击定位原消息"
  >
    {#if quoteSender}
      <span class="quote-sender">{quoteSender}</span>
    {/if}
    <blockquote class="message-quote">{quote.text}</blockquote>
  </button>
{/snippet}

{#if isCompactDelegation && delegationTarget}
  <div class="delegation-wrap">
    <article
      class="msg is-handoff delegation-article"
      id={`chat-message-${message.id}`}
      tabindex="-1"
    >
      <div class="msg-hover-actions">
        <button
          type="button"
          class="sm ghost"
          onclick={() => oncopy(message.id, message.content)}
        >
          {#if copiedId === message.id}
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
            onquote(
              event.currentTarget,
              { type: "message", message_id: message.id },
              message.content,
            )}
        >
          <Reply size={12} /> 回复
        </button>
      </div>

      <button
        type="button"
        class="delegation-bar"
        onclick={() => onselectAgent?.(delegationTarget.id)}
      >
        <span class="delegation-left">
          <span
            class="status-dot"
            class:running={delegationTarget.status === "running"}
            class:succeeded={delegationTarget.status === "succeeded"}
            class:failed={delegationTarget.status === "failed"}
            class:waiting={delegationTarget.status === "waiting"}
          ></span>
          <strong class="delegation-title">委派给 {roleName(delegationTarget.id)}</strong>
          <span class="delegation-preview" data-quote-content>{message.content}</span>
        </span>
        <span class="delegation-right">
          <span>{agentStatusLabel(delegationTarget.status)}</span>
          <ArrowRight size={12} />
        </span>
      </button>
    </article>
  </div>
{:else}
  <article
    class="msg"
    id={`chat-message-${message.id}`}
    tabindex="-1"
    class:from-user={isUser}
    class:grouped
    class:is-handoff={message.kind === "handoff"}
    class:is-delivery={message.kind === "delivery"}
  >
    <div class="msg-hover-actions">
      <button
        type="button"
        class="sm ghost"
        onclick={() => oncopy(message.id, message.content)}
      >
        {#if copiedId === message.id}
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
          onquote(
            event.currentTarget,
            { type: "message", message_id: message.id },
            message.content,
          )}
      >
        <Reply size={12} /> 回复
      </button>
    </div>

    <div class="msg-gutter">
      {#if grouped}
        <time class="gutter-time tabular" datetime={message.timestamp}>
          {formatShortTime(message.timestamp)}
        </time>
      {:else}
        <span class="msg-avatar" data-role={senderRole}>
          {#if isUser}
            你
          {:else if senderRole === "assistant"}
            <Compass size={15} />
          {:else if senderRole === "tech_director"}
            <Layers size={14} />
          {:else if senderRole === "quality_gate"}
            <ShieldCheck size={14} />
          {:else if senderRole === "conversation"}
            <Link size={14} />
          {:else}
            <Terminal size={14} />
          {/if}
        </span>
      {/if}
    </div>

    <div class="msg-main">
      {#if !grouped}
        <div class="msg-header">
          <strong class="msg-sender">
            {#if message.sender.type === "conversation"}
              <span title={message.sender.role.task_id}>{name}</span>
            {:else}
              {name}
            {/if}
          </strong>
          {#if message.private}
            <span class="meta-tag">私聊</span>
          {/if}
          {#if message.kind === "handoff"}
            <span class="meta-tag handoff">工作指令</span>
          {:else if message.kind === "delivery"}
            <span class="meta-tag delivery"><CheckCircle2 size={10} /> 已交付</span>
          {/if}
          <time class="msg-time tabular" datetime={message.timestamp}>
            {formatShortTime(message.timestamp)}
          </time>
        </div>
      {/if}

      {#if message.kind === "handoff"}
        <div class="handoff-card">
          {#if message.recipients.length > 0}
            <div class="handoff-head">
              <div class="handoff-targets">
                {#each message.recipients as target}
                  <button
                    type="button"
                    class="mention-chip interactive"
                    onclick={() => onselectAgent?.(target)}
                  >
                    @{roleName(target)}
                  </button>
                {/each}
              </div>
              {#if message.recipients.length === 1 && onselectAgent}
                <button
                  type="button"
                  class="sm ghost handoff-open"
                  onclick={() => onselectAgent?.(message.recipients[0])}
                >
                  查看成员 <ArrowRight size={11} />
                </button>
              {/if}
            </div>
          {/if}
          {#if message.quote}
            {@render quoteBlock(message.quote)}
          {/if}
          <div class="msg-content" data-quote-content>
            <Markdown text={message.content} />
          </div>
        </div>
      {:else}
        <div class="msg-body" class:delivery-box={message.kind === "delivery"}>
          {#if message.recipients.length > 0 && mode === "group"}
            <div class="msg-mentions">
              {#each message.recipients as target}
                <button
                  type="button"
                  class="mention-chip interactive"
                  onclick={() => onselectAgent?.(target)}
                >
                  @{roleName(target)}
                </button>
              {/each}
            </div>
          {/if}
          {#if message.quote}
            {@render quoteBlock(message.quote)}
          {/if}
          <div class="msg-content" data-quote-content>
            {#if isUser}
              {#if message.content}
                <p class="msg-text">
                  {#each conversationTextParts(message.content, window.location) as part}
                    {#if part.href}
                      <a
                        href={part.href}
                        onclick={(event) => followConversationLink(event, part.href!)}
                      >
                        {part.text}
                      </a>
                    {:else}
                      {part.text}
                    {/if}
                  {/each}
                </p>
              {/if}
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

      {#if deliveries.length > 0}
        <div class="msg-deliveries">
          {#if useCompactSummary}
            <details class="delivery-summary">
              <summary class="delivery-chip" class:delivered={deliveredCount === deliveries.length}>
                {#if deliveredCount === deliveries.length}
                  <Check size={11} />
                {:else}
                  <Clock size={11} />
                {/if}
                <span>{deliveredCount}/{deliveries.length} 已回复</span>
              </summary>
              <div class="delivery-detail-list">
                {#each deliveries as d}
                  <span
                    class="delivery-chip"
                    class:delivered={d.status === "delivered"}
                    class:pending={d.status === "pending" ||
                      d.status === "processing" ||
                      d.status === "interrupted"}
                  >
                    {roleName(d.role)}
                    {#if d.status === "pending"}
                      · 等待接收
                    {:else if d.status === "processing"}
                      · 已读，处理中
                    {:else if d.status === "interrupted"}
                      · 已中断，继续时恢复
                    {:else}
                      · 已回复
                    {/if}
                  </span>
                {/each}
              </div>
            </details>
          {:else}
            {#each deliveries as d}
              {@const key = `${message.id}:${d.role}`}
              <span
                class="delivery-chip"
                class:delivered={d.status === "delivered"}
                class:pending={d.status === "pending" ||
                  d.status === "processing" ||
                  d.status === "interrupted"}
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
                {#if isUser && d.status === "failed" && (!role || mode === "group" || role === d.role)}
                  {#if resendAttempts[key]?.sent}
                    <span class="resend-status" role="status">已重发</span>
                  {:else}
                    <button
                      type="button"
                      class="sm ghost resend-message"
                      aria-label={`重发给${roleName(d.role)}`}
                      disabled={!session.connected || session.updating || busy || !!resending}
                      onclick={() => onresend(message, d.role)}
                    >
                      <RotateCcw size={11} />
                      {resending === key ? "重发中…" : "重发"}
                    </button>
                  {/if}
                {/if}
              </span>
              {#if resendError?.key === key}
                <span class="delivery-chip failed" role="alert">
                  重发失败 · {resendError.message}
                </span>
              {/if}
            {/each}
          {/if}
        </div>
      {/if}
    </div>
  </article>
{/if}

<style>
  .msg {
    position: relative;
    display: grid;
    grid-template-columns: 34px minmax(0, 1fr);
    gap: 12px;
    padding: 8px 24px;
    transition: background 0.12s ease;
  }

  .msg.grouped {
    padding-top: 2px;
    padding-bottom: 4px;
  }

  .msg.from-user {
    background: var(--msg-user-bg);
  }

  .msg:hover {
    background: var(--msg-hover-bg);
  }

  .msg:global(.msg-flash) {
    animation: msg-flash 1.4s ease;
  }

  @keyframes msg-flash {
    0% {
      background: var(--accent-soft);
    }
    100% {
      background: transparent;
    }
  }

  .msg-hover-actions {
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

  .msg:hover .msg-hover-actions,
  .msg:focus-within .msg-hover-actions {
    display: inline-flex;
  }

  @media (hover: none) {
    .msg-hover-actions {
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

  .msg-gutter {
    display: flex;
    justify-content: center;
    align-items: flex-start;
    padding-top: 1px;
  }

  .gutter-time {
    opacity: 0;
    font-size: 10.5px;
    color: var(--text-muted);
    line-height: 22px;
    transition: opacity 0.1s ease;
  }

  .msg:hover .gutter-time {
    opacity: 1;
  }

  .msg-avatar {
    width: 34px;
    height: 34px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    font-size: 12px;
    font-weight: 650;
    flex-shrink: 0;
    background: var(--role-assistant-soft);
    color: var(--role-assistant);
    border: 1px solid color-mix(in srgb, var(--role-assistant) 24%, transparent);
  }

  .msg-avatar[data-role="user"] {
    background: var(--accent);
    color: var(--accent-ink);
    border-color: var(--accent);
  }

  .msg-avatar[data-role="tech_director"] {
    background: var(--role-director-soft);
    color: var(--role-director);
    border-color: color-mix(in srgb, var(--role-director) 24%, transparent);
  }

  .msg-avatar[data-role="quality_gate"] {
    background: var(--role-qa-soft);
    color: var(--role-qa);
    border-color: color-mix(in srgb, var(--role-qa) 24%, transparent);
  }

  .msg-avatar[data-role="executor"] {
    background: var(--role-executor-soft);
    color: var(--role-executor);
    border-color: color-mix(in srgb, var(--role-executor) 24%, transparent);
  }

  .msg-avatar[data-role="conversation"] {
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    border-color: var(--border);
  }

  .msg-main {
    min-width: 0;
    max-width: 860px;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .msg-header {
    display: flex;
    align-items: baseline;
    gap: 7px;
    flex-wrap: wrap;
    line-height: 1.3;
  }

  .msg-sender {
    font-size: 13.5px;
    font-weight: 620;
    color: var(--text-primary);
  }

  .msg-time {
    font-size: 11px;
    color: var(--text-muted);
  }

  .meta-tag {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font-size: 10.5px;
    font-weight: 550;
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    color: var(--text-secondary);
    border: 1px solid var(--border-subtle);
  }

  .meta-tag.handoff {
    background: var(--role-director-soft);
    color: var(--role-director);
    border-color: color-mix(in srgb, var(--role-director) 26%, transparent);
  }

  .meta-tag.delivery {
    background: var(--status-success-soft);
    color: var(--status-success);
    border-color: color-mix(in srgb, var(--status-success) 26%, transparent);
  }

  .msg-body {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .msg-body.delivery-box {
    padding: 11px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid var(--border);
  }

  .msg-content {
    font-size: 14px;
    line-height: 1.62;
    color: var(--text-primary);
  }

  .msg-text {
    white-space: pre-wrap;
    font-size: 14px;
    line-height: 1.62;
    color: var(--text-primary);
  }

  .msg-text a {
    color: var(--link-color);
    text-decoration: underline;
    text-underline-offset: 2px;
  }

  .msg-mentions {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    margin-bottom: 5px;
  }

  .mention-chip {
    display: inline-flex;
    align-items: center;
    font-size: 11.5px;
    font-weight: 550;
    color: var(--link-color);
    background: var(--link-soft);
    border: 1px solid color-mix(in srgb, var(--link-color) 24%, transparent);
    padding: 1px 7px;
    border-radius: 5px;
  }

  button.mention-chip.interactive {
    cursor: pointer;
    line-height: 1.4;
  }

  button.mention-chip.interactive:hover {
    background: color-mix(in srgb, var(--link-color) 18%, transparent);
  }

  /* Quote Jump Block */
  .quote-jump {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 2px;
    max-width: 100%;
    padding: 4px 10px;
    margin-bottom: 6px;
    border: 0;
    border-left: 2px solid var(--border-strong);
    border-radius: 0 6px 6px 0;
    background: var(--bg-surface-2);
    text-align: left;
    white-space: normal;
    cursor: pointer;
  }

  .quote-jump:hover {
    border-left-color: var(--accent);
    background: var(--bg-elevated);
  }

  .quote-sender {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-secondary);
  }

  .message-quote {
    margin: 0;
    font-size: 12px;
    color: var(--text-muted);
    max-height: 5.5em;
    overflow: hidden;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  /* Structured Handoff Card */
  .handoff-card {
    padding: 10px 13px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-left: 3px solid var(--role-director);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .handoff-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }

  .handoff-targets {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
  }

  .handoff-open {
    padding: 2px 7px;
    font-size: 11px;
  }

  /* Inline Delegation Row (Assistant Main View) */
  .delegation-wrap {
    padding: 3px 24px 3px 70px;
    max-width: 930px;
  }

  .delegation-article {
    display: block;
    padding: 0;
    background: transparent !important;
  }

  .delegation-article .msg-hover-actions {
    top: -12px;
    right: 6px;
  }

  .delegation-bar {
    width: 100%;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 7px 11px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .delegation-bar:hover {
    background: var(--bg-surface-2);
    border-color: var(--border);
  }

  .delegation-left {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
    flex: 1;
    font-size: 12px;
  }

  .delegation-title {
    font-weight: 600;
    color: var(--text-primary);
    flex-shrink: 0;
  }

  .delegation-preview {
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }

  .delegation-right {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  /* Deliveries */
  .msg-deliveries {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px 10px;
    margin-top: 2px;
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

  .delivery-summary > summary {
    cursor: pointer;
    list-style: none;
  }

  .delivery-summary > summary::-webkit-details-marker {
    display: none;
  }

  .delivery-detail-list {
    display: flex;
    flex-wrap: wrap;
    gap: 4px 10px;
    padding-top: 4px;
  }

  .resend-message,
  .resend-status {
    white-space: nowrap;
    padding: 2px 6px;
  }

  @media (max-width: 600px) {
    .msg {
      padding: 7px 12px;
      gap: 9px;
      grid-template-columns: 28px minmax(0, 1fr);
    }
    .msg-avatar {
      width: 28px;
      height: 28px;
      border-radius: 7px;
      font-size: 11px;
    }
    .delegation-wrap {
      padding: 3px 12px;
    }
  }
</style>
