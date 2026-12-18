export type TaskNotificationTone = "chime" | "chord" | "subtle" | "off";
export type TaskNotificationPolicy = "smart" | "always";
export type TerminalTaskStatus = "succeeded" | "failed" | "aborted" | "halted";

export interface TaskCompletionAlert {
  id: string;
  taskId: string;
  status: TerminalTaskStatus;
  title: string;
}

const STORAGE_KEY = "polaris.task-notifications";

interface StoredPrefs {
  enabled?: unknown;
  tone?: unknown;
  volume?: unknown;
  policy?: unknown;
  dockBounce?: unknown;
}

const VALID_TONES: readonly TaskNotificationTone[] = ["chime", "chord", "subtle", "off"];
const VALID_POLICIES: readonly TaskNotificationPolicy[] = ["smart", "always"];

export function isTerminalTaskStatus(status: string): status is TerminalTaskStatus {
  return (
    status === "succeeded" ||
    status === "failed" ||
    status === "aborted" ||
    status === "halted"
  );
}

export function shouldNotifyTaskCompletion(
  prefs: Pick<TaskNotificationPrefs, "enabled" | "policy">,
  context: { viewingSameTask: boolean; windowActive: boolean },
): boolean {
  if (!prefs.enabled) return false;
  if (prefs.policy === "always") return true;
  return !context.viewingSameTask || !context.windowActive;
}

function clampVolume(value: number): number {
  if (!Number.isFinite(value)) return 0.55;
  return Math.min(1, Math.max(0.1, Math.round(value * 100) / 100));
}

let sharedAudioContext: AudioContext | null = null;

function getAudioContext(): AudioContext | null {
  if (typeof window === "undefined") return null;
  const Ctx =
    window.AudioContext ||
    (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!Ctx) return null;
  try {
    if (!sharedAudioContext || sharedAudioContext.state === "closed") {
      sharedAudioContext = new Ctx();
    }
    if (sharedAudioContext.state === "suspended") {
      void sharedAudioContext.resume().catch(() => {});
    }
    return sharedAudioContext;
  } catch {
    return null;
  }
}

export function playTaskNotificationTone(
  kind: "succeeded" | "failed",
  tone: TaskNotificationTone,
  volume: number,
): boolean {
  if (tone === "off") return false;
  const ctx = getAudioContext();
  if (!ctx) return false;

  try {
    const now = ctx.currentTime;
    const master = ctx.createGain();
    master.gain.setValueAtTime(Math.max(0.02, clampVolume(volume) * 0.28), now);
    master.connect(ctx.destination);

    const scheduleNote = (
      freq: number,
      startOffset: number,
      duration: number,
      type: OscillatorType,
      peak: number,
    ) => {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = type;
      osc.frequency.setValueAtTime(freq, now + startOffset);
      gain.gain.setValueAtTime(0.0001, now + startOffset);
      gain.gain.exponentialRampToValueAtTime(peak, now + startOffset + 0.015);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + startOffset + duration);
      osc.connect(gain);
      gain.connect(master);
      osc.start(now + startOffset);
      osc.stop(now + startOffset + duration + 0.02);
    };

    if (tone === "chime") {
      if (kind === "succeeded") {
        scheduleNote(659.25, 0, 0.22, "sine", 0.9);
        scheduleNote(880.0, 0.11, 0.34, "sine", 1.0);
      } else {
        scheduleNote(440.0, 0, 0.2, "triangle", 0.85);
        scheduleNote(329.63, 0.13, 0.32, "triangle", 0.9);
      }
    } else if (tone === "chord") {
      if (kind === "succeeded") {
        scheduleNote(523.25, 0, 0.35, "sine", 0.75);
        scheduleNote(659.25, 0.06, 0.38, "sine", 0.75);
        scheduleNote(783.99, 0.12, 0.45, "sine", 0.85);
      } else {
        scheduleNote(392.0, 0, 0.26, "sine", 0.75);
        scheduleNote(311.13, 0.1, 0.36, "sine", 0.85);
      }
    } else {
      if (kind === "succeeded") {
        scheduleNote(987.77, 0, 0.09, "sine", 0.8);
      } else {
        scheduleNote(349.23, 0, 0.14, "triangle", 0.8);
      }
    }
    return true;
  } catch {
    return false;
  }
}

function loadStoredPrefs(): StoredPrefs {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as StoredPrefs)
      : {};
  } catch {
    return {};
  }
}

export class TaskNotificationPrefs {
  enabled = $state(true);
  tone = $state<TaskNotificationTone>("chime");
  volume = $state(0.55);
  policy = $state<TaskNotificationPolicy>("smart");
  dockBounce = $state(true);

  constructor() {
    const saved = loadStoredPrefs();
    if (typeof saved.enabled === "boolean") this.enabled = saved.enabled;
    if (typeof saved.tone === "string" && (VALID_TONES as readonly string[]).includes(saved.tone)) {
      this.tone = saved.tone as TaskNotificationTone;
    }
    if (typeof saved.volume === "number") this.volume = clampVolume(saved.volume);
    if (
      typeof saved.policy === "string" &&
      (VALID_POLICIES as readonly string[]).includes(saved.policy)
    ) {
      this.policy = saved.policy as TaskNotificationPolicy;
    }
    if (typeof saved.dockBounce === "boolean") this.dockBounce = saved.dockBounce;
  }

  #persist(): void {
    if (typeof window === "undefined") return;
    try {
      window.localStorage.setItem(
        STORAGE_KEY,
        JSON.stringify({
          enabled: this.enabled,
          tone: this.tone,
          volume: this.volume,
          policy: this.policy,
          dockBounce: this.dockBounce,
        }),
      );
    } catch {
      // Storage is optional in restricted browser contexts.
    }
  }

  setEnabled(value: boolean): void {
    this.enabled = value;
    this.#persist();
  }

  setTone(value: TaskNotificationTone): void {
    this.tone = value;
    this.#persist();
  }

  setVolume(value: number): void {
    this.volume = clampVolume(value);
    this.#persist();
  }

  setPolicy(value: TaskNotificationPolicy): void {
    this.policy = value;
    this.#persist();
  }

  setDockBounce(value: boolean): void {
    this.dockBounce = value;
    this.#persist();
  }

  play(kind: "succeeded" | "failed", toneOverride?: TaskNotificationTone): boolean {
    return playTaskNotificationTone(kind, toneOverride ?? this.tone, this.volume);
  }
}
