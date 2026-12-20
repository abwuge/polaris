import { expect, test } from '@playwright/test';
import type {
  BehaviorProfileSnapshot,
  CalibrationRevision,
} from '../src/lib/protocol/generated';
import { fixtureSettings, openFixtureApp } from './app-fixture';
import { expectNoHorizontalOverflow } from './layout';

test('model behavior profiles render metrics, apply calibration and roll back cleanly', async ({ page }) => {
  let settings = fixtureSettings();
  let snapshot: BehaviorProfileSnapshot = {
    generated_at: '2026-12-20T06:00:00Z',
    profiles: [
      {
        scope: { model: 'llama3:latest', role: 'executor', transport: 'json' },
        profile: 'local',
        metrics: {
          sample_tasks: 4,
          turns: 16,
          format_repairs: 4,
          format_failure_rate: 0.25,
          repetitions: 1,
          repetition_rate: 0.063,
          replace_calls: 6,
          replace_conflicts: 2,
          replace_size_conflicts: 0,
          replace_conflict_rate: 0.333,
          qa_reviews: 4,
          qa_reworks: 1,
          qa_rework_rate: 0.25,
          compactions: 1,
        },
        effective_knobs: {
          format_repairs: 5,
          replace_kib: 32,
          compact_at_pct: 80,
          review_receipt_kib: 32,
        },
        health: 'degraded',
      },
    ],
    recommendations: [
      {
        id: 'rec-local-1',
        scope: { model: 'llama3:latest', role: 'executor', transport: 'json' },
        reason_code: 'high_format_failure',
        summary: 'Format failures are elevated (25% over 16 turns); raise format_repairs to 7.',
        current_knobs: {
          format_repairs: 5,
          replace_kib: 32,
          compact_at_pct: 80,
          review_receipt_kib: 32,
        },
        proposed_overrides: { format_repairs: 7 },
        proposed_knobs: {
          format_repairs: 7,
          replace_kib: 32,
          compact_at_pct: 80,
          review_receipt_kib: 32,
        },
        confidence: 0.82,
      },
    ],
    revisions: [],
  };

  const applied: unknown[] = [];
  const rolledBack: string[] = [];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'get_model_behavior_profiles') {
        return { type: 'model_behavior_profiles', snapshot };
      }
      if (command.type === 'apply_profile_calibration') {
        applied.push(command);
        const key = `${command.scope.model}::${command.scope.role}::${command.scope.transport}`;
        settings = {
          ...settings,
          execution_overrides: { ...settings.execution_overrides, [key]: command.overrides },
        };
        const revision: CalibrationRevision = {
          id: 'rev-1',
          version: 1,
          scope: command.scope,
          applied_overrides: command.overrides,
          baseline_metrics: snapshot.profiles[0].metrics,
          status: 'active',
          reason: command.reason,
          created_at: '2026-12-20T06:01:00Z',
        };
        snapshot = {
          ...snapshot,
          profiles: snapshot.profiles.map((p) => ({
            ...p,
            effective_knobs: { ...p.effective_knobs, format_repairs: 7 },
            active_override: command.overrides,
            active_revision_id: revision.id,
          })),
          recommendations: [],
          revisions: [revision],
        };
        return { type: 'profile_calibration_updated', revision, snapshot };
      }
      if (command.type === 'rollback_profile_calibration') {
        rolledBack.push(command.revision_id);
        const target = snapshot.revisions.find((r) => r.id === command.revision_id)!;
        const updated: CalibrationRevision = {
          ...target,
          status: 'rolled_back',
          rolled_back_at: '2026-12-20T06:02:00Z',
          rollback_reason: 'Rolled back manually',
        };
        snapshot = {
          ...snapshot,
          profiles: snapshot.profiles.map((p) => ({
            ...p,
            effective_knobs: { ...p.effective_knobs, format_repairs: 5 },
            active_override: undefined,
            active_revision_id: undefined,
          })),
          revisions: [updated],
        };
        return { type: 'profile_calibration_updated', revision: updated, snapshot };
      }
    },
  });

  await page.locator('.footer-settings-btn').click();
  await page.locator('[data-settings-tab="runtime"]').click();

  const panel = page.locator('[data-behavior-profiles]');
  await expect(panel).toBeVisible();
  await panel.locator('summary').click();

  await expect(panel.getByText('llama3:latest').first()).toBeVisible();
  await expect(panel.getByText('25%').first()).toBeVisible();
  await expect(panel.getByText('33.3%')).toBeVisible();
  await expect(panel.locator('[data-calibration-rec="rec-local-1"]')).toBeVisible();
  await expectNoHorizontalOverflow(page);

  await panel.getByRole('button', { name: 'Apply' }).click();
  await expect.poll(() => applied.length).toBe(1);
  await expect(panel.locator('[data-calibration-rec]')).toHaveCount(0);
  const revRow = panel.locator('[data-calibration-rev="rev-1"]');
  await expect(revRow).toBeVisible();
  await expect(revRow).toContainText('v1');

  await revRow.getByRole('button', { name: 'Roll back to previous override' }).click();
  await expect.poll(() => rolledBack).toEqual(['rev-1']);
  await expect(revRow).toContainText('Rolled back manually');
  await expect(revRow.getByRole('button', { name: 'Roll back to previous override' })).toHaveCount(0);
});

test('behavior profile load failure does not trigger infinite retry loop and allows manual refresh', async ({ page }) => {
  const settings = fixtureSettings();
  let requests = 0;

  await openFixtureApp(page, {
    command(command, _attempt, _socket, seq) {
      if (command.type === 'get_settings') return { type: 'settings', settings };
      if (command.type === 'get_model_behavior_profiles') {
        requests += 1;
        return { type: 'err', correlation: seq, message: 'telemetry unavailable' };
      }
    },
  });

  await page.locator('.footer-settings-btn').click();
  await page.locator('[data-settings-tab="runtime"]').click();

  const panel = page.locator('[data-behavior-profiles]');
  await panel.locator('summary').click();

  await expect(panel.getByText('telemetry unavailable')).toBeVisible();
  await page.waitForTimeout(300);
  expect(requests).toBe(1);

  await panel.getByRole('button', { name: 'Refresh behavior profiles' }).click();
  await expect.poll(() => requests).toBe(2);
  await page.waitForTimeout(200);
  expect(requests).toBe(2);
});
