import { t } from "./i18n";

declare global {
  interface Window {
    __POLARIS_CONVERSATION_READY__?: () => void;
  }
}

const uuidPattern = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const desktopPrefix = "polaris://conversation/";
const routePrefix = "#conversation/";

export const conversationEvent = "polaris-conversation";

export function conversationId(value: unknown): string | null {
  return typeof value === "string" && value.length === 36 && uuidPattern.test(value)
    ? value.toLowerCase()
    : null;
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

export async function copyConversationUrl(url: string): Promise<void> {
  try {
    if (navigator.clipboard) {
      await navigator.clipboard.writeText(url);
      return;
    }
  } catch {
    // The desktop WebView may not expose clipboard writes on its custom origin.
  }
  const focused = document.activeElement;
  const field = document.createElement("textarea");
  field.value = url;
  field.readOnly = true;
  field.style.cssText = "position:fixed;left:0;top:0;opacity:0;pointer-events:none";
  document.body.append(field);
  try {
    field.select();
    if (!document.execCommand("copy")) throw new Error(t("app.error.copyLinkFailed"));
  } finally {
    field.remove();
    if (focused instanceof HTMLElement) focused.focus();
  }
}

export function followConversationLink(event: MouseEvent, href: string): boolean {
  const id = conversationFromLink(href, window.location);
  if (!id) return false;
  event.preventDefault();
  window.dispatchEvent(new CustomEvent(conversationEvent, { detail: id }));
  return true;
}

export function conversationTextParts(text: string, location: Location) {
  const parts: { text: string; href?: string }[] = [];
  let offset = 0;
  for (const match of text.matchAll(/(?:^|[\s(<“（])((?:https?:\/\/|polaris:\/\/)[^\s<>"'”，。；、（）]+)/g)) {
    const candidate = match[1];
    const href = candidate.replace(/\)+$/, "");
    if (!conversationFromLink(href, location)) continue;
    const start = match.index + match[0].length - candidate.length;
    parts.push({ text: text.slice(offset, start) }, { text: href, href });
    offset = start + href.length;
  }
  parts.push({ text: text.slice(offset) });
  return parts;
}
