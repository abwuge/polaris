import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { Command, ServerEvent } from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp, runningTask } from './app-fixture';

function push(socket: WebSocketRoute, seq: number, payload: ServerEvent) {
  socket.send(JSON.stringify({ seq, correlation: null, payload }));
}

test('shows clickable task completion banner, respects smart focus suppression, and filters autonomous/pending alerts', async ({ page }) => {
  let socket!: WebSocketRoute;
  let seq = 800;

  // Instrument Web Audio oscillator invocations so we can verify optional tones fire or stay silent.
  await page.addInitScript(() => {
    const tones: Array<{ freq: number; type: string }> = [];
    (window as unknown as { __playedTones: typeof tones }).__playedTones = tones;
    class FakeAudioContext {
      state = 'running';
      currentTime = 0;
      destination = {};
      resume() {
        return Promise.resolve();
      }
      createGain() {
        return {
          gain: {
            setValueAtTime() {},
            exponentialRampToValueAtTime() {},
          },
          connect() {},
        };
      }
      createOscillator() {
        const entry = { freq: 0, type: 'sine' };
        return {
          get type() {
            return entry.type;
          },
          set type(val: string) {
            entry.type = val;
          },
          frequency: {
            setValueAtTime(freq: number) {
              entry.freq = freq;
            },
          },
          connect() {},
          start() {
            tones.push({ ...entry });
          },
          stop() {},
        };
      }
    }
    (window as unknown as { AudioContext: typeof FakeAudioContext }).AudioContext = FakeAudioContext;
  });

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
  });

  // 1. While on Launchpad (not viewing the finished task), a completed task triggers banner + chime.
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-task-1',
    kind: 'task_completed',
    payload: {
      task_id: 'task-running',
      status: 'succeeded',
      title: 'Build release artifacts',
      is_autonomous: false,
    },
  });

  const banner = page.locator('[data-alert-kind="task_completed"]');
  await expect(banner).toBeVisible();
  await expect(banner).toHaveAttribute('data-task-status', 'succeeded');
  await expect(banner).toContainText('Build release artifacts');
  const playedAfterSuccess = await page.evaluate(
    () => (window as unknown as { __playedTones: Array<{ freq: number; type: string }> }).__playedTones.length,
  );
  expect(playedAfterSuccess).toBeGreaterThanOrEqual(2);

  // Clicking Open jumps straight to that task and dismisses the banner.
  await banner.getByRole('button', { name: 'Open' }).click();
  await expect(banner).toHaveCount(0);
  await expect(page.locator('#chat-message-goal')).toBeVisible();

  // 2. While actively viewing that same task in foreground, Smart mode suppresses alert & sound.
  const tonesBeforeSameTask = await page.evaluate(
    () => (window as unknown as { __playedTones: unknown[] }).__playedTones.length,
  );
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-task-same',
    kind: 'task_completed',
    payload: {
      task_id: 'task-running',
      status: 'failed',
      title: 'Same active task',
      is_autonomous: false,
    },
  });
  await page.waitForTimeout(150);
  await expect(banner).toHaveCount(0);
  const tonesAfterSameTask = await page.evaluate(
    () => (window as unknown as { __playedTones: unknown[] }).__playedTones.length,
  );
  expect(tonesAfterSameTask).toBe(tonesBeforeSameTask);

  // 3. Autonomous background cycles and non-terminal pending statuses are ignored.
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-auto-ignored',
    kind: 'task_completed',
    payload: {
      task_id: 'task-other',
      status: 'succeeded',
      title: 'Autonomous cycle',
      is_autonomous: true,
    },
  });
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-pending-ignored',
    kind: 'task_completed',
    payload: {
      task_id: 'task-other',
      status: 'pending',
      title: 'Graceful handoff',
      is_autonomous: false,
    },
  });
  await page.waitForTimeout(150);
  await expect(banner).toHaveCount(0);

  // 4. A different task failing while viewing `task-running` shows a failed banner and plays failure tone.
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-task-other-failed',
    kind: 'task_completed',
    payload: {
      task_id: 'task-done',
      status: 'failed',
      title: 'Nightly verification suite',
      is_autonomous: false,
    },
  });
  await expect(banner).toBeVisible();
  await expect(banner).toHaveAttribute('data-task-status', 'failed');
  await expect(banner).toContainText('Nightly verification suite');
  const tonesAfterFail = await page.evaluate(
    () => (window as unknown as { __playedTones: unknown[] }).__playedTones.length,
  );
  expect(tonesAfterFail).toBeGreaterThan(tonesAfterSameTask);
});

test('persists sound/policy settings, routes desktop native IPC with Dock bounce, and saves task_completion_webhook', async ({ page }) => {
  let socket!: WebSocketRoute;
  let seq = 900;
  let savedSettings: Extract<Command, { type: 'save_settings' }> | null = null;

  await page.addInitScript(() => {
    const desktopCalls: Array<Record<string, unknown>> = [];
    const tones: Array<{ freq: number; type: string }> = [];
    (window as unknown as { __desktopNotifyCalls: typeof desktopCalls }).__desktopNotifyCalls = desktopCalls;
    (window as unknown as { __playedTones: typeof tones }).__playedTones = tones;
    window.__POLARIS_BOOTSTRAP__ = {
      id: 'desktop-local',
      label: 'Local',
      url: 'ws://layout-fixture.invalid/ws',
      token: 'desktop-token',
      ws: 'ws://layout-fixture.invalid/ws',
      transport: 'websocket',
    };
    window.__POLARIS_DESKTOP_NOTIFY__ = (payload) => {
      desktopCalls.push(payload as unknown as Record<string, unknown>);
    };
    class FakeAudioContext {
      state = 'running';
      currentTime = 0;
      destination = {};
      resume() {
        return Promise.resolve();
      }
      createGain() {
        return {
          gain: { setValueAtTime() {}, exponentialRampToValueAtTime() {} },
          connect() {},
        };
      }
      createOscillator() {
        const entry = { freq: 0, type: 'sine' };
        return {
          get type() { return entry.type; },
          set type(val: string) { entry.type = val; },
          frequency: { setValueAtTime(freq: number) { entry.freq = freq; } },
          connect() {},
          start() { tones.push({ ...entry }); },
          stop() {},
        };
      }
    }
    (window as unknown as { AudioContext: typeof FakeAudioContext }).AudioContext = FakeAudioContext;
  });

  await openFixtureApp(page, {
    connect(ws) {
      socket = ws;
    },
    command(command: Command, _attempt, _socket, reqSeq) {
      if (command.type === 'save_settings') {
        savedSettings = command;
        return { type: 'ok', correlation: reqSeq };
      }
      if (command.type === 'get_settings') {
        return { type: 'settings', settings: fixtureSettings() };
      }
    },
  });

  // Open Settings -> Execution to configure Task notifications.
  await page.getByRole('button', { name: 'Settings' }).click();
  await page.locator('[data-settings-tab="execution"]').click();

  const card = page.getByRole('region', { name: 'Task notifications' });
  await expect(card).toBeVisible();
  await expect(card.getByRole('switch', { name: 'Bounce Dock icon' })).toBeChecked();

  // Switch trigger policy to Always and sound to Off (mute).
  await card.getByRole('radio', { name: 'Always' }).click();
  await card.getByRole('radio', { name: 'Off' }).click();
  await expect(card.getByLabel('Volume')).toHaveCount(0);

  // Switch to Autonomous tab and enable task_completion_webhook with a valid URL.
  await page.locator('[data-settings-tab="autonomous"]').click();
  const webhookSwitch = page.getByRole('switch', { name: 'Forward task completions' });
  await expect(webhookSwitch).toBeDisabled();
  await page.locator('#autonomous-webhook-url').fill('https://api.day.app/test-key');
  await expect(webhookSwitch).toBeEnabled();
  await webhookSwitch.click();
  await page.getByRole('button', { name: 'Save' }).click();

  await expect.poll(() => savedSettings).not.toBeNull();
  expect(savedSettings!.autonomous.task_completion_webhook).toBe(true);
  expect(savedSettings!.autonomous.notification_webhook_url).toBe('https://api.day.app/test-key');

  // Return to task view; because policy=Always and sound=Off, desktop IPC fires with bounceDock=true and 0 tones play.
  await page.getByRole('button', { name: 'Back' }).click();
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();
  await expect(page.locator('#chat-message-goal')).toBeVisible();

  const tonesBefore = await page.evaluate(
    () => (window as unknown as { __playedTones: unknown[] }).__playedTones.length,
  );
  push(socket, seq++, {
    type: 'alert',
    alert_id: 'alert-desktop-1',
    kind: 'task_completed',
    payload: {
      task_id: 'layout-task-0',
      status: 'succeeded',
      title: 'Desktop bounce verification',
      is_autonomous: false,
    },
  });

  const desktopCalls = await page.evaluate(
    () => (window as unknown as { __desktopNotifyCalls: Array<Record<string, unknown>> }).__desktopNotifyCalls,
  );
  expect(desktopCalls).toHaveLength(1);
  expect(desktopCalls[0]).toMatchObject({
    body: 'Desktop bounce verification',
    taskId: 'layout-task-0',
    bounceDock: true,
  });
  const tonesAfter = await page.evaluate(
    () => (window as unknown as { __playedTones: unknown[] }).__playedTones.length,
  );
  expect(tonesAfter).toBe(tonesBefore);

  // Clicking a native desktop notification routes straight to the referenced task.
  await page.locator('.new-task-cta').click();
  await expect(page.locator('#chat-message-goal')).toHaveCount(0);
  await page.evaluate(() => {
    window.dispatchEvent(
      new CustomEvent('polaris-desktop-notification-click', { detail: { taskId: 'layout-task-0' } }),
    );
  });
  await expect(page.locator('#chat-message-goal')).toBeVisible();
});
