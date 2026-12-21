import DOMPurify from "dompurify";

let nextMermaidScopeSeq = 0;

export function nextMermaidScopeId(): string {
  nextMermaidScopeSeq += 1;
  return `mmd-${nextMermaidScopeSeq}`;
}

const PAINT_AND_REF_ATTRS = [
  "style",
  "fill",
  "stroke",
  "clip-path",
  "mask",
  "filter",
  "marker-start",
  "marker-mid",
  "marker-end",
];

function stripExternalCss(css: string, idMap?: Map<string, string>): string {
  // Strip both `@import url(...)` and string `@import "..."` / `@import '...'` forms.
  let out = css.replace(/@import\s+(?:url\([^)]*\)|"[^"]*"|'[^']*')[^;]*;?/gi, "");
  // Neutralize any `url(...)` that does not point to a local `#fragment`, and rewrite mapped `#id` refs.
  out = out.replace(/url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s"']*))\s*\)/gi, (_m, dq, sq, bare) => {
    const raw = String(dq ?? sq ?? bare ?? "").trim();
    if (raw.startsWith("#") && raw.length > 1) {
      const target = raw.slice(1);
      const mapped = idMap?.get(target) ?? target;
      return `url(#${mapped})`;
    }
    return "none";
  });
  return out;
}

/**
 * Prefix every selector in a CSS rule block with `#<scopeId>` so `<style>`
 * rules inside an inline Mermaid SVG cannot leak to the host document.
 */
export function scopeMermaidCss(css: string, scopeId: string, idMap?: Map<string, string>): string {
  const cleaned = stripExternalCss(css, idMap);
  const scopePrefix = `#${scopeId}`;
  // Rewrite `#oldId` selector references when present.
  const idRewritten = idMap && idMap.size > 0
    ? cleaned.replace(/#([A-Za-z_][A-Za-z0-9_-]*)/g, (match, id) => {
        const mapped = idMap.get(id);
        return mapped ? `#${mapped}` : match;
      })
    : cleaned;

  const prefixSelectors = (selectorList: string): string =>
    selectorList
      .split(",")
      .map((part) => {
        const sel = part.trim();
        if (!sel) return "";
        if (sel === scopePrefix || sel.startsWith(`${scopePrefix} `) || sel.startsWith(`${scopePrefix}.`) || sel.startsWith(`${scopePrefix}:`) || sel.startsWith(`${scopePrefix}[`)) {
          return sel;
        }
        if (/^svg(?=$|[\s.:#\[>+~])/i.test(sel)) {
          return `${scopePrefix}${sel.slice(3)}`;
        }
        return `${scopePrefix} ${sel}`;
      })
      .filter(Boolean)
      .join(", ");

  // Walk CSS rules, handling simple `@media` / `@supports` blocks and skipping `@keyframes`.
  let out = "";
  let i = 0;
  while (i < idRewritten.length) {
    const brace = idRewritten.indexOf("{", i);
    if (brace < 0) {
      out += idRewritten.slice(i);
      break;
    }
    const prelude = idRewritten.slice(i, brace);
    const trimmedPrelude = prelude.trim();
    // Find matching closing brace.
    let depth = 1;
    let j = brace + 1;
    while (j < idRewritten.length && depth > 0) {
      if (idRewritten[j] === "{") depth++;
      else if (idRewritten[j] === "}") depth--;
      j++;
    }
    const body = idRewritten.slice(brace + 1, Math.max(brace + 1, j - 1));
    if (/^@(?:media|supports|layer)\b/i.test(trimmedPrelude)) {
      out += `${trimmedPrelude} { ${scopeMermaidCss(body, scopeId, undefined)} }`;
    } else if (/^@/.test(trimmedPrelude)) {
      out += `${trimmedPrelude} { ${body} }`;
    } else {
      const scoped = prefixSelectors(trimmedPrelude);
      out += scoped ? `${scoped} { ${body} }` : "";
    }
    i = j;
  }
  return out;
}

function rewriteHrefAttr(el: Element, attr: string, idMap: Map<string, string>): void {
  const val = el.getAttribute(attr);
  if (val === null) return;
  const trimmed = val.trim();
  if (!trimmed.startsWith("#") || trimmed.length <= 1) {
    el.removeAttribute(attr);
    return;
  }
  const target = trimmed.slice(1);
  const mapped = idMap.get(target);
  if (mapped) {
    el.setAttribute(attr, `#${mapped}`);
  }
}

export function sanitizeMermaidSvg(raw: string, scopeId = nextMermaidScopeId()): string {
  const preCleaned = stripExternalCss(raw);
  const clean = DOMPurify.sanitize(preCleaned, {
    USE_PROFILES: { svg: true, svgFilters: true },
    ADD_TAGS: ["style"],
    ADD_ATTR: ["style", "viewBox", "preserveAspectRatio"],
    FORBID_TAGS: ["script", "foreignObject", "iframe", "object", "embed"],
  });
  if (!clean.includes("<svg")) return "";

  if (typeof DOMParser === "undefined") {
    return clean;
  }

  const doc = new DOMParser().parseFromString(clean, "image/svg+xml");
  const svg = doc.documentElement;
  if (!svg || svg.tagName.toLowerCase() !== "svg" || svg.querySelector("parsererror")) {
    return "";
  }

  // Build unique per-instance ID map for every element inside the SVG.
  const idMap = new Map<string, string>();
  const allElements = [svg, ...Array.from(svg.querySelectorAll("*"))];
  for (const el of allElements) {
    if (el === svg) continue;
    const origId = el.getAttribute("id");
    if (origId) {
      const mapped = `${scopeId}-${origId}`;
      idMap.set(origId, mapped);
      el.setAttribute("id", mapped);
    }
  }
  svg.setAttribute("id", scopeId);

  for (const el of allElements) {
    const tag = el.tagName.toLowerCase();
    // Strip any external href/xlink:href (only local `#fragment` refs allowed).
    rewriteHrefAttr(el, "href", idMap);
    rewriteHrefAttr(el, "xlink:href", idMap);

    // Disallow `<image>` and `<feImage>` altogether in offline Mermaid diagrams.
    if (tag === "image" || tag === "feimage") {
      el.remove();
      continue;
    }

    for (const attr of PAINT_AND_REF_ATTRS) {
      const val = el.getAttribute(attr);
      if (val !== null) {
        const sanitized = stripExternalCss(val, idMap);
        if (sanitized !== val) {
          el.setAttribute(attr, sanitized);
        }
      }
    }

    if (tag === "style") {
      el.textContent = scopeMermaidCss(el.textContent ?? "", scopeId, idMap);
    }
  }

  return new XMLSerializer().serializeToString(svg);
}
