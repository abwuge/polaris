import { expect, test } from '@playwright/test';
import type { ChatMessage, Command, TaskRow } from '../src/lib/protocol/generated';
import { openFixtureApp, respond } from './app-fixture';

function makeTask(id: string, title: string, goal = title): TaskRow {
  return {
    id,
    owner: null,
    temporary: false,
    archived_at: null,
    unread: null,
    title,
    goal_text: goal,
    status: 'succeeded',
    workspace: '/workspace/layout',
    updated_at: '2026-12-12T12:00:00Z',
  };
}

function makeSnapshot(id: string, title: string, goal: string, messages: ChatMessage[] = []) {
  const base = respond({ type: 'subscribe_task', task_id: id }, 0);
  if (base.type !== 'task_snapshot') throw new Error('expected task snapshot');
  return { ...base, task_id: id, title, goal_text: goal, messages };
}

test('copies a conversation link as both plain URL and HTML title hyperlink and opens its task after browser reload', async ({ page, context, browserName }) => {
  const id = '550e8400-e29b-41d4-a716-446655440000';
  const title = 'Linked <conversation> & "notes"';
  const snapshots: string[] = [];
  // WebKit grants writes on a user click and only exposes the read permission.
  await context.grantPermissions(browserName === 'webkit' ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [makeTask(id, title)] };
      }
      if (command.type === 'subscribe_task') {
        snapshots.push(command.task_id);
        return makeSnapshot(command.task_id, title, title);
      }
    },
  });

  const recentRow = page.locator('[data-section="recent"] .task-row');
  await recentRow.hover();
  await recentRow.getByRole('button', { name: 'Conversation actions: ' + title }).click();
  await page.getByRole('menuitem', { name: 'Copy Link' }).click();
  await expect(page.getByRole('status')).toContainText('Conversation link copied');

  const expectedUrl = new URL('/#conversation/' + id, page.url()).href;
  const copied = await page.evaluate(async () => {
    const plain = await navigator.clipboard.readText();
    let html = '';
    if (navigator.clipboard.read) {
      const items = await navigator.clipboard.read();
      for (const item of items) {
        if (item.types.includes('text/html')) {
          html = await (await item.getType('text/html')).text();
          break;
        }
      }
    }
    return { plain, html };
  });
  expect(copied.plain).toBe(expectedUrl);
  const parsedLink = await page.evaluate((html) => {
    const doc = new DOMParser().parseFromString(html, 'text/html');
    const anchors = Array.from(doc.body.querySelectorAll('a'));
    return {
      count: anchors.length,
      href: anchors[0]?.getAttribute('href') ?? null,
      text: anchors[0]?.textContent ?? null,
      childElements: anchors[0]?.children.length ?? -1,
    };
  }, copied.html);
  expect(parsedLink).toEqual({
    count: 1,
    href: expectedUrl,
    text: title,
    childElements: 0,
  });

  await page.goto(copied.plain);
  await expect(page.getByRole('heading', { name: title })).toBeVisible();
  await page.reload();
  await expect(page.getByRole('heading', { name: title })).toBeVisible();
  expect(snapshots).toEqual([id, id]);
});

test('displays pasted conversation links as titled hyperlinks in composers, sent user messages, quotes, and assistant replies', async ({ page, context, browserName }) => {
  const hostId = '11111111-2222-4333-8444-555555555555';
  const targetId = '3e5e340a-4104-40bf-b9b3-3392dd07ebbd';
  const hostTitle = '排查当前问题';
  const targetTitle = '排查自主协作触发与门禁机制';
  const desktopUrl = 'polaris://conversation/' + targetId;
  const captured: Extract<Command, { type: 'send_message' }>[] = [];
  const messages: ChatMessage[] = [];
  const opened: string[] = [];

  await context.grantPermissions(browserName === 'webkit' ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return {
          type: 'task_list',
          tasks: [makeTask(hostId, hostTitle), makeTask(targetId, targetTitle)],
        };
      }
      if (command.type === 'subscribe_task') {
        opened.push(command.task_id);
        if (command.task_id === hostId) {
          return makeSnapshot(hostId, hostTitle, `谁把${desktopUrl}暂停掉的？`, messages);
        }
        return makeSnapshot(targetId, targetTitle, targetTitle, []);
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: command.task_id, messages: command.task_id === hostId ? messages : [] };
      }
      if (command.type === 'send_message') {
        captured.push(command);
        messages.push({
          id: command.message_id,
          seq: messages.length + 1,
          task_id: hostId,
          timestamp: '2026-12-14T11:00:00Z',
          sender: { type: 'user' },
          kind: 'message',
          content: command.content,
          recipients: [],
          reply_to: null,
          quote: command.quote ?? null,
          private: false,
          deliveries: [],
        });
        if (captured.length === 1) {
          const webUrl = new URL('/#conversation/' + targetId, page.url()).href;
          messages.push({
            id: 'assistant-reply-1',
            seq: messages.length + 1,
            task_id: hostId,
            timestamp: '2026-12-14T11:00:05Z',
            sender: { type: 'role', role: 'assistant' },
            kind: 'message',
            content: [
              `已核对${desktopUrl}和 ${webUrl}，另见 [自定义标签](${desktopUrl})。`,
              `无效链接不解析：${desktopUrl}?token=secret 与 x${desktopUrl}`,
            ].join('\n\n'),
            recipients: [],
            reply_to: command.message_id,
            quote: null,
            private: false,
            deliveries: [],
          });
        }
        return { type: 'ok', correlation: 0 };
      }
    },
  });

  // 1. New task composer shows a clickable title hyperlink chip immediately on paste,
  // including recovering the URL when pasting a copied rich HTML hyperlink.
  const goalInput = page.getByRole('textbox', { name: 'Task goal' });
  await goalInput.evaluate((element, { url, title }) => {
    const clipboard = new DataTransfer();
    clipboard.setData('text/plain', title);
    clipboard.setData('text/html', `<a href="${url}">${title}</a>`);
    element.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard, bubbles: true, cancelable: true }));
  }, { url: desktopUrl, title: targetTitle });
  await expect(goalInput).toHaveValue(desktopUrl);
  const launchChip = page.locator('.draft-links a', { hasText: targetTitle });
  await expect(launchChip).toHaveAttribute('href', desktopUrl);

  // 2. Open the host conversation: initial goal without spaces around the link renders as a title hyperlink.
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: hostTitle }).click();
  const goalBody = page.locator('#chat-message-goal .user-markdown');
  await expect(goalBody).toHaveText(`谁把${targetTitle}暂停掉的？`);
  const goalLink = goalBody.getByRole('link', { name: targetTitle, exact: true });
  await expect(goalLink).toHaveAttribute('href', desktopUrl);

  // 3. Chat composer shows a clickable title hyperlink chip immediately when pasting a link,
  // and sends the original source while rendering the title hyperlink inline.
  const composer = page.getByRole('textbox', { name: 'Chat message' });
  const msgText = `请看${desktopUrl}以及 \`${desktopUrl}\` 里的细节`;
  await composer.fill(msgText);
  await expect(page.locator('.chat-composer .draft-links a', { hasText: targetTitle })).toHaveAttribute('href', desktopUrl);
  await composer.press('Enter');
  await expect.poll(() => captured.length).toBe(1);
  expect(captured[0].content).toBe(msgText);

  const userRow = page.locator('#chat-message-' + captured[0].message_id);
  const userBody = userRow.locator('.user-markdown');
  await expect(userBody).toHaveText(`请看${targetTitle}以及 ${desktopUrl} 里的细节`);
  await expect(userBody.locator('code')).toHaveText([desktopUrl]);
  const userLink = userBody.getByRole('link', { name: targetTitle, exact: true });
  await expect(userLink).toHaveAttribute('href', desktopUrl);

  // 4. Quoting across the rendered title hyperlink preserves the raw conversation URL in protocol payload,
  // while displaying the human-readable title in the quote preview.
  await userBody.evaluate((element) => {
    const linkEl = element.querySelector('a')!;
    const range = document.createRange();
    range.selectNodeContents(linkEl);
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    selection.addRange(range);
  });
  await userRow.dispatchEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 200, clientY: 200 });
  await page.getByRole('menu', { name: 'Message actions' }).getByRole('menuitem', { name: 'Quote selection' }).click();
  await expect(page.locator('[aria-label="Pending quote"] blockquote')).toHaveText(targetTitle);
  await composer.fill('核对这一条');
  await composer.press('Enter');
  await expect.poll(() => captured.length).toBe(2);
  expect(captured[1].quote).toEqual({
    source: { type: 'message', message_id: captured[0].message_id },
    text: desktopUrl,
  });
  await expect(page.locator('#chat-message-' + captured[1].message_id + ' .message-quote')).toHaveText(targetTitle);

  // 5. Assistant document Markdown also renders bare desktop/web links as title hyperlinks,
  // preserves custom Markdown link labels, and keeps malformed links inert.
  const assistantBody = page.locator('#chat-message-assistant-reply-1 .markdown');
  const assistantLinks = assistantBody.locator('a');
  await expect(assistantLinks).toHaveCount(3);
  await expect(assistantLinks.nth(0)).toHaveText(targetTitle);
  await expect(assistantLinks.nth(0)).toHaveAttribute('href', desktopUrl);
  await expect(assistantLinks.nth(1)).toHaveText(targetTitle);
  await expect(assistantLinks.nth(2)).toHaveText('自定义标签');
  await expect(assistantLinks.nth(2)).toHaveAttribute('href', desktopUrl);

  // 6. Clicking the rendered title hyperlink navigates to the target conversation.
  await userLink.click();
  await expect.poll(() => opened).toEqual([hostId, targetId]);
  await expect(page.getByRole('heading', { name: targetTitle })).toBeVisible();
});

test('fallback execCommand copy still writes both plain URL and HTML title hyperlink when navigator.clipboard.write is unavailable', async ({ page, context, browserName }) => {
  const id = '550e8400-e29b-41d4-a716-446655440000';
  const title = 'Desktop fallback link';
  await context.grantPermissions(browserName === 'webkit' ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [makeTask(id, title)] };
      }
      if (command.type === 'subscribe_task') {
        return makeSnapshot(command.task_id, title, title);
      }
    },
  });

  await page.evaluate(() => {
    Object.defineProperty(navigator.clipboard, 'write', {
      configurable: true,
      value: () => Promise.reject(new DOMException('Unavailable', 'NotAllowedError')),
    });
  });

  const recentRow = page.locator('[data-section="recent"] .task-row');
  await recentRow.hover();
  await recentRow.getByRole('button', { name: 'Conversation actions: ' + title }).click();
  await page.getByRole('menuitem', { name: 'Copy Link' }).click();
  await expect(page.getByRole('status')).toContainText('Conversation link copied');

  const expectedUrl = new URL('/#conversation/' + id, page.url()).href;
  const copied = await page.evaluate(async () => {
    const plain = await navigator.clipboard.readText();
    let html = '';
    if (navigator.clipboard.read) {
      const items = await navigator.clipboard.read();
      for (const item of items) {
        if (item.types.includes('text/html')) {
          html = await (await item.getType('text/html')).text();
          break;
        }
      }
    }
    return { plain, html };
  });
  expect(copied.plain).toBe(expectedUrl);
  expect(copied.html).toContain(`href="${expectedUrl}"`);
  expect(copied.html).toContain(`>${title}</a>`);
});

test('titleizes backticked conversation links, task UUIDs/unique short prefixes, and renders copyable Git commit badges while skipping fenced blocks', async ({ page, context, browserName }) => {
  const hostId = '11111111-2222-4333-8444-555555555555';
  const targetAId = '3420c3f0-d40f-407c-9b82-96214db90cbc';
  const targetBId = 'e1d635a6-9570-4684-97dd-b8783e597bc9';
  const dupPrefix1 = 'abcd1234-1111-4111-8111-111111111111';
  const dupPrefix2 = 'abcd1234-2222-4222-8222-222222222222';
  const targetATitle = '排查「最新消息」按钮点击避让原因';
  const targetBTitle = '对话链接粘贴后显示为标题超链接';
  const workspace = '/workspace/polaris-demo';

  const commit1Full = '5dfc9b468f10edf1aa75a7d29144f3ad43825974';
  const commit1Short = '5dfc9b4';
  const commit1Subject = '排查「最新消息」按钮点击避让原因';
  const commit2Full = 'eea64a749d6f35414e531672c6a7644154c0fa72';
  const commit2Short = 'eea64a7';
  const commit2Subject = 'feat(ui): add floating Quote + Copy selection toolbar';

  const opened: string[] = [];
  const gitQueries: { workspace: string; hashes: string[] }[] = [];

  const assistantContent = [
    `已完成任务（\`3420c3f0\` → \`${commit1Short}\`、${targetBId} → ${commit2Full}），详见 \`polaris://conversation/${targetAId}\`。`,
    `歧义短前缀 abcd1234、未知哈希 \`dead1234\`、纯字母词 \`deadbeef\`、命令 \`git show ${commit2Short}\`、色值 #${commit1Short} 与范围 ${commit1Short}..${commit2Short} 保持原样。`,
    '',
    '```sh',
    `git show ${commit1Short}`,
    `echo 3420c3f0 polaris://conversation/${targetAId}`,
    '```',
  ].join('\n\n');

  const messages: ChatMessage[] = [
    {
      id: 'assistant-entity-msg',
      seq: 1,
      task_id: hostId,
      timestamp: '2026-12-19T14:55:00Z',
      sender: { type: 'role', role: 'assistant' },
      kind: 'message',
      content: assistantContent,
      recipients: [],
      reply_to: null,
      quote: null,
      private: false,
      deliveries: [],
    },
  ];

  await context.grantPermissions(browserName === 'webkit' ? ['clipboard-read'] : ['clipboard-read', 'clipboard-write']);
  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return {
          type: 'task_list',
          tasks: [
            { ...makeTask(hostId, '主任务'), workspace },
            { ...makeTask(targetAId, targetATitle), workspace },
            { ...makeTask(targetBId, targetBTitle), workspace },
            { ...makeTask(dupPrefix1, '重名前缀任务 A'), workspace },
            { ...makeTask(dupPrefix2, '重名前缀任务 B'), workspace },
          ],
        };
      }
      if (command.type === 'subscribe_task') {
        opened.push(command.task_id);
        if (command.task_id === hostId) {
          return makeSnapshot(hostId, '主任务', '主任务', messages);
        }
        return makeSnapshot(command.task_id, targetATitle, targetATitle, []);
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: command.task_id, messages: command.task_id === hostId ? messages : [] };
      }
      if (command.type === 'resolve_git_commits') {
        gitQueries.push({ workspace: command.workspace, hashes: command.hashes });
        const commits: Record<string, { hash: string; short_hash: string; subject: string }> = {};
        if (command.hashes.includes(commit1Short)) {
          commits[commit1Short] = { hash: commit1Full, short_hash: commit1Short, subject: commit1Subject };
        }
        if (command.hashes.includes(commit2Full)) {
          commits[commit2Full] = { hash: commit2Full, short_hash: commit2Short, subject: commit2Subject };
        }
        return { type: 'git_commits_resolved', workspace: command.workspace, commits };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: '主任务' }).click();
  const assistantRow = page.locator('#chat-message-assistant-entity-msg');

  // 1. Batched Git commit resolution fires once for the active task's workspace.
  await expect.poll(() => gitQueries.length).toBe(1);
  expect(gitQueries[0].workspace).toBe(workspace);
  expect(gitQueries[0].hashes).toEqual(expect.arrayContaining([commit1Short, commit2Full, 'dead1234']));
  // Task short prefix, full UUID, and all-letter words are not sent as Git commits.
  expect(gitQueries[0].hashes).not.toContain('3420c3f0');
  expect(gitQueries[0].hashes).not.toContain(targetBId);
  expect(gitQueries[0].hashes).not.toContain('deadbeef');

  // 2. Backticked link, unique 8-char task prefix, and full task UUID render as clickable title chips.
  const convChips = assistantRow.locator('a.entity-chip-conv');
  await expect(convChips).toHaveCount(3);
  await expect(convChips.nth(0)).toHaveText(targetATitle);
  await expect(convChips.nth(0)).toHaveAttribute('title', `Task ID: ${targetAId}`);
  await expect(convChips.nth(1)).toHaveText(targetBTitle);
  await expect(convChips.nth(1)).toHaveAttribute('title', `Task ID: ${targetBId}`);
  await expect(convChips.nth(2)).toHaveText(targetATitle);
  await expect(convChips.nth(2)).toHaveAttribute('href', `polaris://conversation/${targetAId}`);

  // 3. Resolved Git commit hashes render as copyable subject badges with raw hash in tooltip.
  const commitBadges = assistantRow.locator('.entity-chip-commit');
  await expect(commitBadges).toHaveCount(2);
  await expect(commitBadges.nth(0)).toHaveText(commit1Subject);
  await expect(commitBadges.nth(0)).toHaveAttribute('title', `Commit ${commit1Short} · Click to copy hash`);
  await expect(commitBadges.nth(1)).toHaveText(commit2Subject);
  await expect(commitBadges.nth(1)).toHaveAttribute('title', `Commit ${commit2Short} · Click to copy hash`);

  // Clicking a commit badge copies its raw hash and announces status.
  await commitBadges.nth(0).click();
  await expect(page.getByRole('status')).toContainText(`Commit hash ${commit1Short} copied`);
  const copiedCommit = await page.evaluate(() => navigator.clipboard.readText());
  expect(copiedCommit).toBe(commit1Short);

  // 4. Ambiguous prefix, unknown hash, inline commands, CSS colors, ranges, and fenced code blocks stay literal.
  await expect(assistantRow).toContainText('歧义短前缀 abcd1234');
  await expect(assistantRow.locator('code', { hasText: 'dead1234' })).toHaveCount(1);
  await expect(assistantRow.locator('code', { hasText: 'deadbeef' })).toHaveCount(1);
  await expect(assistantRow.locator('code', { hasText: `git show ${commit2Short}` })).toHaveCount(1);
  await expect(assistantRow).toContainText(`色值 #${commit1Short}`);
  await expect(assistantRow).toContainText(`范围 ${commit1Short}..${commit2Short}`);
  const preBlock = assistantRow.locator('pre code');
  await expect(preBlock).toContainText(`git show ${commit1Short}`);
  await expect(preBlock).toContainText(`echo 3420c3f0 polaris://conversation/${targetAId}`);
  await expect(preBlock.locator('a, .entity-chip')).toHaveCount(0);

  // 5. Clicking a resolved task short-prefix chip navigates to that task.
  await convChips.nth(0).click();
  await expect.poll(() => opened).toEqual([hostId, targetAId]);
});

test('renders clickable conversation title links in peer message headers, tool step rows/chips/details, and summary cards', async ({ page }) => {
  const hostId = '11111111-2222-4333-8444-555555555555';
  const peerId = 'b550eb5d-c194-4708-8ff3-2c81d8b5d9be';
  const auditId = '9d79d1a2-4950-43cf-93d7-111122223333';
  const peerTitle = '解耦任务执行与交互式签名合入';
  const auditTitle = '只读巡查：核心安全与可靠性审查';
  const workspace = '/workspace/polaris';
  const commitShort = 'c72c5b0';
  const commitFull = 'c72c5b0123456789abcdef0123456789abcdef01';
  const commitSubject = 'fix(webrtc): harden signaling relay';
  const opened: string[] = [];

  const assistantId = 'assistant';
  const hostSnapshot = {
    ...makeSnapshot(hostId, '清理并完成历史巡查与遗留任务', '清理并完成历史巡查与遗留任务'),
    agents: [
      {
        id: assistantId,
        task_id: hostId,
        parent_id: null,
        role: 'assistant' as const,
        model_binding: null,
        title: 'Assistant',
        instruction: '',
        verification: null,
        status: 'succeeded' as const,
        result: '',
      },
    ],
  };
  const messages: ChatMessage[] = [
    {
      id: 'tool-audit-read',
      task_id: hostId,
      seq: 1,
      sender: { type: 'role', role: assistantId },
      recipients: [],
      kind: 'tool',
      content: `读取对话 ${auditId}`,
      tool: {
        kind: 'conversation',
        intent: '读取只读审计 9d79d1a2 结论',
        target: `对话 ${auditId}`,
        output: '审计已完成',
        duration_ms: 2,
      },
      private: false,
      reply_to: null,
      quote: null,
      deliveries: [],
      timestamp: '2026-12-21T07:56:00Z',
    },
    {
      id: 'tool-fallback-read',
      task_id: hostId,
      seq: 2,
      sender: { type: 'role', role: assistantId },
      recipients: [],
      kind: 'tool',
      content: `读取对话 ${peerId}`,
      private: false,
      reply_to: null,
      quote: null,
      deliveries: [],
      timestamp: '2026-12-21T07:56:10Z',
    },
    {
      id: 'peer-coord-msg',
      task_id: hostId,
      seq: 3,
      sender: { type: 'conversation', role: { task_id: peerId, agent_id: assistantId } },
      recipients: [assistantId],
      kind: 'message',
      content: '收到，已确认由我这边统一构建与平滑重启。',
      private: false,
      reply_to: null,
      quote: null,
      deliveries: [],
      timestamp: '2026-12-21T07:57:00Z',
    },
    {
      id: 'summary-card-msg',
      task_id: hostId,
      seq: 4,
      sender: { type: 'role', role: assistantId },
      recipients: [],
      kind: 'delivery',
      content: [
        '```polaris-summary',
        'title: 汇总 9d79d1a2 进度',
        'status: ok',
        `summary: 已同步 ${peerId} 与提交 ${commitShort}`,
        'metrics:',
        `  - 关联提交: ${commitShort}`,
        '```',
      ].join('\n'),
      private: false,
      reply_to: null,
      quote: null,
      deliveries: [],
      timestamp: '2026-12-21T07:58:00Z',
    },
  ];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return {
          type: 'task_list',
          tasks: [
            { ...makeTask(hostId, '清理并完成历史巡查与遗留任务'), workspace },
            { ...makeTask(peerId, peerTitle), workspace },
            { ...makeTask(auditId, auditTitle), workspace },
          ],
        };
      }
      if (command.type === 'subscribe_task') {
        opened.push(command.task_id);
        if (command.task_id === hostId) {
          return { ...hostSnapshot, workspace, messages };
        }
        const title = command.task_id === peerId ? peerTitle : auditTitle;
        return { ...makeSnapshot(command.task_id, title, title, []), workspace };
      }
      if (command.type === 'get_task_chat') {
        return { type: 'task_chat', task_id: command.task_id, messages: command.task_id === hostId ? messages : [] };
      }
      if (command.type === 'resolve_git_commits') {
        const commits: Record<string, { hash: string; short_hash: string; subject: string }> = {};
        if (command.hashes.includes(commitShort)) {
          commits[commitShort] = { hash: commitFull, short_hash: commitShort, subject: commitSubject };
        }
        return { type: 'git_commits_resolved', workspace: command.workspace, commits };
      }
    },
  });

  await page.locator('[data-section="recent"] .task-item').filter({ hasText: '清理并完成历史巡查与遗留任务' }).click();

  // 1. Peer coordination message header shows clickable conversation title link instead of raw 8-char hash.
  const peerMsg = page.locator('#chat-message-peer-coord-msg');
  const senderLink = peerMsg.locator('.msg-sender a.sender-conv-link');
  await expect(senderLink).toHaveText(peerTitle);
  await expect(senderLink).toHaveAttribute('title', `Task ID: ${peerId}`);
  await expect(peerMsg.locator('.msg-sender')).not.toContainText('b550eb5d');

  // 2. SummaryCard renders conversation links and Git commit badges instead of raw hashes.
  const summaryCard = page.locator('#chat-message-summary-card-msg [data-rich-block="summary"]');
  await expect(summaryCard.locator('.sc-title a.entity-chip-conv')).toHaveText(auditTitle);
  await expect(summaryCard.locator('.sc-summary a.entity-chip-conv')).toHaveText(peerTitle);
  await expect(summaryCard.locator('.sc-summary .entity-chip-commit')).toHaveText(commitSubject);
  await expect(summaryCard.locator('.sc-metrics .entity-chip-commit')).toHaveText(commitSubject);

  // 3. Expand tool group to verify tool rows, intent links, target chips, and expanded ToolStepDetail.
  await page.locator('.rail-summary-bar').click();

  const auditRow = page.locator('#chat-message-tool-audit-read');
  const intentLink = auditRow.locator('.rail-step-intent a.entity-chip-conv');
  const chipLink = auditRow.locator('a.step-chip-link');
  await expect(intentLink).toHaveText(auditTitle);
  await expect(auditRow.locator('.rail-step-intent')).not.toContainText('9d79d1a2');
  await expect(chipLink).toContainText(`对话 · ${auditTitle}`);
  await expect(chipLink).not.toContainText('9d79d1a2');

  // Fallback tool step without structured ToolStep also resolves "读取对话 <uuid>".
  const fallbackRow = page.locator('#chat-message-tool-fallback-read');
  await expect(fallbackRow.locator('.rail-step-intent a.entity-chip-conv')).toHaveText(peerTitle);
  await expect(fallbackRow.locator('.rail-step-intent')).not.toContainText(peerId);

  // Clicking non-link area of the tool row expands ToolStepDetail, which also shows clickable conversation link.
  await auditRow.locator('.rail-step-right').click();
  const detailTargetLink = auditRow.locator('.rail-step-body .target-conv-link');
  await expect(detailTargetLink).toHaveText(auditTitle);
  await expect(auditRow.locator('.rail-step-body .code-bar')).not.toContainText(auditId);

  // Clicking the target chip hyperlink navigates straight to the target conversation.
  await chipLink.click();
  await expect.poll(() => opened).toEqual([hostId, auditId]);
  await expect(page.getByRole('heading', { name: auditTitle })).toBeVisible();

  // Navigate back to host and click peer sender hyperlink.
  await page.locator('[data-section="recent"] .task-item').filter({ hasText: '清理并完成历史巡查与遗留任务' }).click();
  await page.locator('#chat-message-peer-coord-msg .msg-sender a.sender-conv-link').click();
  await expect.poll(() => opened).toEqual([hostId, auditId, hostId, peerId]);
  await expect(page.getByRole('heading', { name: peerTitle })).toBeVisible();
});

test('renders clickable conversation links in MemoryPanel recall usages and background jobs', async ({ page }) => {
  const taskId = '6ca0dae1-81b3-4eb9-81ef-999988887777';
  const taskTitle = '优化记忆检索排序算法';
  const opened: string[] = [];

  await openFixtureApp(page, {
    command(command) {
      if (command.type === 'list_tasks') {
        return { type: 'task_list', tasks: [makeTask(taskId, taskTitle)] };
      }
      if (command.type === 'subscribe_task') {
        opened.push(command.task_id);
        return makeSnapshot(command.task_id, taskTitle, taskTitle, []);
      }
      if (command.type === 'get_memories') {
        return {
          type: 'memory_snapshot',
          snapshot: {
            records: [],
            revisions: [],
            changes: [],
            evidence: [],
            index_status: 'disabled',
            usages: [
              {
                id: 'usage-1',
                task_id: taskId,
                created_at: '2026-12-21T08:00:00Z',
                packet: {
                  role: 'assistant',
                  scope: '/workspace/polaris',
                  estimated_chars: 120,
                  items: [],
                },
                excluded: {},
              },
            ],
            jobs: [
              {
                id: 'job-1',
                task_id: taskId,
                status: 'succeeded',
                attempts: 1,
                message: null,
                input_tokens: 100,
                output_tokens: 20,
                cached_input_tokens: 0,
                tokens_used: 120,
                unconfirmed_tokens: 0,
              },
            ],
          },
        };
      }
    },
  });

  await page.getByRole('button', { name: 'Memory', exact: true }).click();
  await page.getByRole('button', { name: /Recalls/i }).click();
  const recallLink = page.locator('.recall-head a.conversation-link');
  await expect(recallLink).toHaveText(taskTitle);
  await expect(page.locator('.recall-head')).not.toContainText('6ca0dae1');

  await page.getByRole('button', { name: /Background Jobs/i }).click();
  const jobLink = page.locator('a.conversation-link', { hasText: taskTitle });
  await expect(jobLink).toBeVisible();
  await jobLink.click();

  await expect.poll(() => opened).toEqual([taskId]);
  await expect(page.getByRole('heading', { name: taskTitle })).toBeVisible();
});
