export interface ParsedPauseReason {
  reason: string;
  details: string;
  detailsFormat: "plain" | "markdown";
  autoWaiting: boolean;
}

const MAX_HEADLINE_CHARS = 140;

const AUTO_WAIT_PREFIXES = [
  "等待自动合入：",
  "等待自动合入:",
  "Waiting for automatic integration:",
];

const PAUSE_PREFIXES = [
  "任务暂停：",
  "任务暂停:",
  "Paused:",
];

function splitKnownPrefix(raw: string): { prefix: string; body: string; autoWaiting: boolean } {
  const trimmed = raw.trim();
  for (const prefix of AUTO_WAIT_PREFIXES) {
    if (trimmed.startsWith(prefix)) {
      return { prefix, body: trimmed.slice(prefix.length).trim(), autoWaiting: true };
    }
  }
  for (const prefix of PAUSE_PREFIXES) {
    if (trimmed.startsWith(prefix)) {
      return { prefix, body: trimmed.slice(prefix.length).trim(), autoWaiting: false };
    }
  }
  return { prefix: "", body: trimmed, autoWaiting: false };
}

function looksLikeMarkdown(body: string): boolean {
  if (/```polaris-summary\b/.test(body)) return true;
  if (/^#{1,6}\s+\S/m.test(body)) return true;
  if (/\*\*[^*\n]+\*\*/.test(body)) return true;
  if (/\[[^\]]+\]\([^)]+\)/.test(body)) return true;
  if (/<details\b/i.test(body)) return true;
  return false;
}

function extractPolarisSummaryHeadline(body: string): string | null {
  let inSummary = false;
  let fallbackSummary: string | null = null;
  for (const line of body.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!inSummary) {
      if (trimmed.startsWith("```polaris-summary")) {
        inSummary = true;
      }
      continue;
    }
    if (trimmed.startsWith("```")) break;
    if (trimmed.startsWith("title:")) {
      const val = trimmed.slice("title:".length).trim().replace(/^["']|["']$/g, "").trim();
      if (val) return val;
    } else if (!fallbackSummary && trimmed.startsWith("summary:")) {
      const val = trimmed.slice("summary:".length).trim().replace(/^["']|["']$/g, "").trim();
      if (val) fallbackSummary = val;
    }
  }
  return fallbackSummary;
}

function cleanMarkdownLine(line: string): string {
  let s = line.trim();
  s = s.replace(/^(?:[#>]\s*)+/, "");
  s = s.replace(/^(?:[-*•]|\d{1,3}\.)\s+/, "");
  s = s.replace(/\[([^\]]+)\]\([^)]+\)/g, "$1");
  s = s.replace(/\*\*/g, "").replace(/__/g, "").replace(/`/g, "");
  return s.replace(/\s+/g, " ").trim();
}

function isStructuralNoise(trimmed: string): boolean {
  if (!trimmed || trimmed.startsWith("```")) return true;
  if (trimmed.startsWith("<") && trimmed.endsWith(">")) return true;
  return /^[-*_]{3,}$/.test(trimmed);
}

function containsBlockerKeyword(text: string): boolean {
  const lower = text.toLowerCase();
  return (
    text.includes("阻塞") ||
    text.includes("卡住") ||
    text.includes("暂停原因") ||
    lower.includes("blocker") ||
    lower.includes("blocked") ||
    lower.includes("blocking")
  );
}

function hasSubstantiveAfterColon(text: string): boolean {
  const match = text.match(/[:：](.+)$/);
  return Boolean(match && match[1].trim().length >= 4);
}

function truncateHeadline(text: string): string {
  const chars = Array.from(text);
  if (chars.length <= MAX_HEADLINE_CHARS) return text;
  return `${chars.slice(0, MAX_HEADLINE_CHARS - 1).join("")}…`;
}

function extractConciseHeadline(body: string): string {
  const fromSummary = extractPolarisSummaryHeadline(body);
  if (fromSummary) {
    const cleaned = cleanMarkdownLine(fromSummary);
    if (cleaned) return truncateHeadline(cleaned);
  }

  const lines = body.split(/\r?\n/);
  if (lines.length > 1) {
    let inFence = false;
    let inDetails = false;
    let pendingBlockerHeading = false;
    for (const line of lines) {
      const trimmed = line.trim();
      if (trimmed.startsWith("```")) {
        inFence = !inFence;
        continue;
      }
      if (inFence) continue;
      if (/^<details\b/i.test(trimmed)) {
        inDetails = true;
        continue;
      }
      if (/^<\/details/i.test(trimmed)) {
        inDetails = false;
        continue;
      }
      if (inDetails || isStructuralNoise(trimmed)) continue;
      const cleaned = cleanMarkdownLine(trimmed);
      if (!cleaned) continue;
      if (pendingBlockerHeading) return truncateHeadline(cleaned);
      const isLead =
        trimmed.startsWith("#") ||
        trimmed.startsWith("**") ||
        trimmed.startsWith("- **") ||
        trimmed.startsWith("* **");
      if (isLead && containsBlockerKeyword(cleaned)) {
        if (hasSubstantiveAfterColon(cleaned)) return truncateHeadline(cleaned);
        pendingBlockerHeading = true;
      }
    }
  }

  let inFence = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith("```")) {
      inFence = !inFence;
      continue;
    }
    if (inFence || isStructuralNoise(trimmed)) continue;
    const cleaned = cleanMarkdownLine(trimmed);
    if (cleaned) return truncateHeadline(cleaned);
  }
  return "";
}

export function parsePauseReason(
  raw: string,
  translate: (text: string) => string,
  latestAssistantReply?: string,
): ParsedPauseReason | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;

  const { prefix, body, autoWaiting } = splitKnownPrefix(trimmed);
  if (!body) {
    return {
      reason: translate(trimmed),
      details: "",
      detailsFormat: "plain",
      autoWaiting,
    };
  }

  const markdown = looksLikeMarkdown(body);
  if (!markdown) {
    const [firstLine, ...rest] = body.split(/\r?\n/);
    const headline = `${prefix}${firstLine.trim()}`.trim();
    const details = rest.join("\n").trim();
    const duplicatedInChat =
      Boolean(latestAssistantReply) && latestAssistantReply!.trim() === body;
    return {
      reason: translate(headline),
      details: duplicatedInChat ? "" : details,
      detailsFormat: "plain",
      autoWaiting,
    };
  }

  const concise = extractConciseHeadline(body) || truncateHeadline(cleanMarkdownLine(body));
  const headline = `${prefix}${concise}`.trim();
  const duplicatedInChat =
    Boolean(latestAssistantReply) && latestAssistantReply!.trim() === body;
  const details =
    duplicatedInChat || body === concise
      ? ""
      : body;
  return {
    reason: translate(headline),
    details,
    detailsFormat: "markdown",
    autoWaiting,
  };
}
