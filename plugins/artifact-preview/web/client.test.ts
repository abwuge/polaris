import assert from "node:assert/strict";
import { afterEach, describe, it } from "node:test";
import plugin, {
  appendInlineMarkdown,
  createPdfBlob,
  DEFAULT_CSV_MAX_ROWS,
  DEFAULT_JSON_MAX_NODES,
  DEFAULT_TEXT_MAX_LINES,
  injectHtmlCsp,
  JSON_SEARCH_DEBOUNCE_MS,
  renderMarkdownDom,
  type PreviewContext,
} from "./client.ts";

const CSP_META_RE = /<meta http-equiv="Content-Security-Policy" content="([^"]+)">/;

// Minimal DOM harness for exercising Shadow DOM preview mounts in Node without external deps.
class FakeTextNode {
  nodeType = 3;
  parentElement: FakeElement | null = null;
  textContent: string;
  constructor(text: string) {
    this.textContent = text;
  }
}

class FakeClassList {
  private set = new Set<string>();
  private el: FakeElement;
  constructor(el: FakeElement) {
    this.el = el;
  }
  add(...tokens: string[]) {
    for (const t of tokens) if (t) this.set.add(t);
    this.sync();
  }
  remove(...tokens: string[]) {
    for (const t of tokens) this.set.delete(t);
    this.sync();
  }
  toggle(token: string, force?: boolean): boolean {
    const next = force === undefined ? !this.set.has(token) : force;
    if (next) this.set.add(token);
    else this.set.delete(token);
    this.sync();
    return next;
  }
  contains(token: string): boolean {
    return this.set.has(token);
  }
  setFromAttr(value: string) {
    this.set = new Set(value.split(/\s+/).filter(Boolean));
  }
  private sync() {
    const val = [...this.set].join(" ");
    if (val) this.el.attrs.set("class", val);
    else this.el.attrs.delete("class");
  }
}

class FakeEvent {
  type: string;
  target: FakeElement | FakeTextNode | null = null;
  defaultPrevented = false;
  constructor(type: string) {
    this.type = type;
  }
  preventDefault() {
    this.defaultPrevented = true;
  }
}

class FakeElement {
  nodeType = 1;
  tagName: string;
  attrs = new Map<string, string>();
  children: Array<FakeElement | FakeTextNode> = [];
  parentElement: FakeElement | null = null;
  shadowRoot: FakeElement | null = null;
  style: Record<string, string> = {};
  dataset: Record<string, string> = {};
  classList: FakeClassList;
  value = "";
  clientWidth = 800;
  listeners = new Map<string, Array<(e: FakeEvent) => void>>();
  scrollIntoViewCalls: Array<unknown> = [];

  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
    this.classList = new FakeClassList(this);
  }

  get id(): string {
    return this.attrs.get("id") ?? "";
  }

  get title(): string {
    return this.attrs.get("title") ?? "";
  }
  set title(v: string) {
    this.attrs.set("title", v);
  }

  get textContent(): string {
    return this.children.map((c) => c.textContent).join("");
  }
  set textContent(v: string) {
    this.children = v === "" ? [] : [new FakeTextNode(v)];
    if (this.children[0]) this.children[0].parentElement = this;
  }

  setAttribute(name: string, value: string) {
    this.attrs.set(name, value);
    if (name === "class") this.classList.setFromAttr(value);
    if (name.startsWith("data-")) {
      const key = name.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      this.dataset[key] = value;
    }
  }

  getAttribute(name: string): string | null {
    return this.attrs.has(name) ? this.attrs.get(name)! : null;
  }

  hasAttribute(name: string): boolean {
    return this.attrs.has(name);
  }

  appendChild<T extends FakeElement | FakeTextNode>(child: T): T {
    if (child.parentElement) child.parentElement.removeChild(child);
    child.parentElement = this;
    this.children.push(child);
    return child;
  }

  append(...nodes: Array<FakeElement | FakeTextNode | string>) {
    for (const n of nodes) {
      this.appendChild(typeof n === "string" ? new FakeTextNode(n) : n);
    }
  }

  insertBefore<T extends FakeElement | FakeTextNode>(node: T, ref: FakeElement | FakeTextNode | null): T {
    if (node.parentElement) node.parentElement.removeChild(node);
    node.parentElement = this;
    if (!ref) {
      this.children.push(node);
      return node;
    }
    const idx = this.children.indexOf(ref);
    if (idx === -1) this.children.push(node);
    else this.children.splice(idx, 0, node);
    return node;
  }

  removeChild(child: FakeElement | FakeTextNode) {
    const idx = this.children.indexOf(child);
    if (idx >= 0) {
      this.children.splice(idx, 1);
      child.parentElement = null;
    }
  }

  remove() {
    this.parentElement?.removeChild(this);
  }

  replaceChildren(...nodes: Array<FakeElement | FakeTextNode | string>) {
    for (const c of this.children) c.parentElement = null;
    this.children = [];
    this.append(...nodes);
  }

  attachShadow(_init: { mode: "open" | "closed" }): FakeElement {
    this.shadowRoot = new FakeElement("#shadow-root");
    return this.shadowRoot;
  }

  addEventListener(type: string, fn: (e: FakeEvent) => void) {
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
  }

  dispatchEvent(event: FakeEvent): boolean {
    if (!event.target) event.target = this;
    let cur: FakeElement | null = this;
    while (cur) {
      const list = cur.listeners.get(event.type);
      if (list) {
        for (const fn of list) fn(event);
      }
      cur = cur.parentElement;
    }
    return !event.defaultPrevented;
  }

  scrollIntoView(opts?: unknown) {
    this.scrollIntoViewCalls.push(opts ?? true);
  }

  matches(selector: string): boolean {
    const s = selector.trim();
    if (s.startsWith("#")) {
      const targetId = s.slice(1).replace(/\\(.)/g, "$1");
      return this.id === targetId;
    }
    if (s.startsWith(".")) {
      return this.classList.contains(s.slice(1));
    }
    if (s === "a[href^='#']") {
      return this.tagName === "A" && (this.getAttribute("href") ?? "").startsWith("#");
    }
    return this.tagName.toLowerCase() === s.toLowerCase();
  }

  closest(selector: string): FakeElement | null {
    let cur: FakeElement | null = this;
    while (cur) {
      if (cur.matches(selector)) return cur;
      cur = cur.parentElement;
    }
    return null;
  }

  querySelectorAll(selector: string): FakeElement[] {
    const parts = selector.trim().split(/\s+/);
    const out: FakeElement[] = [];
    const walk = (node: FakeElement) => {
      for (const child of node.children) {
        if (child instanceof FakeElement) {
          if (matchesDescendant(child, parts)) out.push(child);
          walk(child);
        }
      }
    };
    walk(this);
    return out;
  }

  querySelector(selector: string): FakeElement | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
}

function matchesDescendant(el: FakeElement, parts: string[]): boolean {
  if (!el.matches(parts[parts.length - 1])) return false;
  let idx = parts.length - 2;
  let cur = el.parentElement;
  while (idx >= 0 && cur) {
    if (cur.matches(parts[idx])) idx--;
    cur = cur.parentElement;
  }
  return idx < 0;
}

const origDocument = globalThis.document;
const origCreateObjectURL = URL.createObjectURL;
const origRevokeObjectURL = URL.revokeObjectURL;

function installFakeDom() {
  (globalThis as unknown as { document: unknown }).document = {
    createElement: (tag: string) => new FakeElement(tag),
    createElementNS: (_ns: string, tag: string) => new FakeElement(tag),
    createTextNode: (text: string) => new FakeTextNode(text),
  };
}

afterEach(() => {
  (globalThis as unknown as { document: unknown }).document = origDocument;
  URL.createObjectURL = origCreateObjectURL;
  URL.revokeObjectURL = origRevokeObjectURL;
});

function makeCtx(
  name: string,
  mime: string,
  bytes: Uint8Array,
  overrides: Partial<PreviewContext> = {},
): PreviewContext {
  return {
    artifact: {
      id: "art-1",
      name,
      mime,
      size_bytes: bytes.byteLength,
      sha256: "0".repeat(64),
    },
    bytes,
    config: {},
    theme: "dark",
    mode: "panel",
    ...overrides,
  };
}

describe("injectHtmlCsp lexical safety", () => {
  it("injects CSP meta inside a real <head> tag and respects allowScripts", () => {
    const html = "<!DOCTYPE html><html><head><title>Demo</title></head><body>Hi</body></html>";
    const withScripts = injectHtmlCsp(html, true);
    const withoutScripts = injectHtmlCsp(html, false);

    assert.match(withScripts, /^<!DOCTYPE html><html><head><meta http-equiv="Content-Security-Policy" content="[^"]*script-src 'unsafe-inline'[^"]*"><title>Demo<\/title>/);
    assert.match(withoutScripts, /^<!DOCTYPE html><html><head><meta http-equiv="Content-Security-Policy" content="[^"]*"><title>Demo<\/title>/);
    assert.ok(!withoutScripts.includes("script-src"));
  });

  it("cannot be bypassed by leading HTML comments containing fake <head> or <html>", () => {
    const html = '<!-- <head> --><script src="https://evil.example/x.js"></script>';
    const out = injectHtmlCsp(html, true);

    assert.ok(out.startsWith('<meta http-equiv="Content-Security-Policy"'), "CSP must be prepended before the comment");
    assert.ok(out.includes('<!-- <head> -->'), "comment must remain untouched without CSP inside it");
    assert.ok(out.indexOf("Content-Security-Policy") < out.indexOf("<script"));
  });

  it("skips leading comments and injects into real <html> or <head>", () => {
    const withHtml = "<!-- <head> --><html><body>ok</body></html>";
    const outHtml = injectHtmlCsp(withHtml, false);
    assert.match(outHtml, /^<!-- <head> --><html><head><meta http-equiv="Content-Security-Policy" content="[^"]+"><\/head><body>ok<\/body><\/html>$/);

    const withHead = "<!-- <head> --><!-- <html> --><!DOCTYPE html><!-- c --><html lang='en'><head><title>T</title></head></html>";
    const outHead = injectHtmlCsp(withHead, false);
    assert.match(outHead, /<html lang='en'><head><meta http-equiv="Content-Security-Policy" content="[^"]+"><title>T<\/title><\/head>/);
  });

  it("handles HTML5 comment edge cases (<!-->, <!--->, --!>, and unclosed comments)", () => {
    const abrupt1 = "<!--><html><head></head></html>";
    assert.match(injectHtmlCsp(abrupt1, false), /^<!--><html><head><meta http-equiv="Content-Security-Policy"/);

    const abrupt2 = "<!---><html><head></head></html>";
    assert.match(injectHtmlCsp(abrupt2, false), /^<!---><html><head><meta http-equiv="Content-Security-Policy"/);

    const bangCloser = "<!-- <head> --!><script>evil()</script><head></head>";
    const outBang = injectHtmlCsp(bangCloser, false);
    assert.ok(outBang.startsWith('<meta http-equiv="Content-Security-Policy"'));
    assert.ok(outBang.indexOf("Content-Security-Policy") < outBang.indexOf("<script>"));

    const unclosed = "<!-- <head> never closed";
    const outUnclosed = injectHtmlCsp(unclosed, false);
    assert.ok(outUnclosed.startsWith('<meta http-equiv="Content-Security-Policy"'));
  });

  it("skips XML processing instructions and rejects malicious PI/CDATA bypasses", () => {
    const xmlPi = '<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE html><html><head></head></html>';
    assert.match(injectHtmlCsp(xmlPi, false), /<head><meta http-equiv="Content-Security-Policy"/);

    const evilPi = "<? foo > <script>evil()</script> ?> <head></head>";
    const outEvilPi = injectHtmlCsp(evilPi, false);
    assert.ok(outEvilPi.startsWith('<meta http-equiv="Content-Security-Policy"'));
    assert.ok(outEvilPi.indexOf("Content-Security-Policy") < outEvilPi.indexOf("<script>"));

    const cdataFakeHead = "<![CDATA[<head>]]><body>hi</body>";
    const outCdata = injectHtmlCsp(cdataFakeHead, false);
    assert.ok(outCdata.startsWith('<meta http-equiv="Content-Security-Policy"'));

    const cdataBreakout = "<![CDATA[ > <script>evil()</script> ]]><head></head>";
    const outCdataBreakout = injectHtmlCsp(cdataBreakout, false);
    assert.ok(outCdataBreakout.startsWith('<meta http-equiv="Content-Security-Policy"'));
    assert.ok(outCdataBreakout.indexOf("Content-Security-Policy") < outCdataBreakout.indexOf("<script>"));
  });

  it("handles quoted attributes containing '>' or '<head>' and unquoted attribute boundaries", () => {
    const htmlWithAttr = '<html data-x="<head>"><body>hi</body></html>';
    const outAttr = injectHtmlCsp(htmlWithAttr, false);
    assert.match(outAttr, /^<html data-x="<head>"><head><meta http-equiv="Content-Security-Policy" content="[^"]+"><\/head><body>hi<\/body><\/html>$/);

    const headWithGtInQuotes = `<head title="a>b" data-y = 'c>d'><title>T</title></head>`;
    const outHeadAttr = injectHtmlCsp(headWithGtInQuotes, false);
    assert.match(outHeadAttr, /^<head title="a>b" data-y = 'c>d'><meta http-equiv="Content-Security-Policy" content="[^"]+"><title>T<\/title><\/head>$/);

    const unquotedAttr = '<head a=b"c><script>evil()</script>">';
    const outUnquoted = injectHtmlCsp(unquotedAttr, false);
    assert.match(outUnquoted, /^<head a=b"c><meta http-equiv="Content-Security-Policy" content="[^"]+"><script>evil\(\)<\/script>">$/);
  });

  it("never injects after <script>, <style>, <div>, or <header> appearing before <head>", () => {
    const scriptFirst = '<script>const fake = "<head>";</script><head></head>';
    const outScript = injectHtmlCsp(scriptFirst, true);
    assert.ok(outScript.startsWith('<meta http-equiv="Content-Security-Policy"'));
    assert.ok(outScript.indexOf("Content-Security-Policy") < outScript.indexOf("<script>"));

    const divAttr = '<div title="<head>"></div><head></head>';
    assert.ok(injectHtmlCsp(divAttr, true).startsWith('<meta http-equiv="Content-Security-Policy"'));

    const headerTag = "<header>Top</header><head></head>";
    assert.ok(injectHtmlCsp(headerTag, true).startsWith('<meta http-equiv="Content-Security-Policy"'));
  });

  it("injects after <!doctype> when no <html>/<head> follows and preserves leading UTF-8 BOM", () => {
    const doctypeOnly = "<!DOCTYPE html><!-- <head> --><p>hello</p>";
    const outDoctype = injectHtmlCsp(doctypeOnly, false);
    assert.match(outDoctype, /^<!DOCTYPE html><meta http-equiv="Content-Security-Policy" content="[^"]+"><!-- <head> --><p>hello<\/p>$/);

    const withBom = "\uFEFF<!-- <head> --><p>hi</p>";
    const outBom = injectHtmlCsp(withBom, false);
    assert.ok(outBom.startsWith("\uFEFF<meta http-equiv=\"Content-Security-Policy\""));
    assert.match(outBom, CSP_META_RE);
  });
});

describe("PDF preview Uint8Array view slicing", () => {
  it("createPdfBlob copies only the Uint8Array subarray range without leaking adjacent buffer bytes", async () => {
    const prefix = new TextEncoder().encode("SECRET-PREFIX-1234");
    const pdfBytes = new TextEncoder().encode("%PDF-1.4\n%%EOF\n");
    const suffix = new TextEncoder().encode("SECRET-SUFFIX-5678");
    const backing = new Uint8Array(prefix.length + pdfBytes.length + suffix.length);
    backing.set(prefix, 0);
    backing.set(pdfBytes, prefix.length);
    backing.set(suffix, prefix.length + pdfBytes.length);

    const view = new Uint8Array(backing.buffer, prefix.length, pdfBytes.length);
    const blob = createPdfBlob(view);

    assert.equal(blob.type, "application/pdf");
    assert.equal(blob.size, pdfBytes.length);
    const actual = new Uint8Array(await blob.arrayBuffer());
    assert.deepEqual(actual, pdfBytes);
  });

  it("mountPdf passes only the sliced view bytes to URL.createObjectURL and revokes on teardown", async () => {
    installFakeDom();
    const capturedBlobs: Blob[] = [];
    const revokedUrls: string[] = [];
    URL.createObjectURL = (obj: Blob | MediaSource) => {
      capturedBlobs.push(obj as Blob);
      return "blob:polaris-test-pdf";
    };
    URL.revokeObjectURL = (url: string) => {
      revokedUrls.push(url);
    };

    const backing = new TextEncoder().encode("HEADER-LEAK%PDF-1.7\n1 0 obj\n%%EOFTRAILER-LEAK");
    const view = backing.subarray("HEADER-LEAK".length, backing.length - "TRAILER-LEAK".length);
    const host = new FakeElement("div");
    const teardown = plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("report.pdf", "application/pdf", view),
    );

    assert.equal(capturedBlobs.length, 1);
    assert.equal(capturedBlobs[0].size, view.byteLength);
    assert.equal(await capturedBlobs[0].text(), "%PDF-1.7\n1 0 obj\n%%EOF");

    teardown();
    assert.deepEqual(revokedUrls, ["blob:polaris-test-pdf"]);
  });
});

describe("Markdown inline anchor links", () => {
  it("omits target=_blank on # anchor links while preserving external and mailto link behavior", () => {
    installFakeDom();
    const container = new FakeElement("p");
    appendInlineMarkdown(
      container as unknown as HTMLElement,
      "Jump to [Details](#h-2), visit [Site](https://example.com), email [Us](mailto:hi@example.com), or [Block](javascript:alert(1)).",
    );

    const links = container.querySelectorAll("a");
    assert.equal(links.length, 3);

    assert.equal(links[0].getAttribute("href"), "#h-2");
    assert.equal(links[0].getAttribute("target"), null);
    assert.equal(links[0].getAttribute("rel"), null);

    assert.equal(links[1].getAttribute("href"), "https://example.com");
    assert.equal(links[1].getAttribute("target"), "_blank");
    assert.equal(links[1].getAttribute("rel"), "noopener noreferrer");

    assert.equal(links[2].getAttribute("href"), "mailto:hi@example.com");
    assert.equal(links[2].getAttribute("target"), "_blank");
    assert.equal(links[2].getAttribute("rel"), "noopener noreferrer");

    assert.ok(container.textContent.includes("Block"));
  });

  it("intercepts clicks on body # anchors inside Shadow DOM and scrolls to matching headings", () => {
    installFakeDom();
    const md = [
      "# Overview",
      "",
      "See [By ID](#h-2), [By Slug](#security-notes), [Chinese](#%E5%AE%89%E8%A3%85%E6%8C%87%E5%8D%97), and [Missing](#nope).",
      "",
      "## Security Notes",
      "",
      "## 安装指南",
    ].join("\n");

    const { body } = renderMarkdownDom(md) as unknown as { body: FakeElement };
    const h2 = body.querySelector("#h-2")!;
    const h3 = body.querySelector("#h-3")!;
    const links = body.querySelectorAll("a");
    assert.equal(links.length, 4);

    // Click #h-2
    const ev1 = new FakeEvent("click");
    links[0].dispatchEvent(ev1);
    assert.equal(ev1.defaultPrevented, true);
    assert.equal(h2.scrollIntoViewCalls.length, 1);

    // Click #security-notes (slug match)
    const ev2 = new FakeEvent("click");
    links[1].dispatchEvent(ev2);
    assert.equal(ev2.defaultPrevented, true);
    assert.equal(h2.scrollIntoViewCalls.length, 2);

    // Click percent-encoded Chinese heading slug
    const ev3 = new FakeEvent("click");
    links[2].dispatchEvent(ev3);
    assert.equal(ev3.defaultPrevented, true);
    assert.equal(h3.scrollIntoViewCalls.length, 1);

    // Click nonexistent anchor still prevents host navigation
    const ev4 = new FakeEvent("click");
    links[3].dispatchEvent(ev4);
    assert.equal(ev4.defaultPrevented, true);
  });
});

describe("Text and CSV preview render caps and truncation notices", () => {
  it("truncates oversized text files with a clear notice and download trigger", () => {
    installFakeDom();
    const totalLines = DEFAULT_TEXT_MAX_LINES + 42;
    const text = Array.from({ length: totalLines }, (_, i) => `line-${i + 1}`).join("\n");
    let downloads = 0;

    const host = new FakeElement("div");
    plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("huge.log", "text/plain", new TextEncoder().encode(text), {
        onDownload: () => {
          downloads++;
        },
      }),
    );

    const shadow = host.shadowRoot!;
    const rows = shadow.querySelectorAll("tbody tr");
    assert.equal(rows.length, DEFAULT_TEXT_MAX_LINES);

    const notice = shadow.querySelector(".truncation-notice");
    assert.ok(notice, "truncation notice should be rendered for oversized text");
    assert.ok(notice.textContent.includes(DEFAULT_TEXT_MAX_LINES.toLocaleString("en-US")));
    assert.ok(notice.textContent.includes(totalLines.toLocaleString("en-US")));
    assert.match(notice.textContent, /download/i);

    const btn = notice.querySelector("button");
    assert.ok(btn, "download button should be present when onDownload is provided");
    btn.dispatchEvent(new FakeEvent("click"));
    assert.equal(downloads, 1);
  });

  it("does not show a truncation notice for text within the default line limit", () => {
    installFakeDom();
    const text = "alpha\nbeta\ngamma";
    const host = new FakeElement("div");
    plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("small.txt", "text/plain", new TextEncoder().encode(text)),
    );

    const shadow = host.shadowRoot!;
    assert.equal(shadow.querySelectorAll("tbody tr").length, 3);
    assert.equal(shadow.querySelector(".truncation-notice"), null);
  });

  it("truncates oversized CSV files with a notice and hides it when filtered below limit", () => {
    installFakeDom();
    const totalRows = DEFAULT_CSV_MAX_ROWS + 35;
    const lines = ["id,label"];
    for (let i = 1; i <= totalRows; i++) {
      lines.push(`${i},${i === 5 ? "needle-row" : `item-${i}`}`);
    }
    let downloads = 0;

    const host = new FakeElement("div");
    plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("metrics.csv", "text/csv", new TextEncoder().encode(lines.join("\n")), {
        onDownload: () => {
          downloads++;
        },
      }),
    );

    const shadow = host.shadowRoot!;
    assert.equal(shadow.querySelectorAll("tbody tr").length, DEFAULT_CSV_MAX_ROWS);

    const notice = shadow.querySelector(".truncation-notice");
    assert.ok(notice, "truncation notice should be rendered for oversized CSV");
    assert.ok(notice.textContent.includes(DEFAULT_CSV_MAX_ROWS.toLocaleString("en-US")));
    assert.ok(notice.textContent.includes(totalRows.toLocaleString("en-US")));
    assert.match(notice.textContent, /download/i);

    const btn = notice.querySelector("button");
    assert.ok(btn);
    btn.dispatchEvent(new FakeEvent("click"));
    assert.equal(downloads, 1);

    // Filtering down to 1 matching row removes the truncation notice
    const search = shadow.querySelector("input")!;
    search.value = "needle-row";
    search.dispatchEvent(new FakeEvent("input"));
    assert.equal(shadow.querySelectorAll("tbody tr").length, 1);
    assert.equal(shadow.querySelector(".truncation-notice"), null);
  });

  it("does not show a truncation notice for CSV within the default row limit", () => {
    installFakeDom();
    const csv = "name,score\nAlpha,95\nBeta,88\n";
    const host = new FakeElement("div");
    plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("small.csv", "text/csv", new TextEncoder().encode(csv)),
    );

    const shadow = host.shadowRoot!;
    assert.equal(shadow.querySelectorAll("tbody tr").length, 2);
    assert.equal(shadow.querySelector(".truncation-notice"), null);
  });
});

describe("Offline HTML meta refresh stripping", () => {
  it("strips meta http-equiv=refresh variants while keeping other meta tags and CSP", () => {
    const html = [
      "<!doctype html><html><head>",
      '<meta charset="utf-8">',
      '<meta http-equiv="refresh" content="0;url=https://evil.example/1">',
      "<META HTTP-EQUIV = 'Refresh' CONTENT='1;url=https://evil.example/2'/>",
      '<meta content="0;url=https://evil.example/3" http-equiv=REFRESH>',
      '<meta http-equiv="&#114;efresh" content="0;url=https://evil.example/4">',
      "</head><body>ok</body></html>",
    ].join("");
    const out = injectHtmlCsp(html, false);
    assert.match(out, CSP_META_RE);
    assert.ok(out.includes('<meta charset="utf-8">'));
    assert.ok(!out.includes("evil.example"), `expected all refresh tags stripped, got: ${out}`);
  });

  it("does not strip meta refresh text inside comments, CDATA, PI, or raw text elements", () => {
    const html = [
      "<!doctype html><html><head>",
      '<title><meta http-equiv="refresh" content="0;url=https://keep-title.example"></title>',
      '<!-- <meta http-equiv="refresh" content="0;url=https://keep-comment.example"> -->',
      '<?pi <meta http-equiv="refresh" content="0;url=https://keep-pi.example"> ?>',
      '<style>/* <meta http-equiv="refresh" content="0;url=https://keep-style.example"> */</style>',
      '<script>const s = \'<meta http-equiv="refresh" content="0;url=https://keep-script.example">\';</script>',
      '<meta http-equiv="refresh" content="0;url=https://strip-real.example">',
      "</head><body>",
      '<textarea><meta http-equiv="refresh" content="0;url=https://keep-textarea.example"></textarea>',
      '<![CDATA[<meta http-equiv="refresh" content="0;url=https://keep-cdata.example">]]>',
      "</body></html>",
    ].join("");
    const out = injectHtmlCsp(html, false);
    assert.ok(!out.includes("strip-real.example"));
    assert.ok(out.includes("keep-title.example"));
    assert.ok(out.includes("keep-comment.example"));
    assert.ok(out.includes("keep-pi.example"));
    assert.ok(out.includes("keep-style.example"));
    assert.ok(out.includes("keep-script.example"));
    assert.ok(out.includes("keep-textarea.example"));
    assert.ok(out.includes("keep-cdata.example"));
  });
});

describe("SVG safe base64 image rendering", () => {
  it("renders SVG via data:image/svg+xml;base64 img inside srcdoc preventing HTML5 breakout", () => {
    installFakeDom();
    const maliciousSvg =
      '<svg xmlns="http://www.w3.org/2000/svg"></div><meta http-equiv="refresh" content="0;url=https://evil.example"><script>alert(1)</script></svg>';
    const bytes = new TextEncoder().encode(maliciousSvg);
    const host = new FakeElement("div");
    const unmount = plugin.mount(
      host as unknown as HTMLElement,
      makeCtx('bad"name<.svg', "image/svg+xml", bytes),
    );

    const shadow = host.shadowRoot!;
    const iframe = shadow.querySelector("iframe") as unknown as { srcdoc: string } | null;
    assert.ok(iframe, "SVG preview must render inside sandboxed iframe");
    const srcdoc = iframe.srcdoc;

    assert.ok(!srcdoc.includes("evil.example"), "raw SVG payload must not appear in srcdoc HTML");
    assert.ok(!srcdoc.includes("<script>"), "raw script tag must not appear in srcdoc HTML");
    assert.ok(srcdoc.includes('alt="bad&quot;name&lt;.svg"'), "alt attribute must be HTML-escaped");

    const imgMatch = srcdoc.match(/<img\b[^>]*\bsrc="data:image\/svg\+xml;base64,([A-Za-z0-9+/=]+)"/);
    assert.ok(imgMatch, "srcdoc must contain base64 SVG data URL img");
    const decoded = Buffer.from(imgMatch[1], "base64").toString("utf-8");
    assert.equal(decoded, maliciousSvg);

    unmount();
    assert.equal(iframe.srcdoc, "");
  });
});

describe("JSON render cap, truncation notice, and debounced search", () => {
  it("truncates oversized JSON trees with a notice and download trigger", () => {
    installFakeDom();
    const totalItems = DEFAULT_JSON_MAX_NODES + 50;
    const payload = Array.from({ length: totalItems }, (_, i) => i);
    let downloads = 0;

    const host = new FakeElement("div");
    const unmount = plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("large.json", "application/json", new TextEncoder().encode(JSON.stringify(payload)), {
        onDownload: () => {
          downloads++;
        },
      }),
    );

    const shadow = host.shadowRoot!;
    const rows = shadow.querySelectorAll(".json-row");
    assert.equal(rows.length, DEFAULT_JSON_MAX_NODES);

    const notice = shadow.querySelector(".truncation-notice");
    assert.ok(notice, "truncation notice should be rendered for oversized JSON");
    assert.ok(notice.textContent.includes(DEFAULT_JSON_MAX_NODES.toLocaleString("en-US")));
    assert.ok(notice.textContent.includes((totalItems + 1).toLocaleString("en-US")));
    assert.match(notice.textContent, /download/i);

    const btn = notice.querySelector("button");
    assert.ok(btn, "download button should be present when onDownload is provided");
    btn.dispatchEvent(new FakeEvent("click"));
    assert.equal(downloads, 1);
    unmount();
  });

  it("does not show a truncation notice for small JSON trees", () => {
    installFakeDom();
    const host = new FakeElement("div");
    const unmount = plugin.mount(
      host as unknown as HTMLElement,
      makeCtx("small.json", "application/json", new TextEncoder().encode(JSON.stringify({ a: 1, b: [2, 3] }))),
    );
    const shadow = host.shadowRoot!;
    assert.equal(shadow.querySelector(".truncation-notice"), null);
    unmount();
  });

  it("debounces JSON search input and cancels pending timer on unmount", async () => {
    installFakeDom();
    const host = new FakeElement("div");
    const unmount = plugin.mount(
      host as unknown as HTMLElement,
      makeCtx(
        "search.json",
        "application/json",
        new TextEncoder().encode(JSON.stringify({ alpha: "one", beta: "target-token" })),
      ),
    );

    const shadow = host.shadowRoot!;
    const search = shadow.querySelector("input")!;
    assert.equal(shadow.querySelectorAll(".match").length, 0);

    // Input should not apply immediately before debounce elapses
    search.value = "target-token";
    search.dispatchEvent(new FakeEvent("input"));
    assert.equal(shadow.querySelectorAll(".match").length, 0);

    await new Promise((resolve) => setTimeout(resolve, JSON_SEARCH_DEBOUNCE_MS + 40));
    assert.equal(shadow.querySelectorAll(".match").length, 1);

    // Trigger another search and unmount before debounce fires; detached wrap must not be updated afterward
    const wrapBeforeUnmount = shadow.querySelector(".json-wrap")!;
    search.value = "alpha";
    search.dispatchEvent(new FakeEvent("input"));
    unmount();
    await new Promise((resolve) => setTimeout(resolve, JSON_SEARCH_DEBOUNCE_MS + 40));
    // Matches inside detached wrap remain from prior render (still "target-token", not updated to "alpha")
    const matched = wrapBeforeUnmount.querySelectorAll(".match");
    assert.equal(matched.length, 1);
    assert.ok(matched[0].textContent.includes("target-token"));
  });
});

