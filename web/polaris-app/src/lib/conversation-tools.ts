import {
  assistantMainMessages,
  buildTimeline,
  memberMessages,
  publicGroupMessages,
  senderLabel,
  type TimelineItem,
} from "./chat";
import { expandCodeBlockElement } from "./code-blocks";
import { formatShortTime } from "./format";
import { t } from "./i18n";
import type {
  AgentId,
  AgentNode,
  ArtifactRef,
  ChatMessage,
  ImageAttachment,
  TaskStatus,
} from "./protocol/generated";
import type { Session } from "./session.svelte";
import { sanitizeTaskGoal } from "./sidebar-tasks";
import {
  groupToolChapters,
  hasNamedPhases,
  runExitLabel,
  toStepView,
} from "./tool-steps";

export type ConversationSearchScope = "current" | "all";
export type ConversationExportFormat = "markdown" | "json";
export type ConversationExportScope = "current" | "all";

export interface ToolStepLocation {
  firstMessage: ChatMessage;
  chapterKey: string | null;
  stepId: string;
}

export interface ConversationSearchHit {
  targetKey: string;
  targetType: "goal" | "message" | "tool" | "result";
  domId: string;
  messageId: string | null;
  channel: string;
  channelLabel: string;
  isTool: boolean;
  toolLocation: ToolStepLocation | null;
  occurrences: number;
  snippet: string;
}

export interface ConversationSearchOccurrence {
  index: number;
  hitIndex: number;
  occurrenceInTarget: number;
  targetKey: string;
  targetType: "goal" | "message" | "tool" | "result";
  domId: string;
  messageId: string | null;
  channel: string;
  channelLabel: string;
  isTool: boolean;
  toolLocation: ToolStepLocation | null;
  snippet: string;
}

export interface ConversationSearchResult {
  query: string;
  hits: ConversationSearchHit[];
  occurrences: ConversationSearchOccurrence[];
  total: number;
  channelCount: number;
}

export interface SearchConversationInput {
  query: string;
  scope: ConversationSearchScope;
  includeTools: boolean;
  activeChannel: string;
  activeMessages: ChatMessage[];
  allMessages: ChatMessage[];
  channels: Map<string, string>;
  agents: AgentNode[];
  assistantId?: AgentId;
  deliveredMessageId?: string;
  initialMessage: string;
  showInitialGoal: boolean;
  fallbackResult: string;
  groupSeconds?: number;
  channelLabel: (channel: string) => string;
}

export type OutlineNodeKind = "user" | "tools" | "delivery" | "reply";

export interface ConversationOutlineNode {
  id: string;
  domId: string;
  kind: OutlineNodeKind;
  turnNumber?: number;
  title: string;
  sender?: string;
  timestamp: string;
  stepCount?: number;
  artifactCount?: number;
  hasError?: boolean;
}

export interface BuildOutlineInput {
  timeline: TimelineItem[];
  agents: AgentNode[];
  initialMessage: string;
  initialImages: ImageAttachment[];
  initialArtifacts: ArtifactRef[];
  showInitialGoal: boolean;
  fallbackResult: string;
  deliveredMessageId?: string;
  createdAt?: string;
  resolveConversationTitle?: (id: string) => string | null;
}

export interface ConversationExportInput {
  taskId: string;
  title: string;
  status?: TaskStatus | string;
  workspace?: string;
  scope: ConversationExportScope;
  channel: string;
  channelLabel: string;
  includeTools: boolean;
  initialMessage: string;
  initialImages?: ImageAttachment[];
  initialArtifacts?: ArtifactRef[];
  showInitialGoal: boolean;
  fallbackResult?: string;
  messages: ChatMessage[];
  allMessages?: ChatMessage[];
  channels?: Map<string, string>;
  agents: AgentNode[];
  assistantId?: AgentId;
  deliveredMessageId?: string;
  resolveChannelLabel?: (channel: string) => string;
  resolveConversationTitle?: (id: string) => string | null;
  exportedAt?: Date;
}

function countMatches(text: string, lowerQuery: string): number {
  if (!text || !lowerQuery) return 0;
  const lower = text.toLowerCase();
  let count = 0;
  let pos = 0;
  while (pos <= lower.length - lowerQuery.length) {
    const idx = lower.indexOf(lowerQuery, pos);
    if (idx === -1) break;
    count += 1;
    pos = idx + lowerQuery.length;
  }
  return count;
}

function extractSnippet(text: string, lowerQuery: string, radius = 32): string {
  const compact = text.replace(/\s+/g, " ").trim();
  if (!compact) return "";
  const idx = compact.toLowerCase().indexOf(lowerQuery);
  if (idx === -1) return compact.slice(0, radius * 2);
  const start = Math.max(0, idx - radius);
  const end = Math.min(compact.length, idx + lowerQuery.length + radius);
  const prefix = start > 0 ? "…" : "";
  const suffix = end < compact.length ? "…" : "";
  return `${prefix}${compact.slice(start, end)}${suffix}`;
}

function toolSearchSegments(message: ChatMessage): string[] {
  const view = toStepView(message);
  const rawSegments: string[] = [];
  if (view.intent) rawSegments.push(view.intent);
  const tool = view.tool;
  if (tool) {
    if (tool.kind === "run") {
      if (tool.command) rawSegments.push(tool.command);
      if (tool.stdout) rawSegments.push(tool.stdout);
      if (tool.stderr) rawSegments.push(tool.stderr);
      else if (tool.error) rawSegments.push(tool.error);
    } else {
      if (tool.target) rawSegments.push(tool.target);
      if (tool.diff) rawSegments.push(tool.diff);
      else if (tool.output) rawSegments.push(tool.output);
      if (tool.error) rawSegments.push(tool.error);

    }
  } else if (message.content) {
    rawSegments.push(message.content);
  }
  return rawSegments.filter(Boolean);
}

function messageSearchSegments(message: ChatMessage): string[] {
  if (message.kind === "tool") return toolSearchSegments(message);
  const segments: string[] = [];
  if (message.quote?.text) segments.push(message.quote.text);
  if (message.content) segments.push(message.content);
  if (message.artifacts?.length) {
    for (const artifact of message.artifacts) {
      if (artifact.name) segments.push(artifact.name);
    }
  }
  return segments;
}

export function buildToolLocationIndex(
  channelMessages: ChatMessage[],
  groupSeconds?: number,
): Map<string, ToolStepLocation> {
  const index = new Map<string, ToolStepLocation>();
  const timeline = buildTimeline(channelMessages, groupSeconds);
  for (const item of timeline) {
    if (item.type !== "tool_group" || item.messages.length === 0) continue;
    const firstMessage = item.messages[0];
    const views = item.messages.map(toStepView);
    const chapters = groupToolChapters(views);
    const phased = hasNamedPhases(chapters);
    for (const chapter of chapters) {
      const chapterKey = phased ? chapter.key : null;
      for (const step of chapter.steps) {
        index.set(step.message.id, {
          firstMessage,
          chapterKey,
          stepId: step.message.id,
        });
      }
    }
  }
  return index;
}

function channelMessagesFor(
  channel: string,
  allMessages: ChatMessage[],
  activeChannel: string,
  activeMessages: ChatMessage[],
  assistantId?: AgentId,
  deliveredMessageId?: string,
): ChatMessage[] {
  if (channel === activeChannel) return activeMessages;
  if (channel === "assistant") {
    return assistantMainMessages(allMessages, assistantId, deliveredMessageId);
  }
  if (channel === "all") {
    return publicGroupMessages(allMessages, deliveredMessageId);
  }
  if (channel.startsWith("role:")) {
    const roleId = channel.slice(5) as AgentId;
    return memberMessages(allMessages, roleId, deliveredMessageId);
  }
  return publicGroupMessages(allMessages, deliveredMessageId);
}

// Use the same channel selectors as TaskWorkspace. Never infer access from
// a sender/recipient ID: the corresponding channel may not exist in this task.
export function visibleConversationChannels(
  messages: ChatMessage[], agents: AgentNode[], assistantId?: AgentId, deliveredId?: string,
): Map<string, string> {
  const channels = new Map<string, string>();
  const add = (channel: string, rows: ChatMessage[]) => {
    for (const row of rows) if (!channels.has(row.id)) channels.set(row.id, channel);
  };
  add("assistant", assistantMainMessages(messages, assistantId, deliveredId));
  add("all", publicGroupMessages(messages, deliveredId));
  for (const agent of agents) {
    if (agent.id !== assistantId) add(`role:${agent.id}`, memberMessages(messages, agent.id, deliveredId));
  }
  return channels;
}

export function searchConversation(input: SearchConversationInput): ConversationSearchResult {
  const query = input.query.trim();
  if (!query) {
    return { query: "", hits: [], occurrences: [], total: 0, channelCount: 0 };
  }
  const lowerQuery = query.toLowerCase();
  const hits: ConversationSearchHit[] = [];
  const occurrences: ConversationSearchOccurrence[] = [];
  const matchedChannels = new Set<string>();
  const toolIndexCache = new Map<string, Map<string, ToolStepLocation>>();

  const getToolLocation = (channel: string, messageId: string): ToolStepLocation | null => {
    let idx = toolIndexCache.get(channel);
    if (!idx) {
      const chMsgs = channelMessagesFor(
        channel,
        input.allMessages,
        input.activeChannel,
        input.activeMessages,
        input.assistantId,
        input.deliveredMessageId,
      );
      idx = buildToolLocationIndex(chMsgs, input.groupSeconds);
      toolIndexCache.set(channel, idx);
    }
    return idx.get(messageId) ?? null;
  };

  const pushHit = (hit: ConversationSearchHit): void => {
    const hitIndex = hits.length;
    hits.push(hit);
    matchedChannels.add(hit.channel);
    for (let i = 0; i < hit.occurrences; i++) {
      occurrences.push({
        index: occurrences.length,
        hitIndex,
        occurrenceInTarget: i,
        targetKey: hit.targetKey,
        targetType: hit.targetType,
        domId: hit.domId,
        messageId: hit.messageId,
        channel: hit.channel,
        channelLabel: hit.channelLabel,
        isTool: hit.isTool,
        toolLocation: hit.toolLocation,
        snippet: hit.snippet,
      });
    }
  };

  const goalText = sanitizeTaskGoal(input.initialMessage);
  const searchGoal = input.scope === "all" || input.showInitialGoal;
  if (searchGoal && goalText) {
    const count = countMatches(goalText, lowerQuery);
    if (count > 0) {
      const channel = input.showInitialGoal ? input.activeChannel : "assistant";
      pushHit({
        targetKey: "goal",
        targetType: "goal",
        domId: "chat-message-goal",
        messageId: null,
        channel,
        channelLabel: input.channelLabel(channel),
        isTool: false,
        toolLocation: null,
        occurrences: count,
        snippet: extractSnippet(goalText, lowerQuery),
      });
    }
  }

  const sourceMessages = input.scope === "all" ? input.allMessages : input.activeMessages;
  for (const message of sourceMessages) {
    const isTool = message.kind === "tool";
    if (isTool && !input.includeTools) continue;
    const segments = messageSearchSegments(message);
    let count = 0;
    let firstSnippet = "";
    for (const seg of segments) {
      const c = countMatches(seg, lowerQuery);
      if (c > 0) {
        count += c;
        if (!firstSnippet) firstSnippet = extractSnippet(seg, lowerQuery);
      }
    }
    if (count === 0) continue;
    const channel = input.scope === "all" ? input.channels.get(message.id) : input.activeChannel;
    if (!channel) continue;
    pushHit({
      targetKey: `msg:${message.id}`,
      targetType: isTool ? "tool" : "message",
      domId: `chat-message-${message.id}`,
      messageId: message.id,
      channel,
      channelLabel: input.channelLabel(channel),
      isTool,
      toolLocation: isTool ? getToolLocation(channel, message.id) : null,
      occurrences: count,
      snippet: firstSnippet,
    });
  }

  if (input.fallbackResult) {
    const searchFallback = input.scope === "all" || input.showInitialGoal;
    if (searchFallback) {
      const count = countMatches(input.fallbackResult, lowerQuery);
      if (count > 0) {
        const channel = input.showInitialGoal ? input.activeChannel : "assistant";
        pushHit({
          targetKey: "result",
          targetType: "result",
          domId: "chat-message-result",
          messageId: null,
          channel,
          channelLabel: input.channelLabel(channel),
          isTool: false,
          toolLocation: null,
          occurrences: count,
          snippet: extractSnippet(input.fallbackResult, lowerQuery),
        });
      }
    }
  }

  return {
    query,
    hits,
    occurrences,
    total: occurrences.length,
    channelCount: matchedChannels.size,
  };
}

export function revealToolStepForSearch(
  session: Session,
  location: ToolStepLocation,
): void {
  const expansion = session.toolGroup(location.firstMessage);
  let changed = false;
  if (expansion.root !== true) {
    expansion.root = true;
    changed = true;
  }
  if (location.chapterKey !== null && expansion.chapters.get(location.chapterKey) !== true) {
    expansion.chapters.set(location.chapterKey, true);
    changed = true;
  }
  if (!expansion.steps.has(location.stepId)) {
    expansion.steps.add(location.stepId);
    changed = true;
  }
  if (changed) {
    expansion.save();
  }
}

const FIND_HIGHLIGHT_ALL = "polaris-find";
const FIND_HIGHLIGHT_CURRENT = "polaris-find-current";

function collectCombinedElementRanges(
  container: Element,
  lowerQuery: string,
  ranges: Range[],
): void {
  const segments: Array<{ node: Text; start: number; end: number }> = [];
  let combined = "";
  const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
  let node = walker.nextNode();
  while (node) {
    const val = node.nodeValue ?? "";
    if (val.length > 0) {
      const start = combined.length;
      combined += val;
      segments.push({ node: node as Text, start, end: combined.length });
    }
    node = walker.nextNode();
  }
  if (combined.length < lowerQuery.length) return;

  const lower = combined.toLowerCase();
  let pos = 0;
  let segCursor = 0;

  const locate = (offset: number, isEnd: boolean): { node: Text; offset: number } | null => {
    while (
      segCursor < segments.length - 1 &&
      (isEnd ? segments[segCursor].end < offset : segments[segCursor].end <= offset)
    ) {
      segCursor += 1;
    }
    const seg = segments[segCursor];
    if (!seg) return null;
    return { node: seg.node, offset: Math.max(0, Math.min(offset - seg.start, seg.end - seg.start)) };
  };

  while (pos <= lower.length - lowerQuery.length) {
    const idx = lower.indexOf(lowerQuery, pos);
    if (idx === -1) break;
    const savedCursor = segCursor;
    const startPos = locate(idx, false);
    const endPos = locate(idx + lowerQuery.length, true);
    if (startPos && endPos) {
      const range = document.createRange();
      range.setStart(startPos.node, startPos.offset);
      range.setEnd(endPos.node, endPos.offset);
      ranges.push(range);
    }
    segCursor = savedCursor;
    pos = idx + lowerQuery.length;
  }
}

function collectTextRanges(
  root: Element,
  lowerQuery: string,
  includeClosedDetails: boolean,
): Range[] {
  const ranges: Range[] = [];
  if (!lowerQuery) return ranges;
  const visitedHighlightedCode = new Set<Element>();
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      const parent = node.parentElement;
      if (!parent) return NodeFilter.FILTER_REJECT;
      const tag = parent.tagName;
      if (tag === "SCRIPT" || tag === "STYLE" || tag === "NOSCRIPT") {
        return NodeFilter.FILTER_REJECT;
      }
      if (parent.closest("[hidden]")) return NodeFilter.FILTER_REJECT;
      if (
        parent.closest(
          ".step-chip, .code-block-header, .code-block-expand-bar, .md-table-toolbar",
        )
      ) {
        return NodeFilter.FILTER_REJECT;
      }
      if (!includeClosedDetails) {
        const details = parent.closest("details:not([open])");
        if (details && !parent.closest("summary")) {
          return NodeFilter.FILTER_REJECT;
        }
      }
      return NodeFilter.FILTER_ACCEPT;
    },
  });

  let current = walker.nextNode();
  while (current) {
    const highlightedCode = current.parentElement?.closest<Element>('pre > code[data-highlighted="true"]');
    if (highlightedCode) {
      if (!visitedHighlightedCode.has(highlightedCode)) {
        visitedHighlightedCode.add(highlightedCode);
        collectCombinedElementRanges(highlightedCode, lowerQuery, ranges);
      }
      current = walker.nextNode();
      continue;
    }

    const text = current.nodeValue ?? "";
    if (text.length >= lowerQuery.length) {
      const lower = text.toLowerCase();
      let pos = 0;
      while (pos <= lower.length - lowerQuery.length) {
        const idx = lower.indexOf(lowerQuery, pos);
        if (idx === -1) break;
        const range = document.createRange();
        range.setStart(current, idx);
        range.setEnd(current, idx + lowerQuery.length);
        ranges.push(range);
        pos = idx + lowerQuery.length;
      }
    }
    current = walker.nextNode();
  }
  return ranges;
}

function openAncestorDetails(node: Node, stopAt: Element): boolean {
  let opened = false;
  let el = node instanceof Element ? node : node.parentElement;
  while (el && el !== stopAt) {
    if (el.tagName === "DETAILS" && !(el as HTMLDetailsElement).open) {
      (el as HTMLDetailsElement).open = true;
      opened = true;
    } else if (
      el instanceof HTMLElement &&
      el.classList.contains("code-block") &&
      el.classList.contains("is-collapsed")
    ) {
      if (expandCodeBlockElement(el)) {
        opened = true;
      }
    }
    el = el.parentElement;
  }
  return opened;
}

export function clearDomSearchHighlight(container: Element | null | undefined): void {
  if (typeof CSS !== "undefined" && "highlights" in CSS) {
    CSS.highlights.delete(FIND_HIGHLIGHT_ALL);
    CSS.highlights.delete(FIND_HIGHLIGHT_CURRENT);
  }
  if (!container) return;
  container.querySelectorAll<HTMLElement>("[data-search-current]").forEach((el) => {
    delete el.dataset.searchCurrent;
  });
}

export interface AppliedDomHighlight {
  article: HTMLElement | null;
  range: Range | null;
  openedDetails: boolean;
}

export function applyDomSearchHighlight(
  container: Element | null | undefined,
  query: string,
  activeDomId: string | null,
  activeOccurrenceInTarget: number,
): AppliedDomHighlight {
  clearDomSearchHighlight(container);
  const trimmed = query.trim();
  if (!container || !trimmed) {
    return { article: null, range: null, openedDetails: false };
  }
  const lowerQuery = trimmed.toLowerCase();
  let activeArticle: HTMLElement | null = null;
  let activeRange: Range | null = null;
  let openedDetails = false;

  if (activeDomId) {
    activeArticle = container.querySelector<HTMLElement>(`[id="${activeDomId.replace(/"/g, '\\"')}"]`);
    if (activeArticle) {
      activeArticle.dataset.searchCurrent = "true";
      const targetRanges = collectTextRanges(activeArticle, lowerQuery, true);
      if (targetRanges.length > 0) {
        const clamped = Math.max(0, Math.min(activeOccurrenceInTarget, targetRanges.length - 1));
        activeRange = targetRanges[clamped];
        openedDetails = openAncestorDetails(activeRange.startContainer, activeArticle);
      }
    }
  }

  const allRanges = collectTextRanges(container, lowerQuery, false);
  if (typeof CSS !== "undefined" && "highlights" in CSS && typeof Highlight !== "undefined") {
    if (allRanges.length > 0) {
      CSS.highlights.set(FIND_HIGHLIGHT_ALL, new Highlight(...allRanges));
    }
    if (activeRange) {
      CSS.highlights.set(FIND_HIGHLIGHT_CURRENT, new Highlight(activeRange));
    }
  }

  return { article: activeArticle, range: activeRange, openedDetails };
}

export function scrollSearchMatchIntoView(
  viewport: HTMLElement,
  article: HTMLElement | null,
  range: Range | null,
  behavior: ScrollBehavior = "smooth",
): void {
  if (range) {
    // Scroll any nested scrollable container (e.g. tool stdout <pre>) first.
    let parent =
      range.startContainer instanceof Element
        ? range.startContainer
        : range.startContainer.parentElement;
    while (parent && parent !== viewport && parent !== article) {
      if (parent.scrollHeight > parent.clientHeight + 2) {
        const style = window.getComputedStyle(parent);
        if (style.overflowY === "auto" || style.overflowY === "scroll") {
          const pRect = parent.getBoundingClientRect();
          const rRect = range.getBoundingClientRect();
          if (rRect.height > 0 && (rRect.top < pRect.top || rRect.bottom > pRect.bottom)) {
            const delta = rRect.top - pRect.top - pRect.height / 2 + rRect.height / 2;
            parent.scrollTop = Math.max(0, parent.scrollTop + delta);
          }
        }
      }
      parent = parent.parentElement;
    }

    const rangeRect = range.getBoundingClientRect();
    const vpRect = viewport.getBoundingClientRect();
    if (rangeRect.height > 0 && vpRect.height > 0) {
      const targetTop =
        viewport.scrollTop + (rangeRect.top - vpRect.top) - vpRect.height / 2 + rangeRect.height / 2;
      viewport.scrollTo({ top: Math.max(0, targetTop), behavior });
      return;
    }
  }
  if (article) {
    const block = article.offsetHeight > viewport.clientHeight ? "start" : "center";
    article.scrollIntoView({ block, behavior });
  }
}

// ---- Outline ----

function stripMarkdownPreview(text: string): string {
  const withoutDetails = text.replace(/<details[\s\S]*?<\/details>/gi, " ");
  const withoutFences = withoutDetails.replace(/```[\s\S]*?```/g, " ");
  const firstMeaningful = withoutFences
    .split(/\r?\n/)
    .map((line) =>
      line
        .replace(/^\s{0,3}#{1,6}\s+/, "")
        .replace(/^\s*[-*+]\s+/, "")
        .replace(/^\s*>\s?/, "")
        .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
        .replace(/[`*_~]/g, "")
        .replace(/<[^>]+>/g, " ")
        .replace(/\s+/g, " ")
        .trim(),
    )
    .find(Boolean);
  return firstMeaningful ?? "";
}

function truncateLabel(text: string, maxLen = 54): string {
  if (text.length <= maxLen) return text;
  return `${text.slice(0, maxLen - 1).trimEnd()}…`;
}

export function buildConversationOutline(input: BuildOutlineInput): ConversationOutlineNode[] {
  const nodes: ConversationOutlineNode[] = [];
  let turnNumber = 0;

  const cleanGoal = sanitizeTaskGoal(input.initialMessage);
  if (
    input.showInitialGoal &&
    (cleanGoal || input.initialImages.length > 0 || input.initialArtifacts.length > 0)
  ) {
    turnNumber += 1;
    const excerpt =
      truncateLabel(stripMarkdownPreview(cleanGoal)) ||
      (input.initialArtifacts[0]?.name
        ? input.initialArtifacts[0].name
        : t("app.imageConversation"));
    nodes.push({
      id: "outline-goal",
      domId: "chat-message-goal",
      kind: "user",
      turnNumber,
      title: excerpt,
      sender: t("common.you"),
      timestamp: input.createdAt ?? "",
      artifactCount: input.initialArtifacts.length || undefined,
    });
  }

  for (const item of input.timeline) {
    if (item.type === "date") continue;

    if (item.type === "tool_group") {
      const views = item.messages.map(toStepView);
      const chapters = groupToolChapters(views);
      const lastPhase = chapters
        .map((ch) => ch.label)
        .filter((label): label is string => Boolean(label))
        .at(-1);
      const hasError = chapters.some((ch) => ch.unhealed);
      nodes.push({
        id: `outline-tools-${item.messages[0].id}`,
        domId: `chat-tool-group-${item.messages[0].id}`,
        kind: "tools",
        title: lastPhase
          ? truncateLabel(lastPhase, 42)
          : t("outline.toolsSummary", { count: item.messages.length }),
        timestamp: item.timestamp,
        stepCount: item.messages.length,
        hasError,
      });
      continue;
    }

    const msg = item.message;
    if (msg.sender.type === "user") {
      turnNumber += 1;
      const excerpt =
        truncateLabel(stripMarkdownPreview(msg.content)) ||
        msg.artifacts?.[0]?.name ||
        (msg.images?.length ? t("app.imageConversation") : t("outline.userTurnFallback", { n: turnNumber }));
      nodes.push({
        id: `outline-msg-${msg.id}`,
        domId: `chat-message-${msg.id}`,
        kind: "user",
        turnNumber,
        title: excerpt,
        sender: t("common.you"),
        timestamp: msg.timestamp,
        artifactCount: msg.artifacts?.length || undefined,
      });
      continue;
    }

    const isDelivery =
      msg.kind === "delivery" ||
      msg.id === input.deliveredMessageId ||
      Boolean(msg.artifacts?.length);

    if (isDelivery) {
      const excerpt =
        truncateLabel(stripMarkdownPreview(msg.content)) ||
        msg.artifacts?.[0]?.name ||
        t("outline.deliveryNode");
      nodes.push({
        id: `outline-msg-${msg.id}`,
        domId: `chat-message-${msg.id}`,
        kind: "delivery",
        title: excerpt,
        sender: senderLabel(msg.sender, input.agents, input.resolveConversationTitle),
        timestamp: msg.timestamp,
        artifactCount: msg.artifacts?.length || undefined,
      });
      continue;
    }

    if (!item.grouped && !(msg.kind === "message" && msg.sender.type === "role" && msg.recipients.length > 0)) {
      const excerpt = truncateLabel(stripMarkdownPreview(msg.content));
      if (excerpt) {
        nodes.push({
          id: `outline-msg-${msg.id}`,
          domId: `chat-message-${msg.id}`,
          kind: "reply",
          title: excerpt,
          sender: senderLabel(msg.sender, input.agents, input.resolveConversationTitle),
          timestamp: msg.timestamp,
        });
      }
    }
  }

  if (input.fallbackResult) {
    nodes.push({
      id: "outline-result",
      domId: "chat-message-result",
      kind: "delivery",
      title: truncateLabel(stripMarkdownPreview(input.fallbackResult)) || t("outline.deliveryNode"),
      sender: t("role.assistant"),
      timestamp: "",
    });
  }

  return nodes;
}

// ---- Export ----

function safeFence(content: string): string {
  let maxTicks = 2;
  const matches = content.match(/`+/g);
  if (matches) {
    for (const run of matches) {
      if (run.length > maxTicks) maxTicks = run.length;
    }
  }
  return "`".repeat(maxTicks + 1);
}

function formatToolStepMarkdown(message: ChatMessage): string[] {
  const view = toStepView(message);
  const lines: string[] = [];
  const badgeParts: string[] = [];
  if (view.chip) badgeParts.push(`\`${view.chip}\``);
  if (view.tool?.kind === "run" && view.tool.exit_code !== undefined) {
    badgeParts.push(runExitLabel(view.tool));
  } else if (view.failed) {
    badgeParts.push(t("tool.failed"));
  }
  if (view.durationLabel) badgeParts.push(view.durationLabel);
  const meta = badgeParts.length ? ` (${badgeParts.join(" · ")})` : "";
  lines.push(`- **${view.intent}**${meta}`);

  const tool = view.tool;
  if (tool?.kind === "run") {
    const blockLines: string[] = [];
    if (tool.command) blockLines.push(`$ ${tool.command}`);
    if (tool.stdout) blockLines.push(tool.stdout.trimEnd());
    if (tool.stderr) blockLines.push(`[stderr]\n${tool.stderr.trimEnd()}`);
    else if (tool.error) blockLines.push(`[error]\n${tool.error.trimEnd()}`);
    if (blockLines.length) {
      const body = blockLines.join("\n");
      const fence = safeFence(body);
      lines.push("", `${fence}text`, body, fence);
    }
  } else if (!tool && message.content) {
    const fence = safeFence(message.content);
    lines.push("", `${fence}text`, message.content, fence);
  } else if (tool?.diff) {
    const body = tool.diff.trimEnd();
    const fence = safeFence(body);
    lines.push("", `${fence}diff`, body, fence);
  } else if (tool?.output || tool?.error) {
    const body = [tool.output?.trimEnd(), tool.error ? `[error]\n${tool.error.trimEnd()}` : ""]
      .filter(Boolean)
      .join("\n");
    if (body) {
      const fence = safeFence(body);
      lines.push("", `${fence}text`, body, fence);
    }
  }
  return lines;
}

function exportRows(input: ConversationExportInput) {
  const all = input.scope === "all";
  const rows = all ? input.allMessages ?? [] : input.messages;
  const targetMessages = rows.filter((row) => row.task_id === input.taskId &&
    (!all || input.channels?.has(row.id)) && (input.includeTools || row.kind !== "tool"));
  const resolveChannel = (row: ChatMessage) => all ? input.channels!.get(row.id)! : input.channel;
  return { targetMessages, resolveChannel };
}

export function buildConversationMarkdown(input: ConversationExportInput): string {
  const exportedAt = input.exportedAt ?? new Date();
  const title = input.title.trim() || t("common.untitled");
  const lines: string[] = [`# ${title}`];

  const metaParts: string[] = [];
  metaParts.push(
    `${t("export.metaChannel")}: ${input.scope === "all" ? t("find.scopeAll") : input.channelLabel}`,
  );
  metaParts.push(`${t("export.metaExportedAt")}: ${exportedAt.toISOString()}`);
  lines.push(`> ${metaParts.join(" · ")}`);

  const cleanGoal = sanitizeTaskGoal(input.initialMessage);
  let turnNumber = 0;

  if (
    input.showInitialGoal &&
    (cleanGoal || input.initialImages?.length || input.initialArtifacts?.length)
  ) {
    turnNumber += 1;
    lines.push("", `## ${t("export.turnHeading", { n: turnNumber, who: t("common.you") })}`);
    if (cleanGoal) lines.push("", cleanGoal);
    if (input.initialArtifacts?.length) {
      lines.push(
        "",
        ...input.initialArtifacts.map((artifact) => `- ${t("export.attachment")}: \`${artifact.name}\``),
      );
    }
    if (input.initialImages?.length) {
      lines.push("", `_${t("export.imagesCount", { count: input.initialImages.length })}_`);
    }
  }

  const { targetMessages, resolveChannel } = exportRows(input);

  let pendingTools: ChatMessage[] = [];
  let pendingToolSenderKey = "";

  const flushTools = (): void => {
    if (pendingTools.length === 0) return;
    if (input.includeTools) {
      const who = senderLabel(
        pendingTools[0].sender,
        input.agents,
        input.resolveConversationTitle,
      );
      lines.push(
        "",
        `<details><summary>${t("export.toolsDetailsSummary", { who, count: pendingTools.length })}</summary>`,
        "",
      );
      for (const toolMsg of pendingTools) {
        lines.push(...formatToolStepMarkdown(toolMsg), "");
      }
      lines.push("</details>");
    }
    pendingTools = [];
    pendingToolSenderKey = "";
  };

  for (const msg of targetMessages) {
    if (msg.kind === "tool") {
      const key =
        msg.sender.type === "role"
          ? `role:${msg.sender.role}`
          : msg.sender.type;
      if (pendingTools.length > 0 && pendingToolSenderKey !== key) {
        flushTools();
      }
      pendingTools.push(msg);
      pendingToolSenderKey = key;
      continue;
    }

    flushTools();
    const who = senderLabel(msg.sender, input.agents, input.resolveConversationTitle);
    const time = formatShortTime(msg.timestamp);
    const channelTag =
      input.scope === "all" && input.resolveChannelLabel
        ? ` [${input.resolveChannelLabel(resolveChannel(msg))}]`
        : "";

    let heading: string;
    if (msg.sender.type === "user") {
      turnNumber += 1;
      heading = `${t("export.turnHeading", { n: turnNumber, who })}${channelTag}`;
    } else if (msg.kind === "delivery" || msg.id === input.deliveredMessageId) {
      heading = `${who} · ${t("outline.deliveryNode")}${channelTag}`;
    } else {
      heading = `${who}${channelTag}`;
    }
    if (time) heading += ` (${time})`;

    lines.push("", `## ${heading}`);
    if (msg.quote?.text) {
      const quoted = msg.quote.text
        .split(/\r?\n/)
        .map((line) => `> ${line}`)
        .join("\n");
      lines.push("", quoted);
    }
    if (msg.content.trim()) {
      lines.push("", msg.content.trim());
    }
    if (msg.artifacts?.length) {
      lines.push(
        "",
        ...msg.artifacts.map((artifact) => `- ${t("export.attachment")}: \`${artifact.name}\``),
      );
    }
    if (msg.images?.length) {
      lines.push("", `_${t("export.imagesCount", { count: msg.images.length })}_`);
    }
  }

  flushTools();

  if (input.fallbackResult?.trim()) {
    lines.push("", `## ${t("role.assistant")} · ${t("outline.deliveryNode")}`, "", input.fallbackResult.trim());
  }

  return `${lines.join("\n").trimEnd()}\n`;
}

export function buildConversationJson(input: ConversationExportInput): string {
  const exportedAt = (input.exportedAt ?? new Date()).toISOString();
  const { targetMessages, resolveChannel } = exportRows(input);

  const payload = {
    schema_version: 1,
    exported_at: exportedAt,
    task: {
      title: input.title.trim() || t("common.untitled"),
      status: input.status ?? null,
    },
    scope: input.scope,
    channel: input.scope === "all" ? "all_channels" : input.channelLabel,
    include_tool_steps: input.includeTools,
    initial_goal: input.showInitialGoal ? sanitizeTaskGoal(input.initialMessage) || null : null,
    initial_attachments: input.showInitialGoal ? input.initialArtifacts?.map(a => a.name) ?? [] : [],
    messages: targetMessages.map((msg) => {
      const ch = resolveChannel(msg);
      const row = {
        timestamp: msg.timestamp,
        channel: input.resolveChannelLabel ? input.resolveChannelLabel(ch) : input.channelLabel,
        sender: {
          type: msg.sender.type,
          label: senderLabel(msg.sender, input.agents, input.resolveConversationTitle),
        },
        kind: msg.kind,
      };
      if (msg.kind === "tool") {
        return { ...row, content: toolSearchSegments(msg).join("\n") };
      }
      return {
        ...row,
        quote: msg.quote?.text ?? null,
        content: msg.content,
        artifacts: msg.artifacts?.map(a => a.name) ?? [],
        image_count: msg.images?.length ?? 0,
      };
    }),
    ...(input.fallbackResult?.trim() ? { fallback_result: input.fallbackResult.trim() } : {}),
  };

  return `${JSON.stringify(payload, null, 2)}\n`;
}

export function exportFilename(
  title: string,
  format: ConversationExportFormat,
  now = new Date(),
): string {
  const datePart = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")}`;
  const sanitized = title
    .trim()
    .replace(/[\\/:*?"<>|\x00-\x1f]/g, " ")
    .replace(/\s+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  const slug = sanitized || "conversation";
  const ext = format === "markdown" ? "md" : "json";
  return `polaris-${slug}-${datePart}.${ext}`;
}

export async function downloadConversationFile(
  filename: string,
  content: string,
  format: ConversationExportFormat,
): Promise<boolean> {
  if (window.__POLARIS_SAVE_CONVERSATION__) {
    const saved = await window.__POLARIS_SAVE_CONVERSATION__(filename, content);
    if (saved === false) throw new Error(t("export.errorFailed"));
    return saved === true;
  }
  const mime =
    format === "markdown"
      ? "text/markdown;charset=utf-8"
      : "application/json;charset=utf-8";
  const blob = new Blob([content], { type: mime });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.style.display = "none";
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
  return true;
}
