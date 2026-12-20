import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import { unzipSync } from 'fflate';
import type { ArtifactRef, ChatMessage, PluginInfo, PluginManifest } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

function loadBuiltPreviewPlugin(): { manifest: PluginManifest; source: string } {
  const repoRoot = resolve(import.meta.dirname, '../../..');
  const zipPath = resolve(repoRoot, 'target/plugins/artifact-preview.zip');
  if (!existsSync(zipPath)) {
    execFileSync('bash', ['scripts/build-plugins.sh', 'artifact-preview'], { cwd: repoRoot, stdio: 'pipe' });
  }
  const files = unzipSync(new Uint8Array(readFileSync(zipPath)));
  const decoder = new TextDecoder();
  const manifest = JSON.parse(decoder.decode(files['plugin.json'])) as PluginManifest;
  const source = decoder.decode(files['client.js']);
  return { manifest, source };
}

function makeArtifact(id: string, name: string, mime: string, body: string | Buffer): { ref: ArtifactRef; bytes: Buffer } {
  const bytes = typeof body === 'string' ? Buffer.from(body, 'utf8') : body;
  return {
    ref: {
      id,
      name,
      mime,
      size_bytes: bytes.length,
      sha256: createHash('sha256').update(bytes).digest('hex'),
    },
    bytes,
  };
}

function makePluginInfo(manifest: PluginManifest, configOverrides: Record<string, string> = {}): PluginInfo {
  const config: Record<string, string> = {};
  for (const field of manifest.settings) config[field.id] = field.default;
  return {
    manifest,
    enabled: true,
    incompatible: false,
    config: { ...config, ...configOverrides },
    error: null,
  };
}

test('HTML attachment stays collapsed by default, renders interactively in strict sandbox, and isolates storage/DOM', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';
  const html = `<!doctype html><html><body>
    <h1 id="title">Interactive Preview</h1>
    <button id="inc" type="button">Count: <span id="n">0</span></button>
    <pre id="isolation"></pre>
    <script>
      let n = 0;
      document.getElementById('inc').addEventListener('click', () => {
        document.getElementById('n').textContent = String(++n);
      });
      let storageBlocked = false;
      try { void window.localStorage.getItem('polaris.profiles'); } catch { storageBlocked = true; }
      let parentBlocked = false;
      try { void window.parent.document.title; } catch { parentBlocked = true; }
      document.getElementById('isolation').textContent = JSON.stringify({
        origin: window.origin,
        storageBlocked,
        parentBlocked,
      });
    </script>
  </body></html>`;
  const artifact = makeArtifact('html-1', 'demo.html', 'text/html', html);
  const messages: ChatMessage[] = [{
    id: 'm1', task_id: taskId, seq: 1, timestamp: new Date().toISOString(),
    sender: { type: 'role', role: 'assistant-id' }, recipients: [], kind: 'delivery',
    content: 'Interactive frontend preview ready', reply_to: null, quote: null, private: false,
    artifacts: [artifact.ref], deliveries: [],
  }];
  const usage = { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 };

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot', task_id: command.task_id, title: null, goal_text: 'Preview test',
        status: 'succeeded', agents: [], messages, recent_events: [], models: [], initial_images: [],
        use_memory: false, decisions: [], can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 2, pct_used: 0, recorded_usage: usage, subtree_usage: usage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk' && command.artifact_id === artifact.ref.id) {
        return {
          type: 'artifact_chunk', task_id: taskId, artifact_id: artifact.ref.id, offset: 0,
          data: artifact.bytes.toString('base64'), eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await expect(page.locator('figure .file-name', { hasText: 'demo.html' })).toBeVisible();
  // Default mode is modal (collapsed): no inline iframe mounted before clicking Preview.
  await expect(page.locator('.inline-preview')).toHaveCount(0);

  const previewBtn = page.getByRole('button', { name: 'Preview demo.html' });
  await expect(previewBtn).toBeVisible();
  await previewBtn.click();

  // Default mode on desktop is non-blocking side-by-side split workbench
  const workbench = page.locator('[data-artifact-workbench]');
  await expect(workbench).toBeVisible();
  await expect(workbench).toHaveAttribute('data-workbench-view', 'preview');

  // Chat composer stays interactive while previewing side-by-side
  const composer = page.getByRole('textbox').last();
  await expect(composer).toBeVisible();
  await composer.fill('Please update the counter color');
  await expect(composer).toHaveValue('Please update the counter color');

  const iframe = workbench.locator('iframe.sandbox-frame');
  await expect(iframe).toBeVisible();
  expect(await iframe.getAttribute('sandbox')).toBe('allow-scripts');

  const frame = workbench.frameLocator('iframe.sandbox-frame');
  await expect(frame.locator('#title')).toHaveText('Interactive Preview');
  await expect(frame.locator('#isolation')).toHaveText(
    JSON.stringify({ origin: 'null', storageBlocked: true, parentBlocked: true }),
  );
  await frame.locator('#inc').click();
  await expect(frame.locator('#n')).toHaveText('1');

  // Switch viewport to mobile (390px) and verify iframe width updates.
  await workbench.getByRole('button', { name: 'Mobile viewport (390px)' }).click();
  await expect.poll(async () => iframe.evaluate((el) => getComputedStyle(el).width)).toBe('390px');

  // One-click expand to full modal dialog still works cleanly
  await workbench.getByRole('button', { name: 'Open full preview for demo.html' }).click();
  const dialog = page.getByRole('dialog', { name: 'demo.html' });
  await expect(dialog).toBeVisible();
  await expect(dialog.locator('iframe.sandbox-frame')).toBeVisible();
  await dialog.getByRole('button', { name: 'Close preview' }).click();
  await expect(dialog).not.toBeVisible();

  // Close the right inspector panel
  await page.getByRole('button', { name: 'Collapse inspector' }).click();
  await expect(workbench).not.toBeVisible();
});

test('preview plugin supports SVG (scriptless), Markdown TOC, JSON tree, CSV table, and PDF; disabled state falls back to download only', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';
  const files = [
    makeArtifact('svg-1', 'icon.svg', 'image/svg+xml', '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20"><script>document.title="pwn"</script><circle cx="10" cy="10" r="8" fill="#3b82f6"/></svg>'),
    makeArtifact('md-1', 'guide.md', 'text/markdown', '# Architecture\n\n## Security\n\n- [x] Sandboxed preview\n\n```ts\nconst ok = true;\n```'),
    makeArtifact('json-1', 'config.json', 'application/json', JSON.stringify({ service: 'polaris', limits: { maxFiles: 12 } })),
    makeArtifact('csv-1', 'metrics.csv', 'text/csv', 'name,score\nAlpha,95\nBeta,88\n'),
    makeArtifact('pdf-1', 'report.pdf', 'application/pdf', '%PDF-1.4\n%%EOF\n'),
  ];
  const byId = new Map(files.map((f) => [f.ref.id, f]));
  const messages: ChatMessage[] = [{
    id: 'm2', task_id: taskId, seq: 1, timestamp: new Date().toISOString(),
    sender: { type: 'role', role: 'assistant-id' }, recipients: [], kind: 'delivery',
    content: 'Full preview suite', reply_to: null, quote: null, private: false,
    artifacts: files.map((f) => f.ref), deliveries: [],
  }];
  const usage = { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 };

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot', task_id: command.task_id, title: null, goal_text: 'Formats',
        status: 'succeeded', agents: [], messages, recent_events: [], models: [], initial_images: [],
        use_memory: false, decisions: [], can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 2, pct_used: 0, recorded_usage: usage, subtree_usage: usage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk', task_id: taskId, artifact_id: entry.ref.id, offset: 0,
          data: entry.bytes.toString('base64'), eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();

  const workbench = page.locator('[data-artifact-workbench]');

  // SVG: scriptless sandbox=""
  await page.getByRole('button', { name: 'Preview icon.svg' }).click();
  await expect(workbench).toBeVisible();
  expect(await workbench.locator('iframe.sandbox-frame').getAttribute('sandbox')).toBe('');

  // Markdown: renders headings + TOC (expand TOC if auto-collapsed for panel width)
  await page.getByRole('button', { name: 'Preview guide.md' }).click();
  const tocBtn = workbench.getByRole('button', { name: 'Toggle table of contents' });
  if (!(await workbench.locator('.md-toc').isVisible())) {
    await tocBtn.click();
  }
  await expect(workbench.locator('.md-toc')).toContainText('Architecture');
  await expect(workbench.locator('.md-body')).toContainText('Sandboxed preview');

  // JSON: renders collapsible tree
  await page.getByRole('button', { name: 'Preview config.json' }).click();
  await expect(workbench.locator('.json-wrap')).toContainText('"service":');
  await expect(workbench.locator('.json-wrap')).toContainText('"polaris"');

  // CSV: renders sortable table
  await page.getByRole('button', { name: 'Preview metrics.csv' }).click();
  await expect(workbench.locator('.csv-table')).toContainText('Alpha');
  await expect(workbench.locator('.csv-table')).toContainText('95');

  // PDF: renders blob iframe
  await page.getByRole('button', { name: 'Preview report.pdf' }).click();
  await expect(workbench.locator('iframe.pdf-frame')).toHaveAttribute('src', /^blob:/);
  await page.getByRole('button', { name: 'Collapse inspector' }).click();
  await expect(workbench).not.toBeVisible();
});

test('without preview plugin enabled, HTML attachment falls back to download only', async ({ page }) => {
  const taskId = 'layout-task-0';
  const artifact = makeArtifact('html-off', 'static.html', 'text/html', '<h1>Only downloadable</h1>');
  const messages: ChatMessage[] = [{
    id: 'm3', task_id: taskId, seq: 1, timestamp: new Date().toISOString(),
    sender: { type: 'role', role: 'assistant-id' }, recipients: [], kind: 'delivery',
    content: 'HTML without preview plugin', reply_to: null, quote: null, private: false,
    artifacts: [artifact.ref], deliveries: [],
  }];
  const usage = { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 };

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [] };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot', task_id: command.task_id, title: null, goal_text: 'No preview plugin',
        status: 'succeeded', agents: [], messages, recent_events: [], models: [], initial_images: [],
        use_memory: false, decisions: [], can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 2, pct_used: 0, recorded_usage: usage, subtree_usage: usage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    },
  });

  await page.locator('.task-item').first().click();
  await expect(page.locator('figure .file-name', { hasText: 'static.html' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Preview static.html' })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Download static.html' })).toBeVisible();
});

function buildFreshPreviewBundle(): { dir: string; bundlePath: string; bundleBytes: Buffer; files: string[] } {
  const appDir = resolve(import.meta.dirname, '..');
  const dir = mkdtempSync(join(tmpdir(), 'polaris-preview-bundle-'));
  execFileSync('npm', ['run', 'preview:bundle'], {
    cwd: appDir,
    env: { ...process.env, POLARIS_PREVIEW_OUT: dir },
    stdio: 'pipe',
  });
  const files = readdirSync(dir);
  const bundlePath = join(dir, 'polaris-preview.html');
  const bundleBytes = readFileSync(bundlePath);
  return { dir, bundlePath, bundleBytes, files };
}

test('built single-file polaris-preview.html is self-contained, verifies on loopback, and opens interactively inside artifact-preview sandbox modal', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const built = buildFreshPreviewBundle();
  try {
    // 1. Clean single-file output with zero external tags and no unresolved Vite preload token.
    expect(built.files).toEqual(['polaris-preview.html']);
    const htmlText = built.bundleBytes.toString('utf8');
    expect(htmlText).not.toMatch(/<link\b[^>]*rel=["'](?:stylesheet|modulepreload)["']/i);
    expect(htmlText).not.toMatch(/<script\b[^>]*\bsrc=/i);
    expect(htmlText).not.toContain('__VITE_PRELOAD__');

    // 2. Local loopback verification (secure context: crypto.subtle SHA-256 + live embedded artifact-preview plugin).
    const server = createServer((_req, res) => {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(built.bundleBytes);
    });
    await new Promise<void>((resolveListen) => server.listen(0, '127.0.0.1', resolveListen));
    const addr = server.address();
    const port = typeof addr === 'object' && addr ? addr.port : 0;
    const externalRequests: string[] = [];
    const pageErrors: string[] = [];
    const pluginWarnings: string[] = [];
    const onRequest = (req: import('@playwright/test').Request) => {
      const url = req.url();
      if (!url.startsWith(`http://127.0.0.1:${port}/`) && !url.startsWith('data:') && !url.startsWith('blob:') && !url.startsWith('about:')) {
        externalRequests.push(url);
      }
    };
    const onPageError = (err: Error) => pageErrors.push(err.message);
    const onConsole = (msg: import('@playwright/test').ConsoleMessage) => {
      if (msg.text().includes('Failed to load preview plugin')) pluginWarnings.push(msg.text());
    };
    page.on('request', onRequest);
    page.on('pageerror', onPageError);
    page.on('console', onConsole);
    try {
      await page.goto(`http://127.0.0.1:${port}/polaris-preview.html?scene=workspace&theme=dark`, { waitUntil: 'networkidle' });
      // Default workspace scene must open the real main preview conversation, not the unread empty task.
      await expect(page.locator('.main-stage')).toContainText('Artifact preview plugin & UI scaffold', { timeout: 10_000 });
      // Raster PNG artifact passes SHA-256 verification cleanly with no error banner.
      await expect(page.locator('figure img[alt="preview-card.png"]')).toBeVisible();
      await expect(page.getByText('Artifact integrity verification failed')).toHaveCount(0);
      // Embedded artifact-preview plugin loads cleanly and previews the HTML attachment in the split workbench.
      await page.getByRole('button', { name: 'Preview polaris-ui-demo.html' }).click();
      const nestedWorkbench = page.locator('[data-artifact-workbench]');
      await expect(nestedWorkbench).toBeVisible();
      expect(await nestedWorkbench.locator('iframe.sandbox-frame').getAttribute('sandbox')).toBe('allow-scripts');
      const nestedFrame = nestedWorkbench.frameLocator('iframe.sandbox-frame');
      await nestedFrame.locator('#btn').click();
      await expect(nestedFrame.locator('#count')).toHaveText('1');
      await page.getByRole('button', { name: 'Collapse inspector' }).click();
      await expect(nestedWorkbench).not.toBeVisible();

      expect(externalRequests).toEqual([]);
      expect(pageErrors).toEqual([]);
      expect(pluginWarnings).toEqual([]);
    } finally {
      page.off('request', onRequest);
      page.off('pageerror', onPageError);
      page.off('console', onConsole);
      server.close();
    }

    // 3. Deliver the same single-file polaris-preview.html into Polaris host and verify strict sandbox modal.
    const taskId = 'layout-task-0';
    const artifact = makeArtifact('bundle-1', 'polaris-preview.html', 'text/html', built.bundleBytes);
    const messages: ChatMessage[] = [{
      id: 'm-bundle', task_id: taskId, seq: 1, timestamp: new Date().toISOString(),
      sender: { type: 'role', role: 'assistant-id' }, recipients: [], kind: 'delivery',
      content: 'Real Svelte component preview bundle', reply_to: null, quote: null, private: false,
      artifacts: [artifact.ref], deliveries: [],
    }];
    const usage = { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 };
    const chunkSize = 256 * 1024;

    await openFixtureApp(page, {
      command(command) {
        if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
        if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
        if (command.type === 'subscribe_task') return {
          type: 'task_snapshot', task_id: command.task_id, title: null, goal_text: 'Bundle preview',
          status: 'succeeded', agents: [], messages, recent_events: [], models: [], initial_images: [],
          use_memory: false, decisions: [], can_resume: false,
          progress: { steps: 1, tokens_used: 10, wall_clock_secs: 2, pct_used: 0, recorded_usage: usage, subtree_usage: usage },
        };
        if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
        if (command.type === 'get_artifact_chunk' && command.artifact_id === artifact.ref.id) {
          const chunk = built.bundleBytes.subarray(command.offset, command.offset + chunkSize);
          return {
            type: 'artifact_chunk', task_id: taskId, artifact_id: artifact.ref.id, offset: command.offset,
            data: chunk.toString('base64'), eof: command.offset + chunk.length === built.bundleBytes.length,
          };
        }
      },
    });

    await page.locator('.task-item').first().click();
    await page.getByRole('button', { name: 'Preview polaris-preview.html' }).click();

    const hostWorkbench = page.locator('[data-artifact-workbench]');
    await expect(hostWorkbench).toBeVisible();
    await hostWorkbench.getByRole('button', { name: 'Open full preview for polaris-preview.html' }).click();

    const dialog = page.getByRole('dialog', { name: 'polaris-preview.html' });
    await expect(dialog).toBeVisible();
    expect(await dialog.locator('iframe.sandbox-frame').getAttribute('sandbox')).toBe('allow-scripts');
    const frame = dialog.frameLocator('iframe.sandbox-frame');
    // Real Polaris App shell + floating preview dock render inside the strict sandboxed iframe!
    await expect(frame.locator('.app-shell')).toBeVisible({ timeout: 10_000 });
    await expect(frame.locator('.preview-dock')).toBeVisible();
    await expect(frame.locator('.main-stage')).toContainText('Artifact preview plugin & UI scaffold');
    await frame.getByRole('tab', { name: 'Settings' }).click();
    await expect(frame.locator('.settings-studio')).toBeVisible();
    await frame.getByRole('tab', { name: 'Memory' }).click();
    await expect(frame.getByText('HTML preview uses opaque sandbox without allow-same-origin')).toBeVisible();
  } finally {
    rmSync(built.dir, { recursive: true, force: true });
  }
});
