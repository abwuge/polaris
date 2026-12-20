import type { ArtifactRef, ChatMessage } from "./protocol/generated";
import { inlineArtifact } from "./artifacts";

export interface TaskArtifactEntry {
  artifact: ArtifactRef;
  taskId: string;
  messageId: string | null;
  seq: number;
  timestamp: string;
  source: "initial" | "message";
  isImage: boolean;
  groupKey: string;
  version: number;
  totalVersions: number;
  isLatest: boolean;
}

export interface TaskArtifactGroup {
  key: string;
  name: string;
  isImage: boolean;
  latest: TaskArtifactEntry;
  versions: TaskArtifactEntry[];
}

export interface TaskArtifactIndex {
  entries: TaskArtifactEntry[];
  groups: TaskArtifactGroup[];
  byId: Map<string, TaskArtifactEntry>;
  groupsByKey: Map<string, TaskArtifactGroup>;
  images: TaskArtifactEntry[];
}

export interface DockedCardItem {
  id: string;
  title: string;
  html: string;
  onSelectChoice?: (choice: string, detail?: string) => void;
}

export interface TaskArtifactWorkbenchController {
  openArtifact(artifact: ArtifactRef, options?: { preferModal?: boolean; diff?: boolean }): void;
  openImageLightbox(artifactId: string): void;
  dockCard(card: DockedCardItem): void;
  undockCard(cardId: string): void;
  locateMessage(messageId: string | null): void;
  isDockedCard(cardId: string): boolean;
  activeArtifactId(): string | null;
  canSplitPanel(): boolean;
  entryFor(artifactId: string): TaskArtifactEntry | undefined;
}

export const artifactWorkbenchContext = Symbol("polaris.artifactWorkbench");

export function normalizeArtifactGroupKey(name: string): string {
  return name.trim().toLowerCase();
}

export function collectTaskArtifacts(
  taskId: string,
  initialArtifacts: ArtifactRef[],
  messages: ChatMessage[],
): TaskArtifactIndex {
  const raw: Array<{
    artifact: ArtifactRef;
    messageId: string | null;
    seq: number;
    timestamp: string;
    source: "initial" | "message";
  }> = [];

  const seenIds = new Set<string>();

  for (const artifact of initialArtifacts) {
    if (seenIds.has(artifact.id)) continue;
    seenIds.add(artifact.id);
    raw.push({
      artifact,
      messageId: null,
      seq: 0,
      timestamp: "",
      source: "initial",
    });
  }

  const orderedMessages = [...messages]
    .filter((message) => !message.private && (message.artifacts?.length ?? 0) > 0)
    .sort((a, b) => a.seq - b.seq);

  for (const message of orderedMessages) {
    for (const artifact of message.artifacts ?? []) {
      if (seenIds.has(artifact.id)) continue;
      seenIds.add(artifact.id);
      raw.push({
        artifact,
        messageId: message.id,
        seq: message.seq,
        timestamp: message.timestamp,
        source: "message",
      });
    }
  }

  // Group same-name deliverables into chronological version chains (v1 -> v2 -> ...)
  const buckets = new Map<string, typeof raw>();
  for (const item of raw) {
    const key = normalizeArtifactGroupKey(item.artifact.name);
    const list = buckets.get(key);
    if (list) list.push(item);
    else buckets.set(key, [item]);
  }

  const entries: TaskArtifactEntry[] = [];
  const byId = new Map<string, TaskArtifactEntry>();
  const groupsByKey = new Map<string, TaskArtifactGroup>();

  for (const [key, list] of buckets.entries()) {
    const totalVersions = list.length;
    const versions: TaskArtifactEntry[] = list.map((item, idx) => {
      const entry: TaskArtifactEntry = {
        artifact: item.artifact,
        taskId,
        messageId: item.messageId,
        seq: item.seq,
        timestamp: item.timestamp,
        source: item.source,
        isImage: inlineArtifact(item.artifact),
        groupKey: key,
        version: idx + 1,
        totalVersions,
        isLatest: idx === totalVersions - 1,
      };
      entries.push(entry);
      byId.set(entry.artifact.id, entry);
      return entry;
    });

    const latest = versions[versions.length - 1];
    groupsByKey.set(key, {
      key,
      name: latest.artifact.name,
      isImage: latest.isImage,
      latest,
      versions,
    });
  }

  // Preserve chronological order of entries and sort groups by most recent delivery first
  entries.sort((a, b) => a.seq - b.seq);
  const groups = [...groupsByKey.values()].sort((a, b) => {
    if (b.latest.seq !== a.latest.seq) return b.latest.seq - a.latest.seq;
    return a.name.localeCompare(b.name);
  });

  const images = entries.filter((entry) => entry.isImage);

  return {
    entries,
    groups,
    byId,
    groupsByKey,
    images,
  };
}
