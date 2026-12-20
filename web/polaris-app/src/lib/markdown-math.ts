import DOMPurify from "dompurify";
import katex from "katex";
import { Marked, type TokenizerAndRendererExtension } from "marked";

export interface MathEntry {
  tex: string;
  raw: string;
  display: boolean;
  block: boolean;
}

export interface MathParseResult {
  html: string;
  sentinel: string;
  entries: MathEntry[];
}

interface ParseContext {
  sentinel: string;
  entries: MathEntry[];
}

let activeContext: ParseContext | null = null;

function isEscaped(src: string, idx: number): boolean {
  let backslashes = 0;
  for (let i = idx - 1; i >= 0 && src[i] === "\\"; i -= 1) {
    backslashes += 1;
  }
  return backslashes % 2 === 1;
}

function findInlineDollarClose(src: string): number {
  if (src.length < 3 || src[0] !== "$" || src[1] === "$") return -1;
  if (/\s/.test(src[1])) return -1;
  for (let i = 1; i < src.length; i += 1) {
    const ch = src[i];
    if (ch === "\n" && (src[i + 1] === "\n" || (src[i + 1] === "\r" && src[i + 2] === "\n"))) {
      return -1;
    }
    if (ch === "$" && !isEscaped(src, i)) {
      if (src[i + 1] === "$") return -1;
      if (/\s/.test(src[i - 1])) return -1;
      if (i + 1 < src.length && /[0-9A-Za-z]/.test(src[i + 1])) return -1;
      return i;
    }
  }
  return -1;
}

function findDelimClose(src: string, openLen: number, closeDelim: string): number {
  for (let i = openLen; i <= src.length - closeDelim.length; i += 1) {
    if (src.startsWith(closeDelim, i) && !isEscaped(src, i)) {
      return i;
    }
  }
  return -1;
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function pickSentinel(source: string): string {
  let token = "\uE000PMATH";
  while (source.includes(token)) {
    token += "X";
  }
  return token;
}

const mathBlockExtension: TokenizerAndRendererExtension = {
  name: "mathBlock",
  level: "block",
  start(src: string) {
    const match = src.match(/(?:^|\r?\n)[ ]{0,3}(?:\$\$|\\\[)/);
    if (!match || match.index === undefined) return -1;
    if (match[0].startsWith("\r\n")) return match.index + 2;
    if (match[0].startsWith("\n")) return match.index + 1;
    return match.index;
  },
  tokenizer(src: string) {
    const openMatch = src.match(/^[ ]{0,3}(\$\$|\\\[)/);
    if (!openMatch) return undefined;
    const delim = openMatch[1];
    const closeDelim = delim === "$$" ? "$$" : "\\]";
    const startIdx = openMatch[0].length;
    const closeIdx = findDelimClose(src, startIdx, closeDelim);
    if (closeIdx === -1) return undefined;
    const afterClose = src.slice(closeIdx + closeDelim.length);
    const tailMatch = afterClose.match(/^[ \t]*(?:\r?\n|$)/);
    if (!tailMatch) return undefined;
    const text = src.slice(startIdx, closeIdx).trim();
    if (!text) return undefined;
    const raw = src.slice(0, closeIdx + closeDelim.length + tailMatch[0].length);
    return {
      type: "mathBlock",
      raw,
      text,
    };
  },
  renderer(token) {
    if (!activeContext) return token.raw;
    const tex = typeof token.text === "string" ? token.text : "";
    const idx =
      activeContext.entries.push({
        tex,
        raw: token.raw,
        display: true,
        block: true,
      }) - 1;
    return `<p>${activeContext.sentinel}_B_${idx}\uE001</p>\n`;
  },
};

const mathInlineExtension: TokenizerAndRendererExtension = {
  name: "mathInline",
  level: "inline",
  start(src: string) {
    return src.search(/\$|\\\(|\\\[/);
  },
  tokenizer(src: string) {
    if (src.startsWith("$$")) {
      const closeIdx = findDelimClose(src, 2, "$$");
      if (closeIdx === -1) return undefined;
      const text = src.slice(2, closeIdx).trim();
      if (!text) return undefined;
      return {
        type: "mathInline",
        raw: src.slice(0, closeIdx + 2),
        text,
        display: true,
      };
    }
    if (src.startsWith("\\[")) {
      const closeIdx = findDelimClose(src, 2, "\\]");
      if (closeIdx === -1) return undefined;
      const text = src.slice(2, closeIdx).trim();
      if (!text) return undefined;
      return {
        type: "mathInline",
        raw: src.slice(0, closeIdx + 2),
        text,
        display: true,
      };
    }
    if (src.startsWith("\\(")) {
      const closeIdx = findDelimClose(src, 2, "\\)");
      if (closeIdx === -1) return undefined;
      const text = src.slice(2, closeIdx).trim();
      if (!text) return undefined;
      return {
        type: "mathInline",
        raw: src.slice(0, closeIdx + 2),
        text,
        display: false,
      };
    }
    if (src.startsWith("$")) {
      const closeIdx = findInlineDollarClose(src);
      if (closeIdx === -1) return undefined;
      const text = src.slice(1, closeIdx);
      if (!text.trim()) return undefined;
      return {
        type: "mathInline",
        raw: src.slice(0, closeIdx + 1),
        text,
        display: false,
      };
    }
    return undefined;
  },
  renderer(token) {
    if (!activeContext) return token.raw;
    const tex = typeof token.text === "string" ? token.text : "";
    const display = Boolean((token as { display?: boolean }).display);
    const idx =
      activeContext.entries.push({
        tex,
        raw: token.raw,
        display,
        block: false,
      }) - 1;
    return `${activeContext.sentinel}_${display ? "D" : "I"}_${idx}\uE001`;
  },
};

const mathMarked = new Marked({ gfm: true });
mathMarked.use({
  extensions: [mathBlockExtension, mathInlineExtension],
});

export function parseMarkdownWithMath(input: string): MathParseResult {
  const sentinel = pickSentinel(input);
  const entries: MathEntry[] = [];
  const prev = activeContext;
  activeContext = { sentinel, entries };
  try {
    const html = mathMarked.parse(input, { async: false });
    return { html, sentinel, entries };
  } finally {
    activeContext = prev;
  }
}

function renderMathElement(entry: MathEntry, asBlock: boolean): HTMLElement {
  let rendered = "";
  try {
    rendered = katex.renderToString(entry.tex, {
      output: "mathml",
      displayMode: entry.display,
      throwOnError: false,
      strict: "ignore",
      trust: false,
      errorColor: "#ef4444",
      maxSize: 10,
      maxExpand: 1000,
    });
  } catch {
    rendered = "";
  }

  if (rendered) {
    const sanitized = DOMPurify.sanitize(rendered, {
      USE_PROFILES: { mathMl: true },
      ADD_FORBID_CONTENTS: ["annotation", "annotation-xml"],
      FORBID_ATTR: ["href"],
      ALLOW_DATA_ATTR: false,
      RETURN_DOM_FRAGMENT: true,
    });
    const mathEl = sanitized.querySelector("math");
    if (mathEl) {
      mathEl.setAttribute("aria-label", entry.tex);
      const wrapper = document.createElement(asBlock ? "div" : "span");
      wrapper.className = asBlock
        ? "math-block"
        : entry.display
          ? "math-inline math-inline-display"
          : "math-inline";
      wrapper.append(mathEl);
      return wrapper;
    }
  }

  const fallback = document.createElement(asBlock ? "div" : "code");
  fallback.className = asBlock ? "math-block math-fallback" : "math-fallback";
  if (asBlock) {
    const code = document.createElement("code");
    code.textContent = entry.raw.trim();
    fallback.append(code);
  } else {
    fallback.textContent = entry.raw;
  }
  return fallback;
}

export function hydrateMathPlaceholders(
  fragment: DocumentFragment,
  sentinel: string,
  entries: MathEntry[],
): void {
  if (entries.length === 0) return;

  const escaped = escapeRegExp(sentinel);
  const exactBlockRe = new RegExp(`^\\s*${escaped}_B_(\\d+)\\uE001\\s*$`);
  const tokenRe = new RegExp(`${escaped}_([BDI])_(\\d+)\\uE001`, "g");

  const walker = document.createTreeWalker(fragment, NodeFilter.SHOW_TEXT);
  const targets: Text[] = [];
  while (walker.nextNode()) {
    const node = walker.currentNode as Text;
    if (node.data.includes(sentinel) && !node.parentElement?.closest("code, pre")) {
      targets.push(node);
    }
  }

  for (const node of targets) {
    const parent = node.parentElement;
    if (parent && parent.tagName === "P" && parent.childNodes.length === 1) {
      const exactMatch = exactBlockRe.exec(node.data);
      if (exactMatch) {
        const entry = entries[Number(exactMatch[1])];
        if (entry) {
          parent.replaceWith(renderMathElement(entry, true));
          continue;
        }
      }
    }

    tokenRe.lastIndex = 0;
    const replacement: Node[] = [];
    let cursor = 0;
    let match: RegExpExecArray | null;
    while ((match = tokenRe.exec(node.data)) !== null) {
      if (match.index > cursor) {
        replacement.push(document.createTextNode(node.data.slice(cursor, match.index)));
      }
      const entry = entries[Number(match[2])];
      if (entry) {
        replacement.push(renderMathElement(entry, false));
      } else {
        replacement.push(document.createTextNode(match[0]));
      }
      cursor = match.index + match[0].length;
    }
    if (replacement.length === 0) continue;
    if (cursor < node.data.length) {
      replacement.push(document.createTextNode(node.data.slice(cursor)));
    }
    node.replaceWith(...replacement);
  }
}
