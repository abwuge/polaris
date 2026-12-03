<script lang="ts">
  import DOMPurify from "dompurify";
  import { marked } from "marked";
  import { conversationTextParts, desktopConversationId, followConversationLink } from "../lib/conversation-link";
  import { openExternal } from "../lib/session.svelte";

  let { text }: { text: string } = $props();

  const html = $derived(renderMarkdown(text));

  function renderMarkdown(text: string): string {
    const content = DOMPurify.sanitize(marked.parse(text, { async: false }), {
      ALLOWED_TAGS: ["p", "br", "strong", "em", "del", "code", "pre", "ul", "ol", "li",
        "blockquote", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "table", "thead",
        "tbody", "tr", "th", "td", "a"],
      ALLOWED_ATTR: ["href", "title", "start"],
      ALLOWED_URI_REGEXP: /^(?:https?:\/\/|polaris:\/\/conversation\/)/i,
      ALLOW_DATA_ATTR: false,
      RETURN_DOM_FRAGMENT: true,
    });
    const walker = document.createTreeWalker(content, NodeFilter.SHOW_TEXT);
    const plainText: Text[] = [];
    while (walker.nextNode()) {
      const node = walker.currentNode as Text;
      if (!node.parentElement?.closest("a, code, pre")) plainText.push(node);
    }
    for (const node of plainText) {
      const parts = conversationTextParts(node.data, window.location);
      if (parts.length === 1) continue;
      node.replaceWith(...parts.map((part) => {
        if (!part.href) return document.createTextNode(part.text);
        const anchor = document.createElement("a");
        anchor.setAttribute("href", part.href);
        anchor.textContent = part.text;
        return anchor;
      }));
    }
    for (const anchor of content.querySelectorAll("a[href]")) {
      const href = anchor.getAttribute("href")!;
      if (!/^https?:\/\//i.test(href) && !desktopConversationId(href)) {
        anchor.removeAttribute("href");
      }
      anchor.setAttribute("target", "_blank");
      anchor.setAttribute("rel", "noopener noreferrer");
    }
    const container = document.createElement("div");
    container.append(content);
    return container.innerHTML;
  }

  function interceptLinks(node: HTMLElement) {
    const onClick = (event: MouseEvent) => {
      const anchor = (event.target as HTMLElement | null)?.closest("a");
      if (!anchor) return;
      const href = anchor.getAttribute("href");
      if (href && followConversationLink(event, href)) return;
      if (href && /^https?:\/\//i.test(href)) {
        event.preventDefault();
        openExternal(href);
      }
    };
    node.addEventListener("click", onClick);
    return {
      destroy() {
        node.removeEventListener("click", onClick);
      },
    };
  }
</script>

<div class="markdown" use:interceptLinks>{@html html}</div>

<style>
  .markdown {
    line-height: 1.65;
    overflow-wrap: anywhere;
  }

  .markdown > :global(:first-child) { margin-top: 0; }
  .markdown > :global(:last-child) { margin-bottom: 0; }
  .markdown :global(p), .markdown :global(ul), .markdown :global(ol), .markdown :global(pre), .markdown :global(blockquote), .markdown :global(table) { margin: 0.75em 0; }
  .markdown :global(h1), .markdown :global(h2), .markdown :global(h3), .markdown :global(h4), .markdown :global(h5), .markdown :global(h6) { font-size: 1.15em; margin: 1em 0 0.4em; }
  .markdown :global(ul), .markdown :global(ol) { padding-inline-start: 1.6em; }
  .markdown :global(code) { font-family: var(--font-mono); background: var(--bg-surface-2); }
  .markdown :global(pre) {
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    overflow-x: auto;
  }
  .markdown :global(blockquote) { border-left: 2px solid var(--border); padding-left: 12px; }
  .markdown :global(table) { border-collapse: collapse; }
  .markdown :global(th), .markdown :global(td) { border: 1px solid var(--border); padding: 5px 8px; text-align: left; }
  .markdown :global(a) { color: var(--accent); text-decoration: underline; }
</style>
