import { injectPreviewBridge } from "./preview-choice-bridge";

export type SummaryCardStatus = "ok" | "info" | "warn" | "error";

export interface SummaryCardMetric {
  label: string;
  value: string;
}

export interface SummaryCardData {
  title: string;
  status: SummaryCardStatus;
  badge?: string;
  summary: string;
  metrics: SummaryCardMetric[];
}

export type RichBlock =
  | { type: "markdown"; content: string }
  | { type: "summary"; data: SummaryCardData; raw: string; pending: boolean }
  | { type: "mermaid"; code: string; pending: boolean }
  | { type: "card"; html: string; title: string; pending: boolean };

export interface CardResizeMessage {
  type: "polaris:card-resize";
  height: number;
}

const FENCE_OPEN_RE = /^[ \t]{0,3}(`{3,}|~{3,})([^\r\n]*)$/;
const MAX_METRICS = 6;
const MIN_CARD_HEIGHT = 110;
const MAX_CARD_HEIGHT = 620;

function normalizeStatus(raw: unknown): SummaryCardStatus {
  const s = typeof raw === "string" ? raw.trim().toLowerCase() : "";
  if (s === "ok" || s === "success" || s === "done" || s === "pass" || s === "passed") {
    return "ok";
  }
  if (s === "warn" || s === "warning" || s === "caution" || s === "partial") {
    return "warn";
  }
  if (s === "error" || s === "fail" || s === "failed" || s === "danger" || s === "blocked") {
    return "error";
  }
  return "info";
}

function stripQuotes(value: string): string {
  const trimmed = value.trim();
  if (
    trimmed.length >= 2 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"')) ||
      (trimmed.startsWith("'") && trimmed.endsWith("'")))
  ) {
    return trimmed.slice(1, -1).trim();
  }
  return trimmed;
}

function parseSummaryJson(raw: string): SummaryCardData | null {
  try {
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const title = typeof parsed.title === "string" ? parsed.title.trim() : "";
    const summary = typeof parsed.summary === "string" ? parsed.summary.trim() : "";
    const badge = typeof parsed.badge === "string" ? parsed.badge.trim() : undefined;
    const status = normalizeStatus(parsed.status);
    const metrics: SummaryCardMetric[] = [];
    if (Array.isArray(parsed.metrics)) {
      for (const item of parsed.metrics) {
        if (metrics.length >= MAX_METRICS) break;
        if (!item || typeof item !== "object") continue;
        const rec = item as Record<string, unknown>;
        const label =
          typeof rec.label === "string"
            ? rec.label.trim()
            : typeof rec.k === "string"
              ? rec.k.trim()
              : typeof rec.name === "string"
                ? rec.name.trim()
                : "";
        const value =
          rec.value != null
            ? String(rec.value).trim()
            : rec.v != null
              ? String(rec.v).trim()
              : "";
        if (label && value) metrics.push({ label, value });
      }
    } else if (parsed.metrics && typeof parsed.metrics === "object") {
      for (const [k, v] of Object.entries(parsed.metrics as Record<string, unknown>)) {
        if (metrics.length >= MAX_METRICS) break;
        const label = k.trim();
        const value = v != null ? String(v).trim() : "";
        if (label && value) metrics.push({ label, value });
      }
    }
    if (!title && !summary && metrics.length === 0) return null;
    return {
      title,
      status,
      ...(badge ? { badge } : {}),
      summary,
      metrics,
    };
  } catch {
    return null;
  }
}

export function parseSummaryCard(raw: string): SummaryCardData | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("{")) {
    const jsonData = parseSummaryJson(trimmed);
    if (jsonData) return jsonData;
  }

  let title = "";
  let status: SummaryCardStatus = "info";
  let badge: string | undefined;
  const summaryLines: string[] = [];
  const metrics: SummaryCardMetric[] = [];
  let inMetrics = false;
  let inSummaryBlock = false;

  for (const rawLine of trimmed.split(/\r?\n/)) {
    const line = rawLine.trimEnd();
    const stripped = line.trim();
    if (!stripped) continue;

    if (inMetrics && (/^\s*[-*]\s+/.test(line) || /^\s{2,}\S/.test(line))) {
      const item = stripped.replace(/^[-*]\s+/, "");
      const sepIdx = item.search(/[:：]/);
      if (sepIdx > 0 && metrics.length < MAX_METRICS) {
        const label = stripQuotes(item.slice(0, sepIdx));
        const value = stripQuotes(item.slice(sepIdx + 1));
        if (label && value) {
          metrics.push({ label, value });
          continue;
        }
      }
    }

    if (inSummaryBlock && /^\s{2,}\S/.test(line)) {
      summaryLines.push(stripped);
      continue;
    }

    const kvMatch = stripped.match(/^([a-zA-Z_][a-zA-Z0-9_-]*)\s*[:：]\s*(.*)$/);
    if (kvMatch) {
      const key = kvMatch[1].toLowerCase();
      const val = stripQuotes(kvMatch[2]);
      inMetrics = false;
      inSummaryBlock = false;

      if (key === "title") {
        title = val;
      } else if (key === "status") {
        status = normalizeStatus(val);
      } else if (key === "badge" || key === "tag") {
        if (val) badge = val;
      } else if (key === "summary" || key === "tldr" || key === "conclusion") {
        if (val === "|" || val === ">") {
          inSummaryBlock = true;
        } else if (val) {
          summaryLines.push(val);
        }
      } else if (key === "metrics" || key === "stats") {
        inMetrics = true;
      }
    }
  }

  const summary = summaryLines.join(" ").trim();
  if (!title && !summary && metrics.length === 0) return null;
  return {
    title,
    status,
    ...(badge ? { badge } : {}),
    summary,
    metrics,
  };
}

export function extractInlineCardTitle(html: string): string {
  const commentMatch = html.match(/<!--\s*title\s*[:：]\s*([^>\r\n]+?)\s*-->/i);
  if (commentMatch?.[1]) {
    return commentMatch[1].trim().slice(0, 120);
  }
  const titleMatch = html.match(/<title[^>]*>([^<]+)<\/title>/i);
  if (titleMatch?.[1]) {
    return titleMatch[1].replace(/\s+/g, " ").trim().slice(0, 120);
  }
  return "";
}

export function parseRichMarkdown(text: string): RichBlock[] {
  if (!text) return [];
  const lines = text.split(/\r?\n/);
  const blocks: RichBlock[] = [];
  let mdBuffer: string[] = [];

  const flushMarkdown = () => {
    if (mdBuffer.length === 0) return;
    const joined = mdBuffer.join("\n");
    if (joined.trim()) {
      blocks.push({ type: "markdown", content: joined });
    }
    mdBuffer = [];
  };

  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const openMatch = line.match(FENCE_OPEN_RE);
    if (!openMatch) {
      mdBuffer.push(line);
      i++;
      continue;
    }

    const fenceToken = openMatch[1];
    const fenceChar = fenceToken[0];
    const fenceLen = fenceToken.length;
    const info = openMatch[2].trim();
    const lang = info.split(/\s+/)[0]?.toLowerCase() ?? "";

    // Find matching closing fence.
    let closeIdx = -1;
    const closeRe = new RegExp(`^[ \\t]{0,3}${fenceChar === "~" ? "~" : "`"}{${fenceLen},}[ \\t]*$`);
    for (let j = i + 1; j < lines.length; j++) {
      if (closeRe.test(lines[j])) {
        closeIdx = j;
        break;
      }
    }

    const isRichLang =
      lang === "polaris-summary" || lang === "mermaid" || lang === "polaris-card";

    if (!isRichLang) {
      const end = closeIdx >= 0 ? closeIdx : lines.length - 1;
      for (let k = i; k <= end; k++) {
        mdBuffer.push(lines[k]);
      }
      i = end + 1;
      continue;
    }

    const bodyLines = closeIdx >= 0 ? lines.slice(i + 1, closeIdx) : lines.slice(i + 1);
    const body = bodyLines.join("\n");
    const pending = closeIdx < 0;

    if (lang === "polaris-summary") {
      const parsed = parseSummaryCard(body);
      if (parsed) {
        flushMarkdown();
        blocks.push({ type: "summary", data: parsed, raw: body, pending });
      } else if (!pending) {
        const end = closeIdx >= 0 ? closeIdx : lines.length - 1;
        for (let k = i; k <= end; k++) mdBuffer.push(lines[k]);
      } else {
        flushMarkdown();
        blocks.push({
          type: "summary",
          data: { title: "", status: "info", summary: "", metrics: [] },
          raw: body,
          pending: true,
        });
      }
    } else if (lang === "mermaid") {
      flushMarkdown();
      blocks.push({ type: "mermaid", code: body.trim(), pending });
    } else if (lang === "polaris-card") {
      flushMarkdown();
      blocks.push({
        type: "card",
        html: body,
        title: extractInlineCardTitle(body),
        pending,
      });
    }

    i = closeIdx >= 0 ? closeIdx + 1 : lines.length;
  }

  flushMarkdown();
  return blocks;
}

function buildResizeScript(token: string): string {
  const tokenJson = JSON.stringify(token);
  return `<script data-polaris-card-resize>
(function () {
  var token = ${tokenJson};
  var lastHeight = 0;
  var rafId = 0;

  function measure() {
    rafId = 0;
    try {
      var body = document.body;
      var root = document.documentElement;
      if (!body || !root) return;
      var h = Math.ceil(Math.max(body.scrollHeight, body.offsetHeight, root.scrollHeight));
      if (!h || Math.abs(h - lastHeight) < 2) return;
      lastHeight = h;
      window.parent.postMessage({ type: "polaris:card-resize", token: token, height: h }, "*");
    } catch (_) {}
  }

  function schedule() {
    if (rafId) return;
    rafId = window.requestAnimationFrame ? window.requestAnimationFrame(measure) : window.setTimeout(measure, 16);
  }

  if (typeof ResizeObserver === "function" && document.body) {
    try {
      var ro = new ResizeObserver(schedule);
      ro.observe(document.body);
    } catch (_) {}
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", schedule);
  } else {
    schedule();
  }
  window.addEventListener("load", schedule);
  window.addEventListener("resize", schedule);
  document.addEventListener("click", function () { setTimeout(schedule, 30); }, true);
})();
</script>`;
}

export const INLINE_CARD_CSP =
  "default-src 'none'; style-src 'unsafe-inline' data:; script-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none';";

function injectIntoHtmlHead(html: string, fragment: string): string {
  const headMatch = /<head\b[^>]*>/i.exec(html);
  if (headMatch) {
    const at = headMatch.index + headMatch[0].length;
    return `${html.slice(0, at)}\n${fragment}${html.slice(at)}`;
  }
  const htmlMatch = /<html\b[^>]*>/i.exec(html);
  if (htmlMatch) {
    const at = htmlMatch.index + htmlMatch[0].length;
    return `${html.slice(0, at)}<head>${fragment}</head>${html.slice(at)}`;
  }
  const doctypeMatch = /^(?:\s|<!--[\s\S]*?-->)*<!doctype\b[^>]*>/i.exec(html);
  if (doctypeMatch) {
    const at = doctypeMatch.index + doctypeMatch[0].length;
    return `${html.slice(0, at)}\n${fragment}${html.slice(at)}`;
  }
  return `${fragment}\n${html}`;
}

export function injectOfflineCsp(rawHtml: string, policy = INLINE_CARD_CSP): string {
  const source = rawHtml ?? "";
  if (!source.trim()) return "";
  const cspMeta = `<meta http-equiv="Content-Security-Policy" content="${policy}" />`;
  return injectIntoHtmlHead(source, cspMeta);
}

export function prepareAutonomousPreviewDocument(rawHtml: string, token: string): string {
  const withCsp = injectOfflineCsp(rawHtml);
  if (!withCsp) return "";
  return injectPreviewBridge(withCsp, token);
}

function themeVarsCss(theme: "dark" | "light"): string {
  if (theme === "light") {
    return `:root {
  color-scheme: light;
  --bg: #ffffff;
  --surface: #f7f7f9;
  --surface-2: #eff0f4;
  --border: rgba(15, 23, 42, 0.12);
  --border-strong: rgba(15, 23, 42, 0.24);
  --text: #141416;
  --text-2: #43454d;
  --muted: #686b76;
  --accent: #2563eb;
  --accent-soft: rgba(37, 99, 235, 0.10);
  --ok: #15803d;
  --ok-soft: rgba(21, 128, 61, 0.10);
  --warn: #b45309;
  --warn-soft: rgba(180, 83, 9, 0.10);
  --err: #dc2626;
  --err-soft: rgba(220, 38, 38, 0.10);
}`;
  }
  return `:root {
  color-scheme: dark;
  --bg: #151519;
  --surface: #1b1b20;
  --surface-2: #24242b;
  --border: rgba(255, 255, 255, 0.11);
  --border-strong: rgba(255, 255, 255, 0.22);
  --text: #f4f4f5;
  --text-2: #bdbdc2;
  --muted: #8c8c94;
  --accent: #60a5fa;
  --accent-soft: rgba(96, 165, 250, 0.14);
  --ok: #4ade80;
  --ok-soft: rgba(74, 222, 128, 0.14);
  --warn: #fbbf24;
  --warn-soft: rgba(251, 191, 36, 0.14);
  --err: #f87171;
  --err-soft: rgba(248, 113, 113, 0.14);
}`;
}

export function prepareInlineCardDocument(
  rawHtml: string,
  options: { token: string; theme: "dark" | "light" },
): string {
  const source = rawHtml.trim();
  if (!source) return "";

  const cspMeta = `<meta http-equiv="Content-Security-Policy" content="${INLINE_CARD_CSP}" />`;
  const baseStyle = `<style data-polaris-card-base>
${themeVarsCss(options.theme)}
html, body {
  margin: 0;
  padding: 0;
  background: transparent;
  color: var(--text);
  font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", "Inter", "PingFang SC", sans-serif;
  font-size: 13px;
  line-height: 1.55;
}
*, *::before, *::after { box-sizing: border-box; }
</style>`;

  const hasFullDoc = /<!doctype\b|<html[\s>]|<head[\s>]/i.test(source);
  let doc: string;

  if (hasFullDoc) {
    doc = injectIntoHtmlHead(source, `${cspMeta}\n${baseStyle}`);
  } else {
    doc = `<!DOCTYPE html>
<html lang="zh-CN" data-theme="${options.theme}">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
${cspMeta}
${baseStyle}
</head>
<body style="padding: 12px;">
${source}
</body>
</html>`;
  }

  const withBridge = injectPreviewBridge(doc, options.token);
  const resizeScript = buildResizeScript(options.token);
  const bodyMatches = [...withBridge.matchAll(/<\/body\s*>/gi)];
  if (bodyMatches.length > 0) {
    const idx = bodyMatches[bodyMatches.length - 1].index ?? -1;
    if (idx >= 0) {
      return `${withBridge.slice(0, idx)}${resizeScript}${withBridge.slice(idx)}`;
    }
  }
  return `${withBridge}\n${resizeScript}`;
}

export function parseCardResizeMessage(
  data: unknown,
  expectedToken: string,
): CardResizeMessage | null {
  if (!data || typeof data !== "object") return null;
  const rec = data as Record<string, unknown>;
  if (rec.type !== "polaris:card-resize") return null;
  if (typeof rec.token !== "string" || rec.token !== expectedToken) return null;
  if (typeof rec.height !== "number" || !Number.isFinite(rec.height)) return null;
  const clamped = Math.max(MIN_CARD_HEIGHT, Math.min(MAX_CARD_HEIGHT, Math.round(rec.height)));
  return { type: "polaris:card-resize", height: clamped };
}
