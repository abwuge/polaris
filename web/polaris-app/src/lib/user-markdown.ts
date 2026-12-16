import { Lexer, type Tokens } from "marked";
import { conversationTextParts } from "./conversation-link";

type Part = {
  start: number;
  text: string;
  code?: boolean;
  href?: string;
  syntax?: { start: number; end: number };
};

export function userMarkdownParts(text: string, location: Location): Part[] {
  const parts: Part[] = [];
  let cursor = 0;
  const plain = (until: number) => {
    for (const part of conversationTextParts(text.slice(cursor, until), location)) {
      if (part.text) parts.push({ start: cursor, ...part });
      cursor += part.text.length;
    }
  };

  const projectLine = (line: string, start: number) => {
    if (!line.includes("`")) return;
    for (const token of Lexer.lexInline(line, { gfm: false })) {
      if (token.type === "codespan") {
        const { raw, text: code } = token as Tokens.Codespan;
        const width = /^`+/.exec(raw)![0].length;
        // Marked removes one edge space when both edges are padded.
        const padding = Number(raw.length - 2 * width > code.length);
        plain(start);
        parts.push({
          start: start + width + padding, text: code, code: true,
          syntax: { start, end: start + raw.length },
        });
        cursor = start + raw.length;
      } else if (token.type === "escape" && token.raw === "\\`") {
        plain(start);
        parts.push({ start: start + 1, text: "`", syntax: { start, end: start + token.raw.length } });
        cursor = start + token.raw.length;
      }
      start += token.raw.length;
    }
  };

  if (text.includes("`")) {
    // Marked identifies literal blocks; only its inline code and backtick
    // escape tokens are projected. Never pass authored text through HTML.
    const blocks = Lexer.lex(text, { gfm: false });
    const normalized = text.replace(/\r\n?/g, "\n");
    if (blocks.map(block => block.raw).join("") === normalized) {
      const crlf = text.matchAll(/\r\n/g);
      let next = crlf.next().value;
      let skipped = 0;
      const original = (offset: number) => {
        // Marked normalizes CRLF before block lexing. Keep source offsets.
        while (next && next.index < offset + skipped) {
          skipped++;
          next = crlf.next().value;
        }
        return offset + skipped;
      };
      let offset = 0;
      for (const block of blocks) {
        let start = original(offset);
        offset += block.raw.length;
        const end = original(offset);
        if (block.type === "code" || block.type === "html") continue;
        // Unlike document Markdown, code spans may not consume a chat line break.
        for (const line of text.slice(start, end).split(/(\r\n?|\n)/)) {
          projectLine(line, start);
          start += line.length;
        }
      }
    }
  }
  plain(text.length);
  return parts;
}

export function userMarkdownQuote(root: Element, range: Range, source: string): string {
  let first: { visible: number; source: number } | undefined;
  let last: typeof first;
  let parts = 0;
  for (const part of root.querySelectorAll<HTMLElement>("[data-source-start]")) {
    const node = part.firstChild;
    if (!(node instanceof Text) || !range.intersectsNode(node)) continue;
    const low = range.startContainer === node ? range.startOffset : 0;
    const high = range.endContainer === node ? range.endOffset : node.length;
    if (low >= high) continue;
    const start = Number(part.dataset.sourceStart);
    first ??= {
      visible: start + low,
      source: low === 0 && part.dataset.syntaxStart ? Number(part.dataset.syntaxStart) : start + low,
    };
    last = {
      visible: start + high,
      source: high === node.length && part.dataset.syntaxEnd ? Number(part.dataset.syntaxEnd) : start + high,
    };
    parts++;
  }
  if (!first || !last) return "";
  // A selection within one inline run quotes just its visible characters.
  // Across runs, keep whole boundary delimiters when fully selected, so the
  // exact original substring still reads as code. Copy Selection stays visual.
  return (parts === 1 ? source.slice(first.visible, last.visible) : source.slice(first.source, last.source)).trim();
}
