import { t } from "./i18n";

const SVG_NS = "http://www.w3.org/2000/svg";

export type TableCopyAction = "copy-markdown" | "copy-tsv";

type TableIconKind = "markdown" | "tsv" | "check";

function createTableIcon(kind: TableIconKind): SVGSVGElement {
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
  svg.classList.add("md-table-btn-icon");

  if (kind === "check") {
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", "M20 6 9 17l-5-5");
    svg.append(path);
    return svg;
  }

  if (kind === "markdown") {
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

  // Spreadsheet / table grid icon for TSV
  const rect = document.createElementNS(SVG_NS, "rect");
  rect.setAttribute("x", "3");
  rect.setAttribute("y", "3");
  rect.setAttribute("width", "18");
  rect.setAttribute("height", "18");
  rect.setAttribute("rx", "2");
  const hLine = document.createElementNS(SVG_NS, "path");
  hLine.setAttribute("d", "M3 9h18M3 15h18");
  const vLine = document.createElementNS(SVG_NS, "path");
  vLine.setAttribute("d", "M9 3v18");
  svg.append(rect, hLine, vLine);
  return svg;
}

function buildTableButton(
  action: TableCopyAction,
  icon: TableIconKind,
  label: string,
  title: string,
): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.setAttribute("type", "button");
  btn.className = "md-table-btn";
  btn.dataset.tableAction = action;
  btn.setAttribute("title", title);
  btn.setAttribute("aria-label", title);

  const labelEl = document.createElement("span");
  labelEl.className = "md-table-btn-label";
  labelEl.textContent = label;

  btn.append(createTableIcon(icon), labelEl);
  return btn;
}

function getTableDimensions(table: HTMLTableElement): { rows: number; cols: number } {
  const allRows = Array.from(table.querySelectorAll("tr"));
  const bodyRows = Array.from(table.querySelectorAll("tbody > tr"));
  const rowCount = bodyRows.length > 0 ? bodyRows.length : Math.max(0, allRows.length - 1);
  let cols = 0;
  for (const row of allRows) {
    const count = row.querySelectorAll(":scope > th, :scope > td").length;
    if (count > cols) cols = count;
  }
  return { rows: rowCount || allRows.length, cols };
}

/**
 * Wrap each Markdown `<table>` in a scrollable `.md-table-block` frame with
 * one-click Copy as Markdown and Copy as TSV actions.
 */
export function enhanceTableBlocks(fragment: DocumentFragment): void {
  for (const table of Array.from(fragment.querySelectorAll("table"))) {
    if (table.closest(".md-table-block")) continue;
    if (table.closest("math")) continue;

    const wrapper = document.createElement("div");
    wrapper.className = "md-table-block";
    wrapper.setAttribute("data-table-block", "");

    const toolbar = document.createElement("div");
    toolbar.className = "md-table-toolbar";

    const dims = getTableDimensions(table);
    const meta = document.createElement("span");
    meta.className = "md-table-meta";
    meta.textContent =
      dims.rows > 0 && dims.cols > 0
        ? t("code.tableMeta", { rows: dims.rows, cols: dims.cols })
        : "";

    const actions = document.createElement("div");
    actions.className = "md-table-actions";

    const mdBtn = buildTableButton(
      "copy-markdown",
      "markdown",
      t("code.tableCopyMarkdown"),
      t("code.tableCopyMarkdownTitle"),
    );
    const tsvBtn = buildTableButton(
      "copy-tsv",
      "tsv",
      t("code.tableCopyTsv"),
      t("code.tableCopyTsvTitle"),
    );

    actions.append(mdBtn, tsvBtn);
    toolbar.append(meta, actions);

    const scroll = document.createElement("div");
    scroll.className = "md-table-scroll";

    table.replaceWith(wrapper);
    scroll.append(table);
    wrapper.append(toolbar, scroll);
  }
}

interface ParsedTable {
  header: string[];
  alignments: Array<"left" | "center" | "right" | null>;
  rows: string[][];
}

function readCellText(cell: Element): string {
  return (cell.textContent ?? "")
    .replace(/\r?\n+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function readCellAlignment(cell: Element | undefined): "left" | "center" | "right" | null {
  if (!cell) return null;
  const align = (cell.getAttribute("align") ?? "").trim().toLowerCase();
  if (align === "left" || align === "center" || align === "right") return align;
  return null;
}

function parseTableElement(block: Element): ParsedTable | null {
  const table = block.matches("table") ? block : block.querySelector("table");
  if (!table) return null;

  const theadRow = table.querySelector("thead > tr");
  const allRows = Array.from(table.querySelectorAll("tr"));
  if (allRows.length === 0) return null;

  const headerTr = theadRow ?? allRows[0];
  const bodyTrs = theadRow
    ? Array.from(table.querySelectorAll("tbody > tr"))
    : allRows.slice(1);

  const headerCells = Array.from(headerTr.querySelectorAll(":scope > th, :scope > td"));
  const bodyCellRows = bodyTrs.map((tr) =>
    Array.from(tr.querySelectorAll(":scope > th, :scope > td")),
  );

  let colCount = headerCells.length;
  for (const row of bodyCellRows) {
    if (row.length > colCount) colCount = row.length;
  }
  if (colCount === 0) return null;

  const alignments: Array<"left" | "center" | "right" | null> = [];
  for (let c = 0; c < colCount; c += 1) {
    const fromHead = readCellAlignment(headerCells[c]);
    const fromFirstBody = readCellAlignment(bodyCellRows[0]?.[c]);
    alignments.push(fromHead ?? fromFirstBody ?? null);
  }

  const padRow = (cells: Element[]): string[] => {
    const vals = cells.map(readCellText);
    while (vals.length < colCount) vals.push("");
    return vals;
  };

  return {
    header: padRow(headerCells),
    alignments,
    rows: bodyCellRows.map(padRow),
  };
}

function escapeMarkdownCell(value: string): string {
  return value.replace(/\|/g, "\\|");
}

function formatAlignmentDelimiter(align: "left" | "center" | "right" | null): string {
  if (align === "left") return ":---";
  if (align === "center") return ":---:";
  if (align === "right") return "---:";
  return "---";
}

export function extractTableMarkdown(block: Element): string {
  const parsed = parseTableElement(block);
  if (!parsed) return "";

  const formatRow = (cells: string[]): string =>
    `| ${cells.map(escapeMarkdownCell).join(" | ")} |`;

  const lines: string[] = [
    formatRow(parsed.header),
    `| ${parsed.alignments.map(formatAlignmentDelimiter).join(" | ")} |`,
    ...parsed.rows.map(formatRow),
  ];
  return lines.join("\n");
}

function sanitizeTsvCell(value: string): string {
  return value.replace(/[\t\r\n]+/g, " ").trim();
}

export function extractTableTsv(block: Element): string {
  const parsed = parseTableElement(block);
  if (!parsed) return "";

  const allRows = [parsed.header, ...parsed.rows];
  return allRows.map((row) => row.map(sanitizeTsvCell).join("\t")).join("\n");
}

export function setTableCopyButtonState(
  button: HTMLElement,
  action: TableCopyAction,
  copied: boolean,
): void {
  if (copied) {
    button.dataset.copied = "1";
  } else {
    delete button.dataset.copied;
  }

  const defaultIcon: TableIconKind = action === "copy-markdown" ? "markdown" : "tsv";
  const existingIcon = button.querySelector("svg.md-table-btn-icon");
  const nextIcon = createTableIcon(copied ? "check" : defaultIcon);
  if (existingIcon) {
    existingIcon.replaceWith(nextIcon);
  } else {
    button.prepend(nextIcon);
  }

  const defaultTitle =
    action === "copy-markdown"
      ? t("code.tableCopyMarkdownTitle")
      : t("code.tableCopyTsvTitle");
  const defaultLabel =
    action === "copy-markdown"
      ? t("code.tableCopyMarkdown")
      : t("code.tableCopyTsv");

  const title = copied ? t("code.copied") : defaultTitle;
  button.setAttribute("title", title);
  button.setAttribute("aria-label", title);

  const labelEl = button.querySelector<HTMLElement>(".md-table-btn-label");
  if (labelEl) {
    labelEl.textContent = copied ? t("code.copied") : defaultLabel;
  }
}
