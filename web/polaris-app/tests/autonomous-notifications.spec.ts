import { expect, test, type WebSocketRoute } from '@playwright/test';
import type {
  AutonomousItem,
  AutonomousSnapshot,
  Command,
  ServerEvent,
} from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp, runningTask } from './app-fixture';

function makeItem(overrides: Partial<AutonomousItem> = {}): AutonomousItem {
  return {
    id: overrides.id ?? 'item-1',
    kind: overrides.kind ?? 'preview',
    status: overrides.status ?? 'active',
    workspace: overrides.workspace ?? '/workspace/layout',
    task_id: overrides.task_id ?? null,
    title: overrides.title ?? 'Remote WebRTC notification preview',
    summary: overrides.summary ?? 'Interactive preview waiting for your review.',
    cost_summary: null,
    preview_artifact_id: null,
    preview_html: overrides.preview_html ?? '<!doctype html><body><p>Preview body</p></body>',
    quick_replies: [],
    commit_sha: null,
    unread: overrides.unread ?? true,
    created_at: overrides.created_at ?? '2026-12-18T01:00:00Z',
    updated_at: overrides.updated_at ?? '2026-12-18T01:00:00Z',
  };
}

function makeSnapshot(
  items: AutonomousItem[],
  overrides: Partial<AutonomousSnapshot['settings']> = {},
): AutonomousSnapshot {
  const settings = fixtureSettings().autonomous;
  return {
    settings: {
      ...settings,
      enabled: true,
      onboarding_dismissed: true,
      ...overrides,
    },
    items,
    needs_onboarding: false,
    onboarding_task_id: null,
    host: null,
    providers: [],
    today_autonomous_tokens: 0,
  };
}

function push(socket: WebSocketRoute, seq: number, payload: ServerEvent) {
  socket.send(JSON.stringify({ seq, correlation: null, payload }));
}

test('surfaces in-app arrival banner, unread badge, title count and jumps straight to card from a task view', async ({ page }) => {
  let socket!: WebSocketRoute;
  let seq = 500;
  let items: AutonomousItem[] = [];
  const actions: Array<{ id: string; action: string }> = [];

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items) };
      }
      if (command.type === 'act_on_autonomous_item') {
        actions.push({ id: command.id, action: command.action });
        items = items.map((item) =>
          item.id === command.id ? { ...item, unread: false } : item,
        );
        const updated = items.find((item) => item.id === command.id)!;
        return { type: 'autonomous_item_updated', item: updated, started_task_id: null };
      }
    },
  });

  // Navigate away from Launchpad into a task conversation.
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator('#chat-message-goal')).toBeVisible();
  await expect(page).toHaveTitle('Polaris');

  // Server publishes a new autonomous preview while user is viewing a task.
  const arrived = makeItem({
    id: 'item-live-1',
    title: 'WebRTC remote reachability ready',
    summary: 'Open to review Plan B changes.',
  });
  items = [arrived];
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-live-1',
    kind: 'autonomous_item_ready',
    payload: {
      item_id: arrived.id,
      kind: arrived.kind,
      title: arrived.title,
      summary: arrived.summary,
    },
  });

  const banner = page.locator('[data-alert-kind="arrival"]');
  await expect(banner).toBeVisible();
  await expect(banner).toContainText('WebRTC remote reachability ready');
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('1');
  await expect(page).toHaveTitle('(1) Polaris');

  // Clicking "View now" jumps directly to Launchpad and opens the card modal.
  await banner.getByRole('button', { name: 'View now' }).click();
  await expect(banner).toHaveCount(0);
  await expect(page.getByRole('dialog', { name: 'WebRTC remote reachability ready' })).toBeVisible();
  expect(actions).toContainEqual({ id: 'item-live-1', action: 'open' });
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveCount(0);
  await expect(page).toHaveTitle('Polaris');
});

test('triggers offline catch-up banner after disconnect/reconnect without re-toasting already seen items', async ({ page }) => {
  let socket!: WebSocketRoute;
  let seq = 600;
  let items: AutonomousItem[] = [];

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      if (command.type === 'get_settings') {
        const s = fixtureSettings();
        s.tuning.reconnect_delay_ms = 80;
        s.tuning.reconnect_cap_ms = 120;
        return { type: 'settings', settings: s };
      }
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items) };
      }
    },
  });

  // Stay on a task view while connected with 0 initial autonomous items.
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator('#chat-message-goal')).toBeVisible();

  // Two items are produced while the remote WebRTC/WS connection is dropped.
  items = [
    makeItem({ id: 'offline-1', title: 'Offline preview A', summary: 'Summary A' }),
    makeItem({ id: 'offline-2', title: 'Offline done B', kind: 'done', summary: 'Summary B' }),
  ];
  socket.close({ code: 1012 });

  const catchup = page.locator('[data-alert-kind="catchup"]');
  await expect(catchup).toBeVisible();
  await expect(catchup).toContainText('2 new autonomous updates while away');
  await expect(catchup).toContainText('Offline preview A');
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('2');
  await expect(page).toHaveTitle('(2) Polaris');

  // Dismissing the banner preserves the unread badge.
  await catchup.getByRole('button', { name: 'Later', exact: true }).click();
  await expect(catchup).toHaveCount(0);
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('2');

  // A subsequent snapshot with the same already-seen IDs must NOT re-trigger the banner.
  push(socket, seq++, { type: 'autonomous_changed' });
  await page.waitForTimeout(200);
  await expect(page.locator('[data-alert-kind="catchup"]')).toHaveCount(0);
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('2');
});

test('supports explicit browser notification opt-in, notification click routing, and offline webhook URL validation/save', async ({ page }) => {
  await page.addInitScript(() => {
    const created: Array<{ title: string; body?: string; tag?: string; onclick: (() => void) | null; closed: boolean }> = [];
    class FakeNotification {
      static permission: NotificationPermission = 'default';
      static async requestPermission(): Promise<NotificationPermission> {
        FakeNotification.permission = 'granted';
        return 'granted';
      }
      #record: (typeof created)[number];
      constructor(title: string, options?: NotificationOptions) {
        this.#record = { title, body: options?.body, tag: options?.tag, onclick: null, closed: false };
        created.push(this.#record);
      }
      get onclick(): (() => void) | null {
        return this.#record.onclick;
      }
      set onclick(fn: (() => void) | null) {
        this.#record.onclick = fn;
      }
      close() {
        this.#record.closed = true;
      }
    }
    Object.defineProperty(window, 'Notification', { value: FakeNotification, configurable: true });
    Object.assign(window, { __fakeNotifications: created });
  });

  let socket!: WebSocketRoute;
  let seq = 700;
  let items: AutonomousItem[] = [];
  let savedSettings: Extract<Command, { type: 'save_settings' }> | null = null;

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items) };
      }
      if (command.type === 'save_settings') {
        savedSettings = command;
        return { type: 'ok', correlation: 0 };
      }
      if (command.type === 'act_on_autonomous_item') {
        items = items.map((item) => (item.id === command.id ? { ...item, unread: false } : item));
        return { type: 'autonomous_item_updated', item: items[0], started_task_id: null };
      }
    },
  });

  // Open Settings -> Autonomous section.
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Autonomous' }).click();

  await expect(page.locator('[data-notification-status="default"]')).toBeVisible();
  await page.getByRole('button', { name: 'Enable', exact: true }).click();
  await expect(page.locator('[data-notification-status="granted"]')).toBeVisible();

  // Validate malformed webhook URL blocks save, then valid URL saves cleanly.
  const webhookInput = page.locator('#autonomous-webhook-url');
  await webhookInput.fill('ftp://not-http.example/hook');
  await expect(webhookInput).toHaveAttribute('aria-invalid', 'true');
  await expect(page.locator('.webhook-error')).toContainText('http:// or https://');

  await webhookInput.fill('https://api.day.app/demo-bark-key');
  await expect(webhookInput).not.toHaveAttribute('aria-invalid', 'true');
  await page.getByRole('button', { name: 'Save Settings' }).click();
  await expect.poll(() => savedSettings?.autonomous.notification_webhook_url).toBe('https://api.day.app/demo-bark-key');

  // Fire an autonomous alert while on Settings and click the OS Notification to open the card.
  const item = makeItem({ id: 'notif-click-1', title: 'Background refactor done', kind: 'done' });
  items = [item];
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-notif-1',
    kind: 'autonomous_item_ready',
    payload: {
      item_id: item.id,
      kind: item.kind,
      title: item.title,
      summary: item.summary,
    },
  });

  await expect.poll(async () => page.evaluate(() => (window as unknown as { __fakeNotifications: Array<{ title: string }> }).__fakeNotifications.length)).toBe(1);
  await page.evaluate(() => {
    const list = (window as unknown as { __fakeNotifications: Array<{ onclick: (() => void) | null }> }).__fakeNotifications;
    list[0]?.onclick?.();
  });

  await expect(page.getByRole('dialog', { name: 'Background refactor done' })).toBeVisible();
});

test('serves lightweight PWA manifest and service worker assets', async ({ request }) => {
  const manifestResp = await request.get('/manifest.json');
  expect(manifestResp.ok()).toBeTruthy();
  const manifest = await manifestResp.json();
  expect(manifest.name).toBe('Polaris');
  expect(manifest.display).toBe('standalone');

  const swResp = await request.get('/sw.js');
  expect(swResp.ok()).toBeTruthy();
  const swText = await swResp.text();
  expect(swText).toContain('notificationclick');
  expect(swText).toContain('polaris-open-autonomous-item');
});

test('reconnects webrtc-direct transport after foreground health check closes dead channel and surfaces offline catch-up banner', async ({ page }) => {
  const settings = fixtureSettings();
  settings.tuning.reconnect_delay_ms = 60;
  settings.tuning.reconnect_cap_ms = 120;
  const offlineItems = [
    makeItem({ id: 'rtc-offline-1', title: 'WebRTC offline preview 1', summary: 'Produced while mobile browser slept.' }),
    makeItem({ id: 'rtc-offline-2', title: 'WebRTC offline done 2', kind: 'done', summary: 'Completed while away.' }),
  ];

  await page.addInitScript(
    ({ baseSettings, initialSnapshot, reconnectSnapshot }) => {
      const state = {
        connects: 0,
        degraded: false,
        snapshot: initialSnapshot,
      };
      Object.assign(window, {
        __rtcTestState: state,
        __setRtcOfflineItems: () => {
          state.snapshot = reconnectSnapshot;
        },
        __markRtcDegraded: () => {
          state.degraded = true;
        },
      });

      const pluginSource = `
        export default {
          id: "webrtc-direct",
          packageId: "webrtc-remote-connection",
          label: "Cross-Device Access",
          matches: (url) => url.pathname.endsWith("/p2p"),
          async connect() {
            const state = window.__rtcTestState;
            state.connects += 1;
            state.degraded = false;
            const wire = new EventTarget();
            let closed = false;
            const listeners = new AbortController();
            const emitClose = () => {
              if (closed) return;
              closed = true;
              listeners.abort();
              wire.dispatchEvent(new Event("close"));
            };
            document.addEventListener("visibilitychange", () => {
              if (document.visibilityState === "visible" && state.degraded) {
                emitClose();
              }
            }, { signal: listeners.signal });
            wire.close = () => {
              closed = true;
              listeners.abort();
            };
            wire.send = (raw) => {
              if (closed || state.degraded) return;
              const req = JSON.parse(raw);
              const cmd = req.payload;
              let payload;
              if (cmd.type === "hello") {
                payload = { type: "hello_accepted", server_version: "fixture", server_id: "rtc-layout" };
              } else if (cmd.type === "list_tasks") {
                payload = {
                  type: "task_list",
                  tasks: [{
                    id: "rtc-task-0", owner: null, temporary: false, archived_at: null, unread: null,
                    status: "running", title: null, goal_text: "RTC remote task",
                    workspace: "/workspace/layout", updated_at: "2026-12-18T01:00:00Z",
                  }],
                };
              } else if (cmd.type === "get_settings") {
                payload = { type: "settings", settings: ${JSON.stringify(baseSettings)} };
              } else if (cmd.type === "list_plugins") {
                payload = { type: "plugin_list", plugins: [] };
              } else if (cmd.type === "list_providers") {
                payload = { type: "provider_list", pending_login: null, protocols: [], providers: [] };
              } else if (cmd.type === "get_autonomous_snapshot") {
                payload = { type: "autonomous_snapshot", snapshot: state.snapshot };
              } else if (cmd.type === "subscribe_task") {
                payload = {
                  type: "task_snapshot", title: null, task_id: cmd.task_id, recent_events: [], models: [],
                  agents: [], messages: [], use_memory: true, initial_images: [], can_resume: false,
                  decisions: [], status: "running", goal_text: "RTC remote task",
                  progress: {
                    steps: 1, tokens_used: 100, wall_clock_secs: 5, pct_used: 0,
                    recorded_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
                    subtree_usage: { metered_events: 0, input_tokens: 0, output_tokens: 0, cached_input_tokens: 0, input_tokens_without_cache_breakdown: 0 },
                  },
                };
              } else {
                payload = { type: "ok", correlation: req.seq };
              }
              queueMicrotask(() => {
                if (!closed) {
                  wire.dispatchEvent(new MessageEvent("message", {
                    data: JSON.stringify({ seq: req.seq, correlation: req.seq, payload }),
                  }));
                }
              });
            };
            return wire;
          },
        };
      `;

      localStorage.setItem('polaris.transport-plugins', JSON.stringify([pluginSource]));
      localStorage.setItem('polaris.profiles', JSON.stringify([{
        id: 'rtc-profile',
        label: 'Remote WebRTC',
        url: 'wss://signal.invalid/p2p',
        ws: 'wss://signal.invalid/p2p',
        token: 'rtc-fixture-token',
        transport: 'webrtc-direct',
      }]));
    },
    {
      baseSettings: settings,
      initialSnapshot: makeSnapshot([]),
      reconnectSnapshot: makeSnapshot(offlineItems),
    },
  );

  await page.goto('/');
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: 'RTC remote task' }).click();
  await expect(page.locator('#chat-message-goal')).toBeVisible();
  await expect.poll(() => page.evaluate(() => (window as unknown as { __rtcTestState: { connects: number } }).__rtcTestState.connects)).toBe(1);

  // Simulate background sleep where WebRTC peer dies and 2 items are produced while away,
  // then return to foreground (firing App.svelte visibilitychange before the wire's listener).
  await page.evaluate(() => {
    const w = window as unknown as { __setRtcOfflineItems: () => void; __markRtcDegraded: () => void };
    w.__setRtcOfflineItems();
    w.__markRtcDegraded();
    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
  });

  await expect.poll(() => page.evaluate(() => (window as unknown as { __rtcTestState: { connects: number } }).__rtcTestState.connects)).toBe(2);
  const catchup = page.locator('[data-alert-kind="catchup"]');
  await expect(catchup).toBeVisible();
  await expect(catchup).toContainText('2 new autonomous updates while away');
  await expect(catchup).toContainText('WebRTC offline preview 1');
  await expect(page.locator('.new-task-cta [data-autonomous-unread-badge]')).toHaveText('2');
  await expect(page).toHaveTitle('(2) Polaris');
});

test('superseded card update removes Launchpad item and clears its active alert banner without dismiss feedback', async ({ page }) => {
  let socket!: WebSocketRoute;
  let seq = 900;
  const now = new Date().toISOString();
  const staleItem: AutonomousItem = {
    id: 'item-superseded-live-1',
    kind: 'preview',
    status: 'active',
    workspace: '/repo/polaris',
    title: 'Obsolete preview card',
    summary: 'Waiting before mainline landed',
    quick_replies: ['Accept', 'Dismiss'],
    unread: true,
    created_at: now,
    updated_at: now,
  };
  let items: AutonomousItem[] = [staleItem];

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command) {
      if (command.type === 'get_autonomous_snapshot') {
        return { type: 'autonomous_snapshot', snapshot: makeSnapshot(items) };
      }
    },
  });

  // Launchpad shows the active preview bubble initially.
  await expect(page.getByText('Obsolete preview card')).toBeVisible();

  // Server pushes a controlled `superseded` update followed by `autonomous_changed`.
  const supersededItem: AutonomousItem = {
    ...staleItem,
    status: 'superseded',
    unread: false,
    resolution: {
      reason: 'Already landed on mainline',
      evidence: 'Verified commit on main',
      commit_sha: 'abcdef1',
      resolved_at: now,
    },
    updated_at: now,
  };
  items = [];
  socket.send(
    JSON.stringify({
      seq: seq++,
      correlation: null,
      payload: { type: 'autonomous_item_updated', item: supersededItem },
    }),
  );
  socket.send(
    JSON.stringify({
      seq: seq++,
      correlation: null,
      payload: { type: 'autonomous_changed' },
    }),
  );

  // Card disappears immediately from Launchpad and unread title clears.
  await expect(page.getByText('Obsolete preview card')).toHaveCount(0);
  await expect(page).toHaveTitle('Polaris');
});
