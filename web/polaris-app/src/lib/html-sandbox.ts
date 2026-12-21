/**
 * Lexical HTML helpers for offline iframe sandboxing (`polaris-card` and
 * Launchpad `preview_html`). Avoids naive regex matching that can be tricked
 * by HTML comments, quoted attributes, processing instructions, CDATA, or
 * raw-text element bodies (`<script>`, `<style>`, `<textarea>`, etc.).
 */

const RAW_TEXT_TAGS = new Set([
  "script",
  "style",
  "textarea",
  "title",
  "xmp",
  "noscript",
]);

function isAsciiWhitespace(ch: string): boolean {
  return ch === " " || ch === "\t" || ch === "\n" || ch === "\r" || ch === "\f";
}

function isTagNameChar(ch: string): boolean {
  const code = ch.charCodeAt(0);
  return (
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    (code >= 48 && code <= 57) ||
    ch === "-" ||
    ch === ":" ||
    ch === "_"
  );
}

/**
 * Advance past an HTML comment starting at `start` (`<!--`).
 * Honors HTML5 abrupt closures (`<!-->`, `<!--->`) and `--!>` endings.
 */
function scanCommentEnd(html: string, start: number): number {
  const afterOpen = start + 4;
  if (html.startsWith(">", afterOpen)) return afterOpen + 1;
  if (html.startsWith("->", afterOpen)) return afterOpen + 2;
  let i = afterOpen;
  while (i < html.length) {
    const dash = html.indexOf("--", i);
    if (dash < 0) return html.length;
    if (html[dash + 2] === ">") return dash + 3;
    if (html[dash + 2] === "!" && html[dash + 3] === ">") return dash + 4;
    i = dash + 1;
  }
  return html.length;
}

/**
 * Scan a tag starting at `start` (`<`), skipping single/double quoted attribute
 * values. Returns the index immediately after `>` (or `html.length` if unclosed).
 */
function scanTagEnd(html: string, start: number): { end: number; closed: boolean } {
  let i = start + 1;
  let quote: string | null = null;
  while (i < html.length) {
    const ch = html[i];
    if (quote) {
      if (ch === quote) quote = null;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === ">") {
      return { end: i + 1, closed: true };
    }
    i++;
  }
  return { end: html.length, closed: false };
}

function scanSpecialEnd(html: string, start: number): number {
  if (html.startsWith("<!--", start)) {
    return scanCommentEnd(html, start);
  }
  if (html.startsWith("<![CDATA[", start)) {
    const end = html.indexOf("]]>", start + 9);
    return end >= 0 ? end + 3 : html.length;
  }
  if (html.startsWith("<?", start)) {
    const end = html.indexOf(">", start + 2);
    return end >= 0 ? end + 1 : html.length;
  }
  if (html.startsWith("<!", start)) {
    const end = html.indexOf(">", start + 2);
    return end >= 0 ? end + 1 : html.length;
  }
  return start + 1;
}

function findRawTextClose(html: string, from: number, tagName: string): number {
  const lower = html.toLowerCase();
  const needle = `</${tagName}`;
  let idx = from;
  while (idx < lower.length) {
    const hit = lower.indexOf(needle, idx);
    if (hit < 0) return html.length;
    let after = hit + needle.length;
    if (after >= html.length) return html.length;
    const next = html[after];
    if (next === ">" || next === "/" || isAsciiWhitespace(next)) {
      const closeEnd = html.indexOf(">", after);
      return closeEnd >= 0 ? closeEnd + 1 : html.length;
    }
    idx = hit + 2;
  }
  return html.length;
}

function parseTagName(html: string, start: number): { name: string; nameEnd: number; closing: boolean } | null {
  let i = start + 1;
  let closing = false;
  if (html[i] === "/") {
    closing = true;
    i++;
  }
  const nameStart = i;
  while (i < html.length && isTagNameChar(html[i])) i++;
  if (i === nameStart) return null;
  const after = html[i];
  if (
    after !== undefined &&
    after !== ">" &&
    after !== "/" &&
    !isAsciiWhitespace(after)
  ) {
    return null;
  }
  return {
    name: html.slice(nameStart, i).toLowerCase(),
    nameEnd: i,
    closing,
  };
}

function isMetaRefreshTag(tagSlice: string): boolean {
  // Walk attributes inside `<meta ...>` to check http-equiv="refresh" (case-insensitive).
  let i = 5; // right after `<meta`
  const end = tagSlice.endsWith(">") ? tagSlice.length - 1 : tagSlice.length;
  while (i < end) {
    while (i < end && (isAsciiWhitespace(tagSlice[i]) || tagSlice[i] === "/")) i++;
    if (i >= end) break;
    const attrStart = i;
    while (
      i < end &&
      !isAsciiWhitespace(tagSlice[i]) &&
      tagSlice[i] !== "=" &&
      tagSlice[i] !== "/" &&
      tagSlice[i] !== ">"
    ) {
      i++;
    }
    const attrName = tagSlice.slice(attrStart, i).toLowerCase();
    while (i < end && isAsciiWhitespace(tagSlice[i])) i++;
    let attrValue = "";
    if (tagSlice[i] === "=") {
      i++;
      while (i < end && isAsciiWhitespace(tagSlice[i])) i++;
      if (i < end && (tagSlice[i] === '"' || tagSlice[i] === "'")) {
        const q = tagSlice[i++];
        const valStart = i;
        while (i < end && tagSlice[i] !== q) i++;
        attrValue = tagSlice.slice(valStart, i);
        if (i < end && tagSlice[i] === q) i++;
      } else {
        const valStart = i;
        while (i < end && !isAsciiWhitespace(tagSlice[i]) && tagSlice[i] !== ">") i++;
        attrValue = tagSlice.slice(valStart, i);
      }
    }
    if (attrName === "http-equiv" && attrValue.trim().toLowerCase() === "refresh") {
      return true;
    }
  }
  return false;
}

/**
 * Strip `<meta http-equiv="refresh" ...>` tags outside comments, CDATA, PIs,
 * and raw-text elements so offline sandboxed previews cannot navigate outbound.
 */
export function stripMetaRefresh(html: string): string {
  if (!html) return html;
  let out = "";
  let last = 0;
  let i = 0;

  while (i < html.length) {
    const lt = html.indexOf("<", i);
    if (lt < 0) break;

    if (html.startsWith("<!--", lt) || html.startsWith("<![CDATA[", lt) || html.startsWith("<?", lt) || html.startsWith("<!", lt)) {
      i = scanSpecialEnd(html, lt);
      continue;
    }

    const parsed = parseTagName(html, lt);
    if (!parsed) {
      i = lt + 1;
      continue;
    }

    const { end, closed } = scanTagEnd(html, lt);
    if (!parsed.closing && parsed.name === "meta") {
      const tagSlice = html.slice(lt, end);
      if (isMetaRefreshTag(tagSlice)) {
        out += html.slice(last, lt);
        last = end;
      }
      i = end;
      continue;
    }

    if (!parsed.closing && closed && RAW_TEXT_TAGS.has(parsed.name)) {
      const isSelfClosing = html[end - 2] === "/";
      i = isSelfClosing ? end : findRawTextClose(html, end, parsed.name);
      continue;
    }

    i = end;
  }

  if (last === 0) return html;
  return out + html.slice(last);
}

export interface HtmlPrologScan {
  bomEnd: number;
  doctypeEnd: number | null;
  htmlEnd: number | null;
  headEnd: number | null;
  hasFullDoc: boolean;
}

/**
 * Scan only the leading HTML prolog (whitespace, comments, PI, CDATA,
 * `<!doctype>`, `<html>`, `<head>`). Stops at the first non-prolog token so
 * comments or body tags cannot spoof document headers.
 */
export function scanHtmlProlog(html: string): HtmlPrologScan {
  const bomEnd = html.startsWith("\uFEFF") ? 1 : 0;
  let i = bomEnd;
  let doctypeEnd: number | null = null;
  let htmlEnd: number | null = null;
  let headEnd: number | null = null;

  while (i < html.length) {
    while (i < html.length && isAsciiWhitespace(html[i])) i++;
    if (i >= html.length || html[i] !== "<") break;

    if (html.startsWith("<!--", i)) {
      const end = scanCommentEnd(html, i);
      if (end >= html.length && !html.endsWith("-->") && !html.endsWith("--!>") && !html.startsWith("<!-->", i) && !html.startsWith("<!--->", i)) {
        // Unclosed comment: do not inject inside it.
        break;
      }
      i = end;
      continue;
    }
    if (html.startsWith("<![CDATA[", i)) {
      const end = html.indexOf("]]>", i + 9);
      if (end < 0) break;
      i = end + 3;
      continue;
    }
    if (html.startsWith("<?", i)) {
      const end = html.indexOf(">", i + 2);
      if (end < 0) break;
      i = end + 1;
      continue;
    }
    if (/^<!doctype(?:\s|>)/i.test(html.slice(i, i + 10))) {
      const { end, closed } = scanTagEnd(html, i);
      if (!closed) break;
      if (doctypeEnd === null && htmlEnd === null && headEnd === null) {
        doctypeEnd = end;
      }
      i = end;
      continue;
    }

    const parsed = parseTagName(html, i);
    if (!parsed || parsed.closing) break;
    const { end, closed } = scanTagEnd(html, i);
    if (!closed) break;

    if (parsed.name === "html" && htmlEnd === null && headEnd === null) {
      htmlEnd = end;
      i = end;
      continue;
    }
    if (parsed.name === "head" && headEnd === null) {
      headEnd = end;
      break;
    }
    // Any other leading element (`<script>`, `<div>`, `<header>`, `<body>`, etc.) ends the prolog.
    break;
  }

  return {
    bomEnd,
    doctypeEnd,
    htmlEnd,
    headEnd,
    hasFullDoc: doctypeEnd !== null || htmlEnd !== null || headEnd !== null,
  };
}

export function hasFullHtmlDocument(html: string): boolean {
  return scanHtmlProlog(html).hasFullDoc;
}

export function injectIntoHtmlHeadLexical(html: string, fragment: string): string {
  const prolog = scanHtmlProlog(html);
  if (prolog.headEnd !== null) {
    return `${html.slice(0, prolog.headEnd)}\n${fragment}${html.slice(prolog.headEnd)}`;
  }
  if (prolog.htmlEnd !== null) {
    return `${html.slice(0, prolog.htmlEnd)}<head>${fragment}</head>${html.slice(prolog.htmlEnd)}`;
  }
  if (prolog.doctypeEnd !== null) {
    return `${html.slice(0, prolog.doctypeEnd)}\n${fragment}${html.slice(prolog.doctypeEnd)}`;
  }
  return `${html.slice(0, prolog.bomEnd)}${fragment}\n${html.slice(prolog.bomEnd)}`;
}

/**
 * Insert a script/fragment immediately before the last real `</body>` or
 * `</html>` closing tag, skipping comments, CDATA, PIs, quoted attributes,
 * and raw-text elements (`<script>`, `<style>`, `<textarea>`, etc.).
 */
export function insertBeforeDocumentEnd(html: string, fragment: string): string {
  let lastBodyClose = -1;
  let lastHtmlClose = -1;
  let i = 0;

  while (i < html.length) {
    const lt = html.indexOf("<", i);
    if (lt < 0) break;

    if (html.startsWith("<!--", lt) || html.startsWith("<![CDATA[", lt) || html.startsWith("<?", lt) || html.startsWith("<!", lt)) {
      i = scanSpecialEnd(html, lt);
      continue;
    }

    const parsed = parseTagName(html, lt);
    if (!parsed) {
      i = lt + 1;
      continue;
    }

    const { end, closed } = scanTagEnd(html, lt);
    if (parsed.closing && closed) {
      if (parsed.name === "body") lastBodyClose = lt;
      else if (parsed.name === "html") lastHtmlClose = lt;
      i = end;
      continue;
    }

    if (!parsed.closing && closed && RAW_TEXT_TAGS.has(parsed.name)) {
      const isSelfClosing = html[end - 2] === "/";
      i = isSelfClosing ? end : findRawTextClose(html, end, parsed.name);
      continue;
    }

    i = end;
  }

  const target = lastBodyClose >= 0 ? lastBodyClose : lastHtmlClose;
  if (target >= 0) {
    return `${html.slice(0, target)}${fragment}${html.slice(target)}`;
  }
  return `${html}\n${fragment}`;
}
