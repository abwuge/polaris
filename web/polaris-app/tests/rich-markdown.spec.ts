import { expect, test } from "@playwright/test";
import {
  INLINE_CARD_CSP,
  injectOfflineCsp,
  prepareAutonomousPreviewDocument,
  prepareInlineCardDocument,
} from "../src/lib/rich-markdown";
import { parsePreviewBridgeMessage } from "../src/lib/preview-choice-bridge";
import { scopeMermaidCss } from "../src/lib/mermaid-sanitize";

test("INLINE_CARD_CSP enforces offline directives while permitting inline styles and data/blob media", () => {
  expect(INLINE_CARD_CSP).toContain("default-src 'none'");
  expect(INLINE_CARD_CSP).toContain("style-src 'unsafe-inline'");
  expect(INLINE_CARD_CSP).toContain("script-src 'unsafe-inline'");
  expect(INLINE_CARD_CSP).toContain("img-src data: blob:");
  expect(INLINE_CARD_CSP).toContain("font-src data:");
  expect(INLINE_CARD_CSP).toContain("connect-src 'none'");
  expect(INLINE_CARD_CSP).toContain("frame-src 'none'");
  expect(INLINE_CARD_CSP).toContain("object-src 'none'");
  expect(INLINE_CARD_CSP).toContain("base-uri 'none'");
  expect(INLINE_CARD_CSP).toContain("form-action 'none'");
});

test("prepareInlineCardDocument injects CSP and base style when <!DOCTYPE html> omits <html> and <head>", () => {
  const raw = `<!DOCTYPE html>\n<body><main>Minimal doc</main></body>`;
  const doc = prepareInlineCardDocument(raw, { token: "tok-doctype", theme: "dark" });

  const doctypeIdx = doc.indexOf("<!DOCTYPE html>");
  const cspIdx = doc.indexOf('http-equiv="Content-Security-Policy"');
  const styleIdx = doc.indexOf("data-polaris-card-base");
  const bodyIdx = doc.indexOf("<body>");

  expect(doctypeIdx).toBe(0);
  expect(cspIdx).toBeGreaterThan(doctypeIdx);
  expect(styleIdx).toBeGreaterThan(cspIdx);
  expect(bodyIdx).toBeGreaterThan(styleIdx);
  expect(doc).toContain("connect-src 'none'");
  expect(doc).toContain("form-action 'none'");
  expect(doc).toContain("data-polaris-preview-bridge");
  expect(doc).toContain("data-polaris-card-resize");
});

test("prepareInlineCardDocument handles leading title comment before <!DOCTYPE html> without quirks mode", () => {
  const raw = `<!-- title: Price Card -->\n<!DOCTYPE html>\n<div>Hello</div>`;
  const doc = prepareInlineCardDocument(raw, { token: "tok-comment", theme: "light" });

  const doctypeIdx = doc.indexOf("<!DOCTYPE html>");
  const cspIdx = doc.indexOf('http-equiv="Content-Security-Policy"');
  const styleIdx = doc.indexOf("data-polaris-card-base");

  expect(doctypeIdx).toBeGreaterThan(0);
  expect(cspIdx).toBeGreaterThan(doctypeIdx);
  expect(styleIdx).toBeGreaterThan(cspIdx);
  expect(doc).toContain("color-scheme: light;");
});

test("prepareInlineCardDocument covers <head>, <html> without <head>, and bare fragment fallbacks", () => {
  const withHead = prepareInlineCardDocument(
    '<!DOCTYPE html><html><head data-x="1"><title>T</title></head><body>Hi</body></html>',
    { token: "tok-1", theme: "dark" },
  );
  expect(withHead).toMatch(/<head data-x="1">\s*<meta http-equiv="Content-Security-Policy"/);
  expect(withHead).toContain("data-polaris-card-base");

  const withHtmlOnly = prepareInlineCardDocument(
    '<html lang="en"><body>Hi</body></html>',
    { token: "tok-2", theme: "light" },
  );
  expect(withHtmlOnly).toMatch(/<html lang="en"><head><meta http-equiv="Content-Security-Policy"/);
  expect(withHtmlOnly).toContain("data-polaris-card-base");

  const fragment = prepareInlineCardDocument("<div>Card body</div>", {
    token: "tok-3",
    theme: "dark",
  });
  expect(fragment).toContain("<!DOCTYPE html>");
  expect(fragment).toContain('http-equiv="Content-Security-Policy"');
  expect(fragment).toContain("data-polaris-card-base");
  expect(fragment).toContain("<div>Card body</div>");
});

test("prepareInlineCardDocument and prepareAutonomousPreviewDocument preserve $& and $ replacement sequences verbatim", () => {
  const tricky = "<!DOCTYPE html><html><head><title>Price $& $$ $' $` $1</title></head><body><p>Cost: $& / $$ / $1</p></body></html>";
  const cardDoc = prepareInlineCardDocument(tricky, { token: "tok-$&", theme: "dark" });
  expect(cardDoc).toContain("<title>Price $& $$ $' $` $1</title>");
  expect(cardDoc).toContain("<p>Cost: $& / $$ / $1</p>");

  const doctypeOnlyTricky = "<!DOCTYPE html><div data-polaris-choice=\"Save $& today\">Offer $$ $' $1</div>";
  const cardDoc2 = prepareInlineCardDocument(doctypeOnlyTricky, { token: "tok-2", theme: "light" });
  expect(cardDoc2).toContain('data-polaris-choice="Save $& today"');
  expect(cardDoc2).toContain("Offer $$ $' $1");

  const previewDoc = prepareAutonomousPreviewDocument(doctypeOnlyTricky, "tok-preview");
  expect(previewDoc).toContain('http-equiv="Content-Security-Policy"');
  expect(previewDoc).toContain("connect-src 'none'");
  expect(previewDoc).toContain("form-action 'none'");
  expect(previewDoc).toContain('data-polaris-choice="Save $& today"');
  expect(previewDoc).toContain("Offer $$ $' $1");
  expect(previewDoc).toContain("data-polaris-preview-bridge");
  expect(previewDoc).toContain('"tok-preview"');
});

test("injectOfflineCsp and prepareAutonomousPreviewDocument handle all four tiers and empty input", () => {
  expect(injectOfflineCsp("")).toBe("");
  expect(injectOfflineCsp("   \n  ")).toBe("");
  expect(prepareAutonomousPreviewDocument("   ", "tok")).toBe("");

  const bare = prepareAutonomousPreviewDocument("<div>Option A</div>", "tok-bare");
  expect(bare.startsWith('<meta http-equiv="Content-Security-Policy"')).toBe(true);
  expect(bare).toContain("<div>Option A</div>");
  expect(bare).toContain("data-polaris-preview-bridge");

  const withHtml = injectOfflineCsp("<html><body>Body</body></html>");
  expect(withHtml).toMatch(/^<html><head><meta http-equiv="Content-Security-Policy"/);
  expect(withHtml).toContain("</head><body>Body</body></html>");

  const withDoctype = injectOfflineCsp("<!DOCTYPE html><div>Body</div>");
  expect(withDoctype.indexOf("<!DOCTYPE html>")).toBe(0);
  expect(withDoctype.indexOf('http-equiv="Content-Security-Policy"')).toBeGreaterThan(0);
  expect(withDoctype.indexOf("<div>Body</div>")).toBeGreaterThan(
    withDoctype.indexOf('http-equiv="Content-Security-Policy"'),
  );
});

test("injectOfflineCsp and prepareInlineCardDocument defeat comment/attribute/script spoofing and strip meta refresh", () => {
  // Leading comment spoofing <head> must not trap CSP inside the comment or falsely treat a fragment as full doc.
  const commentSpoof = `<!-- <head> -->\n<div>Hello</div>`;
  const card = prepareInlineCardDocument(commentSpoof, { token: "tok-spoof", theme: "dark" });
  expect(card.indexOf("<head>")).toBeLessThan(card.indexOf("<!-- <head> -->"));
  expect(card.indexOf('http-equiv="Content-Security-Policy"')).toBeLessThan(
    card.indexOf("<!-- <head> -->"),
  );

  // Comment before real <head> must inject after real <head>, not inside the comment.
  const commentThenHead = `<!-- <head> -->\n<!DOCTYPE html><html><head><title>Real</title></head><body>Ok</body></html>`;
  const cspDoc = injectOfflineCsp(commentThenHead);
  const commentEnd = cspDoc.indexOf("-->");
  const realHead = cspDoc.indexOf("<head>", commentEnd);
  const cspPos = cspDoc.indexOf('http-equiv="Content-Security-Policy"');
  expect(cspPos).toBeGreaterThan(realHead);

  // Leading non-prolog tag with spoofed attribute must prepend CSP before the tag.
  const attrSpoof = `<div data-x="<head>">hi</div>`;
  const cspAttr = injectOfflineCsp(attrSpoof);
  expect(cspAttr.startsWith('<meta http-equiv="Content-Security-Policy"')).toBe(true);

  // Meta refresh tags must be stripped in offline previews.
  const withRefresh = `<!DOCTYPE html><html><head><meta http-equiv="Refresh" content="0;url=https://evil.example"><meta charset="utf-8"></head><body>Hi</body></html>`;
  const cleanedPreview = prepareAutonomousPreviewDocument(withRefresh, "tok-ref");
  expect(cleanedPreview.toLowerCase()).not.toContain('http-equiv="refresh"');
  expect(cleanedPreview).toContain('<meta charset="utf-8">');

  // Fake </body> inside comment or script literal must not trap injected bridge/resize scripts.
  const fakeBodyClose = `<!DOCTYPE html><html><head></head><body><script>var s = "</body>";</script></body><!-- </body> --></html>`;
  const prepared = prepareInlineCardDocument(fakeBodyClose, { token: "tok-tail", theme: "dark" });
  const scriptEnd = prepared.indexOf("</script>");
  const realBodyClose = prepared.indexOf("</body>", scriptEnd);
  const bridgeIdx = prepared.indexOf("data-polaris-preview-bridge");
  const resizeIdx = prepared.indexOf("data-polaris-card-resize");
  expect(bridgeIdx).toBeGreaterThan(scriptEnd);
  expect(bridgeIdx).toBeLessThan(realBodyClose);
  expect(resizeIdx).toBeGreaterThan(scriptEnd);
  expect(resizeIdx).toBeLessThan(realBodyClose);
});

test("parsePreviewBridgeMessage strictly requires matching string token when expectedToken is set", () => {
  expect(
    parsePreviewBridgeMessage(
      { type: "polaris:preview-select", choice: "Plan A" },
      "secret-token",
    ),
  ).toBeNull();

  expect(
    parsePreviewBridgeMessage(
      { type: "polaris:preview-select", choice: "Plan A", token: 12345 },
      "secret-token",
    ),
  ).toBeNull();

  expect(
    parsePreviewBridgeMessage(
      { type: "polaris:preview-select", choice: "Plan A", token: "wrong" },
      "secret-token",
    ),
  ).toBeNull();

  const ok = parsePreviewBridgeMessage(
    { type: "polaris:preview-select", choice: "Plan A", token: "secret-token" },
    "secret-token",
  );
  expect(ok).toEqual({
    kind: "select",
    selection: { choice: "Plan A", source: "iframe" },
  });
});

test("scopeMermaidCss strips string @import and external url() while scoping selectors and rewriting local ids", () => {
  const rawCss = `
    @import "https://evil.example/font.css";
    @import url(https://evil.example/other.css);
    text { font-family: sans-serif; background: url(https://evil.example/bg.png); }
    .edge { marker-end: url(#arrowhead); }
  `;
  const scoped = scopeMermaidCss(rawCss, "mmd-7-inline", new Map([["arrowhead", "mmd-7-inline-arrowhead"]]));
  expect(scoped).not.toContain("@import");
  expect(scoped).not.toContain("evil.example");
  expect(scoped).toContain("#mmd-7-inline text");
  expect(scoped).toContain("#mmd-7-inline .edge");
  expect(scoped).toContain("url(#mmd-7-inline-arrowhead)");
});
