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
