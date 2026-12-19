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
