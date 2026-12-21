import { highlightCodeElement } from "./code-highlight";
import { t } from "./i18n";

const SAFE_LANGUAGE_CLASS = /^language-([a-zA-Z0-9_+#.-]{1,32})$/;
const SVG_NS = "http://www.w3.org/2000/svg";

export const CODE_COLLAPSE_LINE_THRESHOLD = 24;

type CodeIconKind = "copy" | "check" | "wrap" | "chevron-up" | "chevron-down";

function createSvgIcon(kind: CodeIconKind): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "12");
  svg.setAttribute("height", "12");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  svg.classList.add("code-block-btn-icon");

  if (kind === "copy") {
    const rect = document.createElementNS(SVG_NS, "rect");
    rect.setAttribute("width", "14");
    rect.setAttribute("height", "14");
    rect.setAttribute("x", "8");
    rect.setAttribute("y", "8");
    rect.setAttribute("rx", "2");
    rect.setAttribute("ry", "2");
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", "M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2");
    svg.append(rect, path);
    return svg;
  }

  if (kind === "check") {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", "M20 6 9 17l-5-5");
    svg.append(path);
    return svg;
  }

  if (kind === "chevron-up") {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", "m18 15-6-6-6 6");
    svg.append(path);
    return svg;
  }

  if (kind === "chevron-down") {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", "m6 9 6 6 6-6");
    svg.append(path);
    return svg;
  }

  // WrapText icon
  const line1 = document.createElementNS(SVG_NS, "line");
  line1.setAttribute("x1", "3");
  line1.setAttribute("x2", "21");
  line1.setAttribute("y1", "6");
  line1.setAttribute("y2", "6");
  const path = document.createElementNS(SVG_NS, "path");
  path.setAttribute("d", "M3 12h15a3 3 0 1 1 0 6h-4");
  const arrow = document.createElementNS(SVG_NS, "polyline");
  arrow.setAttribute("points", "16 16 14 18 16 20");
  const line2 = document.createElementNS(SVG_NS, "line");
  line2.setAttribute("x1", "3");
  line2.setAttribute("x2", "10");
  line2.setAttribute("y1", "18");
  line2.setAttribute("y2", "18");
  svg.append(line1, path, arrow, line2);
  return svg;
}

export function extractCodeLanguage(codeEl: Element | null): string {
  if (!codeEl) return "";
  const raw = codeEl.getAttribute("class") ?? "";
  for (const token of raw.split(/\s+/)) {
    const match = token.match(SAFE_LANGUAGE_CLASS);
    if (match) return match[1];
  }
  return "";
}

/**
 * Strip all sanitized `class` attributes except a single whitelisted
 * `language-*` class on `<pre><code>` elements.
 */
export function sanitizeCodeClasses(fragment: DocumentFragment): void {
  for (const el of Array.from(fragment.querySelectorAll("[class]"))) {
    if (el.tagName === "CODE" && el.parentElement?.tagName === "PRE") {
      const lang = extractCodeLanguage(el);
      if (lang) {
        el.setAttribute("class", `language-${lang}`);
        continue;
      }
    }
    el.removeAttribute("class");
  }
}

function buildActionButton(
  action: "wrap" | "copy" | "collapse",
  icon: CodeIconKind,
  label: string,
  title: string,
): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.setAttribute("type", "button");
  btn.className = "code-block-btn";
  btn.dataset.codeAction = action;
  btn.setAttribute("title", title);
  btn.setAttribute("aria-label", title);
  if (action === "wrap") {
    btn.setAttribute("aria-pressed", "false");
  } else if (action === "collapse") {
    btn.setAttribute("aria-expanded", "true");
  }
  const textSpan = document.createElement("span");
  textSpan.className = "code-block-btn-label";
  textSpan.textContent = label;
  btn.append(createSvgIcon(icon), textSpan);
  return btn;
}

function countCodeLines(rawText: string): number {
  const normalized = rawText.replace(/\r?\n$/, "");
  if (!normalized) return 0;
  return normalized.split(/\r?\n/).length;
}

function formatLineCount(count: number): string {
  return count === 1 ? t("code.lineCountSingle") : t("code.lineCount", { count });
}

/**
 * Wrap each `<pre><code>` block in a lightweight header container with
 * language label, line count, offline syntax highlighting, optional collapse
 * toggle for long blocks, wrap toggle, and one-click copy button.
 */
export function enhanceCodeBlocks(fragment: DocumentFragment): void {
  for (const pre of Array.from(fragment.querySelectorAll("pre"))) {
    if (pre.closest(".code-block")) continue;
    const codeEl = pre.querySelector(":scope > code");
    if (!codeEl) continue;

    const lang = extractCodeLanguage(codeEl);
    const lineCount = countCodeLines(codeEl.textContent ?? "");

    // Apply offline pure-DOM syntax highlighting after DOMPurify
    if (lang) {
      highlightCodeElement(codeEl, lang);
    }

    const wrapper = document.createElement("div");
    wrapper.className = "code-block";
    wrapper.setAttribute("data-code-block", "");
    if (lang) {
      wrapper.setAttribute("data-code-lang", lang);
    }
    if (lineCount > 0) {
      wrapper.setAttribute("data-code-lines", String(lineCount));
    }

    const collapsible = lineCount > CODE_COLLAPSE_LINE_THRESHOLD;
    if (collapsible) {
      wrapper.classList.add("is-collapsible");
    }

    const header = document.createElement("div");
    header.className = "code-block-header";

    const meta = document.createElement("div");
    meta.className = "code-block-meta";

    const langEl = document.createElement("span");
    langEl.className = "code-block-lang";
    langEl.textContent = lang || t("code.plainText");
    meta.append(langEl);

    if (lineCount > 0) {
      const linesEl = document.createElement("span");
      linesEl.className = "code-block-lines";
      linesEl.textContent = formatLineCount(lineCount);
      meta.append(linesEl);
    }

    const actions = document.createElement("div");
    actions.className = "code-block-actions";

    if (collapsible) {
      const collapseBtn = buildActionButton(
        "collapse",
        "chevron-up",
        t("code.collapse"),
        t("code.collapseCode"),
      );
      actions.append(collapseBtn);
    }

    const wrapBtn = buildActionButton(
      "wrap",
      "wrap",
      t("code.wrap"),
      t("code.wrapLines"),
    );
    const copyBtn = buildActionButton(
      "copy",
      "copy",
      t("code.copy"),
      t("code.copyCode"),
    );

    actions.append(wrapBtn, copyBtn);
    header.append(meta, actions);

    pre.replaceWith(wrapper);
    wrapper.append(header, pre);

    if (collapsible) {
      const expandBar = document.createElement("button");
      expandBar.setAttribute("type", "button");
      expandBar.className = "code-block-expand-bar";
      expandBar.dataset.codeAction = "expand";
      const summaryLabel = t("code.expandSummary", { count: lineCount });
      expandBar.setAttribute("title", summaryLabel);
      expandBar.setAttribute("aria-label", summaryLabel);
      expandBar.hidden = true;

      const labelEl = document.createElement("span");
      labelEl.className = "code-block-expand-label";
      labelEl.textContent = summaryLabel;
      expandBar.append(createSvgIcon("chevron-down"), labelEl);
      wrapper.append(expandBar);
    }
  }
}

export function extractCodeBlockText(block: Element): string {
  const codeEl = block.querySelector("pre > code") ?? block.querySelector("pre");
  const raw = codeEl?.textContent ?? "";
  return raw.replace(/\r?\n$/, "");
}

function syncCodeBlockCollapseUi(block: HTMLElement, collapsed: boolean): void {
  block.classList.toggle("is-collapsed", collapsed);

  const toggleBtn = block.querySelector<HTMLElement>('[data-code-action="collapse"]');
  if (toggleBtn) {
    toggleBtn.setAttribute("aria-expanded", collapsed ? "false" : "true");
    const title = collapsed ? t("code.expandCode") : t("code.collapseCode");
    toggleBtn.setAttribute("title", title);
    toggleBtn.setAttribute("aria-label", title);
    const labelEl = toggleBtn.querySelector<HTMLElement>(".code-block-btn-label");
    if (labelEl) {
      labelEl.textContent = collapsed ? t("code.expand") : t("code.collapse");
    }
    const existingIcon = toggleBtn.querySelector("svg.code-block-btn-icon");
    const nextIcon = createSvgIcon(collapsed ? "chevron-down" : "chevron-up");
    if (existingIcon) {
      existingIcon.replaceWith(nextIcon);
    } else {
      toggleBtn.prepend(nextIcon);
    }
  }

  const expandBar = block.querySelector<HTMLButtonElement>('[data-code-action="expand"]');
  if (expandBar) {
    expandBar.hidden = !collapsed;
  }
}

export function toggleCodeBlockCollapse(
  trigger: HTMLElement,
  forceCollapsed?: boolean,
): boolean {
  const block = trigger.closest<HTMLElement>(".code-block");
  if (!block) return false;
  const nextCollapsed =
    typeof forceCollapsed === "boolean"
      ? forceCollapsed
      : !block.classList.contains("is-collapsed");
  syncCodeBlockCollapseUi(block, nextCollapsed);
  return nextCollapsed;
}

export function expandCodeBlockElement(block: HTMLElement): boolean {
  if (!block.classList.contains("is-collapsed")) return false;
  syncCodeBlockCollapseUi(block, false);
  return true;
}

export function toggleCodeBlockWrap(button: HTMLElement): boolean {
  const block = button.closest<HTMLElement>(".code-block");
  if (!block) return false;
  const wrapped = block.classList.toggle("is-wrapped");
  button.setAttribute("aria-pressed", wrapped ? "true" : "false");
  const title = wrapped ? t("code.unwrapLines") : t("code.wrapLines");
  button.setAttribute("title", title);
  button.setAttribute("aria-label", title);
  const labelEl = button.querySelector<HTMLElement>(".code-block-btn-label");
  if (labelEl) {
    labelEl.textContent = wrapped ? t("code.unwrap") : t("code.wrap");
  }
  return wrapped;
}

export function setCodeCopyButtonState(button: HTMLElement, copied: boolean): void {
  if (copied) {
    button.dataset.copied = "1";
  } else {
    delete button.dataset.copied;
  }
  const existingIcon = button.querySelector("svg.code-block-btn-icon");
  const nextIcon = createSvgIcon(copied ? "check" : "copy");
  if (existingIcon) {
    existingIcon.replaceWith(nextIcon);
  } else {
    button.prepend(nextIcon);
  }
  const title = copied ? t("code.copied") : t("code.copyCode");
  button.setAttribute("title", title);
  button.setAttribute("aria-label", title);
  const labelEl = button.querySelector<HTMLElement>(".code-block-btn-label");
  if (labelEl) {
    labelEl.textContent = copied ? t("code.copied") : t("code.copy");
  }
}
