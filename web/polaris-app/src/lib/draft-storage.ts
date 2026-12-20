import type { TaskRow } from "./protocol/generated";

const TASK_DRAFT_PREFIX = "polaris.draft.task.v1/";
const CHAT_DRAFT_PREFIX = "polaris.draft.chat.v1/";

export const MAX_CHAT_DRAFTS = 40;
export const MAX_DRAFT_BYTES = 32 * 1024;

let lastTimestamp = 0;

function nextTimestamp(): number {
  const now = Date.now();
  lastTimestamp = now > lastTimestamp ? now : lastTimestamp + 1;
  return lastTimestamp;
}

function getStorage(): Storage | null {
  try {
    return typeof window !== "undefined" ? window.localStorage : null;
  } catch {
    return null;
  }
}

function taskDraftKey(profileId: string): string {
  return `${TASK_DRAFT_PREFIX}${encodeURIComponent(profileId)}`;
}

function chatProfilePrefix(profileId: string): string {
  return `${CHAT_DRAFT_PREFIX}${encodeURIComponent(profileId)}/`;
}

function chatTaskPrefix(profileId: string, taskId: string): string {
  return `${chatProfilePrefix(profileId)}${encodeURIComponent(taskId)}/`;
}

function chatDraftKey(profileId: string, taskId: string, channel: string): string {
  return `${chatTaskPrefix(profileId, taskId)}${encodeURIComponent(channel)}`;
}

// One traversal per task list. A child inherits its parent's temporary
// lifetime even if its own row is ordinary or arrives before the parent.
export function temporaryTaskIds(tasks: readonly TaskRow[]): Set<string> {
  const ids = new Set(tasks.filter((task) => task.temporary).map((task) => task.id));
  if (!ids.size) return ids;
  const children = new Map<string, string[]>();
  for (const { id, owner } of tasks) {
    if (!owner) continue;
    const siblings = children.get(owner.task_id);
    if (siblings) siblings.push(id);
    else children.set(owner.task_id, [id]);
  }
  for (const id of ids) {
    for (const child of children.get(id) ?? []) ids.add(child);
  }
  return ids;
}

function truncateUtf8(text: string, maxBytes: number): string {
  // UTF-8 uses at most 3 bytes per UTF-16 code unit (surrogate pairs use 4 bytes for 2 units).
  if (text.length * 3 <= maxBytes) return text;
  let bytes = 0;
  let i = 0;
  while (i < text.length) {
    const code = text.charCodeAt(i);
    let step = 1;
    let charBytes = 1;
    if (code <= 0x7f) {
      charBytes = 1;
    } else if (code <= 0x7ff) {
      charBytes = 2;
    } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        step = 2;
        charBytes = 4;
      } else {
        charBytes = 3;
      }
    } else {
      charBytes = 3;
    }
    if (bytes + charBytes > maxBytes) break;
    bytes += charBytes;
    i += step;
  }
  return i === text.length ? text : text.slice(0, i);
}

interface StoredChatDraft {
  text: string;
  updatedAt: number;
}

function parseStoredChatDraft(raw: string | null): StoredChatDraft | null {
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const record = parsed as Record<string, unknown>;
    if (typeof record.text !== "string" || !record.text.trim()) return null;
    const updatedAt = typeof record.updatedAt === "number" && Number.isFinite(record.updatedAt)
      ? record.updatedAt
      : 0;
    return { text: truncateUtf8(record.text, MAX_DRAFT_BYTES), updatedAt };
  } catch {
    return null;
  }
}

function listProfileChatKeys(storage: Storage, profileId: string): string[] {
  const prefix = chatProfilePrefix(profileId);
  const keys: string[] = [];
  for (let i = 0; i < storage.length; i++) {
    const key = storage.key(i);
    if (key?.startsWith(prefix)) keys.push(key);
  }
  return keys;
}

function evictOldestChatDrafts(
  storage: Storage,
  profileId: string,
  protectedKey: string,
): void {
  const keys = listProfileChatKeys(storage, profileId);
  if (keys.length <= MAX_CHAT_DRAFTS) return;
  const entries = keys
    .filter((key) => key !== protectedKey)
    .map((key) => {
      const parsed = parseStoredChatDraft(storage.getItem(key));
      return { key, updatedAt: parsed ? parsed.updatedAt : -1 };
    })
    .sort((a, b) => a.updatedAt - b.updatedAt);
  for (const entry of entries.slice(0, keys.length - MAX_CHAT_DRAFTS)) storage.removeItem(entry.key);
}

export function readTaskDraft(profileId: string): string {
  if (!profileId) return "";
  const storage = getStorage();
  if (!storage) return "";
  try {
    const raw = storage.getItem(taskDraftKey(profileId));
    if (typeof raw !== "string" || !raw.trim()) return "";
    return truncateUtf8(raw, MAX_DRAFT_BYTES);
  } catch {
    return "";
  }
}

export function writeTaskDraft(profileId: string, text: string): void {
  if (!profileId) return;
  const storage = getStorage();
  if (!storage) return;
  const key = taskDraftKey(profileId);
  if (!text.trim()) {
    try {
      storage.removeItem(key);
    } catch {
      // Storage is optional.
    }
    return;
  }
  const value = truncateUtf8(text, MAX_DRAFT_BYTES);
  try {
    storage.setItem(key, value);
  } catch {
    // Keep the in-memory draft. A failed write must never erase unrelated drafts.
  }
}

export function clearTaskDraft(profileId: string): void {
  if (!profileId) return;
  const storage = getStorage();
  if (!storage) return;
  try {
    storage.removeItem(taskDraftKey(profileId));
  } catch {
    // Storage is optional.
  }
}

export function readChatDraft(profileId: string, taskId: string, channel: string): string {
  if (!profileId || !taskId || !channel) return "";
  const storage = getStorage();
  if (!storage) return "";
  try {
    const key = chatDraftKey(profileId, taskId, channel);
    const raw = storage.getItem(key);
    const parsed = parseStoredChatDraft(raw);
    if (!parsed) {
      if (raw !== null) storage.removeItem(key);
      return "";
    }
    return parsed.text;
  } catch {
    return "";
  }
}

export function writeChatDraft(
  profileId: string,
  taskId: string,
  channel: string,
  text: string,
): void {
  if (!profileId || !taskId || !channel) return;
  const storage = getStorage();
  if (!storage) return;
  const key = chatDraftKey(profileId, taskId, channel);
  if (!text.trim()) {
    try {
      storage.removeItem(key);
    } catch {
      // Storage is optional.
    }
    return;
  }
  const payload = JSON.stringify({
    text: truncateUtf8(text, MAX_DRAFT_BYTES),
    updatedAt: nextTimestamp(),
  } satisfies StoredChatDraft);
  try {
    const before = storage.length;
    storage.setItem(key, payload);
    // Only a successful insertion can increase the draft count.
    if (storage.length > MAX_CHAT_DRAFTS && storage.length > before) {
      evictOldestChatDrafts(storage, profileId, key);
    }
  } catch {
    // Leave other drafts intact when storage is unavailable or full.
  }
}

export function clearChatDraft(profileId: string, taskId: string, channel: string): void {
  if (!profileId || !taskId || !channel) return;
  const storage = getStorage();
  if (!storage) return;
  try {
    storage.removeItem(chatDraftKey(profileId, taskId, channel));
  } catch {
    // Storage is optional.
  }
}

export function clearTaskChatDrafts(profileId: string, taskId: string): void {
  if (!profileId || !taskId) return;
  const storage = getStorage();
  if (!storage) return;
  try {
    const prefix = chatTaskPrefix(profileId, taskId);
    for (let i = storage.length - 1; i >= 0; i--) {
      const key = storage.key(i);
      if (key?.startsWith(prefix)) storage.removeItem(key);
    }
  } catch {
    // Storage is optional.
  }
}

export function pruneChatDrafts(
  profileId: string, known: ReadonlySet<string>, temporary: ReadonlySet<string>,
): void {
  if (!profileId) return;
  const storage = getStorage();
  if (!storage) return;
  try {
    const prefix = chatProfilePrefix(profileId);
    for (let i = storage.length - 1; i >= 0; i--) {
      const key = storage.key(i);
      if (!key?.startsWith(prefix)) continue;
      const encodedTaskId = key.slice(prefix.length).split("/", 1)[0];
      let taskId = "";
      try {
        taskId = decodeURIComponent(encodedTaskId);
      } catch {
        storage.removeItem(key);
        continue;
      }
      if (!known.has(taskId) || temporary.has(taskId)) {
        storage.removeItem(key);
      }
    }
  } catch {
    // Storage is optional.
  }
}

export function clearProfileDrafts(profileId: string): void {
  if (!profileId) return;
  const storage = getStorage();
  if (!storage) return;
  try {
    storage.removeItem(taskDraftKey(profileId));
    const prefix = chatProfilePrefix(profileId);
    for (let i = storage.length - 1; i >= 0; i--) {
      const key = storage.key(i);
      if (key?.startsWith(prefix)) storage.removeItem(key);
    }
  } catch {
    // Storage is optional.
  }
}
