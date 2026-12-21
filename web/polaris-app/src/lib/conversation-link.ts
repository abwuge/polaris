import { isCandidateGitHash, normalizeCommitSubject } from "./git-commits";
import { t } from "./i18n";
import type { GitCommitSummary } from "./protocol/generated";

declare global {
  interface Window {
    __POLARIS_CONVERSATION_READY__?: () => void;
  }
}

const uuidPattern = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const uuidSource = "[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}";
const desktopPrefix = "polaris://conversation/";
const routePrefix = "#conversation/";
const maxLinkTitleChars = 80;

export const conversationEvent = "polaris-conversation";
export const conversationTitleContext = Symbol("polaris-conversation-title");
export const conversationReferenceContext = Symbol("polaris-conversation-reference");

export type ConversationTitleResolver = (id: string) => string | null;

export type ConversationMatch = {
  id: string;
  title: string;
  matchedBy: "uuid" | "prefix";
};

export type ConversationReferenceResolver = (ref: string) => ConversationMatch | null;

export type DocumentEntityPart =
  | { kind: "text"; text: string }
  | {
      kind: "conversation";
      id: string;
      href: string;
      text: string;
      title: string;
      matchedBy: "link" | "uuid" | "prefix";
      raw: string;
    }
  | {
      kind: "commit";
      commit: GitCommitSummary;
      text: string;
      title: string;
      copyHash: string;
    };

export type DocumentEntityOptions = {
  desktop: boolean;
  resolveTitle?: ConversationTitleResolver;
  resolveReference?: ConversationReferenceResolver;
  resolveGitCommit?: (hash: string) => GitCommitSummary | null | undefined;
  onCandidateGitHash?: (hash: string) => void;
};

export type ConversationTextPart = {
  text: string;
  rawLength: number;
  href?: string;
  conversationId?: string;
  labelOffset: number;
  replaced: boolean;
};

export function conversationId(value: unknown): string | null {
  return typeof value === "string" && value.length === 36 && uuidPattern.test(value)
    ? value.toLowerCase()
    : null;
}

export function normalizeConversationTitle(title: string | null | undefined): string {
  const compact = (title ?? "").replace(/\s+/g, " ").trim();
  if (!compact) return "";
  const chars = Array.from(compact);
  return chars.length > maxLinkTitleChars
    ? chars.slice(0, maxLinkTitleChars - 1).join("").trimEnd() + "…"
    : compact;
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function webBase(location: Location): string | null {
  return location.protocol === "https:" || location.protocol === "http:"
    ? location.origin + location.pathname
    : null;
}

export function conversationUrl(id: string, location: Location, desktop: boolean): string | null {
  const uuid = conversationId(id);
  if (!uuid) return null;
  if (desktop) return desktopPrefix + uuid;
  const base = webBase(location);
  return base ? base + routePrefix + uuid : null;
}

export function conversationFromHash(hash: string): string | null {
  return hash.startsWith(routePrefix) ? conversationId(hash.slice(routePrefix.length)) : null;
}

export function desktopConversationId(href: string): string | null {
  return href.startsWith(desktopPrefix) ? conversationId(href.slice(desktopPrefix.length)) : null;
}

export function conversationFromLink(href: string, location: Location): string | null {
  const base = webBase(location);
  return desktopConversationId(href) ??
    (base && href.startsWith(base) ? conversationFromHash(href.slice(base.length)) : null);
}

export function conversationLinkHtml(url: string, title?: string | null): string {
  const label = normalizeConversationTitle(title) || url;
  return `<a href="${escapeHtml(url)}">${escapeHtml(label)}</a>`;
}

function execCopy(plain: string, html?: string): boolean {
  const focused = document.activeElement;
  const field = document.createElement("textarea");
  field.value = plain;
  field.readOnly = true;
  field.style.cssText = "position:fixed;left:0;top:0;opacity:0;pointer-events:none";
  const onCopy = (event: ClipboardEvent) => {
    if (!event.clipboardData) return;
    event.preventDefault();
    event.clipboardData.setData("text/plain", plain);
    if (html) event.clipboardData.setData("text/html", html);
  };
  document.body.append(field);
  document.addEventListener("copy", onCopy, true);
  try {
    field.select();
    return document.execCommand("copy");
  } finally {
    document.removeEventListener("copy", onCopy, true);
    field.remove();
    if (focused instanceof HTMLElement) focused.focus();
  }
}

export async function copyPlainText(text: string): Promise<void> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return;
    }
  } catch {
    // The desktop WebView may not expose clipboard writes on its custom origin.
  }
  if (!execCopy(text)) throw new Error(t("app.error.copyLinkFailed"));
}

export async function copyConversationLink(url: string, title?: string | null): Promise<void> {
  const label = normalizeConversationTitle(title);
  const html = label ? conversationLinkHtml(url, label) : undefined;
  if (html && navigator.clipboard?.write && typeof ClipboardItem !== "undefined") {
    try {
      await navigator.clipboard.write([
        new ClipboardItem({
          "text/plain": new Blob([url], { type: "text/plain" }),
          "text/html": new Blob([html], { type: "text/html" }),
        }),
      ]);
      return;
    } catch {
      // Fall through to execCommand copy with rich HTML data (e.g. desktop WebView).
    }
  }
  if (html) {
    if (execCopy(url, html)) return;
  }
  await copyPlainText(url);
}

export function followConversationLink(event: MouseEvent, href: string): boolean {
  const id = conversationFromLink(href, window.location);
  if (!id) return false;
  event.preventDefault();
  window.dispatchEvent(new CustomEvent(conversationEvent, { detail: id }));
  return true;
}

function pushBareConversationParts(
  text: string,
  location: Location,
  resolveTitle: ConversationTitleResolver | undefined,
  parts: ConversationTextPart[],
): void {
  if (!text) return;
  const base = webBase(location);
  const prefixes = [escapeRegExp(desktopPrefix)];
  if (base) prefixes.push(escapeRegExp(base + routePrefix));
  const pattern = new RegExp(`(?:${prefixes.join("|")})(${uuidSource})`, "gi");
  let offset = 0;
  for (const match of text.matchAll(pattern)) {
    const start = match.index;
    const href = match[0];
    const end = start + href.length;
    if (start > 0 && /[a-zA-Z0-9+.:/-]/.test(text[start - 1])) continue;
    if (end < text.length && /[a-zA-Z0-9?#/-]/.test(text[end])) continue;
    const id = conversationFromLink(href, location);
    if (!id) continue;
    if (start > offset) {
      const gap = text.slice(offset, start);
      parts.push({ text: gap, rawLength: gap.length, labelOffset: 0, replaced: false });
    }
    const resolved = normalizeConversationTitle(resolveTitle?.(id));
    const display = resolved || href;
    parts.push({
      text: display,
      rawLength: href.length,
      href,
      conversationId: id,
      labelOffset: 0,
      replaced: display !== href,
    });
    offset = end;
  }
  if (offset < text.length) {
    const tail = text.slice(offset);
    parts.push({ text: tail, rawLength: tail.length, labelOffset: 0, replaced: false });
  }
}

export function conversationTextParts(
  text: string,
  location: Location,
  resolveTitle?: ConversationTitleResolver,
): ConversationTextPart[] {
  if (!text) return [];
  const parts: ConversationTextPart[] = [];
  let offset = 0;
  const markdownLink = /\[([^\]\r\n]+)\]\(((?:https?:\/\/|polaris:\/\/)[^\s<>"'()]+)\)/g;
  for (const match of text.matchAll(markdownLink)) {
    const href = match[2];
    const id = conversationFromLink(href, location);
    if (!id) continue;
    const start = match.index;
    const raw = match[0];
    if (start > offset) {
      pushBareConversationParts(text.slice(offset, start), location, resolveTitle, parts);
    }
    const rawLabel = match[1];
    const labelIsUrl = rawLabel.trim() === href;
    const resolved = labelIsUrl ? normalizeConversationTitle(resolveTitle?.(id)) : "";
    const display = resolved || rawLabel;
    parts.push({
      text: display,
      rawLength: raw.length,
      href,
      conversationId: id,
      labelOffset: resolved ? 0 : 1,
      replaced: Boolean(resolved),
    });
    offset = start + raw.length;
  }
  if (offset < text.length) {
    pushBareConversationParts(text.slice(offset), location, resolveTitle, parts);
  }
  return parts;
}

export function formatConversationLinksPlainText(
  text: string,
  location: Location,
  resolveTitle?: ConversationTitleResolver,
): string {
  if (!text) return "";
  return conversationTextParts(text, location, resolveTitle)
    .map((part) => part.text)
    .join("");
}

export function pastedConversationLink(
  clipboardData: DataTransfer,
  location: Location,
): { href: string; title: string } | null {
  if (!clipboardData.types.includes("text/html")) return null;
  const plain = clipboardData.getData("text/plain");
  if (plain && conversationTextParts(plain, location).some((part) => Boolean(part.href))) {
    return null;
  }
  const html = clipboardData.getData("text/html");
  if (!html) return null;
  const doc = new DOMParser().parseFromString(html, "text/html");
  const anchors = Array.from(doc.body.querySelectorAll<HTMLAnchorElement>("a[href]"));
  if (anchors.length !== 1) return null;
  const anchor = anchors[0];
  const href = anchor.getAttribute("href")?.trim() ?? "";
  if (!conversationFromLink(href, location)) return null;
  const bodyText = normalizeConversationTitle(doc.body.textContent);
  const anchorText = normalizeConversationTitle(anchor.textContent);
  if (!anchorText || bodyText !== anchorText) return null;
  const plainNormalized = normalizeConversationTitle(plain);
  if (plainNormalized && plainNormalized !== anchorText) return null;
  return { href, title: anchorText };
}

function isBoundaryBeforeEntity(text: string, start: number): boolean {
  if (start === 0) return true;
  return !/[a-zA-Z0-9_#./:-]/.test(text[start - 1]);
}

function isBoundaryAfterEntity(text: string, end: number, allowUuidTrailing: boolean): boolean {
  if (end >= text.length) return true;
  const next = text[end];
  if (/[a-zA-Z0-9_-]/.test(next)) return false;
  if (allowUuidTrailing && next === "?" && end + 1 < text.length && /[a-zA-Z0-9]/.test(text[end + 1])) {
    return false;
  }
  if (next === "." && end + 1 < text.length && /[a-zA-Z0-9.]/.test(text[end + 1])) return false;
  if (next === "/" && end + 1 < text.length && /[a-zA-Z0-9]/.test(text[end + 1])) return false;
  return true;
}

export function resolveInlineCodeEntity(
  rawCode: string,
  location: Location,
  options: DocumentEntityOptions,
): Exclude<DocumentEntityPart, { kind: "text" }> | null {
  const trimmed = rawCode.trim();
  if (!trimmed || /\s/.test(trimmed)) return null;

  const linkConvId = conversationFromLink(trimmed, location);
  if (linkConvId) {
    const resolved = normalizeConversationTitle(options.resolveTitle?.(linkConvId));
    return {
      kind: "conversation",
      id: linkConvId,
      href: trimmed,
      text: resolved || trimmed,
      title: trimmed,
      matchedBy: "link",
      raw: trimmed,
    };
  }

  if (conversationId(trimmed)) {
    const match = options.resolveReference?.(trimmed);
    if (!match) return null;
    const href = conversationUrl(match.id, location, options.desktop);
    if (!href) return null;
    return {
      kind: "conversation",
      id: match.id,
      href,
      text: match.title,
      title: t("markdown.taskIdTooltip", { id: match.id }),
      matchedBy: match.matchedBy,
      raw: trimmed,
    };
  }

  if (trimmed.length === 8 && /^[0-9a-f]{8}$/i.test(trimmed)) {
    const match = options.resolveReference?.(trimmed);
    if (match) {
      const href = conversationUrl(match.id, location, options.desktop);
      if (href) {
        return {
          kind: "conversation",
          id: match.id,
          href,
          text: match.title,
          title: t("markdown.taskIdTooltip", { id: match.id }),
          matchedBy: match.matchedBy,
          raw: trimmed,
        };
      }
    }
  }

  if (isCandidateGitHash(trimmed)) {
    const normalized = trimmed.toLowerCase();
    options.onCandidateGitHash?.(normalized);
    const commit = options.resolveGitCommit?.(normalized);
    const subject = normalizeCommitSubject(commit?.subject);
    if (commit && subject) {
      return {
        kind: "commit",
        commit,
        text: subject,
        title: t("markdown.commitBadgeTooltip", { hash: commit.short_hash }),
        copyHash: trimmed,
      };
    }
  }

  return null;
}

export function documentEntityParts(
  text: string,
  location: Location,
  options: DocumentEntityOptions,
): DocumentEntityPart[] {
  if (!text) return [];
  const base = webBase(location);
  const prefixes = [escapeRegExp(desktopPrefix)];
  if (base) prefixes.push(escapeRegExp(base + routePrefix));
  const pattern = new RegExp(
    `(?:${prefixes.join("|")})(${uuidSource})|(${uuidSource})|([0-9a-f]{7,40})`,
    "gi",
  );

  const parts: DocumentEntityPart[] = [];
  let offset = 0;

  const pushPart = (start: number, end: number, entity: Exclude<DocumentEntityPart, { kind: "text" }>) => {
    if (start > offset) {
      parts.push({ kind: "text", text: text.slice(offset, start) });
    }
    parts.push(entity);
    offset = end;
  };

  for (const match of text.matchAll(pattern)) {
    const start = match.index;
    const raw = match[0];
    const end = start + raw.length;

    if (match[1]) {
      // Group 1: Bare conversation URL
      if (start > 0 && /[a-zA-Z0-9+.:/-]/.test(text[start - 1])) continue;
      if (end < text.length && /[a-zA-Z0-9?#/-]/.test(text[end])) continue;
      const id = conversationFromLink(raw, location);
      if (!id) continue;
      const resolved = normalizeConversationTitle(options.resolveTitle?.(id));
      pushPart(start, end, {
        kind: "conversation",
        id,
        href: raw,
        text: resolved || raw,
        title: raw,
        matchedBy: "link",
        raw,
      });
      continue;
    }

    if (match[2]) {
      // Group 2: Standalone full 36-char UUID
      if (!isBoundaryBeforeEntity(text, start) || !isBoundaryAfterEntity(text, end, true)) continue;
      const refMatch = options.resolveReference?.(raw);
      if (!refMatch) continue;
      const href = conversationUrl(refMatch.id, location, options.desktop);
      if (!href) continue;
      pushPart(start, end, {
        kind: "conversation",
        id: refMatch.id,
        href,
        text: refMatch.title,
        title: t("markdown.taskIdTooltip", { id: refMatch.id }),
        matchedBy: refMatch.matchedBy,
        raw,
      });
      continue;
    }

    if (match[3]) {
      // Group 3: Standalone 7–40 hex token (task 8-char short prefix or Git commit hash)
      if (!isBoundaryBeforeEntity(text, start) || !isBoundaryAfterEntity(text, end, false)) continue;
      if (raw.length === 8) {
        const refMatch = options.resolveReference?.(raw);
        if (refMatch) {
          const href = conversationUrl(refMatch.id, location, options.desktop);
          if (href) {
            pushPart(start, end, {
              kind: "conversation",
              id: refMatch.id,
              href,
              text: refMatch.title,
              title: t("markdown.taskIdTooltip", { id: refMatch.id }),
              matchedBy: refMatch.matchedBy,
              raw,
            });
            continue;
          }
        }
      }
      if (!isCandidateGitHash(raw)) continue;
      const normalized = raw.toLowerCase();
      options.onCandidateGitHash?.(normalized);
      const commit = options.resolveGitCommit?.(normalized);
      const subject = normalizeCommitSubject(commit?.subject);
      if (commit && subject) {
        pushPart(start, end, {
          kind: "commit",
          commit,
          text: subject,
          title: t("markdown.commitBadgeTooltip", { hash: commit.short_hash }),
          copyHash: raw,
        });
      }
    }
  }

  if (offset < text.length) {
    parts.push({ kind: "text", text: text.slice(offset) });
  }
  return parts;
}

export type ResolvedConversationLink = {
  id: string;
  href: string;
  title: string;
  resolved: boolean;
};

export function resolveConversationLink(
  id: string | null | undefined,
  location: Location,
  desktop: boolean,
  resolveTitle?: ConversationTitleResolver,
): ResolvedConversationLink | null {
  const uuid = conversationId(id);
  if (!uuid) return null;
  const href = conversationUrl(uuid, location, desktop);
  if (!href) return null;
  const resolved = normalizeConversationTitle(resolveTitle?.(uuid));
  return {
    id: uuid,
    href,
    title: resolved || uuid.slice(0, 8),
    resolved: Boolean(resolved),
  };
}

export type ParsedConversationTarget = {
  prefix: string;
  taskId: string;
  suffix: string;
};

export function parseConversationTarget(
  target: string | null | undefined,
): ParsedConversationTarget | null {
  const trimmed = target?.trim();
  if (!trimmed) return null;
  // Avoid mistaking filesystem paths (e.g. worktree paths containing a task UUID) for conversation targets.
  if ((trimmed.includes("/") || trimmed.includes("\\")) && !trimmed.includes(desktopPrefix)) {
    return null;
  }
  const match = new RegExp(`(?:${escapeRegExp(desktopPrefix)})?(${uuidSource})`, "i").exec(trimmed);
  if (!match || match.index === undefined) return null;
  const start = match.index;
  const end = start + match[0].length;
  if (!match[0].toLowerCase().startsWith(desktopPrefix)) {
    if (!isBoundaryBeforeEntity(trimmed, start) || !isBoundaryAfterEntity(trimmed, end, true)) {
      return null;
    }
  }
  return {
    prefix: trimmed.slice(0, start).trim(),
    taskId: match[1].toLowerCase(),
    suffix: trimmed.slice(end).trim(),
  };
}

export function inlineEntityParts(
  text: string,
  location: Location,
  options: DocumentEntityOptions,
): DocumentEntityPart[] {
  if (!text) return [];
  const parts: DocumentEntityPart[] = [];
  let offset = 0;
  const markdownLink = /\[([^\]\r\n]+)\]\(((?:https?:\/\/|polaris:\/\/)[^\s<>"'()]+)\)/g;
  for (const match of text.matchAll(markdownLink)) {
    const href = match[2];
    const id = conversationFromLink(href, location);
    if (!id) continue;
    const start = match.index;
    const raw = match[0];
    if (start > offset) {
      parts.push(...documentEntityParts(text.slice(offset, start), location, options));
    }
    const rawLabel = match[1];
    const resolvedTitle = normalizeConversationTitle(options.resolveTitle?.(id));
    const labelTrimmed = rawLabel.trim();
    const labelIsRawRef =
      labelTrimmed === href ||
      conversationId(labelTrimmed) === id ||
      (labelTrimmed.length === 8 && id.startsWith(labelTrimmed.toLowerCase()));
    const display = labelIsRawRef ? (resolvedTitle || rawLabel) : rawLabel;
    parts.push({
      kind: "conversation",
      id,
      href,
      text: display,
      title: t("markdown.taskIdTooltip", { id }),
      matchedBy: "link",
      raw,
    });
    offset = start + raw.length;
  }
  if (offset < text.length) {
    parts.push(...documentEntityParts(text.slice(offset), location, options));
  }
  return parts;
}

export function formatDocumentEntitiesPlainText(
  text: string,
  location: Location,
  options: DocumentEntityOptions,
): string {
  if (!text) return "";
  return inlineEntityParts(text, location, options)
    .map((part) => part.text)
    .join("");
}
