import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import { unzipSync } from 'fflate';
import type { AgentNode, ArtifactRef, ChatMessage, PluginInfo, PluginManifest } from '../src/lib/protocol/generated';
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

const zeroUsage = {
  metered_events: 0,
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  input_tokens_without_cache_breakdown: 0,
};

const png1 = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC',
  'base64',
);
const png2 = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAADklEQVR4nGP4z8DwHwwABPgB/y82T5UAAAAASUVORK5CYII=',
  'base64',
);

test('task artifact inventory merges same-name versions, supports version switching, highlighted diff, JSON diff, and message jump', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';

  const reportV1 = makeArtifact('rep-1', 'report.md', 'text/markdown', '# Quarterly Report\n\nRevenue: 100M\nStatus: Draft\n');
  const reportV2 = makeArtifact('rep-2', 'report.md', 'text/markdown', '# Quarterly Report\n\nRevenue: 128M\nStatus: Approved\nNew Note: Q4 beat target\n');
  const configV1 = makeArtifact('cfg-1', 'settings.json', 'application/json', '{"env":"staging","retries":2}');
  const configV2 = makeArtifact('cfg-2', 'settings.json', 'application/json', '{"env":"production","retries":5}');
  const chart = makeArtifact('img-1', 'chart.png', 'image/png', png1);

  const byId = new Map([reportV1, reportV2, configV1, configV2, chart].map((item) => [item.ref.id, item]));
  const messages: ChatMessage[] = [
    {
      id: 'msg-v1',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T01:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'First draft of quarterly report and config.',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [reportV1.ref, configV1.ref],
      deliveries: [],
    },
    {
      id: 'msg-v2',
      task_id: taskId,
      seq: 2,
      timestamp: '2026-12-20T01:05:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'Updated report and production config with chart.',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [reportV2.ref, configV2.ref, chart.ref],
      deliveries: [],
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Quarterly delivery',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 2, tokens_used: 120, wall_clock_secs: 8, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: entry.ref.id,
          offset: 0,
          data: entry.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();

  // Header shows merged artifact group count (report.md, settings.json, chart.png = 3)
  const artifactsBtn = page.getByRole('button', { name: 'Artifacts' });
  await expect(artifactsBtn).toBeVisible();
  await expect(artifactsBtn.locator('[data-artifact-badge]')).toHaveText('3');

  // Open task artifact inventory list
  await artifactsBtn.click();
  const list = page.locator('[data-artifact-list]');
  await expect(list).toBeVisible();
  await expect(list.locator('.wb-item')).toHaveCount(3);
  await expect(list).toContainText('report.md');
  await expect(list).toContainText('2 versions');

  // Filter by images and search query
  await list.getByRole('tab', { name: 'Images' }).click();
  await expect(list.locator('.wb-item')).toHaveCount(1);
  await expect(list).toContainText('chart.png');
  await list.getByRole('tab', { name: 'All' }).click();
  await list.getByRole('searchbox', { name: 'Filter artifacts…' }).fill('report');
  await expect(list.locator('.wb-item')).toHaveCount(1);

  // Open report.md latest (v2) from inventory
  await list.locator('.wb-item-main', { hasText: 'report.md' }).click();
  const workbench = page.locator('[data-artifact-workbench]');
  await expect(workbench).toHaveAttribute('data-workbench-view', 'preview');
  await expect(workbench.locator('.md-body')).toContainText('Revenue: 128M');

  // Switch version dropdown to v1 and verify content updates
  const versionSelect = workbench.locator('[data-version-select]');
  await expect(versionSelect).toHaveValue('rep-2');
  await versionSelect.selectOption('rep-1');
  await expect(workbench.locator('.md-body')).toContainText('Revenue: 100M');

  // Switch back to v2 and enable highlighted diff view (v1 -> v2)
  await versionSelect.selectOption('rep-2');
  await workbench.getByRole('button', { name: 'Diff' }).click();
  const diffView = workbench.locator('[data-artifact-diff]');
  await expect(diffView).toBeVisible();
  await expect(diffView.locator('[data-diff-stats]')).toContainText('+3');
  await expect(diffView.locator('[data-diff-stats]')).toContainText('−2');
  await expect(diffView.locator('mark.seg-del', { hasText: '100M' })).toBeVisible();
  await expect(diffView.locator('mark.seg-ins', { hasText: '128M' })).toBeVisible();
  await expect(diffView.locator('.diff-added', { hasText: 'New Note: Q4 beat target' })).toBeVisible();

  // Switch to settings.json via quick strip and check pretty-formatted JSON diff
  await workbench.locator('.wb-strip .wb-chip', { hasText: 'settings.json' }).click();
  await workbench.getByRole('button', { name: 'Diff' }).click();
  await expect(workbench.locator('[data-artifact-diff]')).toContainText('"staging"');
  await expect(workbench.locator('[data-artifact-diff]')).toContainText('"production"');

  // Jump to source message from workbench toolbar
  await workbench.getByRole('button', { name: 'Jump to source message' }).click();
  await expect(page.locator('#chat-message-msg-v2')).toBeVisible();

  // Resize right split panel via keyboard slider and confirm width updates
  const resizer = page.getByRole('slider', { name: 'Resize artifact panel' });
  await expect(resizer).toBeVisible();
  const beforeWidth = Number(await resizer.getAttribute('aria-valuenow'));
  await resizer.focus();
  await page.keyboard.press('ArrowLeft');
  await expect.poll(async () => Number(await resizer.getAttribute('aria-valuenow'))).toBe(beforeWidth + 24);
});

test('preview syncs theme live without resetting HTML iframe state and reuses task-level byte cache across channel switches', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';
  const html = `<!doctype html><html><body><button id="bump" type="button">Clicks: <span id="cnt">0</span></button><script>let c=0;document.getElementById('bump').addEventListener('click',()=>{document.getElementById('cnt').textContent=String(++c);});</script></body></html>`;
  const demo = makeArtifact('html-live', 'live.html', 'text/html', html);
  const agents: AgentNode[] = [
    { id: 'assistant-id', parent_id: null, role: 'assistant', title: 'Assistant', status: 'succeeded', generation: 1, result: '', model: null, reasoning_effort: null },
    { id: 'worker-id', parent_id: 'assistant-id', role: 'executor', title: 'Worker', status: 'succeeded', generation: 1, result: '', model: null, reasoning_effort: null },
  ];
  const messages: ChatMessage[] = [
    {
      id: 'm-html',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T02:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'Live demo ready',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [demo.ref],
      deliveries: [],
    },
  ];
  let chunkFetches = 0;

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Theme and cache',
        status: 'succeeded',
        agents,
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk' && command.artifact_id === demo.ref.id) {
        chunkFetches += 1;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: demo.ref.id,
          offset: 0,
          data: demo.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await page.getByRole('button', { name: 'Preview live.html' }).click();

  const workbench = page.locator('[data-artifact-workbench]');
  const frame = workbench.frameLocator('iframe.sandbox-frame');
  await frame.locator('#bump').click();
  await frame.locator('#bump').click();
  await expect(frame.locator('#cnt')).toHaveText('2');
  expect(chunkFetches).toBe(1);

  // Flip document theme live -> plugin shadow root updates without losing iframe state
  await page.evaluate(() => {
    document.documentElement.dataset.theme = 'light';
  });
  await expect.poll(async () => {
    return workbench.locator('.wb-plugin-host').evaluate((el) => {
      return el.shadowRoot?.querySelector('.root')?.getAttribute('data-theme') ?? null;
    });
  }).toBe('light');
  await expect(frame.locator('#cnt')).toHaveText('2');

  // Switch channels (remounts ChatThread + ArtifactAttachment) and open full modal -> reuses cached bytes (still 1 fetch!)
  await page.getByRole('tab', { name: /Group/ }).click();
  await page.getByRole('tab', { name: 'Assistant' }).click();
  await workbench.getByRole('button', { name: 'Open full preview for live.html' }).click();
  await expect(page.getByRole('dialog', { name: 'live.html' })).toBeVisible();
  expect(chunkFetches).toBe(1);
});

test('narrow viewport and modal default-mode fall back cleanly to fullscreen preview modal', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';
  const note = makeArtifact('txt-1', 'notes.txt', 'text/plain', 'Line 1\nLine 2\n');
  const messages: ChatMessage[] = [
    {
      id: 'm-txt',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T02:10:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'Plain notes',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [note.ref],
      deliveries: [],
    },
  ];

  // Compact viewport (< 960px) automatically opens fullscreen modal instead of squeezing chat
  await page.setViewportSize({ width: 780, height: 800 });
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Compact fallback',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk' && command.artifact_id === note.ref.id) {
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: note.ref.id,
          offset: 0,
          data: note.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.getByRole('button', { name: 'Open sidebar' }).click();
  await page.locator('.task-item').first().click();
  await page.getByRole('button', { name: 'Preview notes.txt' }).click();
  const dialog = page.getByRole('dialog', { name: 'notes.txt' });
  await expect(dialog).toBeVisible();
  await expect(dialog.locator('.code-wrap')).toContainText('Line 2');
  await dialog.getByRole('button', { name: 'Close preview' }).click();
  await expect(dialog).not.toBeVisible();

  // Explicit default-mode: "modal" opens fullscreen dialog even on wide desktop viewport
  await page.setViewportSize({ width: 1280, height: 800 });
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') {
        return { type: 'plugin_list', plugins: [makePluginInfo(manifest, { 'default-mode': 'modal' })] };
      }
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Explicit modal mode',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk' && command.artifact_id === note.ref.id) {
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: note.ref.id,
          offset: 0,
          data: note.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await page.getByRole('button', { name: 'Preview notes.txt' }).click();
  const modalDialog = page.getByRole('dialog', { name: 'notes.txt' });
  await expect(modalDialog).toBeVisible();
  await expect(modalDialog.locator('.code-wrap')).toContainText('Line 1');
  await modalDialog.getByRole('button', { name: 'Close preview' }).click();
  await expect(modalDialog).not.toBeVisible();
});

test('polaris-card can dock to the right split panel, keep choice bridge connected to chat draft, and return inline', async ({ page }) => {
  const taskId = 'layout-task-0';
  const messages: ChatMessage[] = [
    {
      id: 'm-card',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T03:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'reply',
      content: [
        'Pick a rollout track:',
        '',
        '```polaris-card',
        '<!-- title: Rollout Planner -->',
        '<button type="button" data-polaris-choice="Option B: Canary 10%">Choose Option B</button>',
        '```',
      ].join('\n'),
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [],
      deliveries: [],
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Rollout card docking',
        status: 'succeeded',
        agents: [{ id: 'assistant-id', parent_id: null, role: 'assistant', title: 'Assistant', status: 'succeeded', generation: 1, result: '', model: null, reasoning_effort: null }],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
    },
  });

  await page.locator('.task-item').first().click();
  const card = page.locator('[data-rich-block="card"]');
  await expect(card).toBeVisible();

  // Dock card to right split panel
  await card.getByRole('button', { name: 'Dock to side panel' }).click();
  await expect(card.locator('[data-card-docked]')).toBeVisible();

  const dockedPanel = page.locator('[data-docked-card-panel]');
  await expect(dockedPanel).toBeVisible();
  const dockedFrame = dockedPanel.frameLocator('iframe.wb-card-frame');
  await dockedFrame.getByRole('button', { name: 'Choose Option B' }).click();

  const selectionBar = dockedPanel.locator('[data-docked-card-selection]');
  await expect(selectionBar).toContainText('Option B: Canary 10%');
  await selectionBar.getByRole('button', { name: 'Use in reply' }).click();

  const composer = page.getByRole('textbox').last();
  await expect(composer).toHaveValue(/Option B: Canary 10%/);

  // Undock card -> inline iframe returns inside chat message
  await page.getByRole('button', { name: 'Undock card' }).click();
  await expect(card.locator('iframe.card-frame')).toBeVisible();
});

test('delivered images share a full lightbox with fit/1:1 zoom, download button, and arrow navigation', async ({ page }) => {
  const taskId = 'layout-task-0';
  const imgA = makeArtifact('img-a', 'screen-1.png', 'image/png', png1);
  const imgB = makeArtifact('img-b', 'screen-2.png', 'image/png', png2);
  const byId = new Map([imgA, imgB].map((i) => [i.ref.id, i]));

  const messages: ChatMessage[] = [
    {
      id: 'm-imgs',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T04:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'Two rendered mockups',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [imgA.ref, imgB.ref],
      deliveries: [],
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Visual gallery',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 10, wall_clock_secs: 1, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: entry.ref.id,
          offset: 0,
          data: entry.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  const firstImgBtn = page.getByRole('button', { name: 'View original screen-1.png' });
  await expect(firstImgBtn).toBeVisible();
  await firstImgBtn.click();

  const lightbox = page.getByRole('dialog', { name: 'screen-1.png' });
  await expect(lightbox).toBeVisible();
  await expect(lightbox.locator('[data-lightbox-counter]')).toHaveText('1 / 2');
  await expect(lightbox.getByRole('button', { name: 'Download screen-1.png' })).toBeVisible();

  // Toggle 1:1 actual size zoom
  await lightbox.getByRole('button', { name: 'Actual size' }).first().click();
  await expect(lightbox.locator('.lightbox-stage')).toHaveClass(/actual/);
  await lightbox.getByRole('button', { name: 'Fit to screen' }).first().click();
  await expect(lightbox.locator('.lightbox-stage')).not.toHaveClass(/actual/);

  // Step to next delivered image via ArrowRight key and back via Previous button
  await page.keyboard.press('ArrowRight');
  const secondLightbox = page.getByRole('dialog', { name: 'screen-2.png' });
  await expect(secondLightbox).toBeVisible();
  await expect(secondLightbox.locator('[data-lightbox-counter]')).toHaveText('2 / 2');

  await secondLightbox.getByRole('button', { name: 'Previous image' }).click();
  await expect(page.getByRole('dialog', { name: 'screen-1.png' })).toBeVisible();
  await page.getByRole('button', { name: 'Close original' }).click();
  await expect(page.getByRole('dialog', { name: 'screen-1.png' })).not.toBeVisible();
});

const jpg4x3 = Buffer.from(
  '/9j/4AAQSkZJRgABAQAASABIAAD/4QBMRXhpZgAATU0AKgAAAAgAAYdpAAQAAAABAAAAGgAAAAAAA6ABAAMAAAABAAEAAKACAAQAAAABAAAABKADAAQAAAABAAAAAwAAAAD/7QA4UGhvdG9zaG9wIDMuMAA4QklNBAQAAAAAAAA4QklNBCUAAAAAABDUHYzZjwCyBOmACZjs+EJ+/8AAEQgAAwAEAwEiAAIRAQMRAf/EAB8AAAEFAQEBAQEBAAAAAAAAAAABAgMEBQYHCAkKC//EALUQAAIBAwMCBAMFBQQEAAABfQECAwAEEQUSITFBBhNRYQcicRQygZGhCCNCscEVUtHwJDNicoIJChYXGBkaJSYnKCkqNDU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6g4SFhoeIiYqSk5SVlpeYmZqio6Slpqeoqaqys7S1tre4ubrCw8TFxsfIycrS09TV1tfY2drh4uPk5ebn6Onq8fLz9PX29/j5+v/EAB8BAAMBAQEBAQEBAQEAAAAAAAABAgMEBQYHCAkKC//EALURAAIBAgQEAwQHBQQEAAECdwABAgMRBAUhMQYSQVEHYXETIjKBCBRCkaGxwQkjM1LwFWJy0QoWJDThJfEXGBkaJicoKSo1Njc4OTpDREVGR0hJSlNUVVZXWFlaY2RlZmdoaWpzdHV2d3h5eoKDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uLj5OXm5+jp6vLz9PX29/j5+v/bAEMAAgICAgICAwICAwUDAwMFBgUFBQUGCAYGBgYGCAoICAgICAgKCgoKCgoKCgwMDAwMDA4ODg4ODw8PDw8PDw8PD//bAEMBAgICBAQEBwQEBxALCQsQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEP/dAAQAAf/aAAwDAQACEQMRAD8A/ASeea5mkubmRpZZWLu7kszMxySSeSSeSaioopJW0RU5uTcpO7Z//9k=',
  'base64',
);

test('text artifacts support one-click copy, preview/source switching, automatic source view without plugin, JSON format toggle, and in-file find', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';

  const report = makeArtifact(
    'md-src',
    'release.md',
    'text/markdown',
    '# Release Notes\n\nAlpha build verified.\n',
  );
  const rawJson = '{"service":"polaris","ports":[8080,8443]}';
  const config = makeArtifact('json-src', 'config.json', 'application/json', rawJson);
  const goCode = makeArtifact(
    'go-src',
    'server.go',
    'application/octet-stream',
    [
      'package main',
      '',
      'func handleToken(token string) string {',
      '  if token == "" {',
      '    return "default-token"',
      '  }',
      '  return token',
      '}',
    ].join('\n'),
  );

  const byId = new Map([report, config, goCode].map((item) => [item.ref.id, item]));
  const messages: ChatMessage[] = [
    {
      id: 'msg-src',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T05:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'Delivered markdown, json, and go source.',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [report.ref, config.ref, goCode.ref],
      deliveries: [],
    },
  ];

  await page.addInitScript(() => {
    const copiedTexts: string[] = [];
    (window as unknown as { __copiedTexts: string[] }).__copiedTexts = copiedTexts;
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          copiedTexts.push(text);
        },
        write: async () => {},
      },
    });
  });

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Source reader & copy',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 40, wall_clock_secs: 2, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: entry.ref.id,
          offset: 0,
          data: entry.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await page.getByRole('button', { name: 'Artifacts' }).click();

  const list = page.locator('[data-artifact-list]');
  await list.locator('.wb-item-main', { hasText: 'release.md' }).click();

  const workbench = page.locator('[data-artifact-workbench]');
  await expect(workbench.locator('.md-body')).toContainText('Alpha build verified.');

  // 1. Copy markdown text content with checkmark feedback
  const copyBtn = workbench.locator('[data-copy-content]');
  await expect(copyBtn).toBeVisible();
  await copyBtn.click();
  await expect(copyBtn).toHaveAttribute('aria-label', 'Copied');
  await expect.poll(() =>
    page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts.at(-1)),
  ).toBe('# Release Notes\n\nAlpha build verified.\n');

  // 2. Toggle Preview <-> Source cleanly (no plugin mount leak)
  const modeToggle = workbench.locator('[data-view-mode-toggle]');
  await expect(modeToggle).toBeVisible();
  await modeToggle.getByRole('button', { name: 'Source' }).click();
  const sourceView = workbench.locator('[data-artifact-source]');
  await expect(sourceView).toBeVisible();
  await expect(workbench.locator('.wb-plugin-host')).toHaveCount(0);
  await expect(sourceView.locator('.source-ln').first()).toHaveText('1');
  await expect(sourceView).toContainText('# Release Notes');

  await modeToggle.getByRole('button', { name: 'Preview' }).click();
  await expect(sourceView).toHaveCount(0);
  await expect(workbench.locator('.md-body')).toContainText('Alpha build verified.');

  // 3. Switch to config.json: copy pretty JSON, then toggle Raw JSON in source view and copy raw JSON
  await workbench.locator('.wb-strip .wb-chip', { hasText: 'config.json' }).click();
  await expect(workbench.locator('.json-wrap')).toContainText('"polaris"');
  await copyBtn.click();
  await expect.poll(() =>
    page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts.at(-1)),
  ).toBe(JSON.stringify(JSON.parse(rawJson), null, 2));

  await modeToggle.getByRole('button', { name: 'Source' }).click();
  await expect(sourceView.locator('[data-source-line-count]')).toContainText('7 lines');
  const jsonToggle = sourceView.locator('[data-source-json-toggle]');
  await expect(jsonToggle).toHaveAttribute('aria-pressed', 'true');
  await jsonToggle.click();
  await expect(jsonToggle).toHaveAttribute('aria-pressed', 'false');
  await expect(sourceView.locator('[data-source-line-count]')).toContainText('1 lines');
  await copyBtn.click();
  await expect.poll(() =>
    page.evaluate(() => (window as unknown as { __copiedTexts: string[] }).__copiedTexts.at(-1)),
  ).toBe(rawJson);

  // 4. Switch to server.go and use Source view word wrap & in-file find bar
  await workbench.locator('.wb-strip .wb-chip', { hasText: 'server.go' }).click();
  await modeToggle.getByRole('button', { name: 'Source' }).click();
  await expect(sourceView).toBeVisible();
  await expect(workbench.locator('.wb-fallback')).toHaveCount(0);
  await expect(sourceView.locator('.source-ln')).toHaveCount(8);

  // 5. Word wrap toggle & in-file find bar with live counter, Enter / Shift+Enter, and Esc close
  const wrapToggle = sourceView.locator('[data-source-wrap-toggle]');
  await wrapToggle.click();
  await expect(sourceView.locator('.source-scroll')).toHaveClass(/wrapped/);

  await sourceView.locator('[data-source-find-toggle]').click();
  const findBar = sourceView.locator('[data-source-find-bar]');
  await expect(findBar).toBeVisible();
  const findInput = findBar.getByRole('searchbox', { name: 'Find in file…' });
  await findInput.fill('token');
  await expect(findBar.locator('[data-source-find-count]')).toHaveText('1/5');
  await expect(sourceView.locator('mark.src-hit.active')).toHaveAttribute('data-source-match', '0');

  await findInput.press('Enter');
  await expect(findBar.locator('[data-source-find-count]')).toHaveText('2/5');
  await expect(sourceView.locator('mark.src-hit.active')).toHaveAttribute('data-source-match', '1');

  await findBar.getByRole('button', { name: 'Next match' }).click();
  await expect(findBar.locator('[data-source-find-count]')).toHaveText('3/5');

  await findInput.press('Shift+Enter');
  await expect(findBar.locator('[data-source-find-count]')).toHaveText('2/5');

  await findInput.press('Escape');
  await expect(findBar).toHaveCount(0);
  await expect(sourceView.locator('mark.src-hit')).toHaveCount(0);

  // 6. Without any preview plugin enabled, plain text/code opens built-in source reader directly
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [] };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'No preview plugin source fallback',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 40, wall_clock_secs: 2, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: entry.ref.id,
          offset: 0,
          data: entry.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await page.getByRole('button', { name: 'Artifacts' }).click();
  await page.locator('[data-artifact-list] .wb-item-main', { hasText: 'server.go' }).click();
  const fallbackWorkbench = page.locator('[data-artifact-workbench]');
  await expect(fallbackWorkbench.locator('[data-view-mode-toggle]')).toHaveCount(0);
  await expect(fallbackWorkbench.locator('.wb-fallback')).toHaveCount(0);
  await expect(fallbackWorkbench.locator('[data-artifact-source]')).toBeVisible();
  await expect(fallbackWorkbench.locator('[data-artifact-source] .source-ln')).toHaveCount(8);
  await expect(fallbackWorkbench.locator('[data-artifact-source]')).toContainText('func handleToken');
});

test('artifact list downloads filtered latest versions as ZIP and preview bar steps between artifacts', async ({ page }) => {
  const { manifest, source } = loadBuiltPreviewPlugin();
  const taskId = 'layout-task-0';

  const docV1 = makeArtifact('doc-1', 'notes.md', 'text/markdown', 'Old draft');
  const docV2 = makeArtifact('doc-2', 'notes.md', 'text/markdown', 'Final release draft');
  const logFile = makeArtifact('log-1', 'run.log', 'text/plain', 'INFO started\nINFO ready\n');
  const iniFile = makeArtifact('ini-1', 'app.ini', 'text/plain', '[server]\nport=8080\n');
  const byId = new Map([docV1, docV2, logFile, iniFile].map((item) => [item.ref.id, item]));

  const messages: ChatMessage[] = [
    {
      id: 'm-z1',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T06:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'First delivery',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [docV1.ref],
      deliveries: [],
    },
    {
      id: 'm-z2',
      task_id: taskId,
      seq: 2,
      timestamp: '2026-12-20T06:05:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'Second delivery',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [docV2.ref, logFile.ref, iniFile.ref],
      deliveries: [],
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_plugins') return { type: 'plugin_list', plugins: [makePluginInfo(manifest)] };
      if (command.type === 'get_plugin_web' && command.id === manifest.id) return { type: 'plugin_web', source };
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'ZIP export & quick step',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 2, tokens_used: 30, wall_clock_secs: 3, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: entry.ref.id,
          offset: 0,
          data: entry.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();
  await page.getByRole('button', { name: 'Artifacts' }).click();

  const list = page.locator('[data-artifact-list]');
  const zipBtn = list.locator('[data-download-zip]');
  await expect(zipBtn).toBeVisible();
  await expect(zipBtn).toContainText('Download ZIP (3)');

  // Trigger ZIP download and verify archive contents include latest version of notes.md + run.log + app.ini
  const [download] = await Promise.all([
    page.waitForEvent('download'),
    zipBtn.click(),
  ]);
  expect(download.suggestedFilename()).toBe('artifacts.zip');
  const downloadPath = await download.path();
  expect(downloadPath).toBeTruthy();
  const unzipped = unzipSync(new Uint8Array(readFileSync(downloadPath!)));
  expect(Object.keys(unzipped).sort()).toEqual(['app.ini', 'notes.md', 'run.log']);
  const dec = new TextDecoder();
  expect(dec.decode(unzipped['notes.md'])).toBe('Final release draft');
  expect(dec.decode(unzipped['app.ini'])).toBe('[server]\nport=8080\n');
  expect(dec.decode(unzipped['run.log'])).toBe('INFO started\nINFO ready\n');

  // Filtering down to a single item hides the ZIP button
  const search = list.getByRole('searchbox', { name: 'Filter artifacts…' });
  await search.fill('run.log');
  await expect(zipBtn).toHaveCount(0);
  await search.fill('');
  await expect(zipBtn).toBeVisible();

  // Open first item in preview and cycle through artifacts with Prev / Next buttons
  const firstName = (await list.locator('.wb-item-name').nth(0).textContent())?.trim() ?? '';
  const secondName = (await list.locator('.wb-item-name').nth(1).textContent())?.trim() ?? '';
  const thirdName = (await list.locator('.wb-item-name').nth(2).textContent())?.trim() ?? '';
  await list.locator('.wb-item-main').first().click();

  const workbench = page.locator('[data-artifact-workbench]');
  await expect(workbench.locator('.wb-filename')).toHaveText(firstName);

  await workbench.locator('[data-artifact-next]').click();
  await expect(workbench.locator('.wb-filename')).toHaveText(secondName);

  await workbench.locator('[data-artifact-next]').click();
  await expect(workbench.locator('.wb-filename')).toHaveText(thirdName);

  await workbench.locator('[data-artifact-prev]').click();
  await expect(workbench.locator('.wb-filename')).toHaveText(secondName);
});

test('image workbench and lightbox support multi-level zoom, shortcuts, resolution metadata, and PNG clipboard copy with fallback', async ({ page }) => {
  const taskId = 'layout-task-0';
  const imgPng = makeArtifact('img-png', 'diagram.png', 'image/png', png2);
  const imgJpg = makeArtifact('img-jpg', 'snapshot.jpg', 'image/jpeg', jpg4x3);
  const byId = new Map([imgPng, imgJpg].map((item) => [item.ref.id, item]));

  const messages: ChatMessage[] = [
    {
      id: 'm-img-ux',
      task_id: taskId,
      seq: 1,
      timestamp: '2026-12-20T07:00:00Z',
      sender: { type: 'role', role: 'assistant-id' },
      recipients: [],
      kind: 'delivery',
      content: 'PNG and JPEG visuals',
      reply_to: null,
      quote: null,
      private: false,
      artifacts: [imgPng.ref, imgJpg.ref],
      deliveries: [],
    },
  ];

  const pageErrors: string[] = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  await page.addInitScript(() => {
    const writes: Array<{ types: string[]; pngMagic: boolean; size: number }> = [];
    (window as unknown as {
      __imageWrites: typeof writes;
      __failImageCopy: boolean;
    }).__imageWrites = writes;
    (window as unknown as { __failImageCopy: boolean }).__failImageCopy = false;

    class MockClipboardItem {
      types: string[];
      private items: Record<string, Blob>;
      constructor(items: Record<string, Blob>) {
        this.items = items;
        this.types = Object.keys(items);
      }
      async getType(type: string) {
        return this.items[type];
      }
    }
    (window as unknown as { ClipboardItem: typeof MockClipboardItem }).ClipboardItem = MockClipboardItem;

    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async () => {},
        write: async (items: MockClipboardItem[]) => {
          if ((window as unknown as { __failImageCopy: boolean }).__failImageCopy) {
            throw new Error('Permission denied');
          }
          for (const item of items) {
            const blob = await item.getType('image/png');
            const buf = new Uint8Array(await blob.arrayBuffer());
            const pngMagic =
              buf.length >= 8 &&
              buf[0] === 0x89 &&
              buf[1] === 0x50 &&
              buf[2] === 0x4e &&
              buf[3] === 0x47;
            writes.push({ types: item.types, pngMagic, size: buf.length });
          }
        },
      },
    });
  });

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'subscribe_task') return {
        type: 'task_snapshot',
        task_id: command.task_id,
        title: null,
        goal_text: 'Image zoom & copy',
        status: 'succeeded',
        agents: [],
        messages,
        recent_events: [],
        models: [],
        initial_images: [],
        use_memory: false,
        decisions: [],
        can_resume: false,
        progress: { steps: 1, tokens_used: 15, wall_clock_secs: 2, pct_used: 0, recorded_usage: zeroUsage, subtree_usage: zeroUsage },
      };
      if (command.type === 'get_task_chat') return { type: 'task_chat', task_id: command.task_id, messages };
      if (command.type === 'get_artifact_chunk') {
        const entry = byId.get(command.artifact_id);
        if (!entry) return;
        return {
          type: 'artifact_chunk',
          task_id: taskId,
          artifact_id: entry.ref.id,
          offset: 0,
          data: entry.bytes.toString('base64'),
          eof: true,
        };
      }
    },
  });

  await page.locator('.task-item').first().click();

  // Open diagram.png inside ArtifactWorkbench and test Copy Image button
  await page.getByRole('button', { name: 'Artifacts' }).click();
  await page.locator('[data-artifact-list] .wb-item-main', { hasText: 'diagram.png' }).click();
  const workbench = page.locator('[data-artifact-workbench]');
  await expect(workbench.locator('.wb-image-meta')).toContainText('2 × 2');
  const wbCopyBtn = workbench.locator('[data-copy-image]');
  await wbCopyBtn.click();
  await expect(wbCopyBtn).toHaveAttribute('aria-label', 'Image copied');
  await expect.poll(() =>
    page.evaluate(() => (window as unknown as { __imageWrites: Array<{ types: string[]; pngMagic: boolean }> }).__imageWrites.length),
  ).toBe(1);

  // Open Lightbox from workbench
  await workbench.getByRole('button', { name: 'Open lightbox' }).first().click();
  const lightbox = page.getByRole('dialog', { name: 'diagram.png' });
  await expect(lightbox).toBeVisible();
  await expect(lightbox.locator('[data-lightbox-dimensions]')).toHaveText('2 × 2');

  const zoomSelect = lightbox.locator('[data-lightbox-zoom]');
  await expect(zoomSelect).toHaveValue('fit');

  // Keyboard zoom: + -> 100%, + -> 150%, - -> 100%, 0 -> fit
  await page.keyboard.press('=');
  await expect(zoomSelect).toHaveValue('1');
  await expect(lightbox.locator('.lightbox-stage')).toHaveClass(/actual/);

  await page.keyboard.press('+');
  await expect(zoomSelect).toHaveValue('1.5');
  await expect(lightbox.locator('.stage-img-wrap img')).toHaveCSS('width', '3px');

  await page.keyboard.press('-');
  await expect(zoomSelect).toHaveValue('1');

  await page.keyboard.press('0');
  await expect(zoomSelect).toHaveValue('fit');
  await expect(lightbox.locator('.lightbox-stage')).not.toHaveClass(/actual/);

  // Preset select -> 200%, then double-click image returns to Fit, double-click again enters 100%
  await zoomSelect.selectOption('2');
  await expect(zoomSelect).toHaveValue('2');
  await expect(lightbox.locator('.stage-img-wrap img')).toHaveCSS('width', '4px');

  await lightbox.locator('.stage-img-wrap').dblclick();
  await expect(zoomSelect).toHaveValue('fit');
  await lightbox.locator('.stage-img-wrap').dblclick();
  await expect(zoomSelect).toHaveValue('1');

  // Step via ArrowRight to JPEG image -> verify 4 × 3 dimensions & JPEG-to-PNG offscreen canvas copy
  await page.keyboard.press('ArrowRight');
  const jpgLightbox = page.getByRole('dialog', { name: 'snapshot.jpg' });
  await expect(jpgLightbox).toBeVisible();
  await expect(jpgLightbox.locator('[data-lightbox-dimensions]')).toHaveText('4 × 3');
  await expect(jpgLightbox.locator('[data-lightbox-zoom]')).toHaveValue('fit');

  const lbCopyBtn = jpgLightbox.locator('[data-lightbox-copy]');
  await lbCopyBtn.click();
  await expect(lbCopyBtn).toHaveAttribute('aria-label', 'Image copied');
  await expect.poll(() =>
    page.evaluate(() => (window as unknown as { __imageWrites: Array<{ types: string[]; pngMagic: boolean }> }).__imageWrites.at(-1)),
  ).toEqual(expect.objectContaining({ types: ['image/png'], pngMagic: true }));

  // Clipboard failure shows gentle notice without throwing page errors
  await page.evaluate(() => {
    (window as unknown as { __failImageCopy: boolean }).__failImageCopy = true;
  });
  await lbCopyBtn.click();
  await expect(jpgLightbox.locator('[data-lightbox-copy-notice]')).toBeVisible();
  expect(pageErrors).toEqual([]);
});
