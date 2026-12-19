import { userMarkdownQuote } from "./user-markdown";

export interface SelectionExtraction {
  selectedText: string;
  selectedQuote: string;
  range: Range;
}

export interface ToolbarPosition {
  x: number;
  y: number;
  placement: "above" | "below";
}

export interface ToolbarPositionParams {
  rangeRect: DOMRect;
  viewportRect: DOMRect;
  windowWidth: number;
  windowHeight: number;
  toolbarWidth: number;
  toolbarHeight: number;
  avoidRect?: DOMRect | null;
}

const VIEWPORT_MARGIN = 8;
const SELECTION_GAP = 8;
const AVOID_PADDING = 6;

export function findSelectedArticle(
  viewport: Element,
  selection: Selection | null,
): HTMLElement | null {
  if (!selection || selection.isCollapsed || selection.rangeCount !== 1) {
    return null;
  }
  const range = selection.getRangeAt(0);
  if (
    !viewport.contains(range.startContainer) ||
    !viewport.contains(range.endContainer)
  ) {
    return null;
  }
  const startEl =
    range.startContainer instanceof Element
      ? range.startContainer
      : range.startContainer.parentElement;
  const endEl =
    range.endContainer instanceof Element
      ? range.endContainer
      : range.endContainer.parentElement;
  const startArticle = startEl?.closest<HTMLElement>("article") ?? null;
  const endArticle = endEl?.closest<HTMLElement>("article") ?? null;
  if (!startArticle || startArticle !== endArticle || !viewport.contains(startArticle)) {
    return null;
  }
  return startArticle;
}

export function extractArticleSelection(
  article: Element | null,
  fullText: string,
  selection: Selection | null,
): SelectionExtraction | null {
  if (!article || !selection || selection.isCollapsed || selection.rangeCount !== 1) {
    return null;
  }
  const range = selection.getRangeAt(0);
  const raw = selection.toString().trim();
  if (!raw) return null;

  const contentNodes = article.querySelectorAll("[data-quote-content]");
  const content = Array.from(contentNodes).find(
    (element) =>
      element.contains(range.startContainer) && element.contains(range.endContainer),
  );
  if (!content) return null;

  const selectedQuote = content.hasAttribute("data-user-markdown")
    ? userMarkdownQuote(content, range, fullText)
    : raw;
  if (!selectedQuote) return null;

  return {
    selectedText: raw,
    selectedQuote,
    range,
  };
}

export function computeSelectionToolbarPosition(
  params: ToolbarPositionParams,
): ToolbarPosition | null {
  const {
    rangeRect,
    viewportRect,
    windowWidth,
    windowHeight,
    toolbarWidth,
    toolbarHeight,
    avoidRect,
  } = params;

  if (rangeRect.width === 0 && rangeRect.height === 0) {
    return null;
  }
  if (
    rangeRect.bottom <= viewportRect.top ||
    rangeRect.top >= viewportRect.bottom ||
    rangeRect.right <= viewportRect.left ||
    rangeRect.left >= viewportRect.right
  ) {
    return null;
  }

  const visibleTop = Math.max(rangeRect.top, viewportRect.top);
  const visibleBottom = Math.min(rangeRect.bottom, viewportRect.bottom);
  const visibleLeft = Math.max(rangeRect.left, viewportRect.left);
  const visibleRight = Math.min(rangeRect.right, viewportRect.right);
  const centerX = (visibleLeft + visibleRight) / 2;

  const minLeft = Math.max(VIEWPORT_MARGIN, viewportRect.left + VIEWPORT_MARGIN);
  const maxLeft = Math.max(
    minLeft,
    Math.min(
      windowWidth - toolbarWidth - VIEWPORT_MARGIN,
      viewportRect.right - toolbarWidth - VIEWPORT_MARGIN,
    ),
  );
  let x = Math.max(minLeft, Math.min(centerX - toolbarWidth / 2, maxLeft));

  const minTop = Math.max(VIEWPORT_MARGIN, viewportRect.top + VIEWPORT_MARGIN);
  const maxTop = Math.max(
    minTop,
    Math.min(
      windowHeight - toolbarHeight - VIEWPORT_MARGIN,
      viewportRect.bottom - toolbarHeight - VIEWPORT_MARGIN,
    ),
  );

  const aboveTop = visibleTop - toolbarHeight - SELECTION_GAP;
  const belowTop = visibleBottom + SELECTION_GAP;
  let y: number;
  let placement: "above" | "below";

  if (aboveTop >= minTop) {
    y = Math.min(aboveTop, maxTop);
    placement = "above";
  } else if (belowTop <= maxTop) {
    y = Math.max(minTop, belowTop);
    placement = "below";
  } else {
    y = minTop;
    placement = "below";
  }

  if (avoidRect && avoidRect.width > 0 && avoidRect.height > 0) {
    const overlaps = (candX: number, candY: number) =>
      candX < avoidRect.right + AVOID_PADDING &&
      candX + toolbarWidth > avoidRect.left - AVOID_PADDING &&
      candY < avoidRect.bottom + AVOID_PADDING &&
      candY + toolbarHeight > avoidRect.top - AVOID_PADDING;

    if (overlaps(x, y)) {
      const aboveAvoid = avoidRect.top - toolbarHeight - SELECTION_GAP;
      if (aboveAvoid >= minTop && !overlaps(x, aboveAvoid)) {
        y = aboveAvoid;
        placement = "above";
      } else {
        const rightOfAvoid = avoidRect.right + SELECTION_GAP;
        const leftOfAvoid = avoidRect.left - toolbarWidth - SELECTION_GAP;
        if (rightOfAvoid <= maxLeft && !overlaps(rightOfAvoid, y)) {
          x = rightOfAvoid;
        } else if (leftOfAvoid >= minLeft && !overlaps(leftOfAvoid, y)) {
          x = leftOfAvoid;
        }
      }
    }
  }

  return {
    x: Math.round(x),
    y: Math.round(y),
    placement,
  };
}
