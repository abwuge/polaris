import { DEFAULT_SETTINGS, type AgentId, type AgentNode, type ChatMessage, type ChatSender } from "./protocol/generated";
import { i18n, t } from "./i18n";

export function participants(message: ChatMessage): AgentId[] {
  return [
    ...new Set([
      ...message.recipients,
      ...(message.sender.type === "role" ? [message.sender.role] : []),
    ]),
  ].sort();
}

export function inRole(message: ChatMessage, role: AgentId): boolean {
  return (
    message.recipients.includes(role) ||
    (message.sender.type === "role" && message.sender.role === role)
  );
}

export function conversationKey(message: ChatMessage): string {
  return participants(message).join(",");
}

export function rootAssistant(nodes: AgentNode[]): AgentNode | undefined {
  return nodes.find((node) => node.role === "assistant" && node.parent_id === null);
}

export function memberLabel(nodes: AgentNode[], id: AgentId): string {
  const node = nodes.find((entry) => entry.id === id);
  if (!node) return t("common.member");
  const sameTitle = nodes.filter((entry) => entry.title === node.title);
  if (sameTitle.length <= 1) return node.title;
  const index = sameTitle.findIndex((entry) => entry.id === id);
  return `${node.title} #${index + 1}`;
}

export function senderKey(sender: ChatSender): string {
  if (sender.type === "user") return "user";
  if (sender.type === "role") return `role:${sender.role}`;
  return `conversation:${sender.role.task_id}`;
}

export function senderLabel(
  sender: ChatSender,
  nodes: AgentNode[],
  resolveConversationTitle?: (id: string) => string | null,
): string {
  if (sender.type === "user") return t("common.you");
  if (sender.type === "role") return memberLabel(nodes, sender.role);
  const title = resolveConversationTitle?.(sender.role.task_id)?.trim();
  return t("chat.fromConversation", { id: title || sender.role.task_id.slice(0, 8) });
}

export function isRoleDirective(message: ChatMessage): boolean {
  return (
    message.kind === "message" &&
    message.sender.type === "role" &&
    message.recipients.length > 0
  );
}

export function isInteraction(message: ChatMessage, deliveredMessageId?: string): boolean {
  return (
    message.kind === "delivery" ||
    message.kind === "message" ||
    (message.kind === "reply" &&
      (message.reply_to !== null || message.id === deliveredMessageId))
  );
}

export function publicGroupMessages(
  messages: ChatMessage[],
  deliveredMessageId?: string,
): ChatMessage[] {
  const groupPosts = new Set(
    messages
      .filter((message) => message.kind === "message" && !message.private)
      .map((message) => message.id),
  );
  return messages.filter((message) => {
    if (!isInteraction(message, deliveredMessageId)) return false;
    if (message.kind === "message") return groupPosts.has(message.id);
    return message.reply_to === null || groupPosts.has(message.reply_to);
  });
}

export function assistantMainMessages(
  messages: ChatMessage[],
  assistantId: AgentId | undefined,
  deliveredMessageId?: string,
): ChatMessage[] {
  if (!assistantId) return publicGroupMessages(messages, deliveredMessageId);
  const assistantPosts = new Set(
    messages
      .filter(
        (message) =>
          message.kind === "message" &&
          (inRole(message, assistantId) || (!message.private && message.recipients.length === 0)),
      )
      .map((message) => message.id),
  );
  const publicPosts = new Set(
    messages
      .filter((message) => message.kind === "message" && !message.private)
      .map((message) => message.id),
  );
  return messages.filter((message) => {
    if (message.kind === "delivery") return true;
    if (message.kind === "tool") {
      return message.sender.type === "role" && message.sender.role === assistantId;
    }
    if (message.kind === "message") {
      return assistantPosts.has(message.id);
    }
    // reply
    if (message.sender.type === "role" && message.sender.role === assistantId) {
      return (
        message.reply_to === null ||
        assistantPosts.has(message.reply_to) ||
        publicPosts.has(message.reply_to)
      );
    }
    return isInteraction(message, deliveredMessageId) && inRole(message, assistantId);
  });
}

export function memberMessages(
  messages: ChatMessage[],
  agentId: AgentId,
  deliveredMessageId?: string,
): ChatMessage[] {
  return messages.filter((message) =>
    isInteraction(message, deliveredMessageId)
      ? inRole(message, agentId)
      : message.sender.type === "role" && message.sender.role === agentId,
  );
}

export function findMessageChannel(
  messages: ChatMessage[],
  messageId: string,
  assistantId: AgentId | undefined,
  deliveredMessageId?: string,
): string {
  if (assistantMainMessages(messages, assistantId, deliveredMessageId).some((m) => m.id === messageId)) {
    return "assistant";
  }
  if (publicGroupMessages(messages, deliveredMessageId).some((m) => m.id === messageId)) {
    return "all";
  }
  const target = messages.find((m) => m.id === messageId);
  if (target?.sender.type === "role") return `role:${target.sender.role}`;
  if (target?.recipients.length) return `role:${target.recipients[0]}`;
  return "all";
}

export function toolSummaryLine(content: string): string {
  const first = content
    .split("\n")
    .map((line) => line.trim())
    .find(Boolean);
  return first || t("chat.toolOutput");
}

function dayKey(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`;
}

function dayLabel(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  const now = new Date();
  const today = dayKey(now.toISOString());
  const yesterdayDate = new Date(now);
  yesterdayDate.setDate(now.getDate() - 1);
  const yesterday = dayKey(yesterdayDate.toISOString());
  const key = dayKey(iso);
  if (key === today) return t("date.today");
  if (key === yesterday) return t("date.yesterday");
  const sameYear = date.getFullYear() === now.getFullYear();
  return date.toLocaleDateString(
    i18n.locale,
    sameYear
      ? { month: "short", day: "numeric" }
      : { year: "numeric", month: "short", day: "numeric" },
  );
}

export type TimelineItem =
  | { type: "date"; id: string; label: string }
  | {
      type: "tool_group";
      id: string;
      sender: ChatSender;
      timestamp: string;
      messages: ChatMessage[];
    }
  | {
      type: "message";
      id: string;
      message: ChatMessage;
      grouped: boolean;
    };

export function buildTimeline(
  messages: ChatMessage[],
  groupSeconds = DEFAULT_SETTINGS.tuning.chat_group_secs,
): TimelineItem[] {
  const groupWindowMs = groupSeconds * 1000;
  const items: TimelineItem[] = [];
  let lastDay = "";
  let lastSender = "";
  let lastTimestamp = 0;

  for (const message of messages) {
    const currentDay = dayKey(message.timestamp);
    if (currentDay && currentDay !== lastDay) {
      if (lastDay !== "" || messages.length > 0) {
        items.push({
          type: "date",
          id: `date-${currentDay}-${message.id}`,
          label: dayLabel(message.timestamp),
        });
      }
      lastDay = currentDay;
      lastSender = "";
      lastTimestamp = 0;
    }

    if (message.kind === "tool") {
      const prev = items.at(-1);
      if (
        prev?.type === "tool_group" &&
        senderKey(prev.sender) === senderKey(message.sender)
      ) {
        prev.messages.push(message);
      } else {
        items.push({
          type: "tool_group",
          id: `tools-${message.id}`,
          sender: message.sender,
          timestamp: message.timestamp,
          messages: [message],
        });
      }
      lastSender = "";
      lastTimestamp = 0;
      continue;
    }

    const currentSender = senderKey(message.sender);
    const currentMs = Date.parse(message.timestamp);
    const isSpecial = isRoleDirective(message) || message.kind === "delivery";
    const grouped =
      !isSpecial &&
      currentSender === lastSender &&
      !Number.isNaN(currentMs) &&
      lastTimestamp > 0 &&
      groupWindowMs > 0 &&
      Math.abs(currentMs - lastTimestamp) <= groupWindowMs;

    items.push({
      type: "message",
      id: message.id,
      message,
      grouped,
    });

    lastSender = isSpecial ? "" : currentSender;
    lastTimestamp = !isSpecial && !Number.isNaN(currentMs) ? currentMs : 0;
  }

  return items;
}
