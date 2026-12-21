import { expect, test, type Page, type WebSocketRoute } from "@playwright/test";
import type { AgentNode, ChatMessage, ServerEvent, TaskRow } from "../src/lib/protocol/generated";
import { fixtureSettings, openFixtureApp, respond, runningTask } from "./app-fixture";
import { confirmCandidate } from "./composition-events";

const taskId = "11111111-2222-4333-8444-555555555555";
const secondTaskId = "22222222-3333-4444-8555-666666666666";

const agents: AgentNode[] = [
  {
    id: "assistant",
    task_id: taskId,
    parent_id: null,
    role: "assistant",
    model_binding: null,
    title: "Assistant",
    instruction: "",
    verification: null,
    status: "running",
    result: "",
  },
  {
    id: "worker",
    task_id: taskId,
    parent_id: "assistant",
    role: "executor",
    model_binding: null,
    title: "Worker",
    instruction: "Implement UI",
    verification: null,
    status: "running",
    result: "",
  },
];

function makeMessage(
  partial: Partial<ChatMessage> & Pick<ChatMessage, "id" | "seq" | "sender" | "content">,
): ChatMessage {
  return {
    task_id: taskId,
    recipients: [],
    kind: "message",
    timestamp: new Date(Date.UTC(2026, 11, 20, 12, 0, partial.seq)).toISOString(),
    private: false,
    reply_to: null,
    quote: null,
    deliveries: [],
    ...partial,
  };
}

async function installClipboardSpy(page: Page): Promise<void> {
  await page.addInitScript(() => {
    const writes: string[] = [];
    (window as unknown as { __copiedTexts: string[] }).__copiedTexts = writes;
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          writes.push(text);
        },
      },
    });
  });
}

async function readCopiedTexts(page: Page): Promise<string[]> {
  return page.evaluate(
    () => (window as unknown as { __copiedTexts: string[] }).__copiedTexts ?? [],
  );
}

test.afterEach(async ({ page }) => {
  expect(await page.pageErrors()).toEqual([]);
});

test("workspace picker opens compact menu on desktop and web with pinning, filtering, keyboard nav, native dialog, and manual entry", async ({ page }) => {
  const wsUrl = "ws://desktop-workspace-fixture.invalid/ws";
  const workspaceTasks: TaskRow[] = [
    {
      id: taskId,
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      status: "succeeded",
      title: "Alpha",
      goal_text: "Alpha work",
      workspace: "/Users/alice/projects/alpha-app",
      updated_at: "2026-12-20T12:00:00Z",
    },
    {
      id: secondTaskId,
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      status: "succeeded",
      title: "Beta",
      goal_text: "Beta work",
      workspace: "/Users/alice/projects/beta-service",
      updated_at: "2026-12-20T11:00:00Z",
    },
    {
      id: "33333333-4444-4555-8666-777777777777",
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      status: "succeeded",
      title: "Gamma",
      goal_text: "Gamma work",
      workspace: "/Users/alice/projects/gamma-cli",
      updated_at: "2026-12-20T10:00:00Z",
    },
    {
      id: "44444444-5555-4666-8777-888888888888",
      owner: null,
      temporary: false,
      archived_at: null,
      unread: null,
      status: "succeeded",
      title: "Delta",
      goal_text: "Delta work",
      workspace: "/Users/alice/projects/delta-docs",
      updated_at: "2026-12-20T09:00:00Z",
    },
  ];

  await page.routeWebSocket(wsUrl, (socket) => {
    socket.onMessage((raw) => {
      const frame = JSON.parse(String(raw));
      const cmd = frame.payload;
      let payload: ServerEvent;
      if (cmd.type === "list_tasks") {
        payload = { type: "task_list", tasks: workspaceTasks };
      } else if (cmd.type === "get_settings") {
        const s = fixtureSettings();
        s.default_workspace = "/Users/alice/projects/alpha-app";
        payload = { type: "settings", settings: s };
      } else {
        payload = respond(cmd, frame.seq);
      }
      socket.send(JSON.stringify({ seq: frame.seq, correlation: frame.seq, payload }));
    });
  });

  await page.addInitScript((address) => {
    if (window !== window.top) return;
    localStorage.setItem(
      "polaris.profiles",
      JSON.stringify([
        {
          id: "desktop-local",
          label: "Desktop Local",
          url: address,
          ws: address,
          token: "fixture",
          transport: "websocket",
        },
      ]),
    );
    (window as unknown as { __nativePickCalls: string[] }).__nativePickCalls = [];
    window.__POLARIS_PICK_WORKSPACE__ = async (current?: string) => {
      (window as unknown as { __nativePickCalls: string[] }).__nativePickCalls.push(current ?? "");
      return "/Users/alice/projects/finder-picked";
    };
  }, wsUrl);

  await page.goto("/");

  const trigger = page.getByRole("button", { name: "Change workspace directory" });
  await expect(trigger).toBeVisible();
  await expect(trigger).toContainText("alpha-app");

  // Clicking on desktop-local opens the compact popup FIRST instead of jumping straight to Finder
  await trigger.click();
  const popup = page.getByRole("dialog", { name: "Workspaces" });
  await expect(popup).toBeVisible();
  expect(
    await page.evaluate(() => (window as unknown as { __nativePickCalls: string[] }).__nativePickCalls.length),
  ).toBe(0);

  // Shows folder name + shortened parent path and active state
  const alphaRow = popup.locator('[data-workspace-path="/Users/alice/projects/alpha-app"]');
  await expect(alphaRow).toHaveAttribute("data-active", "true");
  await expect(alphaRow.locator(".workspace-item-name")).toHaveText("alpha-app");
  await expect(alphaRow.locator(".workspace-item-parent")).toHaveText("~/projects");

  // >3 workspaces shows filter input with IME composition protection
  const filterInput = popup.getByLabel("Filter workspaces…");
  await expect(filterInput).toBeVisible();

  // Pin gamma-cli and verify it moves to the top and persists in localStorage
  const gammaRow = popup.locator('[data-workspace-path="/Users/alice/projects/gamma-cli"]');
  await gammaRow.getByRole("button", { name: "Pin workspace" }).click();
  await expect(popup.locator(".workspace-row").first()).toHaveAttribute(
    "data-workspace-path",
    "/Users/alice/projects/gamma-cli",
  );
  const storedPins = await page.evaluate(() =>
    JSON.parse(localStorage.getItem("polaris.pinned-workspaces") ?? "[]"),
  );
  expect(storedPins).toEqual(["/Users/alice/projects/gamma-cli"]);

  // IME composing Enter inside filter input must NOT close/select
  await filterInput.focus();
  await confirmCandidate(filterInput);
  await expect(popup).toBeVisible();

  // Filter + keyboard navigation (ArrowDown / ArrowUp / Enter)
  await filterInput.fill("beta");
  await expect(popup.locator(".workspace-row")).toHaveCount(1);
  await filterInput.press("Enter");
  await expect(popup).toBeHidden();
  await expect(trigger).toContainText("beta-service");

  // Keyboard navigation across full list + Escape
  await trigger.click();
  await expect(popup).toBeVisible();
  await filterInput.press("ArrowDown");
  await filterInput.press("Escape");
  await expect(popup).toBeHidden();

  // Desktop bottom fixed action invokes __POLARIS_PICK_WORKSPACE__
  await trigger.click();
  await popup.getByRole("button", { name: "Choose folder with system dialog…" }).click();
  await expect(trigger).toContainText("finder-picked");
  expect(
    await page.evaluate(() => (window as unknown as { __nativePickCalls: string[] }).__nativePickCalls),
  ).toEqual(["/Users/alice/projects/beta-service"]);

  // Manual path entry remains accessible
  await trigger.click();
  await popup.getByRole("button", { name: "Enter path", exact: true }).click();
  const pathInput = popup.getByLabel("Workspace directory");
  await pathInput.fill("/Users/alice/projects/custom-manual");
  await pathInput.press("Enter");
  await expect(trigger).toContainText("custom-manual");
});

test("slash commands, sent-history recall, expanded editor, draft stats, clear/undo, and launch shortcut hint", async ({ page }) => {
  const sentCommands: string[] = [];
  const memoryToggles: boolean[] = [];

  const threadMessages: ChatMessage[] = [
    makeMessage({
      id: "u-1",
      seq: 1,
      sender: { type: "user" },
      content: "First user question",
    }),
    makeMessage({
      id: "a-1",
      seq: 2,
      sender: { type: "role", role: "assistant" },
      kind: "reply",
      content: "First assistant reply",
    }),
    makeMessage({
      id: "u-2",
      seq: 3,
      sender: { type: "user" },
      content: "Second user follow-up",
    }),
  ];

  await openFixtureApp(page, {
    command(command, _, _ws, seq) {
      sentCommands.push(command.type);
      if (command.type === "list_tasks") {
        return {
          type: "task_list",
          tasks: [
            {
              id: taskId,
              owner: null,
              temporary: false,
              archived_at: null,
              unread: null,
              status: "running",
              title: "Interactive Chat",
              goal_text: runningTask,
              workspace: "/workspace/layout",
              updated_at: "2026-12-20T12:00:00Z",
            },
          ],
        };
      }
      if (command.type === "subscribe_task") {
        const base = respond(command, seq);
        if (base.type === "task_snapshot") {
          return {
            ...base,
            task_id: command.task_id,
            status: "running",
            use_memory: true,
            agents,
            messages: threadMessages,
            goal_text: "Initial goal text",
          };
        }
      }
      if (command.type === "set_task_memory") {
        memoryToggles.push(command.enabled);
        return { type: "ok", correlation: seq };
      }
      if (command.type === "list_project_todos") {
        return { type: "project_todos", todos: [] };
      }
    },
  });

  // 1. TaskView new-task composer: shortcut hint, expand editor, draft stats, clear + undo
  await expect(page.locator(".composer-shortcut-hint")).toBeVisible();
  const goalBox = page.getByLabel("Task goal");
  const initialGoalHeight = await goalBox.evaluate((el) => el.getBoundingClientRect().height);
  await page.getByRole("button", { name: "Expand editor" }).click();
  const expandedGoalHeight = await goalBox.evaluate((el) => el.getBoundingClientRect().height);
  expect(expandedGoalHeight).toBeGreaterThan(initialGoalHeight + 60);
  await page.getByRole("button", { name: "Collapse editor" }).click();

  const longDraft = "Line 1\nLine 2\nLine 3\nLine 4\nLine 5\nLine 6";
  await goalBox.fill(longDraft);
  await expect(page.locator("[data-draft-stats]")).toContainText("6 lines");
  await page.getByRole("button", { name: "Clear draft" }).click();
  await expect(goalBox).toHaveValue("");
  await page.getByRole("button", { name: "Restore cleared draft" }).click();
  await expect(goalBox).toHaveValue(longDraft);

  // Open task conversation
  await page.getByRole("list", { name: "Recent" }).getByText("Interactive Chat").click();
  const composer = page.getByLabel("Chat message");
  await expect(composer).toBeVisible();

  // 2. Sent history recall with ArrowUp / ArrowDown
  await composer.focus();
  await composer.press("ArrowUp");
  await expect(composer).toHaveValue("Second user follow-up");
  await composer.press("ArrowUp");
  await expect(composer).toHaveValue("First user question");
  await composer.press("ArrowUp");
  await expect(composer).toHaveValue("Initial goal text");
  await composer.press("ArrowDown");
  await expect(composer).toHaveValue("First user question");
  await composer.press("ArrowDown");
  await expect(composer).toHaveValue("Second user follow-up");
  await composer.press("ArrowDown");
  await expect(composer).toHaveValue("");

  // Non-empty draft is NOT overwritten by ArrowUp
  await composer.fill("My unsent note");
  await composer.press("ArrowUp");
  await expect(composer).toHaveValue("My unsent note");

  // 3. ChatComposer expand, stats, clear + undo
  const collapsedChatHeight = await composer.evaluate((el) => el.getBoundingClientRect().height);
  await page.getByRole("button", { name: "Expand editor" }).click();
  const expandedChatHeight = await composer.evaluate((el) => el.getBoundingClientRect().height);
  expect(expandedChatHeight).toBeGreaterThan(collapsedChatHeight + 80);
  await page.getByRole("button", { name: "Collapse editor" }).click();

  await composer.fill("a".repeat(310));
  await expect(page.locator("[data-draft-stats]")).toContainText("310 chars");
  await page.getByRole("button", { name: "Clear draft" }).click();
  await expect(composer).toHaveValue("");
  await page.getByRole("button", { name: "Restore cleared draft" }).click();
  await expect(composer).toHaveValue("a".repeat(310));
  await page.getByRole("button", { name: "Clear draft" }).click();

  // 4. Slash commands: IME guard, filtering, keyboard selection & execution
  await composer.focus();
  await composer.evaluate((el) => {
    const field = el as HTMLTextAreaElement;
    field.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    field.value = "/";
    field.dispatchEvent(new InputEvent("input", { bubbles: true, isComposing: true, data: "/" }));
  });
  await expect(page.getByRole("listbox", { name: "Quick commands" })).toHaveCount(0);
  await composer.evaluate((el) => {
    const field = el as HTMLTextAreaElement;
    field.value = "";
    field.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true, data: "" }));
  });

  await composer.fill("/");
  const slashMenu = page.getByRole("listbox", { name: "Quick commands" });
  await expect(slashMenu).toBeVisible();
  await expect(slashMenu.locator('[data-slash-command="stop"]')).toBeVisible();

  // Escape closes slash menu without erasing text
  await composer.press("Escape");
  await expect(slashMenu).toHaveCount(0);

  // /find opens find bar
  await composer.fill("/fi");
  await expect(slashMenu.locator('[data-slash-command="find"]')).toBeVisible();
  await composer.press("Enter");
  await expect(page.locator(".find-bar")).toBeVisible();
  await expect(composer).toHaveValue("");
  await page.keyboard.press("Escape");

  // /outline toggles outline panel
  await composer.focus();
  await composer.fill("/out");
  await composer.press("Tab");
  await expect(page.locator(".outline-rail")).toBeVisible();

  // /export opens export menu
  await composer.focus();
  await composer.fill("/exp");
  await composer.press("Enter");
  await expect(page.locator(".export-popover")).toBeVisible();
  await page.keyboard.press("Escape");

  // /memory toggles task memory
  await composer.focus();
  await composer.fill("/mem");
  await composer.press("Enter");
  expect(memoryToggles).toEqual([false]);

  // /stop triggers stop_task
  await composer.focus();
  await composer.fill("/sto");
  await composer.press("Enter");
  expect(sentCommands).toContain("stop_task");

  // /clear clears draft with undo
  await composer.focus();
  await composer.fill("Keep me\n/clear");
  await composer.press("Enter");
  await expect(composer).toHaveValue("");
  await expect(page.getByRole("button", { name: "Restore cleared draft" })).toBeVisible();

  // /todos switches to project todos view
  await composer.focus();
  await composer.fill("/todos");
  await composer.press("Enter");
  await expect(page.locator(".todo-studio")).toBeVisible();

  // Return to task and test /new
  await page.getByRole("navigation", { name: "Main navigation" }).getByRole("button", { name: "Tasks", exact: true }).click();
  await page.getByRole("list", { name: "Recent" }).getByText("Interactive Chat").click();
  await composer.focus();
  await composer.fill("/new");
  await composer.press("Enter");
  await expect(page.getByLabel("Task goal")).toBeVisible();
});

test("message quick actions (edit in composer with draft undo, new task from assistant) and context menu copy plain text", async ({ page }) => {
  await installClipboardSpy(page);

  const markdownReply = [
    "## Release Checklist",
    "",
    "Verify **build** with `npm run check` and read [Polaris Guide](https://example.com/guide).",
    "",
    "| Item | State |",
    "| --- | --- |",
    "| Lint | **Pass** |",
  ].join("\n");

  const threadMessages: ChatMessage[] = [
    makeMessage({
      id: "msg-user-edit",
      seq: 1,
      sender: { type: "user" },
      content: "Please check the build pipeline",
    }),
    makeMessage({
      id: "msg-assistant-reply",
      seq: 2,
      sender: { type: "role", role: "assistant" },
      kind: "reply",
      content: markdownReply,
    }),
  ];

  await openFixtureApp(page, {
    command(command, _, _ws, seq) {
      if (command.type === "list_tasks") {
        return {
          type: "task_list",
          tasks: [
            {
              id: taskId,
              owner: null,
              temporary: false,
              archived_at: null,
              unread: null,
              status: "succeeded",
              title: "Release Review",
              goal_text: "Review release notes",
              workspace: "/Users/alice/projects/polaris-repo",
              updated_at: "2026-12-20T12:00:00Z",
            },
          ],
        };
      }
      if (command.type === "subscribe_task") {
        const base = respond(command, seq);
        if (base.type === "task_snapshot") {
          return {
            ...base,
            task_id: command.task_id,
            status: "succeeded",
            agents: agents.map((a) => ({ ...a, status: "succeeded" })),
            messages: threadMessages,
            goal_text: "Review release notes",
          };
        }
      }
    },
  });

  await page.getByRole("list", { name: "Recent" }).getByText("Release Review").click();
  const composer = page.getByLabel("Chat message");
  await expect(composer).toBeVisible();

  // 1. User message "Edit in composer" preserves existing different draft via Undo
  await composer.fill("Unfinished draft note");
  const userRow = page.locator("#chat-message-msg-user-edit");
  await userRow.hover();
  await userRow.getByRole("button", { name: "Edit in composer" }).click();
  await expect(composer).toHaveValue("Please check the build pipeline");
  await expect(composer).toBeFocused();
  const undoBtn = page.getByRole("button", { name: "Restore previous draft" });
  await expect(undoBtn).toBeVisible();
  await undoBtn.click();
  await expect(composer).toHaveValue("Unfinished draft note");

  // 2. Context menu "Copy plain text" strips markdown while keeping prose, code text, and link label
  const assistantRow = page.locator("#chat-message-msg-assistant-reply");
  await assistantRow.click({ button: "right" });
  const menu = page.getByRole("menu", { name: "Message actions" });
  await expect(menu).toBeVisible();
  await menu.getByRole("menuitem", { name: "Copy plain text" }).click();
  const copied = await readCopiedTexts(page);
  expect(copied).toHaveLength(1);
  expect(copied[0]).toContain("Release Checklist");
  expect(copied[0]).toContain("Verify build with npm run check and read Polaris Guide.");
  expect(copied[0]).toContain("Lint\tPass");
  expect(copied[0]).not.toContain("**");
  expect(copied[0]).not.toContain("## ");
  expect(copied[0]).not.toContain("---");
  expect(copied[0]).not.toContain("https://example.com/guide");

  // 3. Assistant message "New task from message" keeps workspace and prefills conversation link + excerpt
  await assistantRow.hover();
  await assistantRow.getByRole("button", { name: "New task from message" }).click();
  const goalBox = page.getByLabel("Task goal");
  await expect(goalBox).toBeVisible();
  await expect(goalBox).toBeFocused();
  const prefilled = await goalBox.inputValue();
  expect(prefilled).toContain(`polaris://conversation/${taskId}`);
  expect(prefilled).toContain("Release Checklist");
  await expect(page.getByRole("button", { name: "Change workspace directory" })).toContainText(
    "polaris-repo",
  );
});

test("jump-bottom button displays unread new message count while scrolled up and resets on bottom or task switch", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 760 });
  let liveSocket: WebSocketRoute | undefined;

  const longText = Array.from(
    { length: 28 },
    (_, i) => `- Paragraph line ${i + 1} to ensure chat stream is scrollable.`,
  ).join("\n");

  const initialMessages: ChatMessage[] = [
    makeMessage({ id: "m-1", seq: 1, sender: { type: "user" }, content: "Start long discussion" }),
    makeMessage({ id: "m-2", seq: 2, sender: { type: "role", role: "assistant" }, kind: "reply", content: longText }),
    makeMessage({ id: "m-3", seq: 3, sender: { type: "user" }, content: "More details please" }),
    makeMessage({ id: "m-4", seq: 4, sender: { type: "role", role: "assistant" }, kind: "reply", content: longText }),
  ];

  await openFixtureApp(page, {
    connect(socket) {
      liveSocket = socket;
    },
    command(command, _, _ws, seq) {
      if (command.type === "list_tasks") {
        return {
          type: "task_list",
          tasks: [
            {
              id: taskId,
              owner: null,
              temporary: false,
              archived_at: null,
              unread: null,
              status: "running",
              title: "Long Thread",
              goal_text: "Long thread",
              workspace: "/workspace/layout",
              updated_at: "2026-12-20T12:00:00Z",
            },
            {
              id: secondTaskId,
              owner: null,
              temporary: false,
              archived_at: null,
              unread: null,
              status: "succeeded",
              title: "Other Thread",
              goal_text: "Other thread",
              workspace: "/workspace/layout",
              updated_at: "2026-12-20T11:00:00Z",
            },
          ],
        };
      }
      if (command.type === "subscribe_task") {
        const base = respond(command, seq);
        if (base.type === "task_snapshot") {
          return {
            ...base,
            task_id: command.task_id,
            agents,
            messages: command.task_id === taskId ? initialMessages : [],
            goal_text: command.task_id === taskId ? "Long thread" : "Other thread",
          };
        }
      }
    },
  });

  await page.getByRole("list", { name: "Recent" }).getByText("Long Thread").click();
  const stream = page.locator(".chat-stream");
  await expect(stream).toBeVisible();

  // Wait until initial scroll settles at bottom, then scroll up to read history
  await expect(page.locator(".jump-bottom")).toHaveCount(0);
  await stream.evaluate((el) => {
    el.scrollTop = 40;
    el.dispatchEvent(new Event("scroll"));
  });

  const jumpBtn = page.locator(".jump-bottom");
  await expect(jumpBtn).toBeVisible();
  await expect(jumpBtn).toContainText("Latest");

  // Push 2 new messages while user is scrolled up
  const pushMsg = (seq: number, id: string, content: string) => {
    liveSocket!.send(
      JSON.stringify({
        seq: 100 + seq,
        correlation: null,
        payload: {
          type: "task_chat",
          task_id: taskId,
          messages: [
            makeMessage({
              id,
              seq,
              sender: { type: "role", role: "assistant" },
              kind: "reply",
              content,
            }),
          ],
        } satisfies ServerEvent,
      }),
    );
  };

  pushMsg(5, "m-5", "First newly arrived message");
  await expect(jumpBtn).toHaveAttribute("data-unread-count", "1");
  await expect(jumpBtn).toContainText("1 new");

  pushMsg(6, "m-6", "Second newly arrived message");
  await expect(jumpBtn).toHaveAttribute("data-unread-count", "2");
  await expect(jumpBtn).toContainText("2 new");

  // Clicking jump-bottom resets unread count and hides button
  await jumpBtn.click();
  await expect(jumpBtn).toHaveCount(0);

  // Scroll up again, receive 1 new message, then switch task and switch back: unread resets
  await stream.evaluate((el) => {
    el.scrollTop = 40;
    el.dispatchEvent(new Event("scroll"));
  });
  await expect(jumpBtn).toBeVisible();
  pushMsg(7, "m-7", "Third message before switching");
  await expect(jumpBtn).toHaveAttribute("data-unread-count", "1");

  await page.getByRole("list", { name: "Recent" }).getByText("Other Thread").click();
  await expect(jumpBtn).toHaveCount(0);
});
