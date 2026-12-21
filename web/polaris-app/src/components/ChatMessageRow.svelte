<script lang="ts">
  import {
    Compass,
    Layers,
    ShieldCheck,
    Terminal,
    Link,
    Check,
    Clock,
    AlertCircle,
    RotateCcw,
    ArrowRight,
    CheckCircle2,
    User,
  } from "@lucide/svelte";
  import type {
    AgentId,
    AgentNode,
    ChatDelivery,
    ChatMessage,
    ChatQuote,
    ChatQuoteSource,
  } from "../lib/protocol/generated";
  import type { Session } from "../lib/session.svelte";
  import { memberLabel, senderLabel } from "../lib/chat";
  import { agentStatusDetail, t, tDynamic } from "../lib/i18n";
  import { formatShortTime } from "../lib/format";
  import {
    followConversationLink,
    formatDocumentEntitiesPlainText,
    resolveConversationLink,
  } from "../lib/conversation-link";
  import AutonomousCardQuote from "./AutonomousCardQuote.svelte";
  import Markdown from "./Markdown.svelte";
  import ImagePreviews from "./ImagePreviews.svelte";
  import ArtifactAttachment from "./ArtifactAttachment.svelte";
  import MessageQuickActions from "./MessageQuickActions.svelte";

  let {
    session,
    message,
    mode,
    role = null,
    grouped = false,
    busy = false,
    resending = "",
    resendAttempts = {},
    resendError = null,
    resolveQuoteSender,
    oncontextmenu,
    oncopy,
    onquote,
    onedit,
    onnewtask,
    onresend,
    onjumpQuote,
    onselectAgent,
    onSelectChoice,
  }: {
    session: Session;
    message: ChatMessage;
    mode: "assistant" | "group" | "dm";
    role?: AgentId | null;
    grouped?: boolean;
    busy?: boolean;
    resending?: string;
    resendAttempts?: Record<string, { id: string; sent: boolean }>;
    resendError?: { key: string; message: string } | null;
    resolveQuoteSender: (source: ChatQuoteSource) => string;
    oncontextmenu: (
      event: MouseEvent,
      opts: {
        id: string;
        text: string;
        source: ChatQuoteSource;
        targetAgent?: AgentId;
      },
    ) => void;
    oncopy?: (text: string) => Promise<boolean> | boolean | void;
    onquote?: (source: ChatQuoteSource, text: string) => void;
    onedit?: (text: string) => void;
    onnewtask?: (text: string) => void;
    onresend: (message: ChatMessage, recipient: AgentId) => void;
    onjumpQuote: (source: Exclude<ChatQuoteSource, { type: "autonomous_item" }>) => void;
    onselectAgent?: (id: AgentId) => void;
    onSelectChoice?: (choice: string, detail?: string) => void;
  } = $props();

  const isUser = $derived(message.sender.type === "user");
  const richHuman = $derived(
    mode === "assistant" && !isUser && message.kind !== "handoff",
  );
  const senderRole = $derived.by(() => {
    const sender = message.sender;
    if (sender.type === "role") {
      return session.agents.find((n) => n.id === sender.role)?.role ?? "executor";
    }
    return sender.type;
  });
  const desktop = typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__);
  const name = $derived(
    senderLabel(message.sender, session.agents, (id) => session.conversationTitle(id)),
  );
  const senderConversation = $derived(
    message.sender.type === "conversation"
      ? resolveConversationLink(
          message.sender.role.task_id,
          window.location,
          desktop,
          (id) => session.conversationTitle(id),
        )
      : null,
  );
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
  const allDelivered = $derived(deliveries.length > 0 && deliveredCount === deliveries.length);
  const hideDeliveries = $derived(
    deliveries.length === 0 || (mode !== "group" && allDelivered),
  );
  const useCompactSummary = $derived(
    mode === "group" && deliveries.length > 1 && failedDeliveries.length === 0,
  );
  const showDeliveryRole = $derived(mode === "group" || deliveries.length > 1);

  function deliveryDetail(d: ChatDelivery): string {
    const who = roleName(d.role);
    if (d.status === "pending") return t("msg.delivery.pending", { who });
    if (d.status === "processing") return t("msg.delivery.processing", { who });
    if (d.status === "interrupted") return t("msg.delivery.interrupted", { who });
    if (d.status === "delivered") return t("msg.delivery.delivered", { who });
    return t("msg.delivery.failed", { who, error: d.error ? tDynamic(d.error) : t("msg.replyFailed") });
  }
  const menuTargetAgent = $derived.by((): AgentId | undefined => {
    if (message.kind === "handoff" && message.recipients.length === 1) {
      return message.recipients[0];
    }
    if (mode === "group" && message.sender.type === "role") {
      return message.sender.role;
    }
    return undefined;
  });

  function handleMenu(event: MouseEvent): void {
    oncontextmenu(event, {
      id: message.id,
      text: message.content,
      source: { type: "message", message_id: message.id },
      targetAgent: menuTargetAgent,
    });
  }
</script>

{#snippet quoteBlock(quote: ChatQuote)}
  {@const source = quote.source}
  {#if source.type === "autonomous_item"}
    <AutonomousCardQuote text={quote.text} {session} />
  {:else}
    {@const quoteSender = resolveQuoteSender(source)}
    <button
      type="button"
      class="quote-jump"
      onclick={() => onjumpQuote(source)}
      title={t("msg.jumpToOriginal")}
    >
      {#if quoteSender}
        <span class="quote-sender">{quoteSender}</span>
      {/if}
      <blockquote class="message-quote">
        {formatDocumentEntitiesPlainText(quote.text, window.location, {
          desktop,
          resolveTitle: (id) => session.conversationTitle(id),
          resolveReference: (ref) => session.resolveConversationReference(ref),
          resolveGitCommit: session.activeWorkspace
            ? (hash) => session.getGitCommit(session.activeWorkspace, hash)
            : undefined,
        })}
      </blockquote>
    </button>
  {/if}
{/snippet}

{#snippet reviewStatusBadge()}
  {#if message.review_status === "reviewing"}
    <span class="meta-tag reviewing" data-review-status="reviewing">
      <ShieldCheck size={11} />
      <span>{t("msg.reviewingTag")}</span>
    </span>
  {:else if message.review_status === "needs_revision"}
    <span class="meta-tag needs-revision" data-review-status="needs_revision">
      <Clock size={11} />
      <span>{t("msg.needsRevisionTag")}</span>
    </span>
  {:else if message.review_status === "superseded"}
    <span class="meta-tag superseded" data-review-status="superseded">
      <RotateCcw size={11} />
      <span>{t("msg.supersededTag")}</span>
    </span>
  {/if}
{/snippet}

{#if isCompactDelegation && delegationTarget}
  <div class="delegation-wrap">
    <article
      class="msg is-handoff delegation-article"
      id={`chat-message-${message.id}`}
      tabindex="-1"
      oncontextmenu={handleMenu}
    >
      <button
        type="button"
        class="delegation-bar"
        title={`${roleName(delegationTarget.id)} · ${agentStatusDetail(delegationTarget.status, delegationTarget.wait_reason, delegationTarget.wait_target)}`}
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
          <strong class="delegation-title">{t("msg.delegatedTo", { who: roleName(delegationTarget.id) })}</strong>
          <span class="delegation-preview" data-quote-content>{message.content}</span>
        </span>
        <span class="delegation-right" aria-hidden="true">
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
    class:is-superseded={message.review_status === "superseded"}
    oncontextmenu={handleMenu}
  >
    <div class="msg-gutter">
      {#if grouped}
        <time class="gutter-time tabular" datetime={message.timestamp}>
          {formatShortTime(message.timestamp)}
        </time>
      {:else}
        <span class="msg-avatar" data-role={senderRole} aria-label={isUser ? t("common.you") : undefined}>
          {#if isUser}
            <User size={14} />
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
          {#if !isUser}
            <strong class="msg-sender">
              {#if senderConversation}
                <span class="sender-from-conv">
                  <span class="sender-from-prefix">{t("chat.fromConversationPrefix")}</span>
                  <a
                    class="conversation-link entity-chip entity-chip-conv sender-conv-link"
                    href={senderConversation.href}
                    title={t("markdown.taskIdTooltip", { id: senderConversation.id })}
                    data-conversation-id={senderConversation.id}
                    onclick={(event) => followConversationLink(event, senderConversation.href)}
                  >{senderConversation.title}</a>
                </span>
              {:else if message.sender.type === "conversation"}
                <span title={message.sender.role.task_id}>{name}</span>
              {:else}
                {name}
              {/if}
            </strong>
          {/if}
          {#if message.private}
            <span class="meta-tag">{t("msg.privateTag")}</span>
          {/if}
          {#if message.kind === "handoff"}
            <span class="meta-tag handoff">{t("msg.handoffTag")}</span>
          {:else if message.kind === "delivery"}
            <span class="delivery-mark" role="img" aria-label={t("chat.delivered")} title={t("chat.delivered")}>
              <CheckCircle2 size={13} />
            </span>
          {/if}
          {@render reviewStatusBadge()}
          <time class="msg-time tabular" datetime={message.timestamp}>
            {formatShortTime(message.timestamp)}
          </time>
        </div>
      {:else if message.review_status}
        <div class="msg-grouped-status">
          {@render reviewStatusBadge()}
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
                  {t("msg.viewMember")} <ArrowRight size={11} />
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
          <div class="msg-content" data-quote-content={isUser ? undefined : ""}>
            {#if isUser}
              {#if message.content}
                <Markdown text={message.content} mode="user" />
              {/if}
            {:else}
              <Markdown
                text={message.content}
                rich={richHuman}
                onSelectChoice={richHuman ? onSelectChoice : undefined}
              />
            {/if}
            <ImagePreviews images={message.images ?? []} />
            {#each message.artifacts ?? [] as artifact (artifact.id)}
              <ArtifactAttachment {session} taskId={message.task_id} {artifact} />
            {/each}
          </div>
        </div>
      {/if}

      {#if !hideDeliveries}
        <div class="msg-deliveries">
          {#if useCompactSummary}
            <details class="delivery-summary">
              <summary
                class="delivery-chip"
                class:delivered={allDelivered}
                title={t("msg.repliedCount", { delivered: deliveredCount, total: deliveries.length })}
                aria-label={t("msg.repliedCount", { delivered: deliveredCount, total: deliveries.length })}
              >
                {#if allDelivered}
                  <Check size={11} />
                {:else}
                  <Clock size={11} />
                {/if}
                <span class="tabular">{deliveredCount}/{deliveries.length}</span>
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
                    {deliveryDetail(d)}
                  </span>
                {/each}
              </div>
            </details>
          {:else}
            {#each deliveries as d}
              {@const key = `${message.id}:${d.role}`}
              {@const detail = deliveryDetail(d)}
              <span
                class="delivery-chip"
                class:delivered={d.status === "delivered"}
                class:pending={d.status === "pending" ||
                  d.status === "processing" ||
                  d.status === "interrupted"}
                class:failed={d.status === "failed"}
                title={detail}
                aria-label={d.status !== "failed" ? detail : undefined}
              >
                {#if d.status === "delivered"}
                  <Check size={11} />
                  <span>{roleName(d.role)}</span>
                {:else if d.status === "pending" || d.status === "processing"}
                  <Clock size={11} />
                  {#if showDeliveryRole}
                    <span>{roleName(d.role)}</span>
                  {/if}
                {:else if d.status === "interrupted"}
                  <Clock size={11} />
                  <span>{showDeliveryRole ? t("msg.interruptedBy", { who: roleName(d.role) }) : t("msg.interrupted")}</span>
                {:else}
                  <AlertCircle size={11} />
                  <span>{t("msg.delivery.failed", { who: roleName(d.role), error: d.error ? tDynamic(d.error) : t("msg.replyFailed") })}</span>
                {/if}
                {#if isUser && d.status === "failed" && (!role || mode === "group" || role === d.role)}
                  {#if resendAttempts[key]?.sent}
                    <span class="resend-status" role="status">{t("msg.resent")}</span>
                  {:else}
                    <button
                      type="button"
                      class="icon-btn resend-message"
                      aria-label={t("msg.resendTo", { who: roleName(d.role) })}
                      title={resending === key ? t("msg.resending") : t("msg.resendTo", { who: roleName(d.role) })}
                      disabled={!session.connected || session.updating || busy || !!resending}
                      onclick={() => onresend(message, d.role)}
                    >
                      <RotateCcw size={12} />
                    </button>
                  {/if}
                {/if}
              </span>
              {#if resendError?.key === key}
                <span class="delivery-chip failed" role="alert">
                  {t("msg.resendFailed", { error: tDynamic(resendError.message) })}
                </span>
              {/if}
            {/each}
          {/if}
        </div>
      {/if}

      {#if message.content.trim() && oncopy && onquote}
        <MessageQuickActions
          text={message.content}
          {busy}
          {oncopy}
          onquote={() => onquote({ type: "message", message_id: message.id }, message.content)}
          onedit={isUser && onedit ? () => onedit(message.content) : undefined}
          onnewtask={!isUser && message.kind !== "handoff" && onnewtask
            ? () => onnewtask(message.content)
            : undefined}
        />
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

  .msg:focus {
    outline: none;
  }

  .msg:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -3px;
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
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
    line-height: 1.3;
  }

  .msg-sender {
    font-size: 13.5px;
    font-weight: 620;
    color: var(--text-primary);
  }

  .sender-from-conv {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 5px;
    max-width: 100%;
  }

  .sender-from-prefix {
    font-weight: 560;
    color: var(--text-secondary);
  }

  .sender-conv-link {
    max-width: min(440px, 100%);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 560;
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

  .meta-tag.reviewing {
    background: var(--status-info-soft);
    color: var(--status-info);
    border-color: color-mix(in srgb, var(--status-info) 28%, transparent);
  }

  .meta-tag.needs-revision,
  .meta-tag.superseded {
    background: var(--status-warn-soft);
    color: var(--status-warn);
    border-color: color-mix(in srgb, var(--status-warn) 30%, transparent);
  }

  .msg-grouped-status {
    display: flex;
    align-items: center;
    gap: 6px;
  }

  .msg.is-superseded .msg-body {
    opacity: 0.78;
    transition: opacity 0.15s ease;
  }

  .msg.is-superseded:hover .msg-body,
  .msg.is-superseded:focus-within .msg-body {
    opacity: 1;
  }

  .delivery-mark {
    display: inline-flex;
    align-items: center;
    color: var(--status-success);
  }

  .msg-body {
    min-width: 0;
    overflow-wrap: anywhere;
  }

  .msg-body.delivery-box {
    padding: 11px 14px;
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: 1px solid color-mix(in srgb, var(--status-success) 28%, var(--border));
  }

  .msg-content {
    font-size: 14px;
    line-height: 1.62;
    color: var(--text-primary);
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

  .resend-message {
    width: 22px;
    height: 22px;
    padding: 0;
    color: inherit;
  }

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
