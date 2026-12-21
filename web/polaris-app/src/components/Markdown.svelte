<script lang="ts">
  import { getContext } from "svelte";
  import DOMPurify from "dompurify";
  import {
    hydrateMathPlaceholders,
    parseMarkdownWithMath,
  } from "../lib/markdown-math";
  import {
    conversationFromLink,
    conversationReferenceContext,
    conversationTextParts,
    conversationTitleContext,
    copyPlainText,
    desktopConversationId,
    documentEntityParts,
    followConversationLink,
    resolveInlineCodeEntity,
    type ConversationReferenceResolver,
    type ConversationTitleResolver,
    type DocumentEntityPart,
  } from "../lib/conversation-link";
  import {
    gitCommitContext,
    type GitCommitResolverContext,
  } from "../lib/git-commits";
  import {
    enhanceCodeBlocks,
    extractCodeBlockText,
    sanitizeCodeClasses,
    setCodeCopyButtonState,
    toggleCodeBlockCollapse,
    toggleCodeBlockWrap,
  } from "../lib/code-blocks";
  import {
    enhanceTableBlocks,
    extractTableMarkdown,
    extractTableTsv,
    setTableCopyButtonState,
    type TableCopyAction,
  } from "../lib/table-blocks";
  import { parseRichMarkdown } from "../lib/rich-markdown";
  import { openExternal } from "../lib/session.svelte";
  import { userMarkdownParts } from "../lib/user-markdown";
  import InlineCardFrame from "./InlineCardFrame.svelte";
  import MermaidDiagram from "./MermaidDiagram.svelte";
  import SummaryCard from "./SummaryCard.svelte";

  let {
    text,
    mode = "document",
    rich = false,
    workspace,
    onSelectChoice,
  }: {
    text: string;
    mode?: "document" | "user";
    rich?: boolean;
    workspace?: string;
    onSelectChoice?: (choice: string, detail?: string) => void;
  } = $props();

  const resolveConversationTitle = getContext<ConversationTitleResolver | undefined>(
    conversationTitleContext,
  );
  const resolveConversationRef = getContext<ConversationReferenceResolver | undefined>(
    conversationReferenceContext,
  );
  const gitContext = getContext<GitCommitResolverContext | undefined>(
    gitCommitContext,
  );

  const BASE_ALLOWED_TAGS = [
    "p", "br", "strong", "em", "del", "code", "pre", "ul", "ol", "li",
    "blockquote", "h1", "h2", "h3", "h4", "h5", "h6", "hr", "table", "thead",
    "tbody", "tr", "th", "td", "a", "input",
  ];
  const RICH_ALLOWED_TAGS = [...BASE_ALLOWED_TAGS, "details", "summary"];
  const BASE_ALLOWED_ATTR = ["href", "title", "start", "align", "type", "checked", "disabled", "class"];
  const RICH_ALLOWED_ATTR = [...BASE_ALLOWED_ATTR, "open"];

  const CALLOUT_LABELS: Record<string, string> = {
    summary: "Summary",
    note: "Note",
    tip: "Tip",
    important: "Important",
    warning: "Warning",
    caution: "Caution",
  };

  type RenderedMarkdown = {
    html: string;
    gitCandidates: string[];
  };

  const resolvedWorkspace = $derived(
    (workspace ?? gitContext?.defaultWorkspace() ?? "").trim(),
  );

  const richBlocks = $derived.by(() => {
    if (mode !== "document" || !rich) return [];
    return parseRichMarkdown(text).map((block) =>
      block.type === "markdown"
        ? { ...block, rendered: renderMarkdown(block.content, true) }
        : block,
    );
  });

  const plainRendered = $derived<RenderedMarkdown>(
    mode === "document" && !rich
      ? renderMarkdown(text, false)
      : { html: "", gitCandidates: [] },
  );

  const gitCandidates = $derived.by(() => {
    if (mode !== "document") return [];
    const set = new Set<string>();
    if (rich) {
      for (const block of richBlocks) {
        if (block.type === "markdown") {
          for (const hash of block.rendered.gitCandidates) set.add(hash);
        }
      }
    } else {
      for (const hash of plainRendered.gitCandidates) set.add(hash);
    }
    return [...set];
  });

  $effect(() => {
    if (mode !== "document" || !gitContext || !resolvedWorkspace) return;
    if (!gitContext.connected() || gitCandidates.length === 0) return;
    gitContext.requestCommits(resolvedWorkspace, gitCandidates);
  });

  const parts = $derived(
    mode === "user"
      ? userMarkdownParts(text, window.location, resolveConversationTitle)
      : [],
  );

  function normalizeDetailsBlocks(source: string): string {
    // Ensure a blank line after </summary> and before </details> so inner
    // Markdown lists/tables render properly even when omitted by the author.
    return source
      .replace(/(<\/summary>)[ \t]*\n(?!\s*\n)/gi, "$1\n\n")
      .replace(/([^\n])\n[ \t]*(<\/details>)/gi, "$1\n\n$2");
  }

  function enhanceCallouts(fragment: DocumentFragment): void {
    for (const bq of fragment.querySelectorAll("blockquote")) {
      const firstP = bq.firstElementChild;
      if (!firstP || firstP.tagName !== "P") continue;
      const firstNode = firstP.firstChild;
      if (!firstNode || firstNode.nodeType !== Node.TEXT_NODE) continue;
      const raw = firstNode.textContent ?? "";
      const match = raw.match(/^\s*\[!(SUMMARY|NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:[ \t]+([^\n]*))?(?:\n|$)/i);
      if (!match) continue;

      const kind = match[1].toLowerCase();
      const customTitle = match[2]?.trim();
      const rest = raw.slice(match[0].length);

      bq.classList.add("callout", `callout-${kind}`);
      bq.setAttribute("data-callout", kind);

      const titleEl = document.createElement("div");
      titleEl.className = "callout-title";
      titleEl.textContent = customTitle || CALLOUT_LABELS[kind] || kind;

      if (rest) {
        firstNode.textContent = rest;
        bq.insertBefore(titleEl, firstP);
      } else {
        firstNode.remove();
        // Remove leading <br> left after [!TAG]\n
        if (firstP.firstChild?.nodeName === "BR") {
          firstP.firstChild.remove();
        }
        if (!firstP.textContent?.trim() && firstP.children.length === 0) {
          firstP.replaceWith(titleEl);
        } else {
          bq.insertBefore(titleEl, firstP);
        }
      }
    }
  }

  function buildEntityElement(
    part: Exclude<DocumentEntityPart, { kind: "text" }>,
    fromCode = false,
  ): HTMLElement {
    if (part.kind === "conversation") {
      const anchor = document.createElement("a");
      anchor.setAttribute("href", part.href);
      anchor.setAttribute("title", part.title);
      anchor.setAttribute("target", "_blank");
      anchor.setAttribute("rel", "noopener noreferrer");
      anchor.classList.add("conversation-link");
      if (part.matchedBy !== "link" || fromCode || part.text !== part.href) {
        anchor.classList.add("entity-chip", "entity-chip-conv");
      }
      anchor.dataset.entityKind = "conversation";
      anchor.dataset.matchedBy = part.matchedBy;
      anchor.textContent = part.text;
      return anchor;
    }

    const badge = document.createElement("span");
    badge.className = "entity-chip entity-chip-commit";
    badge.setAttribute("role", "button");
    badge.setAttribute("tabindex", "0");
    badge.setAttribute("title", part.title);
    badge.setAttribute("aria-label", `${part.text} (${part.title})`);
    badge.dataset.entityKind = "commit";
    badge.dataset.commitHash = part.commit.hash;
    badge.dataset.commitShort = part.commit.short_hash;
    badge.dataset.copyHash = part.copyHash;
    badge.textContent = part.text;
    return badge;
  }

  function enhanceTaskLists(fragment: DocumentFragment): void {
    for (const input of Array.from(fragment.querySelectorAll("input"))) {
      const type = (input.getAttribute("type") ?? "").toLowerCase();
      const li = input.closest("li");
      const isLeadingTaskCheckbox =
        type === "checkbox" &&
        input.hasAttribute("disabled") &&
        li !== null &&
        (input.parentElement === li ||
          (input.parentElement?.tagName === "P" &&
            input.parentElement.parentElement === li &&
            input.parentElement === li.firstElementChild)) &&
        input.previousElementSibling === null &&
        !(input.previousSibling?.textContent?.trim());

      if (!isLeadingTaskCheckbox) {
        input.remove();
        continue;
      }

      const checked = input.hasAttribute("checked");
      for (const attr of Array.from(input.attributes)) {
        const name = attr.name.toLowerCase();
        if (name !== "type" && name !== "disabled" && name !== "checked") {
          input.removeAttribute(attr.name);
        }
      }
      input.setAttribute("type", "checkbox");
      input.setAttribute("disabled", "");
      input.setAttribute("tabindex", "-1");
      input.classList.add("task-list-checkbox");
      if (checked) {
        input.setAttribute("checked", "");
      }

      li.classList.add("task-list-item");
      if (checked) {
        li.classList.add("task-list-item-done");
      }
      const list = li.parentElement;
      if (list && (list.tagName === "UL" || list.tagName === "OL")) {
        list.classList.add("contains-task-list");
      }
    }
  }

  function sanitizeTableAlignment(fragment: DocumentFragment): void {
    for (const el of Array.from(fragment.querySelectorAll("[align]"))) {
      if (el.tagName !== "TH" && el.tagName !== "TD") {
        el.removeAttribute("align");
        continue;
      }
      const val = (el.getAttribute("align") ?? "").trim().toLowerCase();
      if (val === "left" || val === "center" || val === "right") {
        el.setAttribute("align", val);
      } else {
        el.removeAttribute("align");
      }
    }
  }

  function renderMarkdown(raw: string, allowRich: boolean): RenderedMarkdown {
    const input = allowRich ? normalizeDetailsBlocks(raw) : raw;
    const parsed = parseMarkdownWithMath(input);
    const content = DOMPurify.sanitize(parsed.html, {
      ALLOWED_TAGS: allowRich ? RICH_ALLOWED_TAGS : BASE_ALLOWED_TAGS,
      ALLOWED_ATTR: allowRich ? RICH_ALLOWED_ATTR : BASE_ALLOWED_ATTR,
      ADD_URI_SAFE_ATTR: ["align", "type", "checked", "disabled", "class"],
      ALLOWED_URI_REGEXP: /^(?:https?:\/\/|polaris:\/\/conversation\/)/i,
      ALLOW_DATA_ATTR: false,
      RETURN_DOM_FRAGMENT: true,
    });
    sanitizeCodeClasses(content);
    enhanceTaskLists(content);
    sanitizeTableAlignment(content);
    enhanceTableBlocks(content);
    enhanceCodeBlocks(content);
    if (allowRich) {
      enhanceCallouts(content);
    }
    hydrateMathPlaceholders(content, parsed.sentinel, parsed.entries);

    const candidateSet = new Set<string>();
    const activeWs = resolvedWorkspace;
    const entityOptions = {
      desktop: Boolean(window.__POLARIS_BOOTSTRAP__),
      resolveTitle: resolveConversationTitle,
      resolveReference: resolveConversationRef,
      resolveGitCommit: activeWs && gitContext
        ? (hash: string) => gitContext.getCommit(activeWs, hash)
        : undefined,
      onCandidateGitHash: activeWs && gitContext
        ? (hash: string) => {
            candidateSet.add(hash);
          }
        : undefined,
    };

    for (const anchor of Array.from(content.querySelectorAll("a[href]"))) {
      const href = anchor.getAttribute("href")!;
      let decodedHref = href;
      try {
        decodedHref = decodeURI(href);
      } catch {
        // Keep raw href when percent-encoding is malformed.
      }
      const currentText = anchor.textContent ?? "";
      // Marked's GFM autolinker greedily consumes trailing CJK/punctuation after
      // a bare http(s)://.../#conversation/<uuid> URL. Split it back cleanly.
      if (
        !conversationFromLink(href, window.location) &&
        (decodedHref === currentText || href === currentText)
      ) {
        const segments = conversationTextParts(currentText, window.location, resolveConversationTitle);
        if (segments.length > 0 && segments[0].href) {
          anchor.replaceWith(...segments.map((part) => {
            if (!part.href) return document.createTextNode(part.text);
            const next = document.createElement("a");
            next.setAttribute("href", part.href);
            next.setAttribute("title", part.href);
            next.classList.add("conversation-link");
            if (part.replaced) next.classList.add("entity-chip", "entity-chip-conv");
            next.setAttribute("target", "_blank");
            next.setAttribute("rel", "noopener noreferrer");
            next.textContent = part.text;
            return next;
          }));
          continue;
        }
      }
      const convId = conversationFromLink(href, window.location);
      if (!/^https?:\/\//i.test(href) && !desktopConversationId(href)) {
        anchor.removeAttribute("href");
      } else if (convId) {
        anchor.classList.add("conversation-link");
        const trimmed = currentText.trim();
        if (!trimmed || trimmed === href) {
          const resolved = resolveConversationTitle?.(convId);
          if (resolved) {
            anchor.textContent = resolved;
            anchor.classList.add("entity-chip", "entity-chip-conv");
          }
        }
        if (!anchor.getAttribute("title")) {
          anchor.setAttribute("title", href);
        }
      }
      anchor.setAttribute("target", "_blank");
      anchor.setAttribute("rel", "noopener noreferrer");
    }

    // Upgrade standalone inline <code> elements (skipping multi-line <pre> blocks and existing links).
    for (const codeEl of Array.from(content.querySelectorAll("code"))) {
      if (codeEl.closest("pre, a")) continue;
      const entity = resolveInlineCodeEntity(
        codeEl.textContent ?? "",
        window.location,
        entityOptions,
      );
      if (!entity) continue;
      codeEl.replaceWith(buildEntityElement(entity, true));
    }

    // Upgrade bare conversation links, matched task UUIDs/8-char prefixes, and Git commit hashes in prose.
    const walker = document.createTreeWalker(content, NodeFilter.SHOW_TEXT);
    const plainText: Text[] = [];
    while (walker.nextNode()) {
      const node = walker.currentNode as Text;
      if (
        !node.parentElement?.closest(
          "a, code, pre, .entity-chip, .code-block-header, .code-block-expand-bar, .md-table-toolbar, math, .math-inline, .math-block, .math-fallback",
        )
      ) {
        plainText.push(node);
      }
    }
    for (const node of plainText) {
      const segments = documentEntityParts(node.data, window.location, entityOptions);
      if (!segments.some((part) => part.kind !== "text")) continue;
      node.replaceWith(...segments.map((part) =>
        part.kind === "text"
          ? document.createTextNode(part.text)
          : buildEntityElement(part, false),
      ));
    }

    const container = document.createElement("div");
    container.append(content);
    return {
      html: container.innerHTML,
      gitCandidates: [...candidateSet],
    };
  }

  const copiedTimers = new WeakMap<HTMLElement, number>();

  function copyCommitBadge(badge: HTMLElement): void {
    const copyHash = badge.dataset.copyHash || badge.dataset.commitShort || badge.dataset.commitHash;
    const shortHash = badge.dataset.commitShort || copyHash;
    if (!copyHash) return;
    void copyPlainText(copyHash)
      .then(() => {
        badge.dataset.copied = "1";
        const prev = copiedTimers.get(badge);
        if (prev) window.clearTimeout(prev);
        const timer = window.setTimeout(() => {
          delete badge.dataset.copied;
          copiedTimers.delete(badge);
        }, 1400);
        copiedTimers.set(badge, timer);
        if (shortHash) gitContext?.notifyCopied?.(shortHash);
      })
      .catch(() => {
        // Ignore clipboard errors in restricted environments.
      });
  }

  function copyCodeBlock(button: HTMLElement): void {
    const block = button.closest<HTMLElement>(".code-block");
    if (!block) return;
    const text = extractCodeBlockText(block);
    void copyPlainText(text)
      .then(() => {
        setCodeCopyButtonState(button, true);
        const prev = copiedTimers.get(button);
        if (prev) window.clearTimeout(prev);
        const timer = window.setTimeout(() => {
          setCodeCopyButtonState(button, false);
          copiedTimers.delete(button);
        }, 1400);
        copiedTimers.set(button, timer);
      })
      .catch(() => {
        // Ignore clipboard errors in restricted environments.
      });
  }

  function copyTableBlock(button: HTMLElement, action: TableCopyAction): void {
    const block = button.closest<HTMLElement>(".md-table-block");
    if (!block) return;
    const text =
      action === "copy-markdown"
        ? extractTableMarkdown(block)
        : extractTableTsv(block);
    if (!text) return;
    void copyPlainText(text)
      .then(() => {
        setTableCopyButtonState(button, action, true);
        const prev = copiedTimers.get(button);
        if (prev) window.clearTimeout(prev);
        const timer = window.setTimeout(() => {
          setTableCopyButtonState(button, action, false);
          copiedTimers.delete(button);
        }, 1400);
        copiedTimers.set(button, timer);
      })
      .catch(() => {
        // Ignore clipboard errors in restricted environments.
      });
  }

  function interceptInteractions(node: HTMLElement) {
    const onClick = (event: MouseEvent) => {
      const target = event.target as HTMLElement | null;
      const codeActionBtn = target?.closest<HTMLElement>("[data-code-action]");
      if (codeActionBtn) {
        event.preventDefault();
        event.stopPropagation();
        const action = codeActionBtn.dataset.codeAction;
        if (action === "copy") {
          copyCodeBlock(codeActionBtn);
        } else if (action === "wrap") {
          toggleCodeBlockWrap(codeActionBtn);
        } else if (action === "collapse") {
          toggleCodeBlockCollapse(codeActionBtn);
        } else if (action === "expand") {
          toggleCodeBlockCollapse(codeActionBtn, false);
        }
        return;
      }
      const tableActionBtn = target?.closest<HTMLElement>("[data-table-action]");
      if (tableActionBtn) {
        event.preventDefault();
        event.stopPropagation();
        const action = tableActionBtn.dataset.tableAction;
        if (action === "copy-markdown" || action === "copy-tsv") {
          copyTableBlock(tableActionBtn, action);
        }
        return;
      }
      const commitBadge = target?.closest<HTMLElement>(".entity-chip-commit");
      if (commitBadge) {
        if (window.getSelection()?.toString()) return;
        event.preventDefault();
        copyCommitBadge(commitBadge);
        return;
      }
      const anchor = target?.closest("a");
      if (!anchor) return;
      const href = anchor.getAttribute("href");
      if (href && followConversationLink(event, href)) return;
      if (href && /^https?:\/\//i.test(href)) {
        event.preventDefault();
        openExternal(href);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Enter" && event.key !== " ") return;
      const commitBadge = (event.target as HTMLElement | null)?.closest<HTMLElement>(".entity-chip-commit");
      if (!commitBadge) return;
      event.preventDefault();
      copyCommitBadge(commitBadge);
    };
    node.addEventListener("click", onClick);
    node.addEventListener("keydown", onKeyDown);
    return {
      destroy() {
        node.removeEventListener("click", onClick);
        node.removeEventListener("keydown", onKeyDown);
      },
    };
  }
</script>

{#if mode === "user"}
  <p class="markdown user-markdown" data-quote-content data-user-markdown>
    {#each parts as part (part.start)}
      {#if part.code}<code
          data-source-start={part.start}
          data-syntax-start={part.syntax?.start}
          data-syntax-end={part.syntax?.end}
        >{part.text}</code>
      {:else if part.href}<a
          class:conversation-link={Boolean(part.conversationId)}
          data-source-start={part.start}
          data-syntax-start={part.syntax?.start}
          data-syntax-end={part.syntax?.end}
          data-atomic={part.atomic ? "1" : undefined}
          href={part.href}
          title={part.title}
          onclick={(event) => followConversationLink(event, part.href!)}
        >{part.text}</a>
      {:else}<span
          data-source-start={part.start}
          data-syntax-start={part.syntax?.start}
          data-syntax-end={part.syntax?.end}
        >{part.text}</span>
      {/if}
    {/each}
  </p>
{:else if rich}
  <div class="markdown rich-markdown" use:interceptInteractions>
    {#each richBlocks as block, idx (`${block.type}:${idx}`)}
      {#if block.type === "summary"}
        <SummaryCard data={block.data} pending={block.pending} {workspace} />
      {:else if block.type === "mermaid"}
        <MermaidDiagram code={block.code} pending={block.pending} />
      {:else if block.type === "card"}
        <InlineCardFrame
          html={block.html}
          title={block.title}
          pending={block.pending}
          {onSelectChoice}
        />
      {:else}
        <div class="md-segment">{@html block.rendered.html}</div>
      {/if}
    {/each}
  </div>
{:else}
  <div class="markdown" use:interceptInteractions>{@html plainRendered.html}</div>
{/if}

<style>
  .markdown {
    line-height: 1.65;
    overflow-wrap: anywhere;

    /* Syntax highlighting palette (dark default) */
    --hl-comment: #7f8694;
    --hl-keyword: #c678dd;
    --hl-string: #98c379;
    --hl-number: #d19a66;
    --hl-literal: #e5c07b;
    --hl-type: #56b6c2;
    --hl-function: #61afef;
    --hl-attr: #e0a060;
    --hl-tag: #e06c75;
    --hl-var: #7dd3fc;
    --hl-operator: #9ca3af;
    --hl-diff-add: #4ade80;
    --hl-diff-add-bg: rgba(74, 222, 128, 0.14);
    --hl-diff-del: #f87171;
    --hl-diff-del-bg: rgba(248, 113, 113, 0.14);
    --hl-diff-hunk: #60a5fa;
    --hl-diff-hunk-bg: rgba(96, 165, 250, 0.14);
    --hl-diff-meta: #a1a1aa;
  }

  :global(:root[data-theme="light"]) .markdown,
  :global(.theme-preview[data-preview="light"]) .markdown {
    --hl-comment: #6a737d;
    --hl-keyword: #8250df;
    --hl-string: #116329;
    --hl-number: #953800;
    --hl-literal: #7c4d00;
    --hl-type: #0550ae;
    --hl-function: #0969da;
    --hl-attr: #9a3412;
    --hl-tag: #cf222e;
    --hl-var: #0284c7;
    --hl-operator: #57606a;
    --hl-diff-add: #116329;
    --hl-diff-add-bg: rgba(21, 128, 61, 0.12);
    --hl-diff-del: #b91c1c;
    --hl-diff-del-bg: rgba(220, 38, 38, 0.11);
    --hl-diff-hunk: #1d4ed8;
    --hl-diff-hunk-bg: rgba(37, 99, 235, 0.11);
    --hl-diff-meta: #57606a;
  }

  .user-markdown {
    white-space: pre-wrap;
    font-size: 14px;
    line-height: 1.62;
    color: var(--text-primary);
  }

  .markdown > :global(:first-child),
  .md-segment > :global(:first-child) { margin-top: 0; }
  .markdown > :global(:last-child),
  .md-segment > :global(:last-child) { margin-bottom: 0; }
  .markdown :global(p), .markdown :global(ul), .markdown :global(ol), .markdown :global(pre), .markdown :global(blockquote), .markdown :global(table) { margin: 0.75em 0; }
  .markdown :global(h1),
  .markdown :global(h2),
  .markdown :global(h3),
  .markdown :global(h4),
  .markdown :global(h5),
  .markdown :global(h6) {
    font-weight: 650;
    line-height: 1.35;
    color: var(--text-primary);
  }
  .markdown :global(h1) {
    font-size: 1.42em;
    font-weight: 700;
    margin: 1.1em 0 0.5em;
    padding-bottom: 0.25em;
    border-bottom: 1px solid var(--border-subtle);
  }
  .markdown :global(h2) {
    font-size: 1.24em;
    font-weight: 670;
    margin: 1.05em 0 0.42em;
  }
  .markdown :global(h3) {
    font-size: 1.1em;
    font-weight: 640;
    margin: 0.95em 0 0.36em;
  }
  .markdown :global(h4) {
    font-size: 1em;
    font-weight: 620;
    margin: 0.85em 0 0.3em;
    color: var(--text-secondary);
  }
  .markdown :global(h5),
  .markdown :global(h6) {
    font-size: 0.92em;
    font-weight: 600;
    margin: 0.78em 0 0.25em;
    color: var(--text-secondary);
  }
  .markdown :global(ul), .markdown :global(ol) { padding-inline-start: 1.6em; }
  .markdown :global(ul.contains-task-list),
  .markdown :global(ol.contains-task-list) {
    padding-inline-start: 0.25em;
  }
  .markdown :global(li ul.contains-task-list),
  .markdown :global(li ol.contains-task-list) {
    padding-inline-start: 1.45em;
  }
  .markdown :global(li.task-list-item) {
    list-style: none;
    position: relative;
    padding-inline-start: 1.55em;
  }
  .markdown :global(li.task-list-item > p:first-child) {
    margin-top: 0;
  }
  .markdown :global(li.task-list-item > input.task-list-checkbox),
  .markdown :global(li.task-list-item > p:first-child > input.task-list-checkbox) {
    appearance: none;
    -webkit-appearance: none;
    position: absolute;
    left: 0;
    top: 0.3em;
    width: 14px;
    height: 14px;
    margin: 0;
    border-radius: 4px;
    border: 1.5px solid var(--border-strong);
    background: transparent;
    cursor: default;
    vertical-align: middle;
  }
  .markdown :global(li.task-list-item > input.task-list-checkbox:checked),
  .markdown :global(li.task-list-item > p:first-child > input.task-list-checkbox:checked) {
    border-color: var(--status-success);
    background: var(--status-success);
  }
  .markdown :global(li.task-list-item > input.task-list-checkbox:checked::after),
  .markdown :global(li.task-list-item > p:first-child > input.task-list-checkbox:checked::after) {
    content: "";
    position: absolute;
    left: 3.5px;
    top: 1px;
    width: 4px;
    height: 7.5px;
    border: solid #ffffff;
    border-width: 0 1.8px 1.8px 0;
    transform: rotate(42deg);
  }
  .markdown :global(code) {
    font-family: var(--font-mono);
    background: var(--bg-surface-2);
    padding: 0.12em 0.38em;
    border-radius: 4px;
    font-size: 0.9em;
  }
  .markdown :global(pre) {
    padding: 11px 13px;
    border-radius: var(--radius-sm);
    background: var(--bg-code);
    border: 1px solid var(--border-subtle);
    overflow-x: auto;
  }
  .markdown :global(pre code) {
    background: transparent;
    padding: 0;
    font-size: 12px;
  }
  .markdown :global(.code-block) {
    margin: 0.75em 0;
    border-radius: var(--radius-sm);
    background: var(--bg-code);
    border: 1px solid var(--border-subtle);
    overflow: hidden;
  }
  .markdown :global(.code-block-header) {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 5px 8px 5px 12px;
    background: color-mix(in srgb, var(--bg-surface-2) 72%, var(--bg-code));
    border-bottom: 1px solid var(--border-subtle);
    user-select: none;
    -webkit-user-select: none;
  }
  .markdown :global(.code-block-meta) {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .markdown :global(.code-block-lang) {
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 550;
    color: var(--text-muted);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .markdown :global(.code-block-lines) {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
    opacity: 0.78;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .markdown :global(.code-block-actions) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }
  .markdown :global(.code-block-btn) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 7px;
    border-radius: 5px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: 11px;
    font-weight: 520;
    line-height: 1;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }
  .markdown :global(.code-block-btn:hover),
  .markdown :global(.code-block-btn:focus-visible) {
    background: var(--bg-surface);
    border-color: var(--border);
    color: var(--text-primary);
  }
  .markdown :global(.code-block-btn:focus-visible) {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .markdown :global(.code-block-btn[aria-pressed="true"]) {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 32%, transparent);
    color: var(--accent);
  }
  .markdown :global(.code-block-btn[data-copied="1"]) {
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 35%, transparent);
    color: var(--status-success);
  }
  .markdown :global(.code-block > pre) {
    margin: 0;
    border: 0;
    border-radius: 0;
    background: transparent;
    padding: 11px 13px;
    overflow-x: auto;
    transition: max-height 0.2s ease;
  }
  .markdown :global(.code-block.is-collapsed > pre) {
    max-height: 210px;
    overflow-y: hidden;
    mask-image: linear-gradient(to bottom, #000 58%, transparent 100%);
    -webkit-mask-image: linear-gradient(to bottom, #000 58%, transparent 100%);
  }
  .markdown :global(.code-block.is-wrapped > pre) {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    word-break: break-word;
    overflow-x: hidden;
  }
  .markdown :global(.code-block.is-wrapped > pre code) {
    white-space: inherit;
  }
  .markdown :global(.code-block-expand-bar) {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    width: 100%;
    padding: 6px 12px;
    border: 0;
    border-top: 1px solid var(--border-subtle);
    background: color-mix(in srgb, var(--bg-surface-2) 72%, var(--bg-code));
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: 11.5px;
    font-weight: 540;
    cursor: pointer;
    user-select: none;
    -webkit-user-select: none;
    transition: background 0.12s ease, color 0.12s ease;
  }
  .markdown :global(.code-block-expand-bar[hidden]) {
    display: none;
  }
  .markdown :global(.code-block-expand-bar:hover),
  .markdown :global(.code-block-expand-bar:focus-visible) {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }
  .markdown :global(.code-block-expand-bar:focus-visible) {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }

  /* Syntax highlighting tokens */
  .markdown :global(.tok-comment) { color: var(--hl-comment); font-style: italic; }
  .markdown :global(.tok-keyword) { color: var(--hl-keyword); font-weight: 520; }
  .markdown :global(.tok-string) { color: var(--hl-string); }
  .markdown :global(.tok-number) { color: var(--hl-number); }
  .markdown :global(.tok-literal) { color: var(--hl-literal); }
  .markdown :global(.tok-type) { color: var(--hl-type); }
  .markdown :global(.tok-function) { color: var(--hl-function); }
  .markdown :global(.tok-attr) { color: var(--hl-attr); }
  .markdown :global(.tok-tag) { color: var(--hl-tag); }
  .markdown :global(.tok-var) { color: var(--hl-var); }
  .markdown :global(.tok-operator) { color: var(--hl-operator); }
  .markdown :global(.tok-diff-add) {
    color: var(--hl-diff-add);
    background: var(--hl-diff-add-bg);
    border-radius: 2px;
  }
  .markdown :global(.tok-diff-del) {
    color: var(--hl-diff-del);
    background: var(--hl-diff-del-bg);
    border-radius: 2px;
  }
  .markdown :global(.tok-diff-hunk) {
    color: var(--hl-diff-hunk);
    background: var(--hl-diff-hunk-bg);
    border-radius: 2px;
    font-weight: 550;
  }
  .markdown :global(.tok-diff-meta) {
    color: var(--hl-diff-meta);
    font-weight: 550;
  }

  .markdown :global(blockquote) { border-left: 2.5px solid var(--border-strong); padding-left: 12px; color: var(--text-secondary); }

  /* Enhanced Markdown table frame with horizontal scroll & copy toolbar */
  .markdown :global(.md-table-block) {
    margin: 0.75em 0;
    border-radius: var(--radius-sm);
    border: 1px solid var(--border);
    background: var(--bg-surface);
    overflow: hidden;
  }
  .markdown :global(.md-table-toolbar) {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 4px 8px 4px 12px;
    background: color-mix(in srgb, var(--bg-surface-2) 72%, var(--bg-surface));
    border-bottom: 1px solid var(--border-subtle);
    user-select: none;
    -webkit-user-select: none;
  }
  .markdown :global(.md-table-meta) {
    font-family: var(--font-mono);
    font-size: 10.5px;
    color: var(--text-muted);
    opacity: 0.85;
    white-space: nowrap;
  }
  .markdown :global(.md-table-actions) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }
  .markdown :global(.md-table-btn) {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 7px;
    border-radius: 5px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: 11px;
    font-weight: 520;
    line-height: 1;
    cursor: pointer;
    transition: background 0.12s ease, color 0.12s ease, border-color 0.12s ease;
  }
  .markdown :global(.md-table-btn:hover),
  .markdown :global(.md-table-btn:focus-visible) {
    background: var(--bg-surface);
    border-color: var(--border);
    color: var(--text-primary);
  }
  .markdown :global(.md-table-btn:focus-visible) {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .markdown :global(.md-table-btn[data-copied="1"]) {
    background: var(--status-success-soft);
    border-color: color-mix(in srgb, var(--status-success) 35%, transparent);
    color: var(--status-success);
  }
  .markdown :global(.md-table-scroll) {
    width: 100%;
    overflow-x: auto;
  }
  .markdown :global(table) {
    border-collapse: collapse;
    width: 100%;
    min-width: max-content;
  }
  .markdown :global(.md-table-scroll > table) {
    margin: 0;
    display: table;
  }
  .markdown :global(th), .markdown :global(td) {
    border-bottom: 1px solid var(--border-subtle);
    border-right: 1px solid var(--border-subtle);
    padding: 7px 11px;
    text-align: left;
    vertical-align: top;
  }
  .markdown :global(th:last-child), .markdown :global(td:last-child) {
    border-right: 0;
  }
  .markdown :global(tbody tr:last-child td) {
    border-bottom: 0;
  }
  .markdown :global(tbody tr:hover) {
    background: var(--msg-hover-bg);
  }
  .markdown :global(th[align="left"]), .markdown :global(td[align="left"]) { text-align: left; }
  .markdown :global(th[align="center"]), .markdown :global(td[align="center"]) { text-align: center; }
  .markdown :global(th[align="right"]), .markdown :global(td[align="right"]) {
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .markdown :global(th) {
    background: var(--bg-surface-2);
    font-weight: 600;
    border-bottom: 1px solid var(--border);
  }
  .markdown :global(a) { color: var(--link-color); text-decoration: underline; text-underline-offset: 2px; }

  /* KaTeX MathML rendering (100% offline, zero font bundle) */
  .markdown :global(.math-inline) {
    display: inline;
    overflow-wrap: normal;
  }
  .markdown :global(.math-inline math) {
    font-size: 1.02em;
  }
  .markdown :global(.math-block),
  .markdown :global(.math-inline-display) {
    display: block;
    margin: 0.85em 0;
    padding: 0.6em 0.85em;
    overflow-x: auto;
    overflow-y: hidden;
    overflow-wrap: normal;
    text-align: center;
    background: color-mix(in srgb, var(--bg-surface-2) 55%, transparent);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-sm);
  }
  .markdown :global(.math-block math),
  .markdown :global(.math-inline-display math) {
    font-size: 1.08em;
  }
  .markdown :global(.math-fallback) {
    font-family: var(--font-mono);
    font-size: 0.9em;
    color: var(--text-secondary);
  }
  .markdown :global(div.math-block.math-fallback) {
    text-align: left;
  }

  .markdown :global(.entity-chip) {
    display: inline;
    padding: 0.06em 0.44em;
    border-radius: 5px;
    font-size: 0.92em;
    font-weight: 500;
    line-height: 1.45;
    box-decoration-break: clone;
    -webkit-box-decoration-break: clone;
    transition: background 0.12s ease, border-color 0.12s ease, color 0.12s ease;
  }

  .markdown :global(a.entity-chip-conv) {
    color: var(--link-color);
    background: var(--status-info-soft);
    border: 1px solid color-mix(in srgb, var(--link-color) 28%, transparent);
    text-decoration: none;
  }

  .markdown :global(a.entity-chip-conv:hover),
  .markdown :global(a.entity-chip-conv:focus-visible) {
    background: color-mix(in srgb, var(--link-color) 18%, transparent);
    border-color: color-mix(in srgb, var(--link-color) 48%, transparent);
  }

  .markdown :global(.entity-chip-commit) {
    color: var(--status-success);
    background: var(--status-success-soft);
    border: 1px solid color-mix(in srgb, var(--status-success) 30%, transparent);
    cursor: pointer;
  }

  .markdown :global(.entity-chip-commit:hover),
  .markdown :global(.entity-chip-commit:focus-visible) {
    background: color-mix(in srgb, var(--status-success) 20%, transparent);
    border-color: color-mix(in srgb, var(--status-success) 52%, transparent);
  }

  .markdown :global(.entity-chip-commit[data-copied="1"]) {
    border-color: var(--status-success);
    box-shadow: 0 0 0 2px var(--status-success-soft);
  }

  .markdown :global(.entity-chip:focus-visible) {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }

  /* Rich-only progressive disclosure blocks (human-facing assistant replies) */
  .rich-markdown :global(details) {
    margin: 0.75em 0;
    border-radius: var(--radius-sm);
    background: var(--bg-surface-2);
    border: 1px solid var(--border);
    overflow: hidden;
  }

  .rich-markdown :global(details > summary) {
    position: relative;
    padding: 8px 12px 8px 28px;
    cursor: pointer;
    font-size: 12.5px;
    font-weight: 560;
    color: var(--text-secondary);
    list-style: none;
    user-select: none;
    transition: background 0.12s ease, color 0.12s ease;
  }

  .rich-markdown :global(details > summary::-webkit-details-marker) {
    display: none;
  }

  .rich-markdown :global(details > summary::before) {
    content: "";
    position: absolute;
    left: 12px;
    top: 50%;
    width: 6px;
    height: 6px;
    border-right: 1.6px solid currentColor;
    border-bottom: 1.6px solid currentColor;
    transform: translateY(-50%) rotate(-45deg);
    transition: transform 0.14s ease;
    opacity: 0.75;
  }

  .rich-markdown :global(details[open] > summary::before) {
    transform: translateY(-65%) rotate(45deg);
  }

  .rich-markdown :global(details > summary:hover) {
    color: var(--text-primary);
    background: var(--msg-hover-bg);
  }

  .rich-markdown :global(details[open] > summary) {
    color: var(--text-primary);
    border-bottom: 1px solid var(--border-subtle);
  }

  .rich-markdown :global(details > :not(summary)) {
    padding-inline: 13px;
  }

  .rich-markdown :global(details > :nth-child(2)) {
    margin-top: 10px;
  }

  .rich-markdown :global(details > :last-child:not(summary)) {
    margin-bottom: 10px;
  }

  /* Lightweight GitHub-style Callouts */
  .rich-markdown :global(blockquote.callout) {
    margin: 0.75em 0;
    padding: 9px 13px;
    border-left: 3px solid var(--status-info);
    border-radius: 0 var(--radius-sm) var(--radius-sm) 0;
    background: var(--status-info-soft);
    color: var(--text-primary);
  }

  .rich-markdown :global(blockquote.callout-summary),
  .rich-markdown :global(blockquote.callout-note) {
    border-left-color: var(--status-info);
    background: var(--status-info-soft);
  }

  .rich-markdown :global(blockquote.callout-tip) {
    border-left-color: var(--status-success);
    background: var(--status-success-soft);
  }

  .rich-markdown :global(blockquote.callout-important) {
    border-left-color: var(--status-director);
    background: var(--status-director-soft);
  }

  .rich-markdown :global(blockquote.callout-warning) {
    border-left-color: var(--status-warn);
    background: var(--status-warn-soft);
  }

  .rich-markdown :global(blockquote.callout-caution) {
    border-left-color: var(--status-danger);
    background: var(--status-danger-soft);
  }

  .rich-markdown :global(.callout-title) {
    font-size: 12px;
    font-weight: 650;
    margin-bottom: 4px;
    color: var(--text-primary);
  }

  .rich-markdown :global(blockquote.callout > p:last-child) {
    margin-bottom: 0;
  }
</style>
