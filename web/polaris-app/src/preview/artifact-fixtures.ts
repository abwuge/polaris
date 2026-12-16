const SAMPLE_PNG_B64 =
  "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAW0lEQVR4nO3PQQ0AIBDAsO2f9A4cQ0K8k1K6M3vZ6Q8BAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIECBAgAABAgQIPB84tQEB9mM4WQAAAABJRU5ErkJggg==";

const SAMPLE_HTML = `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <style>
    body { margin: 0; font-family: -apple-system, BlinkMacSystemFont, sans-serif; background: #0f172a; color: #e2e8f0; padding: 24px; }
    .card { max-width: 560px; margin: 0 auto; border: 1px solid #334155; border-radius: 12px; padding: 20px; background: #1e293b; }
    h1 { margin: 0 0 8px; font-size: 18px; }
    p { margin: 0 0 16px; color: #94a3b8; font-size: 13px; }
    .row { display: flex; gap: 10px; align-items: center; }
    button { background: #3b82f6; color: #fff; border: 0; border-radius: 8px; padding: 8px 14px; font-weight: 600; cursor: pointer; }
    button:hover { background: #2563eb; }
    .pill { font-size: 12px; padding: 4px 10px; border-radius: 999px; background: rgba(56,189,248,0.16); color: #38bdf8; }
  </style>
</head>
<body>
  <div class="card">
    <h1>Sandboxed Interactive HTML Preview</h1>
    <p>Rendered inside Polaris without leaving the conversation.</p>
    <div class="row">
      <button id="btn" type="button">Clicks: <span id="count">0</span></button>
      <span class="pill" id="state">Ready</span>
    </div>
  </div>
  <script>
    let count = 0;
    document.getElementById('btn').addEventListener('click', () => {
      count += 1;
      document.getElementById('count').textContent = String(count);
      document.getElementById('state').textContent = 'Interactive OK';
    });
  </script>
</body>
</html>`;

const SAMPLE_MARKDOWN = `# Preview Architecture

## Goals

- Keep the Polaris host minimal and secure.
- Isolate untrusted HTML inside \`sandbox="allow-scripts"\` without \`allow-same-origin\`.
- Reuse real Svelte components for fast visual reviews.

| Format | Mode | Isolation |
| --- | --- | --- |
| HTML | Modal (default) | Opaque sandbox + offline CSP |
| SVG | Modal | Scriptless \`sandbox=""\` |
| Markdown / JSON / CSV | Modal | Safe DOM rendering |
`;

const SAMPLE_JSON = JSON.stringify(
  {
    plugin: "artifact-preview",
    version: 3,
    sandbox: { allowScripts: true, allowSameOrigin: false, offlineCsp: true },
    limits: { maxFileMib: 16, maxFiles: 12, maxTotalMib: 64 },
  },
  null,
  2,
);

/** Synthetic mock data is hashed at build time, not inside an opaque iframe. */
export const previewArtifacts = [
  { id: "art-png", name: "preview-card.png", mime: "image/png", base64: SAMPLE_PNG_B64 },
  { id: "art-html", name: "polaris-ui-demo.html", mime: "text/html", text: SAMPLE_HTML },
  { id: "art-md", name: "architecture.md", mime: "text/markdown", text: SAMPLE_MARKDOWN },
  { id: "art-json", name: "preview-config.json", mime: "application/json", text: SAMPLE_JSON },
] as const;
