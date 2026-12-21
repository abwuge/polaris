export interface ArtifactRef {
  id: string;
  name: string;
  mime: string;
  size_bytes: number;
  sha256: string;
}

export type PreviewMode = "inline" | "panel" | "modal";

export interface PreviewContext {
  artifact: ArtifactRef;
  bytes: Uint8Array;
  config: Record<string, string>;
  theme: "dark" | "light";
  mode: PreviewMode;
  onDownload?: () => void;
  onExpand?: () => void;
}

export interface ArtifactPreviewPlugin {
  id: string;
  packageId: string;
  label: string;
  canPreview(artifact: ArtifactRef, config: Record<string, string>): boolean;
  shouldInline?(artifact: ArtifactRef, config: Record<string, string>): boolean;
  mount(host: HTMLElement, ctx: PreviewContext): () => void;
  setTheme?(host: HTMLElement, theme: "dark" | "light"): void;
}

const themeListeners = new WeakMap<HTMLElement, (theme: "dark" | "light") => void>();

type FormatKind = "html" | "svg" | "markdown" | "json" | "csv" | "pdf" | "text";

const TEXT_EXTENSIONS = new Set([
  "txt", "log", "css", "js", "mjs", "cjs", "ts", "tsx", "jsx",
  "xml", "yaml", "yml", "toml", "rs", "py", "sh", "bash", "zsh",
  "sql", "svelte", "go", "java", "c", "cpp", "h", "hpp", "diff", "patch", "ini", "conf",
]);

function extOf(name: string): string {
  const dot = name.lastIndexOf(".");
  return dot >= 0 ? name.slice(dot + 1).toLowerCase() : "";
}

function detectFormat(artifact: ArtifactRef): FormatKind | null {
  const mime = artifact.mime.toLowerCase().split(";")[0].trim();
  const ext = extOf(artifact.name);
  if (mime === "text/html" || ext === "html" || ext === "htm") return "html";
  if (mime === "image/svg+xml" || ext === "svg") return "svg";
  if (mime === "text/markdown" || ext === "md" || ext === "markdown") return "markdown";
  if (mime === "application/json" || ext === "json") return "json";
  if (mime === "text/csv" || ext === "csv") return "csv";
  if (mime === "application/pdf" || ext === "pdf") return "pdf";
  if (
    mime === "text/plain" ||
    mime === "text/css" ||
    mime === "text/javascript" ||
    mime === "application/javascript" ||
    mime === "application/xml" ||
    mime === "text/xml" ||
    mime === "text/yaml" ||
    mime === "application/x-yaml" ||
    TEXT_EXTENSIONS.has(ext)
  ) {
    return "text";
  }
  return null;
}

function parseBool(value: string | undefined, fallback: boolean): boolean {
  if (value === undefined || value.trim() === "") return fallback;
  const v = value.trim().toLowerCase();
  if (v === "true" || v === "1" || v === "yes" || v === "on") return true;
  if (v === "false" || v === "0" || v === "no" || v === "off") return false;
  return fallback;
}

function parsePositiveInt(value: string | undefined, fallback: number): number {
  const n = Number.parseInt(value ?? "", 10);
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

export const DEFAULT_CSV_MAX_ROWS = 1000;
export const DEFAULT_TEXT_MAX_LINES = 2000;
export const DEFAULT_JSON_MAX_NODES = 2000;
export const JSON_SEARCH_DEBOUNCE_MS = 120;

const RAW_TEXT_TAGS = new Set([
  "script",
  "style",
  "textarea",
  "title",
  "xmp",
  "iframe",
  "noembed",
  "noframes",
]);

function isAsciiWhitespace(ch: string): boolean {
  return ch === " " || ch === "\t" || ch === "\n" || ch === "\r" || ch === "\f";
}

function isTagNameDelimiter(ch: string | undefined): boolean {
  return ch === undefined || isAsciiWhitespace(ch) || ch === "/" || ch === ">";
}

function findStartTagEnd(html: string, start: number): number {
  const len = html.length;
  let i = start;
  let afterEquals = false;
  while (i < len) {
    const ch = html[i];
    if (ch === ">") return i + 1;
    if (isAsciiWhitespace(ch)) {
      i++;
      continue;
    }
    if (afterEquals && (ch === '"' || ch === "'")) {
      const close = html.indexOf(ch, i + 1);
      if (close === -1) return -1;
      i = close + 1;
      afterEquals = false;
      continue;
    }
    if (ch === "=") {
      afterEquals = true;
      i++;
      continue;
    }
    if (afterEquals) {
      while (i < len && !isAsciiWhitespace(html[i]) && html[i] !== ">") {
        i++;
      }
      afterEquals = false;
      continue;
    }
    while (i < len && !isAsciiWhitespace(html[i]) && html[i] !== "=" && html[i] !== ">") {
      i++;
    }
  }
  return -1;
}

function findCommentEnd(html: string, i: number): number {
  if (html[i + 4] === ">") return i + 5;
  if (html.startsWith("->", i + 4)) return i + 6;
  const closeNormal = html.indexOf("-->", i + 4);
  const closeBang = html.indexOf("--!>", i + 4);
  if (closeNormal === -1 && closeBang === -1) return -1;
  if (closeNormal !== -1 && (closeBang === -1 || closeNormal < closeBang)) {
    return closeNormal + 3;
  }
  return closeBang + 4;
}

function decodeHtmlAttrEntities(value: string): string {
  return value.replace(/&#x([0-9a-f]+);?|&#([0-9]+);?|&(amp|lt|gt|quot|apos);/gi, (match, hex, dec, named) => {
    if (hex) {
      const cp = Number.parseInt(hex, 16);
      return Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : match;
    }
    if (dec) {
      const cp = Number.parseInt(dec, 10);
      return Number.isFinite(cp) && cp >= 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : match;
    }
    switch ((named as string).toLowerCase()) {
      case "amp":
        return "&";
      case "lt":
        return "<";
      case "gt":
        return ">";
      case "quot":
        return '"';
      case "apos":
        return "'";
      default:
        return match;
    }
  });
}

function isMetaRefreshTag(tagContent: string): boolean {
  // tagContent is the slice after "<meta" up to (not including) the closing ">"
  const len = tagContent.length;
  let i = 0;
  while (i < len) {
    while (i < len && (isAsciiWhitespace(tagContent[i]) || tagContent[i] === "/")) i++;
    if (i >= len) break;
    const nameStart = i;
    while (
      i < len &&
      !isAsciiWhitespace(tagContent[i]) &&
      tagContent[i] !== "=" &&
      tagContent[i] !== "/" &&
      tagContent[i] !== ">"
    ) {
      i++;
    }
    const name = tagContent.slice(nameStart, i).toLowerCase();
    while (i < len && isAsciiWhitespace(tagContent[i])) i++;
    let value = "";
    if (i < len && tagContent[i] === "=") {
      i++;
      while (i < len && isAsciiWhitespace(tagContent[i])) i++;
      if (i < len && (tagContent[i] === '"' || tagContent[i] === "'")) {
        const quote = tagContent[i++];
        const valStart = i;
        const close = tagContent.indexOf(quote, i);
        if (close === -1) {
          value = tagContent.slice(valStart);
          i = len;
        } else {
          value = tagContent.slice(valStart, close);
          i = close + 1;
        }
      } else {
        const valStart = i;
        while (i < len && !isAsciiWhitespace(tagContent[i]) && tagContent[i] !== ">") {
          i++;
        }
        value = tagContent.slice(valStart, i);
      }
    }
    if (name === "http-equiv" && decodeHtmlAttrEntities(value).trim().toLowerCase() === "refresh") {
      return true;
    }
  }
  return false;
}

function findRawTextCloseEnd(html: string, from: number, tagName: string): number {
  const len = html.length;
  const closePrefix = `</${tagName}`;
  let pos = from;
  while (pos < len) {
    const idx = html.indexOf("</", pos);
    if (idx === -1) return len;
    if (
      html.slice(idx, idx + closePrefix.length).toLowerCase() === closePrefix &&
      isTagNameDelimiter(html[idx + closePrefix.length])
    ) {
      const end = html.indexOf(">", idx + closePrefix.length);
      return end === -1 ? len : end + 1;
    }
    pos = idx + 2;
  }
  return len;
}

function stripMetaRefreshTags(html: string): string {
  const len = html.length;
  let out = "";
  let copyFrom = 0;
  let i = 0;

  while (i < len) {
    const lt = html.indexOf("<", i);
    if (lt === -1) break;
    i = lt;

    if (html.startsWith("<!--", i)) {
      const end = findCommentEnd(html, i);
      i = end === -1 ? len : end;
      continue;
    }

    if (html.slice(i, i + 9).toUpperCase() === "<![CDATA[") {
      const end = html.indexOf("]]>", i + 9);
      i = end === -1 ? len : end + 3;
      continue;
    }

    if (html.startsWith("<?", i)) {
      const end = html.indexOf(">", i + 2);
      i = end === -1 ? len : end + 1;
      continue;
    }

    // Parse ASCII tag name after "<"
    const nameStart = i + 1;
    if (nameStart < len && /[a-zA-Z]/.test(html[nameStart])) {
      let nameEnd = nameStart + 1;
      while (nameEnd < len && /[a-zA-Z0-9-]/.test(html[nameEnd])) {
        nameEnd++;
      }
      if (isTagNameDelimiter(html[nameEnd])) {
        const tagName = html.slice(nameStart, nameEnd).toLowerCase();
        const tagEnd = findStartTagEnd(html, nameEnd);
        if (tagEnd === -1) {
          i = len;
          break;
        }
        if (tagName === "plaintext") {
          i = len;
          break;
        }
        if (RAW_TEXT_TAGS.has(tagName)) {
          i = findRawTextCloseEnd(html, tagEnd, tagName);
          continue;
        }
        if (tagName === "meta") {
          const attrsSlice = html.slice(nameEnd, tagEnd - 1);
          if (isMetaRefreshTag(attrsSlice)) {
            out += html.slice(copyFrom, i);
            copyFrom = tagEnd;
          }
          i = tagEnd;
          continue;
        }
        i = tagEnd;
        continue;
      }
    }

    i = lt + 1;
  }

  if (copyFrom === 0) return html;
  return out + html.slice(copyFrom);
}

export function injectHtmlCsp(html: string, allowScripts: boolean): string {
  const sanitized = stripMetaRefreshTags(html);
  const policy = allowScripts
    ? "default-src 'none'; style-src 'unsafe-inline' data:; script-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';"
    : "default-src 'none'; style-src 'unsafe-inline' data:; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';";
  const meta = `<meta http-equiv="Content-Security-Policy" content="${policy}">`;

  const len = sanitized.length;
  const bomOffset = sanitized.startsWith("\uFEFF") ? 1 : 0;
  let i = bomOffset;
  let doctypeEnd: number | null = null;
  let htmlTagEnd: number | null = null;

  while (i < len) {
    while (i < len && isAsciiWhitespace(sanitized[i])) i++;
    if (i >= len) break;

    if (sanitized[i] !== "<") {
      break;
    }

    if (sanitized.startsWith("<!--", i)) {
      const end = findCommentEnd(sanitized, i);
      if (end === -1) break;
      i = end;
      continue;
    }

    if (sanitized.startsWith("<?", i)) {
      const end = sanitized.indexOf(">", i + 2);
      if (end === -1) break;
      i = end + 1;
      continue;
    }

    if (sanitized.slice(i, i + 9).toUpperCase() === "<![CDATA[") {
      break;
    }

    if (sanitized.slice(i, i + 9).toLowerCase() === "<!doctype" && isTagNameDelimiter(sanitized[i + 9])) {
      if (doctypeEnd !== null || htmlTagEnd !== null) break;
      const end = sanitized.indexOf(">", i + 9);
      if (end === -1) break;
      doctypeEnd = end + 1;
      i = end + 1;
      continue;
    }

    if (sanitized.slice(i, i + 5).toLowerCase() === "<html" && isTagNameDelimiter(sanitized[i + 5])) {
      if (htmlTagEnd !== null) break;
      const end = findStartTagEnd(sanitized, i + 5);
      if (end === -1) break;
      htmlTagEnd = end;
      i = end;
      continue;
    }

    if (sanitized.slice(i, i + 5).toLowerCase() === "<head" && isTagNameDelimiter(sanitized[i + 5])) {
      const end = findStartTagEnd(sanitized, i + 5);
      if (end === -1) break;
      return sanitized.slice(0, end) + meta + sanitized.slice(end);
    }

    break;
  }

  if (htmlTagEnd !== null) {
    return sanitized.slice(0, htmlTagEnd) + `<head>${meta}</head>` + sanitized.slice(htmlTagEnd);
  }
  if (doctypeEnd !== null) {
    return sanitized.slice(0, doctypeEnd) + meta + sanitized.slice(doctypeEnd);
  }
  return sanitized.slice(0, bomOffset) + meta + sanitized.slice(bomOffset);
}

function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  attrs?: Record<string, string>,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      node.setAttribute(k, v);
    }
  }
  if (text !== undefined) node.textContent = text;
  return node;
}

function svgIcon(pathD: string, size = 14): SVGSVGElement {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("width", String(size));
  svg.setAttribute("height", String(size));
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  for (const part of pathD.split("|")) {
    const p = document.createElementNS(ns, "path");
    p.setAttribute("d", part);
    svg.appendChild(p);
  }
  return svg;
}

const ICONS = {
  responsive: "M4 6h16v12H4z|M9 20h6",
  desktop: "M2 4h20v13H2z|M8 21h8|M12 17v4",
  mobile: "M7 2h10v20H7z|M12 18h.01",
  reload: "M3 12a9 9 0 1 0 3-6.7L3 8|M3 3v5h5",
  zoomIn: "M11 8v6|M8 11h6|M21 21l-4.3-4.3|M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0z",
  zoomOut: "M8 11h6|M21 21l-4.3-4.3|M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0z",
  reset: "M3 12a9 9 0 1 0 9-9|M3 3v6h6",
  copy: "M9 9h11v11H9z|M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1",
  shield: "M12 2l8 4v6c0 5-3.5 9.5-8 10-4.5-.5-8-5-8-10V6z",
  toc: "M4 6h16|M4 12h10|M4 18h14",
  code: "M8 9l-4 3 4 3|M16 9l4 3-4 3|M14 4l-4 16",
  wrap: "M3 6h18|M3 12h15a3 3 0 0 1 0 6h-4|M16 16l-2 2 2 2|M3 18h7",
  expand: "M15 3h6v6|M9 21H3v-6|M21 3l-7 7|M3 21l7-7",
  grid: "M3 3h7v7H3z|M14 3h7v7h-7z|M14 14h7v7h-7z|M3 14h7v7H3z",
  sun: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8z|M12 2v2|M12 20v2|M4.9 4.9l1.4 1.4|M17.7 17.7l1.4 1.4|M2 12h2|M20 12h2|M4.9 19.1l1.4-1.4|M17.7 6.3l1.4-1.4",
  moon: "M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z",
};

function iconButton(iconPath: string, title: string, onClick: () => void, active = false): HTMLButtonElement {
  const btn = el("button", { type: "button", class: active ? "tb-btn active" : "tb-btn", title, "aria-label": title });
  btn.appendChild(svgIcon(iconPath));
  btn.addEventListener("click", onClick);
  return btn;
}

const SHADOW_STYLES = `
:host {
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  min-height: 0;
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
  color: var(--text-primary, #e6e8ec);
  background: var(--bg-surface, #16181d);
}
.root {
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  min-height: 0;
  --pv-bg: var(--bg-surface, #16181d);
  --pv-bg2: var(--bg-surface-2, #1e2128);
  --pv-canvas: var(--bg-canvas, #101216);
  --pv-border: var(--border, rgba(255,255,255,0.12));
  --pv-text: var(--text-primary, #e6e8ec);
  --pv-muted: var(--text-muted, #8e96a4);
  --pv-accent: var(--link-color, #60a5fa);
  --pv-accent-soft: var(--link-soft, rgba(96,165,250,0.15));
}
.root[data-theme="light"] {
  --pv-bg: var(--bg-surface, #ffffff);
  --pv-bg2: var(--bg-surface-2, #f4f5f7);
  --pv-canvas: var(--bg-canvas, #eef0f3);
  --pv-border: var(--border, rgba(0,0,0,0.12));
  --pv-text: var(--text-primary, #17191f);
  --pv-muted: var(--text-muted, #5c6472);
  --pv-accent: var(--link-color, #2563eb);
  --pv-accent-soft: var(--link-soft, rgba(37,99,235,0.1));
}
.toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--pv-border);
  background: var(--pv-bg2);
  flex-shrink: 0;
  flex-wrap: wrap;
}
.tb-group {
  display: inline-flex;
  align-items: center;
  gap: 4px;
}
.tb-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  height: 26px;
  min-width: 26px;
  padding: 0 7px;
  border: 1px solid transparent;
  border-radius: 6px;
  background: transparent;
  color: var(--pv-muted);
  cursor: pointer;
  font-size: 12px;
}
.tb-btn:hover {
  background: var(--pv-bg);
  color: var(--pv-text);
  border-color: var(--pv-border);
}
.tb-btn.active {
  background: var(--pv-accent-soft);
  color: var(--pv-accent);
  border-color: color-mix(in srgb, var(--pv-accent) 40%, transparent);
}
.tb-input {
  height: 26px;
  padding: 0 8px;
  border: 1px solid var(--pv-border);
  border-radius: 6px;
  background: var(--pv-bg);
  color: var(--pv-text);
  font-size: 12px;
  width: 180px;
}
.tb-meta {
  font-size: 11.5px;
  color: var(--pv-muted);
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
.stage {
  flex: 1;
  min-height: 0;
  overflow: auto;
  display: flex;
  background: var(--pv-canvas);
}
.html-stage {
  justify-content: center;
  align-items: stretch;
  padding: 0;
}
.html-stage.framed {
  padding: 16px;
}
.html-stage[data-backdrop="light"] {
  background: #e9ecf1;
}
.html-stage[data-backdrop="dark"] {
  background: #0d1015;
}
.sandbox-frame {
  border: 0;
  width: 100%;
  height: 100%;
  background: #ffffff;
  transition: width 120ms ease;
}
.html-stage.framed .sandbox-frame {
  border: 1px solid var(--pv-border);
  border-radius: 8px;
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.25);
}
.pdf-frame {
  border: 0;
  width: 100%;
  height: 100%;
  background: #ffffff;
}
/* Markdown */
.md-layout {
  display: flex;
  width: 100%;
  height: 100%;
  min-height: 0;
  background: var(--pv-bg);
}
.md-toc {
  width: 220px;
  flex-shrink: 0;
  border-right: 1px solid var(--pv-border);
  background: var(--pv-bg2);
  overflow-y: auto;
  padding: 12px;
  font-size: 12px;
}
.md-toc a {
  display: block;
  padding: 4px 6px;
  border-radius: 5px;
  color: var(--pv-muted);
  text-decoration: none;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.md-toc a:hover {
  background: var(--pv-bg);
  color: var(--pv-text);
}
.md-body {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  padding: 22px 28px;
  line-height: 1.65;
  font-size: 14px;
  color: var(--pv-text);
}
.md-body h1, .md-body h2, .md-body h3, .md-body h4 {
  margin: 1.1em 0 0.5em;
  line-height: 1.3;
  font-weight: 650;
}
.md-body h1 { font-size: 1.6em; border-bottom: 1px solid var(--pv-border); padding-bottom: 6px; }
.md-body h2 { font-size: 1.3em; border-bottom: 1px solid var(--pv-border); padding-bottom: 4px; }
.md-body p { margin: 0.65em 0; }
.md-body a { color: var(--pv-accent); }
.md-body code {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 0.88em;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--pv-bg2);
}
.md-code-wrap {
  margin: 10px 0;
  border: 1px solid var(--pv-border);
  border-radius: 8px;
  overflow: hidden;
  background: var(--pv-canvas);
}
.md-code-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 4px 10px;
  font-size: 11px;
  color: var(--pv-muted);
  border-bottom: 1px solid var(--pv-border);
  background: var(--pv-bg2);
}
.md-code-wrap pre {
  margin: 0;
  padding: 10px 12px;
  overflow-x: auto;
  font-size: 12.5px;
  line-height: 1.5;
}
.md-code-wrap pre code { background: transparent; padding: 0; }
.md-body blockquote {
  margin: 8px 0;
  padding: 4px 12px;
  border-left: 3px solid var(--pv-accent);
  color: var(--pv-muted);
  background: var(--pv-bg2);
  border-radius: 0 6px 6px 0;
}
.md-body table {
  border-collapse: collapse;
  width: 100%;
  margin: 10px 0;
  font-size: 13px;
}
.md-body th, .md-body td {
  border: 1px solid var(--pv-border);
  padding: 6px 10px;
  text-align: left;
}
.md-body th { background: var(--pv-bg2); font-weight: 600; }
.md-body ul, .md-body ol { padding-left: 22px; margin: 6px 0; }
.md-body hr { border: 0; border-top: 1px solid var(--pv-border); margin: 16px 0; }
/* JSON tree */
.json-wrap {
  width: 100%;
  padding: 12px 16px;
  overflow: auto;
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12.5px;
  line-height: 1.55;
  background: var(--pv-bg);
}
.json-node { padding-left: 16px; }
.json-row { display: flex; align-items: baseline; gap: 6px; padding: 1px 4px; border-radius: 4px; }
.json-row.match { background: var(--pv-accent-soft); }
.json-toggle {
  border: 0;
  background: transparent;
  color: var(--pv-muted);
  cursor: pointer;
  width: 14px;
  padding: 0;
  font-family: inherit;
  font-size: 11px;
  text-align: center;
}
.json-key { color: var(--pv-accent); }
.json-str { color: #22c55e; }
.root[data-theme="light"] .json-str { color: #15803d; }
.json-num { color: #f59e0b; }
.root[data-theme="light"] .json-num { color: #b45309; }
.json-bool { color: #a855f7; }
.json-null { color: var(--pv-muted); font-style: italic; }
.json-meta { color: var(--pv-muted); font-size: 11.5px; }
/* CSV table */
.csv-wrap {
  width: 100%;
  height: 100%;
  overflow: auto;
  background: var(--pv-bg);
}
.csv-table {
  border-collapse: collapse;
  width: 100%;
  font-size: 12.5px;
}
.csv-table th, .csv-table td {
  border: 1px solid var(--pv-border);
  padding: 6px 10px;
  text-align: left;
  white-space: nowrap;
  max-width: 420px;
  overflow: hidden;
  text-overflow: ellipsis;
}
.csv-table thead th {
  position: sticky;
  top: 0;
  background: var(--pv-bg2);
  font-weight: 600;
  cursor: pointer;
  user-select: none;
  z-index: 1;
}
.csv-table thead th:hover { color: var(--pv-accent); }
.csv-table tbody tr:nth-child(even) { background: color-mix(in srgb, var(--pv-bg2) 50%, transparent); }
.csv-idx { color: var(--pv-muted); text-align: right; width: 42px; }
/* Text/code */
.code-wrap {
  width: 100%;
  height: 100%;
  overflow: auto;
  background: var(--pv-bg);
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 12.5px;
  line-height: 1.55;
}
.code-table {
  border-collapse: collapse;
  width: 100%;
}
.code-ln {
  user-select: none;
  text-align: right;
  padding: 0 12px 0 10px;
  color: var(--pv-muted);
  border-right: 1px solid var(--pv-border);
  width: 1%;
  white-space: nowrap;
  vertical-align: top;
}
.code-line {
  padding: 0 14px;
  white-space: pre;
}
.code-wrap.wrapped .code-line {
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}
.code-hit { background: var(--pv-accent-soft); border-radius: 2px; }
.truncation-notice {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 6px 12px;
  border-bottom: 1px solid var(--pv-border);
  background: var(--pv-bg2);
  color: var(--pv-muted);
  font-size: 12px;
  flex-shrink: 0;
  flex-wrap: wrap;
}
.truncation-btn {
  border: 1px solid var(--pv-border);
  border-radius: 5px;
  background: var(--pv-bg);
  color: var(--pv-text);
  font-size: 11.5px;
  padding: 3px 9px;
  cursor: pointer;
}
.truncation-btn:hover {
  border-color: var(--pv-accent);
  color: var(--pv-accent);
}
.err-box {
  padding: 14px 16px;
  font-size: 13px;
  color: #ef4444;
}
`;

function copyText(text: string, button: HTMLButtonElement): void {
  if (!navigator.clipboard?.writeText) return;
  void navigator.clipboard.writeText(text).then(() => {
    const prev = button.title;
    button.classList.add("active");
    button.title = "Copied";
    window.setTimeout(() => {
      button.classList.remove("active");
      button.title = prev;
    }, 1200);
  });
}

function mountHtml(
  root: HTMLElement,
  ctx: PreviewContext,
  onThemeSync?: (fn: (theme: "dark" | "light") => void) => void,
): () => void {
  const allowScripts = parseBool(ctx.config["html-allow-scripts"], true);
  const allowNetwork = parseBool(ctx.config["html-allow-network"], false);
  const rawHtml = new TextDecoder("utf-8", { fatal: false }).decode(ctx.bytes);
  const safeHtml = allowNetwork ? rawHtml : injectHtmlCsp(rawHtml, allowScripts);

  let viewport: "responsive" | "desktop" | "mobile" = "responsive";
  let backdrop: "dark" | "light" = ctx.theme;
  let customBackdrop = false;

  const toolbar = el("div", { class: "toolbar" });
  const left = el("div", { class: "tb-group" });
  const right = el("div", { class: "tb-group" });

  const stage = el("div", { class: "stage html-stage", "data-backdrop": backdrop });
  const iframe = el("iframe", {
    class: "sandbox-frame",
    title: ctx.artifact.name,
    sandbox: allowScripts ? "allow-scripts" : "",
    referrerpolicy: "no-referrer",
  });

  const applyViewport = () => {
    btnResp.classList.toggle("active", viewport === "responsive");
    btnDesk.classList.toggle("active", viewport === "desktop");
    btnMob.classList.toggle("active", viewport === "mobile");
    stage.classList.toggle("framed", viewport !== "responsive");
    iframe.style.width =
      viewport === "desktop" ? "1280px" : viewport === "mobile" ? "390px" : "100%";
  };

  const loadDoc = () => {
    iframe.srcdoc = "";
    queueMicrotask(() => {
      iframe.srcdoc = safeHtml;
    });
  };

  const btnResp = iconButton(ICONS.responsive, "Responsive viewport (100%)", () => {
    viewport = "responsive";
    applyViewport();
  }, true);
  const btnDesk = iconButton(ICONS.desktop, "Desktop viewport (1280px)", () => {
    viewport = "desktop";
    applyViewport();
  });
  const btnMob = iconButton(ICONS.mobile, "Mobile viewport (390px)", () => {
    viewport = "mobile";
    applyViewport();
  });

  const applyBackdrop = (next: "dark" | "light") => {
    backdrop = next;
    stage.dataset.backdrop = backdrop;
    btnTheme.replaceChildren(svgIcon(backdrop === "dark" ? ICONS.sun : ICONS.moon));
  };

  const btnTheme = iconButton(
    backdrop === "dark" ? ICONS.sun : ICONS.moon,
    "Toggle preview backdrop",
    () => {
      customBackdrop = true;
      applyBackdrop(backdrop === "dark" ? "light" : "dark");
    },
  );
  onThemeSync?.((nextTheme) => {
    if (!customBackdrop) applyBackdrop(nextTheme);
  });
  const btnReload = iconButton(ICONS.reload, "Reload preview", loadDoc);

  left.append(btnResp, btnDesk, btnMob);

  const badgeText = allowNetwork
    ? (allowScripts ? "Sandbox · Network" : "Sandbox · Static · Network")
    : (allowScripts ? "Sandbox · Offline" : "Sandbox · Static");
  const badge = el("span", { class: "tb-meta", title: `HTML sandbox isolation (${badgeText})` });
  badge.append(svgIcon(ICONS.shield, 13), el("span", undefined, badgeText));

  right.append(badge, btnTheme, btnReload);
  if (ctx.mode === "inline" && ctx.onExpand) {
    right.append(iconButton(ICONS.expand, "Open full preview", ctx.onExpand));
  }
  toolbar.append(left, right);
  stage.appendChild(iframe);
  root.append(toolbar, stage);
  applyViewport();
  iframe.srcdoc = safeHtml;

  return () => {
    iframe.srcdoc = "";
  };
}

function bytesToBase64(bytes: Uint8Array): string {
  const chunkSize = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += chunkSize) {
    const chunk = bytes.subarray(i, Math.min(i + chunkSize, bytes.length));
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

function escapeHtmlAttr(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

function mountSvg(root: HTMLElement, ctx: PreviewContext): () => void {
  const svgDataUrl = `data:image/svg+xml;base64,${bytesToBase64(ctx.bytes.slice())}`;
  const safeAlt = escapeHtmlAttr(ctx.artifact.name);
  let zoom = 100;
  let bg: "checker" | "light" | "dark" = "checker";

  const toolbar = el("div", { class: "toolbar" });
  const left = el("div", { class: "tb-group" });
  const right = el("div", { class: "tb-group" });
  const zoomLabel = el("span", { class: "tb-meta" }, "100%");

  const stage = el("div", { class: "stage" });
  const iframe = el("iframe", {
    class: "sandbox-frame",
    title: ctx.artifact.name,
    sandbox: "",
    referrerpolicy: "no-referrer",
  });

  const renderSvgDoc = () => {
    zoomLabel.textContent = `${zoom}%`;
    const bgCss =
      bg === "checker"
        ? "background-color:#d8dce2;background-image:linear-gradient(45deg,#b8bec8 25%,transparent 25%),linear-gradient(-45deg,#b8bec8 25%,transparent 25%),linear-gradient(45deg,transparent 75%,#b8bec8 75%),linear-gradient(-45deg,transparent 75%,#b8bec8 75%);background-size:16px 16px;background-position:0 0,0 8px,8px -8px,-8px 0;"
        : bg === "light"
          ? "background:#ffffff;"
          : "background:#111318;";
    const scale = (zoom / 100).toFixed(2);
    iframe.srcdoc = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:;"><style>html,body{margin:0;width:100%;height:100%;${bgCss}display:grid;place-items:center;overflow:auto;}.box{transform:scale(${scale});transform-origin:center center;padding:20px;line-height:0;}.svg-img{display:block;max-width:90vw;max-height:85vh;height:auto;}</style></head><body><div class="box"><img class="svg-img" src="${svgDataUrl}" alt="${safeAlt}"></div></body></html>`;
  };

  const btnOut = iconButton(ICONS.zoomOut, "Zoom out", () => {
    zoom = Math.max(25, zoom - 25);
    renderSvgDoc();
  });
  const btnReset = iconButton(ICONS.reset, "Reset zoom (100%)", () => {
    zoom = 100;
    renderSvgDoc();
  });
  const btnIn = iconButton(ICONS.zoomIn, "Zoom in", () => {
    zoom = Math.min(400, zoom + 25);
    renderSvgDoc();
  });

  const btnBgChecker = iconButton(ICONS.grid, "Checkerboard background", () => {
    bg = "checker";
    updateBgBtns();
    renderSvgDoc();
  }, true);
  const btnBgLight = iconButton(ICONS.sun, "Light background", () => {
    bg = "light";
    updateBgBtns();
    renderSvgDoc();
  });
  const btnBgDark = iconButton(ICONS.moon, "Dark background", () => {
    bg = "dark";
    updateBgBtns();
    renderSvgDoc();
  });

  const updateBgBtns = () => {
    btnBgChecker.classList.toggle("active", bg === "checker");
    btnBgLight.classList.toggle("active", bg === "light");
    btnBgDark.classList.toggle("active", bg === "dark");
  };

  left.append(btnOut, zoomLabel, btnIn, btnReset);
  right.append(btnBgChecker, btnBgLight, btnBgDark);
  if (ctx.mode === "inline" && ctx.onExpand) {
    right.append(iconButton(ICONS.expand, "Open full preview", ctx.onExpand));
  }
  toolbar.append(left, right);
  stage.appendChild(iframe);
  root.append(toolbar, stage);
  renderSvgDoc();

  return () => {
    iframe.srcdoc = "";
  };
}

function slugifyHeading(text: string): string {
  return text
    .trim()
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s-]/gu, "")
    .replace(/\s+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-|-$/g, "");
}

function escapeIdSelector(id: string): string {
  if (typeof CSS !== "undefined" && typeof CSS.escape === "function") {
    return CSS.escape(id);
  }
  return id.replace(/[^a-zA-Z0-9_-]/g, "\\$&");
}

function resolveMarkdownAnchor(
  body: HTMLElement,
  headings: Array<{ level: number; text: string; id: string }>,
  fragment: string,
): HTMLElement | null {
  let decoded = fragment;
  try {
    decoded = decodeURIComponent(fragment);
  } catch {
    // Keep raw fragment when percent-encoding is malformed
  }
  const candidates = decoded === fragment ? [fragment] : [decoded, fragment];
  for (const candidate of candidates) {
    const byId = body.querySelector(`#${escapeIdSelector(candidate)}`);
    if (byId) return byId as HTMLElement;
  }
  const targetSlug = slugifyHeading(decoded);
  if (!targetSlug) return null;
  const matched = headings.find((h) => slugifyHeading(h.text) === targetSlug);
  if (!matched) return null;
  const byHeadingId = body.querySelector(`#${escapeIdSelector(matched.id)}`);
  return byHeadingId ? (byHeadingId as HTMLElement) : null;
}

export function appendInlineMarkdown(parent: HTMLElement, text: string): void {
  const tokenRe = /(`[^`]+`|\*\*[^*]+\*\*|~~[^~]+~~|\*[^*]+\*|\[([^\]]+)\]\(([^)\s]+)\))/g;
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(text)) !== null) {
    if (m.index > last) {
      parent.appendChild(document.createTextNode(text.slice(last, m.index)));
    }
    const token = m[0];
    if (token.startsWith("`")) {
      parent.appendChild(el("code", undefined, token.slice(1, -1)));
    } else if (token.startsWith("**")) {
      const strong = el("strong");
      appendInlineMarkdown(strong, token.slice(2, -2));
      parent.appendChild(strong);
    } else if (token.startsWith("~~")) {
      const del = el("del");
      appendInlineMarkdown(del, token.slice(2, -2));
      parent.appendChild(del);
    } else if (token.startsWith("*")) {
      const em = el("em");
      appendInlineMarkdown(em, token.slice(1, -1));
      parent.appendChild(em);
    } else if (token.startsWith("[")) {
      const label = m[2];
      const href = m[3];
      if (href.startsWith("#")) {
        const a = el("a", { href }, label);
        parent.appendChild(a);
      } else if (/^(https?:|mailto:)/i.test(href)) {
        const a = el("a", { href, target: "_blank", rel: "noopener noreferrer" }, label);
        parent.appendChild(a);
      } else {
        parent.appendChild(document.createTextNode(label));
      }
    }
    last = m.index + token.length;
  }
  if (last < text.length) {
    parent.appendChild(document.createTextNode(text.slice(last)));
  }
}

export function renderMarkdownDom(source: string): { body: HTMLElement; headings: Array<{ level: number; text: string; id: string }> } {
  const body = el("div", { class: "md-body" });
  const headings: Array<{ level: number; text: string; id: string }> = [];
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i++;
      continue;
    }
    // Fenced code block
    const fence = /^```([^\s`]*)/.exec(line);
    if (fence) {
      const lang = fence[1] || "text";
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !/^```\s*$/.test(lines[i])) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      const codeText = codeLines.join("\n");
      const wrap = el("div", { class: "md-code-wrap" });
      const head = el("div", { class: "md-code-head" });
      head.appendChild(el("span", undefined, lang));
      const cpBtn = iconButton(ICONS.copy, "Copy code", () => copyText(codeText, cpBtn));
      head.appendChild(cpBtn);
      const pre = el("pre");
      pre.appendChild(el("code", undefined, codeText));
      wrap.append(head, pre);
      body.appendChild(wrap);
      continue;
    }
    // Heading
    const heading = /^(#{1,6})\s+(.*)$/.exec(line);
    if (heading) {
      const level = heading[1].length;
      const text = heading[2].trim();
      const id = `h-${headings.length + 1}`;
      headings.push({ level, text, id });
      const h = el(`h${level}` as "h1" | "h2" | "h3" | "h4" | "h5" | "h6", { id });
      appendInlineMarkdown(h, text);
      body.appendChild(h);
      i++;
      continue;
    }
    // Horizontal rule
    if (/^(-{3,}|\*{3,}|_{3,})\s*$/.test(line.trim())) {
      body.appendChild(el("hr"));
      i++;
      continue;
    }
    // Blockquote
    if (line.startsWith(">")) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].startsWith(">")) {
        quoteLines.push(lines[i].replace(/^>\s?/, ""));
        i++;
      }
      const bq = el("blockquote");
      appendInlineMarkdown(bq, quoteLines.join(" "));
      body.appendChild(bq);
      continue;
    }
    // Table
    if (line.includes("|") && i + 1 < lines.length && /^\s*\|?[\s:-]+\|[\s|:-]*$/.test(lines[i + 1])) {
      const parseRow = (row: string) =>
        row.trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map((c) => c.trim());
      const headers = parseRow(line);
      i += 2;
      const table = el("table");
      const thead = el("thead");
      const tr = el("tr");
      for (const h of headers) {
        const th = el("th");
        appendInlineMarkdown(th, h);
        tr.appendChild(th);
      }
      thead.appendChild(tr);
      const tbody = el("tbody");
      while (i < lines.length && lines[i].includes("|") && lines[i].trim() !== "") {
        const row = parseRow(lines[i]);
        const btr = el("tr");
        for (let c = 0; c < headers.length; c++) {
          const td = el("td");
          appendInlineMarkdown(td, row[c] ?? "");
          btr.appendChild(td);
        }
        tbody.appendChild(btr);
        i++;
      }
      table.append(thead, tbody);
      body.appendChild(table);
      continue;
    }
    // Lists
    const ulMatch = /^\s*[-*+]\s+(.*)$/.exec(line);
    const olMatch = /^\s*\d+\.\s+(.*)$/.exec(line);
    if (ulMatch || olMatch) {
      const ordered = Boolean(olMatch);
      const list = el(ordered ? "ol" : "ul");
      while (i < lines.length) {
        const m = ordered ? /^\s*\d+\.\s+(.*)$/.exec(lines[i]) : /^\s*[-*+]\s+(.*)$/.exec(lines[i]);
        if (!m) break;
        const li = el("li");
        const task = /^\[( |x|X)\]\s+(.*)$/.exec(m[1]);
        if (task) {
          const cb = el("input", { type: "checkbox", disabled: "true" });
          if (task[1].toLowerCase() === "x") cb.checked = true;
          li.appendChild(cb);
          li.appendChild(document.createTextNode(" "));
          appendInlineMarkdown(li, task[2]);
        } else {
          appendInlineMarkdown(li, m[1]);
        }
        list.appendChild(li);
        i++;
      }
      body.appendChild(list);
      continue;
    }
    // Paragraph
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() !== "" &&
      !/^(#{1,6}\s|```|>|\s*[-*+]\s|\s*\d+\.\s|(-{3,}|\*{3,}|_{3,})\s*$)/.test(lines[i])
    ) {
      para.push(lines[i]);
      i++;
    }
    const p = el("p");
    appendInlineMarkdown(p, para.join(" "));
    body.appendChild(p);
  }
  body.addEventListener("click", (e) => {
    const rawTarget = e.target as { closest?: (sel: string) => Element | null; parentElement?: { closest?: (sel: string) => Element | null } | null } | null;
    const anchor = typeof rawTarget?.closest === "function"
      ? rawTarget.closest("a[href^='#']")
      : typeof rawTarget?.parentElement?.closest === "function"
        ? rawTarget.parentElement.closest("a[href^='#']")
        : null;
    if (!anchor) return;
    const href = anchor.getAttribute("href");
    if (!href || !href.startsWith("#")) return;
    e.preventDefault();
    const fragment = href.slice(1);
    if (!fragment) return;
    const targetHeading = resolveMarkdownAnchor(body, headings, fragment);
    targetHeading?.scrollIntoView({ behavior: "smooth", block: "start" });
  });
  return { body, headings };
}

function mountMarkdown(root: HTMLElement, ctx: PreviewContext, hostWidth = 0): () => void {
  const source = new TextDecoder("utf-8", { fatal: false }).decode(ctx.bytes);
  let showToc = ctx.mode === "modal" || (ctx.mode === "panel" && hostWidth >= 600);
  let showRaw = false;

  const toolbar = el("div", { class: "toolbar" });
  const left = el("div", { class: "tb-group" });
  const right = el("div", { class: "tb-group" });
  const stage = el("div", { class: "stage" });

  const { body, headings } = renderMarkdownDom(source);
  const layout = el("div", { class: "md-layout" });
  const toc = el("nav", { class: "md-toc", "aria-label": "Table of contents" });
  for (const h of headings) {
    const a = el("a", { href: `#${h.id}`, title: h.text }, h.text);
    a.style.paddingLeft = `${6 + (h.level - 1) * 12}px`;
    a.addEventListener("click", (e) => {
      e.preventDefault();
      const target = body.querySelector(`#${escapeIdSelector(h.id)}`);
      target?.scrollIntoView({ behavior: "smooth", block: "start" });
    });
    toc.appendChild(a);
  }
  const rawPre = el("div", { class: "code-wrap" });
  const rawLines = source.replace(/\r\n?/g, "\n").split("\n");
  if (rawLines.length > DEFAULT_TEXT_MAX_LINES) {
    rawPre.appendChild(createTruncationNotice(DEFAULT_TEXT_MAX_LINES, rawLines.length, "lines", ctx.onDownload));
  }
  rawPre.appendChild(buildCodeTable(rawLines, ""));

  const render = () => {
    btnToc.classList.toggle("active", showToc && !showRaw && headings.length > 0);
    btnRaw.classList.toggle("active", showRaw);
    stage.replaceChildren();
    if (showRaw) {
      stage.appendChild(rawPre);
    } else {
      layout.replaceChildren();
      if (showToc && headings.length > 0) layout.appendChild(toc);
      layout.appendChild(body);
      stage.appendChild(layout);
    }
  };

  const btnToc = iconButton(ICONS.toc, "Toggle table of contents", () => {
    showToc = !showToc;
    showRaw = false;
    render();
  });
  const btnRaw = iconButton(ICONS.code, "Toggle raw Markdown source", () => {
    showRaw = !showRaw;
    render();
  });
  const btnCopy = iconButton(ICONS.copy, "Copy Markdown", () => copyText(source, btnCopy));

  if (headings.length > 0) left.appendChild(btnToc);
  left.append(btnRaw);
  right.append(el("span", { class: "tb-meta" }, `${headings.length} headings`), btnCopy);
  if (ctx.mode === "inline" && ctx.onExpand) {
    right.append(iconButton(ICONS.expand, "Open full preview", ctx.onExpand));
  }
  toolbar.append(left, right);
  root.append(toolbar, stage);
  render();
  return () => {};
}

function countJsonNodes(root: unknown): number {
  let count = 0;
  const stack: unknown[] = [root];
  while (stack.length > 0) {
    const cur = stack.pop();
    count++;
    if (cur !== null && typeof cur === "object") {
      if (Array.isArray(cur)) {
        for (let i = cur.length - 1; i >= 0; i--) {
          stack.push(cur[i]);
        }
      } else {
        const vals = Object.values(cur as Record<string, unknown>);
        for (let i = vals.length - 1; i >= 0; i--) {
          stack.push(vals[i]);
        }
      }
    }
  }
  return count;
}

function mountJson(root: HTMLElement, ctx: PreviewContext): () => void {
  const source = new TextDecoder("utf-8", { fatal: false }).decode(ctx.bytes);
  let parsed: unknown;
  let parseError = "";
  try {
    parsed = JSON.parse(source);
  } catch (e) {
    parseError = e instanceof Error ? e.message : String(e);
  }

  const toolbar = el("div", { class: "toolbar" });
  const left = el("div", { class: "tb-group" });
  const right = el("div", { class: "tb-group" });
  const stage = el("div", { class: "stage" });

  if (parseError) {
    const box = el("div", { class: "json-wrap" });
    box.append(el("div", { class: "err-box" }, `Invalid JSON: ${parseError}`), buildCodeTable(source, ""));
    stage.appendChild(box);
    root.append(toolbar, stage);
    return () => {};
  }

  const maxNodes = parsePositiveInt(ctx.config["json-max-nodes"], DEFAULT_JSON_MAX_NODES);
  const totalNodes = countJsonNodes(parsed);

  let defaultExpanded = 2;
  let query = "";
  let noticeEl: HTMLElement | null = null;
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  const wrap = el("div", { class: "json-wrap" });

  const syncNotice = (rendered: number, truncated: boolean) => {
    if (noticeEl) {
      noticeEl.remove();
      noticeEl = null;
    }
    if (truncated) {
      noticeEl = createTruncationNotice(rendered, totalNodes, "nodes", ctx.onDownload);
      root.insertBefore(noticeEl, stage);
    }
  };

  const matchesQuery = (key: string | null, value: unknown, q: string): boolean => {
    if (!q) return false;
    if (key && key.toLowerCase().includes(q)) return true;
    if (value === null || typeof value !== "object") {
      return String(value).toLowerCase().includes(q);
    }
    return false;
  };

  interface RenderBudget {
    rendered: number;
    limit: number;
    truncated: boolean;
  }

  const renderNode = (
    key: string | null,
    value: unknown,
    depth: number,
    q: string,
    budget: RenderBudget,
  ): HTMLElement | null => {
    if (budget.rendered >= budget.limit) {
      budget.truncated = true;
      return null;
    }
    budget.rendered++;

    const container = el("div", { class: depth > 0 ? "json-node" : "" });
    const isObj = value !== null && typeof value === "object";
    const row = el("div", { class: matchesQuery(key, value, q) ? "json-row match" : "json-row" });

    if (!isObj) {
      row.appendChild(el("span", { class: "json-toggle" }, ""));
      if (key !== null) {
        row.appendChild(el("span", { class: "json-key" }, `"${key}":`));
      }
      if (typeof value === "string") {
        row.appendChild(el("span", { class: "json-str" }, JSON.stringify(value)));
      } else if (typeof value === "number") {
        row.appendChild(el("span", { class: "json-num" }, String(value)));
      } else if (typeof value === "boolean") {
        row.appendChild(el("span", { class: "json-bool" }, String(value)));
      } else {
        row.appendChild(el("span", { class: "json-null" }, "null"));
      }
      container.appendChild(row);
      return container;
    }

    const isArr = Array.isArray(value);
    const entries: Array<[string, unknown]> = isArr
      ? (value as unknown[]).map((v, idx) => [String(idx), v])
      : Object.entries(value as Record<string, unknown>);
    let expanded = depth < defaultExpanded || Boolean(q);
    const toggle = el("button", { type: "button", class: "json-toggle", "aria-label": "Toggle node" }, expanded ? "▾" : "▸");
    row.appendChild(toggle);
    if (key !== null) {
      row.appendChild(el("span", { class: "json-key" }, `"${key}":`));
    }
    const summary = el(
      "span",
      { class: "json-meta" },
      isArr ? `[${entries.length}]` : `{${entries.length}}`,
    );
    row.appendChild(summary);
    container.appendChild(row);

    const childrenBox = el("div");
    const renderChildren = (activeBudget: RenderBudget) => {
      childrenBox.replaceChildren();
      toggle.textContent = expanded ? "▾" : "▸";
      if (!expanded) return;
      for (const [k, v] of entries) {
        const child = renderNode(isArr ? null : k, v, depth + 1, q, activeBudget);
        if (!child) break;
        childrenBox.appendChild(child);
      }
    };
    toggle.addEventListener("click", () => {
      expanded = !expanded;
      const expandBudget: RenderBudget = { rendered: 0, limit: maxNodes, truncated: false };
      renderChildren(expandBudget);
      if (expandBudget.truncated) {
        syncNotice(maxNodes, true);
      }
    });
    renderChildren(budget);
    container.appendChild(childrenBox);
    return container;
  };

  const rerender = () => {
    const budget: RenderBudget = { rendered: 0, limit: maxNodes, truncated: false };
    const tree = renderNode(null, parsed, 0, query.trim().toLowerCase(), budget);
    if (tree) {
      wrap.replaceChildren(tree);
    } else {
      wrap.replaceChildren();
    }
    syncNotice(budget.rendered, budget.truncated);
  };

  const cancelPendingSearch = () => {
    if (searchTimer !== null) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
  };

  const search = el("input", { class: "tb-input", type: "search", placeholder: "Filter JSON…", "aria-label": "Filter JSON" });
  search.addEventListener("input", () => {
    cancelPendingSearch();
    searchTimer = setTimeout(() => {
      searchTimer = null;
      query = search.value;
      rerender();
    }, JSON_SEARCH_DEBOUNCE_MS);
  });

  const btnExpandAll = el("button", { type: "button", class: "tb-btn", title: "Expand all" }, "Expand");
  btnExpandAll.addEventListener("click", () => {
    cancelPendingSearch();
    query = search.value;
    defaultExpanded = 99;
    rerender();
  });
  const btnCollapseAll = el("button", { type: "button", class: "tb-btn", title: "Collapse all" }, "Collapse");
  btnCollapseAll.addEventListener("click", () => {
    cancelPendingSearch();
    query = search.value;
    defaultExpanded = 1;
    rerender();
  });
  const btnCopy = iconButton(ICONS.copy, "Copy formatted JSON", () =>
    copyText(JSON.stringify(parsed, null, 2), btnCopy),
  );

  left.append(search, btnExpandAll, btnCollapseAll);
  right.append(btnCopy);
  if (ctx.mode === "inline" && ctx.onExpand) {
    right.append(iconButton(ICONS.expand, "Open full preview", ctx.onExpand));
  }
  toolbar.append(left, right);
  stage.appendChild(wrap);
  root.append(toolbar, stage);
  rerender();
  return () => {
    cancelPendingSearch();
  };
}

function parseCsv(text: string): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let field = "";
  let inQuotes = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (inQuotes) {
      if (ch === '"') {
        if (text[i + 1] === '"') {
          field += '"';
          i++;
        } else {
          inQuotes = false;
        }
      } else {
        field += ch;
      }
    } else if (ch === '"') {
      inQuotes = true;
    } else if (ch === ",") {
      row.push(field);
      field = "";
    } else if (ch === "\r" || ch === "\n") {
      if (ch === "\r" && text[i + 1] === "\n") i++;
      row.push(field);
      rows.push(row);
      row = [];
      field = "";
    } else {
      field += ch;
    }
  }
  if (field.length > 0 || row.length > 0) {
    row.push(field);
    rows.push(row);
  }
  return rows.filter((r) => !(r.length === 1 && r[0] === ""));
}

function createTruncationNotice(
  rendered: number,
  total: number,
  unit: "rows" | "lines" | "nodes",
  onDownload?: () => void,
): HTMLElement {
  const notice = el("div", {
    class: "truncation-notice",
    role: "status",
    "data-truncated": "true",
  });
  const msg = el(
    "span",
    undefined,
    `Showing first ${rendered.toLocaleString("en-US")} of ${total.toLocaleString("en-US")} ${unit}. Download the full file to view all content.`,
  );
  notice.appendChild(msg);
  if (onDownload) {
    const btn = el("button", { type: "button", class: "truncation-btn" }, "Download full file");
    btn.addEventListener("click", onDownload);
    notice.appendChild(btn);
  }
  return notice;
}

function mountCsv(root: HTMLElement, ctx: PreviewContext): () => void {
  const source = new TextDecoder("utf-8", { fatal: false }).decode(ctx.bytes);
  const rows = parseCsv(source);
  const headers = rows[0] ?? [];
  const bodyRows = rows.slice(1);
  let sortCol = -1;
  let sortAsc = true;
  let query = "";
  let noticeEl: HTMLElement | null = null;

  const toolbar = el("div", { class: "toolbar" });
  const left = el("div", { class: "tb-group" });
  const right = el("div", { class: "tb-group" });
  const stage = el("div", { class: "stage" });
  const wrap = el("div", { class: "csv-wrap" });
  const meta = el("span", { class: "tb-meta" });

  const renderTable = () => {
    const q = query.trim().toLowerCase();
    const filtered = q
      ? bodyRows.filter((r) => r.some((cell) => cell.toLowerCase().includes(q)))
      : [...bodyRows];
    if (sortCol >= 0) {
      const dir = sortAsc ? 1 : -1;
      filtered.sort((a, b) => {
        const av = a[sortCol] ?? "";
        const bv = b[sortCol] ?? "";
        const an = Number(av);
        const bn = Number(bv);
        if (av !== "" && bv !== "" && Number.isFinite(an) && Number.isFinite(bn)) {
          return (an - bn) * dir;
        }
        return av.localeCompare(bv) * dir;
      });
    }
    const cap = Math.min(filtered.length, DEFAULT_CSV_MAX_ROWS);
    const truncated = filtered.length > cap;
    meta.textContent = truncated
      ? `Showing ${cap} of ${filtered.length} / ${bodyRows.length} rows · ${headers.length} cols`
      : `${filtered.length} / ${bodyRows.length} rows · ${headers.length} cols`;
    const table = el("table", { class: "csv-table" });
    const thead = el("thead");
    const htr = el("tr");
    htr.appendChild(el("th", { class: "csv-idx" }, "#"));
    headers.forEach((h, idx) => {
      const marker = sortCol === idx ? (sortAsc ? " ↑" : " ↓") : "";
      const th = el("th", { title: h }, `${h}${marker}`);
      th.addEventListener("click", () => {
        if (sortCol === idx) sortAsc = !sortAsc;
        else {
          sortCol = idx;
          sortAsc = true;
        }
        renderTable();
      });
      htr.appendChild(th);
    });
    thead.appendChild(htr);

    const tbody = el("tbody");
    for (let i = 0; i < cap; i++) {
      const tr = el("tr");
      tr.appendChild(el("td", { class: "csv-idx" }, String(i + 1)));
      for (let c = 0; c < headers.length; c++) {
        const val = filtered[i][c] ?? "";
        tr.appendChild(el("td", { title: val }, val));
      }
      tbody.appendChild(tr);
    }
    table.append(thead, tbody);
    wrap.replaceChildren(table);

    if (noticeEl) {
      noticeEl.remove();
      noticeEl = null;
    }
    if (truncated) {
      noticeEl = createTruncationNotice(cap, filtered.length, "rows", ctx.onDownload);
      root.insertBefore(noticeEl, stage);
    }
  };

  const search = el("input", { class: "tb-input", type: "search", placeholder: "Filter rows…", "aria-label": "Filter CSV rows" });
  search.addEventListener("input", () => {
    query = search.value;
    renderTable();
  });
  const btnCopy = iconButton(ICONS.copy, "Copy CSV", () => copyText(source, btnCopy));

  left.appendChild(search);
  right.append(meta, btnCopy);
  if (ctx.mode === "inline" && ctx.onExpand) {
    right.append(iconButton(ICONS.expand, "Open full preview", ctx.onExpand));
  }
  toolbar.append(left, right);
  stage.appendChild(wrap);
  root.append(toolbar, stage);
  renderTable();
  return () => {};
}

function buildCodeTable(sourceOrLines: string | string[], query: string, maxLines = DEFAULT_TEXT_MAX_LINES): HTMLElement {
  const lines = typeof sourceOrLines === "string"
    ? sourceOrLines.replace(/\r\n?/g, "\n").split("\n")
    : sourceOrLines;
  const table = el("table", { class: "code-table" });
  const tbody = el("tbody");
  const q = query.trim().toLowerCase();
  const cap = Math.min(lines.length, maxLines);
  for (let i = 0; i < cap; i++) {
    const tr = el("tr");
    tr.appendChild(el("td", { class: "code-ln" }, String(i + 1)));
    const td = el("td", { class: "code-line" });
    const text = lines[i];
    if (q) {
      const lower = text.toLowerCase();
      let pos = 0;
      let idx = lower.indexOf(q, pos);
      while (idx >= 0) {
        if (idx > pos) td.appendChild(document.createTextNode(text.slice(pos, idx)));
        td.appendChild(el("mark", { class: "code-hit" }, text.slice(idx, idx + q.length)));
        pos = idx + q.length;
        idx = lower.indexOf(q, pos);
      }
      if (pos < text.length) td.appendChild(document.createTextNode(text.slice(pos)));
    } else {
      td.textContent = text;
    }
    tr.appendChild(td);
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  return table;
}

function mountText(root: HTMLElement, ctx: PreviewContext): () => void {
  const source = new TextDecoder("utf-8", { fatal: false }).decode(ctx.bytes);
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const lineCount = lines.length;
  const cap = Math.min(lineCount, DEFAULT_TEXT_MAX_LINES);
  const truncated = lineCount > cap;
  let wrapped = false;
  let query = "";

  const toolbar = el("div", { class: "toolbar" });
  const left = el("div", { class: "tb-group" });
  const right = el("div", { class: "tb-group" });
  const stage = el("div", { class: "stage" });
  const wrap = el("div", { class: "code-wrap" });

  const render = () => {
    wrap.classList.toggle("wrapped", wrapped);
    btnWrap.classList.toggle("active", wrapped);
    wrap.replaceChildren(buildCodeTable(lines, query, DEFAULT_TEXT_MAX_LINES));
  };

  const search = el("input", { class: "tb-input", type: "search", placeholder: "Find in file…", "aria-label": "Find in file" });
  search.addEventListener("input", () => {
    query = search.value;
    render();
  });
  const btnWrap = iconButton(ICONS.wrap, "Toggle word wrap", () => {
    wrapped = !wrapped;
    render();
  });
  const btnCopy = iconButton(ICONS.copy, "Copy content", () => copyText(source, btnCopy));

  left.append(search, btnWrap);
  const metaText = truncated ? `Showing ${cap} / ${lineCount} lines` : `${lineCount} lines`;
  right.append(el("span", { class: "tb-meta" }, metaText), btnCopy);
  if (ctx.mode === "inline" && ctx.onExpand) {
    right.append(iconButton(ICONS.expand, "Open full preview", ctx.onExpand));
  }
  toolbar.append(left, right);
  stage.appendChild(wrap);
  if (truncated) {
    root.append(toolbar, createTruncationNotice(cap, lineCount, "lines", ctx.onDownload), stage);
  } else {
    root.append(toolbar, stage);
  }
  render();
  return () => {};
}

export function createPdfBlob(bytes: Uint8Array): Blob {
  return new Blob([bytes.slice()], { type: "application/pdf" });
}

function mountPdf(root: HTMLElement, ctx: PreviewContext): () => void {
  const blobUrl = URL.createObjectURL(createPdfBlob(ctx.bytes));
  const stage = el("div", { class: "stage" });
  const iframe = el("iframe", {
    class: "pdf-frame",
    title: ctx.artifact.name,
    src: blobUrl,
    referrerpolicy: "no-referrer",
  });
  stage.appendChild(iframe);
  root.appendChild(stage);
  return () => {
    iframe.src = "about:blank";
    URL.revokeObjectURL(blobUrl);
  };
}

const plugin: ArtifactPreviewPlugin = {
  id: "artifact-preview",
  packageId: "artifact-preview",
  label: "Artifact Preview",

  canPreview(artifact: ArtifactRef): boolean {
    return detectFormat(artifact) !== null;
  },

  shouldInline(artifact: ArtifactRef, config: Record<string, string>): boolean {
    if ((config["default-mode"] ?? "panel").trim().toLowerCase() !== "inline") {
      return false;
    }
    const maxKib = parsePositiveInt(config["inline-max-kib"], 512);
    return artifact.size_bytes <= maxKib * 1024;
  },

  setTheme(host: HTMLElement, theme: "dark" | "light"): void {
    themeListeners.get(host)?.(theme);
  },

  mount(host: HTMLElement, ctx: PreviewContext): () => void {
    const format = detectFormat(ctx.artifact);
    const shadow = host.shadowRoot ?? host.attachShadow({ mode: "open" });
    shadow.replaceChildren();
    const style = el("style", undefined, SHADOW_STYLES);
    const root = el("div", { class: "root", "data-theme": ctx.theme });
    shadow.append(style, root);

    let extraThemeSync: ((theme: "dark" | "light") => void) | null = null;
    themeListeners.set(host, (nextTheme) => {
      root.dataset.theme = nextTheme;
      extraThemeSync?.(nextTheme);
    });

    let teardown: () => void = () => {};
    switch (format) {
      case "html":
        teardown = mountHtml(root, ctx, (fn) => {
          extraThemeSync = fn;
        });
        break;
      case "svg":
        teardown = mountSvg(root, ctx);
        break;
      case "markdown":
        teardown = mountMarkdown(root, ctx, host.clientWidth);
        break;
      case "json":
        teardown = mountJson(root, ctx);
        break;
      case "csv":
        teardown = mountCsv(root, ctx);
        break;
      case "pdf":
        teardown = mountPdf(root, ctx);
        break;
      case "text":
        teardown = mountText(root, ctx);
        break;
      default:
        root.appendChild(el("div", { class: "err-box" }, `Unsupported preview format: ${ctx.artifact.mime}`));
        break;
    }
    return () => {
      themeListeners.delete(host);
      teardown();
      shadow.replaceChildren();
    };
  },
};

export default plugin;
