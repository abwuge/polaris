import { expect, test, type WebSocketRoute } from '@playwright/test';
import type { AgentNode, ArtifactRef, ChatMessage, ServerEvent } from '../src/lib/protocol/generated';
import { openFixtureApp, runningTask } from './app-fixture';

const taskId = 'layout-task-0';
const root: AgentNode = {
  id: 'root',
  task_id: taskId,
  parent_id: null,
  role: 'assistant',
  model_binding: null,
  title: 'Task Assistant',
  instruction: 'Deliver verified report',
  verification: null,
  status: 'running',
  result: '',
};
const usage = {
  metered_events: 0,
  input_tokens: 0,
  output_tokens: 0,
  cached_input_tokens: 0,
  input_tokens_without_cache_breakdown: 0,
};

const artifactV1: ArtifactRef = {
  id: 'art-v1',
  name: 'report.txt',
  mime: 'text/plain',
  size_bytes: 13,
  sha256: '1111111111111111111111111111111111111111111111111111111111111111',
};

const artifactV2: ArtifactRef = {
  id: 'art-v2',
  name: 'report.txt',
  mime: 'text/plain',
  size_bytes: 16,
  sha256: '2222222222222222222222222222222222222222222222222222222222222222',
};

test('shows reviewing badge with viewable attachment during QA and transitions to superseded on follow-up correction', async ({
  page,
}) => {
  let ws: WebSocketRoute | undefined;
  const firstMessage: ChatMessage = {
    id: 'msg-preview-1',
    seq: 1,
    task_id: taskId,
    timestamp: '2026-12-19T05:00:00Z',
    sender: { type: 'role', role: root.id },
    recipients: [],
    kind: 'reply',
    content: 'Initial report with full summary.',
    reply_to: null,
    quote: null,
    private: false,
    artifacts: [artifactV1],
    review_status: 'reviewing',
    deliveries: [],
  };

  await openFixtureApp(page, {
    command(command, _attempt, socket) {
      if (command.type === 'subscribe_task') {
        ws = socket;
        return {
          type: 'task_snapshot',
          title: 'Report delivery',
          task_id: taskId,
          recent_events: [],
          models: [],
          messages: [firstMessage],
          agents: [root],
          use_memory: true,
          initial_images: [],
          can_resume: false,
          decisions: [],
          status: 'running',
          goal_text: runningTask,
          progress: {
            steps: 2,
            tokens_used: 240,
            wall_clock_secs: 12,
            pct_used: 0,
            recorded_usage: usage,
            subtree_usage: usage,
          },
        };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: taskId, messages: [firstMessage] };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: runningTask }).click();

  const firstRow = page.locator('#chat-message-msg-preview-1');
  await expect(firstRow).toBeVisible();
  await expect(firstRow.locator('[data-review-status="reviewing"]')).toHaveText('Reviewing');
  await expect(firstRow).toContainText('report.txt');

  // QA rejects -> preview transitions to needs_revision, then correction supersedes it.
  let frameSeq = 100;
  const push = (payload: ServerEvent) =>
    ws?.send(JSON.stringify({ seq: ++frameSeq, correlation: null, payload }));
  push({
    type: 'task_chat',
    task_id: taskId,
    messages: [{ ...firstMessage, review_status: 'needs_revision' }],
  });
  await expect(firstRow.locator('[data-review-status="needs_revision"]')).toHaveText(
    'Needs revision',
  );

  const correctionMessage: ChatMessage = {
    id: 'msg-correction-2',
    seq: 2,
    task_id: taskId,
    timestamp: '2026-12-19T05:00:30Z',
    sender: { type: 'role', role: root.id },
    recipients: [],
    kind: 'delivery',
    content: 'Added missing units in report.txt; other conclusions remain unchanged.',
    reply_to: null,
    quote: null,
    private: false,
    artifacts: [artifactV2],
    deliveries: [],
  };
  push({
    type: 'task_chat',
    task_id: taskId,
    messages: [{ ...firstMessage, review_status: 'superseded' }, correctionMessage],
  });

  await expect(firstRow.locator('[data-review-status="superseded"]')).toHaveText('Superseded');
  await expect(firstRow).toHaveClass(/is-superseded/);

  const secondRow = page.locator('#chat-message-msg-correction-2');
  await expect(secondRow).toBeVisible();
  await expect(secondRow.locator('[data-review-status]')).toHaveCount(0);
  await expect(secondRow.locator('.delivery-mark')).toBeVisible();
  await expect(secondRow).toContainText('report.txt');
});
