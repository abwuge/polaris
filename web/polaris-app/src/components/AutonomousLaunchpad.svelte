<script lang="ts">
  import { onDestroy, type Snippet } from "svelte";
  import polarisIcon from "../../../../assets/branding/polaris-icon.svg";
  import {
    Check,
    ChevronLeft,
    ChevronRight,
    History,
    KeyRound,
    Layers,
    LoaderCircle,
    MessageCircle,
    Orbit,
    PanelBottom,
    RotateCcw,
    Search,
    Square,
    Trash2,
    X,
  } from "@lucide/svelte";
  import type {
    AutonomousFeedbackKind,
    AutonomousItem,
    AutonomousItemKind,
    AutonomousLaunchpadStyle,
    PendingSigningIntegration,
    TaskRow,
  } from "../lib/protocol/generated";
  import {
    computeOrbitCap,
    filterHistoryTasks,
    filterPendingSigning,
    filterTriageItems,
    groupHistoryStatuses,
    groupHistoryWorkspaces,
    groupPendingSigningWorkspaces,
    groupTriageKinds,
    groupTriageWorkspaces,
    orderTriageItems,
    pickNextIdAfterRemoval,
    resolveQueueIndex,
    stepQueueId,
    type HistoryStatusFilter,
    type HistoryStatusGroupKey,
    type TriageKindFilter,
  } from "../lib/autonomous-triage";
  import { protectComposition } from "../lib/composition";
  import { formatDocumentEntitiesPlainText } from "../lib/conversation-link";
  import { t, taskStatusLabel } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import {
    buildAutonomousHistoryTasks,
    formatRelativeTime,
    isRunningStatus,
    taskDisplayTitle,
    workspaceShortName,
  } from "../lib/sidebar-tasks";
  import AutonomousModal, { type AutonomousModalTarget } from "./AutonomousModal.svelte";

  interface Rect {
    x: number;
    y: number;
    w: number;
    h: number;
  }

  interface OrbitPlacement {
    item: AutonomousItem;
    x: number;
    y: number;
    w: number;
    h: number;
    angle: number;
    scale: number;
    driftDur: number;
    driftDelay: number;
    driftX: number;
    driftY: number;
  }

  interface PendingUndoEntry {
    item: AutonomousItem;
    action: "dismiss" | "accept";
  }

  const UNDO_GRACE_MS = 5000;

  let {
    session,
    onOpen,
    children,
  }: {
    session: Session;
    onOpen: (id: string) => void;
    children: Snippet;
  } = $props();

  let launchpadEl = $state<HTMLDivElement>();
  let innerEl = $state<HTMLDivElement>();
  let containerSize = $state({ w: 1120, h: 760 });
  let safeRect = $state<Rect>({ x: 190, y: 170, w: 740, h: 360 });

  let modalTarget = $state<AutonomousModalTarget | null>(null);
  let modalQueueIds = $state<string[]>([]);
  let modalRevision = 0;
  let activeAskId = $state<string | null>(null);
  let speechBusy = $state(false);
  let dockExpanded = $state(false);
  let dockWorkspaceFilter = $state<string>("all");
  let trayOpen = $state(false);
  let trayWorkspaceFilter = $state<string>("all");
  let trayKindFilter = $state<TriageKindFilter>("all");
  let trayUnreadOnly = $state(false);
  let trayQuery = $state("");
  let trayAnchorEl = $state<HTMLDivElement>();
  let undoToastEl = $state<HTMLDivElement>();
  let historyOpen = $state(false);
  let historyStatusFilter = $state<HistoryStatusFilter>("all");
  let historyWorkspaceFilter = $state<string>("all");
  let historyQuery = $state("");
  let historyAnchorEl = $state<HTMLDivElement>();
  let historyBusyId = $state<string | null>(null);
  let signingOpen = $state(false);
  let signingWorkspaceFilter = $state<string>("all");
  let signingQuery = $state("");
  let signingAnchorEl = $state<HTMLDivElement>();
  let signingBusy = $state(false);
  let signingBusyId = $state<string | null>(null);
  let nowMs = $state(Date.now());
  let pendingUndo = $state<PendingUndoEntry[]>([]);
  let committingIds = $state<string[]>([]);
  let undoTimer: number | null = null;

  $effect(() => {
    if (!trayOpen && !historyOpen && !signingOpen) return;
    nowMs = Date.now();
    const timer = window.setInterval(() => {
      nowMs = Date.now();
    }, 60_000);
    return () => window.clearInterval(timer);
  });

  let dragOffsets = $state<Record<string, { dx: number; dy: number }>>({});
  let draggingId = $state<string | null>(null);
  let activeDrag: {
    id: string;
    pointerId: number;
    startX: number;
    startY: number;
    origDx: number;
    origDy: number;
    baseX: number;
    baseY: number;
    w: number;
    h: number;
    moved: boolean;
  } | null = null;
  let suppressClickId = "";

  const rawActiveItems = $derived(
    (session.autonomous?.items ?? []).filter((item) => item.status === "active"),
  );

  const hiddenItemIds = $derived(
    new Set([...pendingUndo.map((entry) => entry.item.id), ...committingIds]),
  );

  const activeItems = $derived(
    rawActiveItems.filter((item) => !hiddenItemIds.has(item.id)),
  );

  const activeById = $derived(
    new Map(activeItems.map((item) => [item.id, item])),
  );

  const showOnboardingBubble = $derived(
    Boolean(session.autonomous?.needs_onboarding && session.ready),
  );

  const askItems = $derived(
    showOnboardingBubble
      ? []
      : activeItems.filter((item) => item.kind === "ask"),
  );

  const askIndex = $derived(resolveQueueIndex(askItems, activeAskId));

  const askItem = $derived(askIndex >= 0 ? askItems[askIndex] : null);

  const nonAskItems = $derived(
    activeItems.filter((item) => item.kind !== "ask"),
  );

  const floatingItems = $derived(
    nonAskItems.filter((item) => item.kind !== "done"),
  );

  const doneItems = $derived(
    nonAskItems.filter((item) => item.kind === "done"),
  );

  const layoutStyle = $derived<AutonomousLaunchpadStyle>(
    session.autonomous?.settings.launchpad_style ?? "orbit",
  );

  const trayItems = $derived(
    orderTriageItems(activeItems, !showOnboardingBubble),
  );

  const trayWorkspaces = $derived(groupTriageWorkspaces(trayItems));

  const trayKinds = $derived(groupTriageKinds(trayItems));

  const effectiveTrayWorkspace = $derived(
    trayWorkspaceFilter !== "all" && trayWorkspaces.some((ws) => ws.key === trayWorkspaceFilter)
      ? trayWorkspaceFilter
      : "all",
  );

  const effectiveTrayKind = $derived<TriageKindFilter>(
    trayKindFilter !== "all" && trayKinds.some((group) => group.kind === trayKindFilter)
      ? trayKindFilter
      : "all",
  );

  const trayUnreadCount = $derived(
    trayItems.filter((item) => item.unread).length,
  );

  const filteredTrayItems = $derived(
    filterTriageItems(
      trayItems,
      effectiveTrayWorkspace,
      trayUnreadOnly,
      effectiveTrayKind,
      trayQuery,
    ),
  );

  const trayFiltersActive = $derived(
    effectiveTrayWorkspace !== "all" ||
      trayUnreadOnly ||
      effectiveTrayKind !== "all" ||
      trayQuery.trim().length > 0,
  );

  const showTraySearch = $derived(
    trayItems.length >= 4 || trayQuery.trim().length > 0,
  );

  $effect(() => {
    if (trayWorkspaceFilter !== "all" && !trayWorkspaces.some((ws) => ws.key === trayWorkspaceFilter)) {
      trayWorkspaceFilter = "all";
    }
    if (trayKindFilter !== "all" && !trayKinds.some((group) => group.kind === trayKindFilter)) {
      trayKindFilter = "all";
    }
  });

  const batchDismissableItems = $derived(
    filteredTrayItems.filter((item) => item.kind === "preview" || item.kind === "topic"),
  );

  const batchDoneItems = $derived(
    filteredTrayItems.filter((item) => item.kind === "done"),
  );

  const orbitCap = $derived(computeOrbitCap(containerSize.w, containerSize.h));

  const orbitVisibleItems = $derived(floatingItems.slice(0, orbitCap));

  const orbitOverflowCount = $derived(
    Math.max(0, floatingItems.length - orbitCap),
  );

  const showTrayAnchor = $derived(
    (layoutStyle === "tray" && trayItems.length > 0) ||
      (layoutStyle === "orbit" && (orbitOverflowCount > 0 || (trayOpen && trayItems.length > 0))),
  );

  const showSwitcher = $derived(
    Boolean(session.autonomous?.settings.enabled || activeItems.length > 0),
  );

  const historyTasks = $derived(buildAutonomousHistoryTasks(session.tasks));

  const historyStatuses = $derived(groupHistoryStatuses(historyTasks));

  const historyWorkspaces = $derived(groupHistoryWorkspaces(historyTasks));

  const effectiveHistoryStatus = $derived<HistoryStatusFilter>(
    historyStatusFilter !== "all" &&
      historyStatuses.some((group) => group.status === historyStatusFilter)
      ? historyStatusFilter
      : "all",
  );

  const effectiveHistoryWorkspace = $derived(
    historyWorkspaceFilter !== "all" &&
      historyWorkspaces.some((ws) => ws.key === historyWorkspaceFilter)
      ? historyWorkspaceFilter
      : "all",
  );

  const filteredHistoryTasks = $derived(
    filterHistoryTasks(
      historyTasks,
      effectiveHistoryStatus,
      effectiveHistoryWorkspace,
      historyQuery,
    ),
  );

  const historyFiltersActive = $derived(
    effectiveHistoryStatus !== "all" ||
      effectiveHistoryWorkspace !== "all" ||
      historyQuery.trim().length > 0,
  );

  const showHistorySearch = $derived(
    historyTasks.length > 4 || historyQuery.trim().length > 0,
  );

  $effect(() => {
    if (
      historyStatusFilter !== "all" &&
      !historyStatuses.some((group) => group.status === historyStatusFilter)
    ) {
      historyStatusFilter = "all";
    }
    if (
      historyWorkspaceFilter !== "all" &&
      !historyWorkspaces.some((ws) => ws.key === historyWorkspaceFilter)
    ) {
      historyWorkspaceFilter = "all";
    }
  });

  const backgroundRunningCount = $derived(
    historyTasks.filter((task) => task.autonomous_background && isRunningStatus(task.status)).length,
  );

  const pendingSigning = $derived<PendingSigningIntegration[]>(
    session.autonomous?.pending_signing ?? [],
  );

  const signingWorkspaces = $derived(groupPendingSigningWorkspaces(pendingSigning));

  const effectiveSigningWorkspace = $derived(
    signingWorkspaceFilter !== "all" &&
      signingWorkspaces.some((ws) => ws.key === signingWorkspaceFilter)
      ? signingWorkspaceFilter
      : "all",
  );

  const filteredSigning = $derived(
    filterPendingSigning(pendingSigning, effectiveSigningWorkspace, signingQuery),
  );

  const signingFilterActive = $derived(
    effectiveSigningWorkspace !== "all" || signingQuery.trim().length > 0,
  );

  const showSigningSearch = $derived(
    pendingSigning.length > 3 || signingQuery.trim().length > 0,
  );

  $effect(() => {
    if (
      signingWorkspaceFilter !== "all" &&
      !signingWorkspaces.some((ws) => ws.key === signingWorkspaceFilter)
    ) {
      signingWorkspaceFilter = "all";
    }
  });

  $effect(() => {
    if (signingOpen && pendingSigning.length === 0) {
      signingOpen = false;
    }
    if (!signingOpen && (signingWorkspaceFilter !== "all" || signingQuery !== "")) {
      signingWorkspaceFilter = "all";
      signingQuery = "";
    }
  });

  function kindLabel(kind: AutonomousItemKind): string {
    switch (kind) {
      case "ask":
        return t("autonomous.kind.ask");
      case "preview":
        return t("autonomous.kind.preview");
      case "topic":
        return t("autonomous.kind.topic");
      case "done":
        return t("autonomous.kind.done");
    }
  }

  function historyStatusLabel(status: HistoryStatusGroupKey): string {
    switch (status) {
      case "running":
        return t("status.task.running");
      case "succeeded":
        return t("status.task.succeeded");
      case "failed":
        return t("status.task.failed");
      case "halted":
        return t("status.task.halted");
    }
  }

  const showHistoryButton = $derived(
    Boolean(session.autonomous?.settings.enabled || historyTasks.length > 0),
  );

  const showCorner = $derived(
    showTrayAnchor || showSwitcher || showHistoryButton || pendingSigning.length > 0,
  );

  const isNarrow = $derived(containerSize.w <= 820);

  const hasNarrowOrbit = $derived(
    layoutStyle === "orbit" && orbitVisibleItems.length > 0 && isNarrow,
  );

  const dockWorkspaces = $derived(groupTriageWorkspaces(floatingItems));

  const effectiveDockWorkspace = $derived(
    dockExpanded && dockWorkspaceFilter !== "all" && dockWorkspaces.some((ws) => ws.key === dockWorkspaceFilter)
      ? dockWorkspaceFilter
      : "all",
  );

  const filteredDockItems = $derived(
    effectiveDockWorkspace === "all"
      ? floatingItems
      : floatingItems.filter((item) => item.workspace === effectiveDockWorkspace),
  );

  const visibleDockItems = $derived(
    dockExpanded ? filteredDockItems : floatingItems.slice(0, 4),
  );

  const hiddenDockCount = $derived(
    Math.max(0, floatingItems.length - 4),
  );

  const modalQueue = $derived.by(() => {
    if (!modalTarget || modalTarget.mode !== "item") return [] as AutonomousItem[];
    const resolved: AutonomousItem[] = [];
    for (const id of modalQueueIds) {
      const matched = activeById.get(id);
      if (matched) resolved.push(matched);
    }
    return resolved;
  });

  const modalQueueIndex = $derived.by(() => {
    const current = modalTarget;
    if (!current || current.mode !== "item") return -1;
    return modalQueue.findIndex((item) => item.id === current.item.id);
  });

  const undoToastLabel = $derived.by(() => {
    if (pendingUndo.length === 0) return "";
    const allDismiss = pendingUndo.every((entry) => entry.action === "dismiss");
    const allAccept = pendingUndo.every((entry) => entry.action === "accept");
    if (allDismiss && pendingUndo.length === 1) {
      return t("autonomous.undo.dismissedSingle", { title: pendingUndo[0].item.title });
    }
    if (allDismiss) {
      return t("autonomous.undo.dismissedCount", { count: pendingUndo.length });
    }
    if (allAccept) {
      return t("autonomous.undo.acknowledgedCount", { count: pendingUndo.length });
    }
    return t("autonomous.undo.mixedCount", { count: pendingUndo.length });
  });

  function hashString(input: string): number {
    let h = 2166136261 >>> 0;
    for (let i = 0; i < input.length; i++) {
      h ^= input.charCodeAt(i);
      h = Math.imul(h, 16777619) >>> 0;
    }
    return h >>> 0;
  }

  function makeRng(seedStr: string): () => number {
    let state = hashString(seedStr) || 1;
    return () => {
      state = (state + 0x6d2b79f5) >>> 0;
      let v = Math.imul(state ^ (state >>> 15), 1 | state);
      v = (v + Math.imul(v ^ (v >>> 7), 61 | v)) ^ v;
      return ((v ^ (v >>> 14)) >>> 0) / 4294967296;
    };
  }

  function rectsOverlap(a: Rect, b: Rect, pad = 0): boolean {
    return !(
      a.x + a.w + pad <= b.x ||
      b.x + b.w + pad <= a.x ||
      a.y + a.h + pad <= b.y ||
      b.y + b.h + pad <= a.y
    );
  }

  function rectDistance(a: Rect, b: Rect): number {
    const dx = Math.max(0, b.x - (a.x + a.w), a.x - (b.x + b.w));
    const dy = Math.max(0, b.y - (a.y + a.h), a.y - (b.y + b.h));
    return Math.hypot(dx, dy);
  }

  function overlapArea(a: Rect, b: Rect): number {
    const ox = Math.max(0, Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x));
    const oy = Math.max(0, Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y));
    return ox * oy;
  }

  function bubbleFootprint(kind: AutonomousItem["kind"], narrow: boolean): { w: number; h: number } {
    if (narrow) {
      if (kind === "preview") return { w: 168, h: 52 };
      if (kind === "done") return { w: 132, h: 34 };
      return { w: 156, h: 38 };
    }
    if (kind === "preview") return { w: 208, h: 66 };
    if (kind === "done") return { w: 152, h: 36 };
    return { w: 186, h: 42 };
  }

  function clamp(val: number, min: number, max: number): number {
    if (max < min) return min;
    return Math.min(max, Math.max(min, val));
  }

  const orbitPlacements = $derived.by((): OrbitPlacement[] => {
    if (layoutStyle !== "orbit" || orbitVisibleItems.length === 0) return [];
    const W = Math.max(320, containerSize.w);
    const H = Math.max(460, containerSize.h);
    const narrow = W <= 820;

    // Safe central hero + composer zone + subtle bottom-right switcher/overflow corner.
    const centerSafe: Rect = {
      x: safeRect.x - (narrow ? 6 : 16),
      y: safeRect.y - (narrow ? 10 : 14),
      w: safeRect.w + (narrow ? 12 : 32),
      h: safeRect.h + (narrow ? 20 : 28),
    };
    const cornerWidth = showTrayAnchor ? 316 : 216;
    const switcherSafe: Rect = {
      x: W - cornerWidth,
      y: H - 56,
      w: cornerWidth - 8,
      h: 48,
    };

    const placed: Rect[] = [];
    const results: OrbitPlacement[] = [];

    for (let idx = 0; idx < orbitVisibleItems.length; idx++) {
      const item = orbitVisibleItems[idx];
      const rng = makeRng(item.id);
      const { w, h } = bubbleFootprint(item.kind, narrow);
      const sign = rng() < 0.5 ? -1 : 1;
      const angle = Number((sign * (1.1 + rng() * 3.1)).toFixed(2));
      const scale = Number((0.93 + rng() * 0.12).toFixed(3));
      const driftDur = Number((5.0 + rng() * 3.5).toFixed(2));
      const driftDelay = Number((-(rng() * 7.5)).toFixed(2));
      const driftX = Number(((rng() < 0.5 ? -1 : 1) * (2.5 + rng() * 3.5)).toFixed(1));
      const driftY = Number(((rng() < 0.5 ? -1 : 1) * (3.5 + rng() * 4.5)).toFixed(1));

      const marginX = narrow ? 10 : 18;
      const marginTop = narrow ? 10 : 18;
      const marginBottom = narrow ? 48 : 24;

      const candidates: Rect[] = [];
      const addCandidate = (x: number, y: number) => {
        candidates.push({
          x: Math.round(clamp(x, marginX, W - w - marginX)),
          y: Math.round(clamp(y, marginTop, H - h - marginBottom)),
          w,
          h,
        });
      };

      if (narrow) {
        // Asymmetric staggered clouds above and below the central composer.
        const topMaxY = Math.max(marginTop + 6, centerSafe.y - h - 8);
        const botMinY = Math.min(H - h - marginBottom, centerSafe.y + centerSafe.h + 8);
        const botMaxY = Math.max(botMinY, H - h - marginBottom);
        for (let c = 0; c < 18; c++) {
          const onTop = (c + idx) % 2 === 0;
          const x = marginX + rng() * Math.max(10, W - w - marginX * 2);
          const y = onTop
            ? marginTop + rng() * Math.max(4, topMaxY - marginTop)
            : botMinY + rng() * Math.max(4, botMaxY - botMinY);
          addCandidate(x, y);
        }
      } else {
        const leftMaxX = centerSafe.x - w - 14;
        const rightMinX = centerSafe.x + centerSafe.w + 14;
        const rightMaxX = W - w - marginX;
        const topMaxY = centerSafe.y - h - 12;
        const botMinY = centerSafe.y + centerSafe.h + 12;
        const botMaxY = H - h - marginBottom;

        if (leftMaxX >= marginX + 6) {
          for (let c = 0; c < 14; c++) {
            addCandidate(
              marginX + rng() * (leftMaxX - marginX),
              marginTop + rng() * Math.max(10, H - h - marginTop - marginBottom),
            );
          }
        }
        if (rightMaxX >= rightMinX + 6) {
          for (let c = 0; c < 14; c++) {
            addCandidate(
              rightMinX + rng() * (rightMaxX - rightMinX),
              marginTop + rng() * Math.max(10, H - h - marginTop - 60),
            );
          }
        }
        if (topMaxY >= marginTop + 4) {
          for (let c = 0; c < 12; c++) {
            addCandidate(
              marginX + 20 + rng() * Math.max(10, W - w - marginX * 2 - 40),
              marginTop + rng() * Math.max(4, topMaxY - marginTop),
            );
          }
        }
        if (botMaxY >= botMinY + 4) {
          for (let c = 0; c < 12; c++) {
            addCandidate(
              marginX + 20 + rng() * Math.max(10, W - w - marginX * 2 - 130),
              botMinY + rng() * Math.max(4, botMaxY - botMinY),
            );
          }
        }
        if (candidates.length === 0) {
          for (let c = 0; c < 16; c++) {
            const onTop = c % 2 === 0;
            addCandidate(
              marginX + rng() * Math.max(10, W - w - marginX * 2),
              onTop ? marginTop + rng() * 28 : H - h - 56 - rng() * 20,
            );
          }
        }
      }

      let best = candidates[0] ?? { x: marginX, y: marginTop, w, h };
      let bestScore = -Infinity;

      for (const cand of candidates) {
        const hitSafe = rectsOverlap(cand, centerSafe, 4);
        const hitSwitcher = rectsOverlap(cand, switcherSafe, 6);
        const hitPlaced = placed.some((p) => rectsOverlap(cand, p, narrow ? 8 : 14));

        let score = 0;
        if (hitSafe) score -= 10_000 + overlapArea(cand, centerSafe);
        if (hitSwitcher) score -= 4_000;
        if (hitPlaced) {
          let totalOverlap = 0;
          for (const p of placed) totalOverlap += overlapArea(cand, p);
          score -= 5_000 + totalOverlap;
        }

        // Encourage comfortable breathing room between bubbles without pushing all of them to corners.
        if (placed.length > 0) {
          const minPeerDist = Math.min(...placed.map((p) => rectDistance(cand, p)));
          score += Math.min(minPeerDist, 190) * 1.4;
        }

        // Soft preference for hovering organically near the central workspace rather than rigid corners.
        const distToSafe = rectDistance(cand, centerSafe);
        score -= Math.abs(distToSafe - (narrow ? 14 : 62)) * 0.45;

        // Avoid pinning exactly to screen corners.
        const edgeDist = Math.min(cand.x, W - (cand.x + cand.w), cand.y, H - (cand.y + cand.h));
        score += Math.min(edgeDist, 42) * 0.7;

        // Deterministic organic jitter so sibling items feel hand-scattered.
        score += rng() * 34;

        if (score > bestScore) {
          bestScore = score;
          best = cand;
        }
      }

      placed.push(best);
      results.push({
        item,
        x: best.x,
        y: best.y,
        w,
        h,
        angle,
        scale,
        driftDur,
        driftDelay,
        driftX,
        driftY,
      });
    }

    return results;
  });

  function measureLayout(): void {
    if (!launchpadEl) return;
    const w = launchpadEl.clientWidth;
    const h = Math.max(launchpadEl.clientHeight, launchpadEl.scrollHeight);
    if (w > 0 && h > 0) {
      containerSize = { w, h };
    }
    if (innerEl) {
      safeRect = {
        x: innerEl.offsetLeft,
        y: innerEl.offsetTop,
        w: innerEl.offsetWidth,
        h: innerEl.offsetHeight,
      };
    }
  }

  $effect(() => {
    const lp = launchpadEl;
    const inner = innerEl;
    if (!lp) return;
    measureLayout();
    const observer = new ResizeObserver(() => measureLayout());
    observer.observe(lp);
    if (inner) observer.observe(inner);
    return () => observer.disconnect();
  });

  $effect(() => {
    showOnboardingBubble;
    askItem?.id;
    askItems.length;
    nonAskItems.length;
    layoutStyle;
    const frame = requestAnimationFrame(() => measureLayout());
    return () => cancelAnimationFrame(frame);
  });

  async function actOnItem(item: AutonomousItem, action: AutonomousFeedbackKind, note?: string) {
    const result = await session.actOnAutonomousItem(
      item.id, action, note, action === "reply" ? crypto.randomUUID() : undefined,
    );
    if ("error" in result) {
      session.fail(result.error);
      return null;
    }
    return result.taskId;
  }

  function clearUndoTimer(): void {
    if (undoTimer !== null) {
      window.clearTimeout(undoTimer);
      undoTimer = null;
    }
  }

  async function flushPendingUndo(): Promise<void> {
    clearUndoTimer();
    const entries = pendingUndo;
    if (entries.length === 0) return;
    pendingUndo = [];
    const batchIds = entries.map((entry) => entry.item.id);
    committingIds = [...committingIds, ...batchIds];
    try {
      await Promise.allSettled(
        entries.map((entry) => actOnItem(entry.item, entry.action)),
      );
    } finally {
      const doneSet = new Set(batchIds);
      committingIds = committingIds.filter((id) => !doneSet.has(id));
    }
  }

  function queueSoftAction(items: AutonomousItem[], action: "dismiss" | "accept"): void {
    if (items.length === 0) return;
    const existing = new Set(pendingUndo.map((entry) => entry.item.id));
    const additions: PendingUndoEntry[] = [];
    for (const item of items) {
      if (!existing.has(item.id)) {
        existing.add(item.id);
        additions.push({ item, action });
      }
    }
    if (additions.length === 0) return;

    // Advance activeAskId gracefully if the currently visible ask is being dismissed.
    const currentAsk = askItem;
    if (currentAsk && additions.some((entry) => entry.item.id === currentAsk.id)) {
      const removedIds = new Set(additions.map((entry) => entry.item.id));
      const remainingAskIds = new Set(
        askItems.filter((item) => !removedIds.has(item.id)).map((item) => item.id),
      );
      activeAskId = pickNextIdAfterRemoval(
        askItems.map((item) => item.id),
        currentAsk.id,
        remainingAskIds,
      );
    }

    pendingUndo = [...pendingUndo, ...additions];
    clearUndoTimer();
    undoTimer = window.setTimeout(() => {
      void flushPendingUndo();
    }, UNDO_GRACE_MS);
  }

  function undoPendingAction(): void {
    clearUndoTimer();
    const restoredAsk = pendingUndo.find((entry) => entry.item.kind === "ask")?.item ?? null;
    pendingUndo = [];
    if (restoredAsk) {
      activeAskId = restoredAsk.id;
    }
  }

  onDestroy(() => {
    void flushPendingUndo();
  });

  function showModal(target: AutonomousModalTarget | null): void {
    modalRevision++;
    modalTarget = target;
    if (!target) modalQueueIds = [];
  }

  function defaultQueueForItem(item: AutonomousItem): string[] {
    if (item.kind === "ask") return askItems.map((entry) => entry.id);
    if (item.kind === "done") return doneItems.map((entry) => entry.id);
    return floatingItems.map((entry) => entry.id);
  }

  function openItemModal(item: AutonomousItem, queueIds?: string[]): void {
    const resolvedQueue = queueIds && queueIds.length > 0 ? queueIds : defaultQueueForItem(item);
    modalQueueIds = resolvedQueue.includes(item.id) ? resolvedQueue : [item.id, ...resolvedQueue];
    if (item.kind === "ask") {
      activeAskId = item.id;
    }
    showModal({ mode: "item", item });
    if (item.unread) {
      void actOnItem(item, "open");
    }
  }

  function handleModalStep(delta: -1 | 1): void {
    if (!modalTarget || modalTarget.mode !== "item" || modalQueue.length <= 1) return;
    const nextId = stepQueueId(modalQueue, modalTarget.item.id, delta);
    if (!nextId || nextId === modalTarget.item.id) return;
    const nextItem = activeById.get(nextId);
    if (!nextItem) return;
    openItemModal(nextItem, modalQueue.map((entry) => entry.id));
  }

  function handleModalAdvanceAfterDismiss(dismissedId: string): boolean {
    const remainingIds = new Set(
      activeItems.filter((entry) => entry.id !== dismissedId).map((entry) => entry.id),
    );
    const nextId = pickNextIdAfterRemoval(modalQueueIds, dismissedId, remainingIds);
    if (!nextId) {
      modalQueueIds = [];
      return false;
    }
    const nextItem = activeById.get(nextId);
    if (!nextItem) {
      modalQueueIds = [];
      return false;
    }
    const nextQueueIds = modalQueueIds.filter((id) => id !== dismissedId && remainingIds.has(id));
    openItemModal(nextItem, nextQueueIds);
    return true;
  }

  function stepAsk(delta: -1 | 1): void {
    if (askItems.length <= 1) return;
    activeAskId = stepQueueId(askItems, askItem?.id ?? null, delta);
  }

  async function handleAcknowledgeDone(item: AutonomousItem, event: MouseEvent): Promise<void> {
    event.stopPropagation();
    await actOnItem(item, "accept");
  }

  $effect(() => {
    const targetId = session.pendingAutonomousModalItemId;
    if (!targetId) return;
    const matched = activeItems.find((item) => item.id === targetId);
    if (!matched) return;
    session.pendingAutonomousModalItemId = null;
    trayOpen = false;
    openItemModal(matched);
  });

  async function handleStartOnboarding(): Promise<void> {
    if (speechBusy) return;
    const existingTaskId = session.autonomous?.onboarding_task_id;
    if (existingTaskId) {
      showModal({ mode: "onboarding", taskId: existingTaskId });
      return;
    }
    speechBusy = true;
    const revision = modalRevision;
    try {
      const taskId = await session.startAutonomousOnboarding();
      if (taskId && revision === modalRevision) {
        showModal({ mode: "onboarding", taskId });
      }
    } finally {
      speechBusy = false;
    }
  }

  async function handleDismissOnboarding(): Promise<void> {
    if (speechBusy) return;
    speechBusy = true;
    try {
      await session.dismissAutonomousOnboarding();
    } finally {
      speechBusy = false;
    }
  }

  async function handleAskQuickReply(item: AutonomousItem, reply: string): Promise<void> {
    if (speechBusy) return;
    speechBusy = true;
    const revision = modalRevision;
    try {
      const started = await actOnItem(item, "reply", reply);
      if (started && revision === modalRevision) {
        showModal({ mode: "item", item: { ...item, task_id: started, status: "accepted" } });
      }
    } finally {
      speechBusy = false;
    }
  }

  function handleDismissAsk(item: AutonomousItem): void {
    if (speechBusy) return;
    queueSoftAction([item], "dismiss");
  }

  function handleQuickDismissItem(item: AutonomousItem, event: MouseEvent): void {
    event.stopPropagation();
    queueSoftAction([item], "dismiss");
  }

  function handlePageHide(): void {
    void flushPendingUndo();
  }

  function handleBubblePointerDown(placement: OrbitPlacement, event: PointerEvent): void {
    if (event.button !== 0) return;
    const current = dragOffsets[placement.item.id] ?? { dx: 0, dy: 0 };
    activeDrag = {
      id: placement.item.id,
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      origDx: current.dx,
      origDy: current.dy,
      baseX: placement.x,
      baseY: placement.y,
      w: placement.w,
      h: placement.h,
      moved: false,
    };
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
  }

  function handleBubblePointerMove(event: PointerEvent): void {
    if (!activeDrag || activeDrag.pointerId !== event.pointerId) return;
    const deltaX = event.clientX - activeDrag.startX;
    const deltaY = event.clientY - activeDrag.startY;
    if (!activeDrag.moved && Math.hypot(deltaX, deltaY) > 6) {
      activeDrag.moved = true;
      draggingId = activeDrag.id;
    }
    if (!activeDrag.moved) return;

    const minDx = 8 - activeDrag.baseX;
    const maxDx = containerSize.w - activeDrag.w - 8 - activeDrag.baseX;
    const minDy = 8 - activeDrag.baseY;
    const maxDy = containerSize.h - activeDrag.h - 8 - activeDrag.baseY;

    const nextDx = clamp(activeDrag.origDx + deltaX, minDx, maxDx);
    const nextDy = clamp(activeDrag.origDy + deltaY, minDy, maxDy);
    dragOffsets = {
      ...dragOffsets,
      [activeDrag.id]: { dx: nextDx, dy: nextDy },
    };
  }

  function handleBubblePointerUp(event: PointerEvent): void {
    if (!activeDrag || activeDrag.pointerId !== event.pointerId) return;
    const finished = activeDrag;
    activeDrag = null;
    draggingId = null;
    try {
      (event.currentTarget as HTMLElement).releasePointerCapture(event.pointerId);
    } catch {
      // Ignore if pointer capture already released.
    }
    if (finished.moved) {
      suppressClickId = finished.id;
      window.setTimeout(() => {
        if (suppressClickId === finished.id) suppressClickId = "";
      }, 60);
    }
  }

  const desktop = typeof window !== "undefined" && Boolean(window.__POLARIS_BOOTSTRAP__);

  function itemTooltip(item: AutonomousItem): string {
    const raw = item.summary ? `${item.title}\n${item.summary}` : item.title;
    const ws = item.workspace?.trim() || session.activeWorkspace;
    return formatDocumentEntitiesPlainText(raw, window.location, {
      desktop,
      resolveTitle: (id) => session.conversationTitle(id),
      resolveReference: (ref) => session.resolveConversationReference(ref),
      resolveGitCommit: ws ? (hash) => session.getGitCommit(ws, hash) : undefined,
    });
  }

  function handleBubbleClick(item: AutonomousItem): void {
    if (suppressClickId === item.id) {
      suppressClickId = "";
      return;
    }
    openItemModal(item);
  }

  function setLayout(style: AutonomousLaunchpadStyle): void {
    if (layoutStyle === style) return;
    trayOpen = false;
    void session.setAutonomousLaunchpadStyle(style);
  }

  function toggleTray(): void {
    trayOpen = !trayOpen;
    if (trayOpen) {
      historyOpen = false;
      signingOpen = false;
    }
  }

  function toggleHistory(): void {
    historyOpen = !historyOpen;
    if (historyOpen) {
      trayOpen = false;
      signingOpen = false;
    }
  }

  function toggleSigning(): void {
    signingOpen = !signingOpen;
    if (signingOpen) {
      trayOpen = false;
      historyOpen = false;
    }
  }

  async function handleRetrySigning(taskIds: string[] = [], event?: MouseEvent): Promise<void> {
    event?.stopPropagation();
    if (signingBusy) return;
    signingBusy = true;
    signingBusyId = taskIds.length === 1 ? taskIds[0] : null;
    try {
      const result = await session.retryPendingIntegrations(taskIds);
      if ("error" in result) {
        session.fail(result.error);
      } else if (result.queued.length > 0) {
        session.notice = t("autonomous.signing.queued", { count: result.queued.length });
      } else {
        session.notice = t("autonomous.signing.noneQueued");
      }
    } finally {
      signingBusy = false;
      signingBusyId = null;
    }
  }

  async function handleHistoryAction(task: TaskRow, event: MouseEvent): Promise<void> {
    event.stopPropagation();
    if (historyBusyId) return;
    historyBusyId = task.id;
    try {
      if (isRunningStatus(task.status)) {
        await session.perform(
          () => session.request({ type: "stop_task", task_id: task.id }),
          t("app.notice.stopRequested"),
        );
      } else {
        await session.perform(
          () => session.request({ type: "delete_task", task_id: task.id }),
          t("app.notice.conversationRemoved"),
        );
      }
    } finally {
      historyBusyId = null;
    }
  }

  function handleWindowKeyDown(event: KeyboardEvent): void {
    if (event.key === "Escape" && !modalTarget) {
      if (trayOpen) trayOpen = false;
      if (historyOpen) historyOpen = false;
      if (signingOpen) signingOpen = false;
    }
  }

  function handleWindowPointerDown(event: PointerEvent): void {
    const target = event.target as Node;
    if (undoToastEl && undoToastEl.contains(target)) return;
    if (trayOpen && trayAnchorEl && !trayAnchorEl.contains(target)) {
      trayOpen = false;
    }
    if (historyOpen && historyAnchorEl && !historyAnchorEl.contains(target)) {
      historyOpen = false;
    }
    if (signingOpen && signingAnchorEl && !signingAnchorEl.contains(target)) {
      signingOpen = false;
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeyDown} onpointerdown={handleWindowPointerDown} onpagehide={handlePageHide} />

<div
  class="launchpad"
  class:layout-orbit={layoutStyle === "orbit"}
  class:has-narrow-orbit={hasNarrowOrbit}
  bind:this={launchpadEl}
>
  {#if layoutStyle === "orbit" && orbitPlacements.length > 0}
    <div class="orbit-layer" aria-label={t("autonomous.title")}>
      {#each orbitPlacements as p (p.item.id)}
        {@const offset = dragOffsets[p.item.id]}
        {@const left = p.x + (offset?.dx ?? 0)}
        {@const top = p.y + (offset?.dy ?? 0)}
        {@const isDragging = draggingId === p.item.id}
        <button
          type="button"
          class="orbit-bubble shape-{p.item.kind}"
          class:is-dragging={isDragging}
          class:is-unread={p.item.unread}
          style="left:{left}px; top:{top}px; max-width:{p.w}px; --rot:{p.angle}deg; --sc:{p.scale}; --dur:{p.driftDur}s; --delay:{p.driftDelay}s; --dx:{p.driftX}px; --dy:{p.driftY}px;"
          title={itemTooltip(p.item)}
          onpointerdown={(event) => handleBubblePointerDown(p, event)}
          onpointermove={handleBubblePointerMove}
          onpointerup={handleBubblePointerUp}
          onpointercancel={handleBubblePointerUp}
          onclick={() => handleBubbleClick(p.item)}
        >
          <span class="kind-dot kind-{p.item.kind}" aria-hidden="true"></span>
          <span class="orbit-body">
            <span class="orbit-title">{p.item.title}</span>
            {#if p.item.kind === "preview" && !isNarrow && (p.item.workspace || p.item.cost_summary)}
              <span class="orbit-sub">
                {p.item.workspace ? workspaceShortName(p.item.workspace) : p.item.cost_summary}
              </span>
            {/if}
          </span>
        </button>
      {/each}
    </div>
  {/if}

  <div class="launchpad-inner" bind:this={innerEl}>
    <header class="launchpad-hero">
      <img
        class="hero-emblem"
        class:has-speech={showOnboardingBubble || Boolean(askItem)}
        src={polarisIcon}
        alt="Polaris"
      />

      {#if showOnboardingBubble}
        <div class="speech-bubble" role="region" aria-label={t("autonomous.onboarding.title")}>
          <div class="speech-head">
            <span class="kind-dot kind-ask speech-dot" aria-hidden="true"></span>
            <p class="speech-text">{t("autonomous.onboarding.prompt")}</p>
          </div>
          <div class="speech-actions">
            <button
              type="button"
              class="primary sm speech-chip"
              disabled={speechBusy}
              onclick={() => void handleStartOnboarding()}
            >
              {#if speechBusy}
                <LoaderCircle size={12} class="spin" />
              {/if}
              <span>{t("autonomous.onboarding.chat")}</span>
            </button>
            <button
              type="button"
              class="ghost sm speech-chip"
              disabled={speechBusy}
              onclick={() => void handleDismissOnboarding()}
            >
              {t("autonomous.onboarding.manual")}
            </button>
          </div>
        </div>
      {:else if askItem}
        <div class="speech-bubble" role="region" aria-label={askItem.title}>
          {#if askItems.length > 1}
            <div
              class="speech-queue-bar"
              role="group"
              aria-label={t("autonomous.ask.queueLabel", { current: askIndex + 1, total: askItems.length })}
            >
              <div class="speech-queue-meta">
                <span class="speech-queue-pill tabular" data-autonomous-ask-counter>
                  {askIndex + 1}/{askItems.length}
                </span>
                {#if askItem.workspace}
                  <span class="speech-ws-pill">{workspaceShortName(askItem.workspace)}</span>
                {/if}
              </div>
              <div class="speech-queue-nav">
                <button
                  type="button"
                  class="icon-btn speech-nav-btn"
                  data-autonomous-ask-prev
                  aria-label={t("autonomous.ask.prev")}
                  title={t("autonomous.ask.prev")}
                  disabled={speechBusy}
                  onclick={() => stepAsk(-1)}
                >
                  <ChevronLeft size={13} />
                </button>
                <button
                  type="button"
                  class="icon-btn speech-nav-btn"
                  data-autonomous-ask-next
                  aria-label={t("autonomous.ask.next")}
                  title={t("autonomous.ask.next")}
                  disabled={speechBusy}
                  onclick={() => stepAsk(1)}
                >
                  <ChevronRight size={13} />
                </button>
              </div>
            </div>
          {/if}
          <div class="speech-head">
            <span class="kind-dot kind-ask speech-dot" aria-hidden="true"></span>
            <div class="speech-copy">
              <div class="speech-title-row">
                <strong class="speech-title">{askItem.title}</strong>
                {#if askItems.length === 1 && askItem.workspace}
                  <span class="speech-ws-pill">{workspaceShortName(askItem.workspace)}</span>
                {/if}
              </div>
              {#if askItem.summary && askItem.summary !== askItem.title}
                <p class="speech-sub">{askItem.summary}</p>
              {/if}
            </div>
            <div class="speech-tools">
              <button
                type="button"
                class="icon-btn speech-icon-btn"
                aria-label={t("autonomous.ask.expand")}
                title={t("autonomous.ask.expand")}
                disabled={speechBusy}
                onclick={() => openItemModal(askItem, askItems.map((entry) => entry.id))}
              >
                <MessageCircle size={14} />
              </button>
              <button
                type="button"
                class="icon-btn speech-icon-btn"
                aria-label={t("autonomous.action.dismiss")}
                title={t("autonomous.action.dismiss")}
                disabled={speechBusy}
                onclick={() => handleDismissAsk(askItem)}
              >
                <X size={14} />
              </button>
            </div>
          </div>
          {#if askItem.quick_replies.length > 0}
            <div class="speech-actions">
              {#each askItem.quick_replies as reply (reply)}
                <button
                  type="button"
                  class="sm speech-chip"
                  disabled={speechBusy}
                  onclick={() => void handleAskQuickReply(askItem, reply)}
                >
                  {reply}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
    </header>

    {@render children()}

    {#if layoutStyle === "dock" && floatingItems.length > 0}
      <div class="dock-section" role="group" aria-label={t("autonomous.title")}>
        {#if dockExpanded && dockWorkspaces.length > 1}
          <div class="dock-filters" role="group" aria-label={t("autonomous.tray.title")}>
            <button
              type="button"
              class="filter-chip"
              class:active={effectiveDockWorkspace === "all"}
              aria-pressed={effectiveDockWorkspace === "all"}
              onclick={() => (dockWorkspaceFilter = "all")}
            >
              <span>{t("autonomous.tray.filterAll")}</span>
              <span class="filter-count tabular">{floatingItems.length}</span>
            </button>
            {#each dockWorkspaces as ws (ws.key)}
              <button
                type="button"
                class="filter-chip"
                class:active={effectiveDockWorkspace === ws.key}
                aria-pressed={effectiveDockWorkspace === ws.key}
                onclick={() => (dockWorkspaceFilter = ws.key)}
              >
                <span>{ws.label}</span>
                <span class="filter-count tabular">{ws.count}</span>
              </button>
            {/each}
          </div>
        {/if}
        <div class="dock-row">
          {#each visibleDockItems as item (item.id)}
            <div class="dock-chip" class:is-unread={item.unread} data-autonomous-dock-item={item.id}>
              <button
                type="button"
                class="dock-bubble"
                title={itemTooltip(item)}
                onclick={() => openItemModal(item, visibleDockItems.map((entry) => entry.id))}
              >
                <span class="kind-dot kind-{item.kind}" aria-hidden="true"></span>
                <span class="dock-title">{item.title}</span>
              </button>
              <button
                type="button"
                class="icon-btn dock-chip-dismiss"
                data-autonomous-dock-dismiss={item.id}
                aria-label={t("autonomous.action.dismiss")}
                title={t("autonomous.action.dismiss")}
                onclick={(event) => handleQuickDismissItem(item, event)}
              >
                <X size={11} />
              </button>
            </div>
          {/each}
          {#if hiddenDockCount > 0}
            <button
              type="button"
              class="dock-more"
              aria-expanded={dockExpanded}
              onclick={() => {
                dockExpanded = !dockExpanded;
                if (!dockExpanded) dockWorkspaceFilter = "all";
              }}
            >
              {dockExpanded
                ? t("autonomous.dock.less")
                : t("autonomous.dock.more", { count: hiddenDockCount })}
            </button>
          {/if}
        </div>
      </div>
    {/if}

    {#if layoutStyle !== "tray" && doneItems.length > 0}
      <div
        class="done-strip"
        data-autonomous-done-strip
        role="region"
        aria-label={t("autonomous.done.stripLabel")}
      >
        {#each doneItems as item (item.id)}
          <div
            class="done-chip"
            class:is-unread={item.unread}
            data-autonomous-done-item={item.id}
          >
            <button
              type="button"
              class="done-chip-main"
              title={itemTooltip(item)}
              onclick={() => openItemModal(item)}
            >
              <span class="kind-dot kind-done" aria-hidden="true"></span>
              <span class="done-chip-title">{item.title}</span>
              {#if item.workspace}
                <span class="done-chip-meta">{workspaceShortName(item.workspace)}</span>
              {/if}
            </button>
            <button
              type="button"
              class="icon-btn done-chip-ack"
              data-autonomous-done-ack={item.id}
              aria-label={t("autonomous.action.acknowledge")}
              title={t("autonomous.action.acknowledge")}
              onclick={(event) => void handleAcknowledgeDone(item, event)}
            >
              <Check size={12} />
            </button>
          </div>
        {/each}
      </div>
    {/if}
  </div>

  {#if showCorner}
    <div class="launchpad-corner">
      {#if showTrayAnchor}
        <div class="tray-anchor" bind:this={trayAnchorEl}>
          {#if trayOpen}
            <div
              class="tray-drawer"
              data-autonomous-tray-drawer
              role="dialog"
              aria-label={t("autonomous.tray.title")}
            >
              <header class="tray-drawer-head">
                <div class="tray-drawer-title-group">
                  <Layers size={13} />
                  <span class="tray-drawer-title">{t("autonomous.tray.title")}</span>
                  <span class="tray-head-count tabular">{trayItems.length}</span>
                </div>
                <button
                  type="button"
                  class="icon-btn tray-close-btn"
                  aria-label={t("common.close")}
                  title={t("common.close")}
                  onclick={() => (trayOpen = false)}
                >
                  <X size={13} />
                </button>
              </header>

              {#if trayWorkspaces.length > 1 || trayKinds.length > 1 || effectiveTrayKind !== "all" || trayUnreadCount > 0 || trayUnreadOnly}
                <div class="tray-filters" role="group" aria-label={t("autonomous.tray.title")}>
                  {#if trayWorkspaces.length > 1}
                    <button
                      type="button"
                      class="filter-chip"
                      class:active={effectiveTrayWorkspace === "all"}
                      data-autonomous-filter-ws="all"
                      aria-pressed={effectiveTrayWorkspace === "all"}
                      onclick={() => (trayWorkspaceFilter = "all")}
                    >
                      <span>{t("autonomous.tray.filterAll")}</span>
                      <span class="filter-count tabular">{trayItems.length}</span>
                    </button>
                    {#each trayWorkspaces as ws (ws.key)}
                      <button
                        type="button"
                        class="filter-chip"
                        class:active={effectiveTrayWorkspace === ws.key}
                        data-autonomous-filter-ws={ws.key}
                        aria-pressed={effectiveTrayWorkspace === ws.key}
                        onclick={() => (trayWorkspaceFilter = ws.key)}
                      >
                        <span>{ws.label}</span>
                        <span class="filter-count tabular">{ws.count}</span>
                      </button>
                    {/each}
                  {/if}
                  {#if trayKinds.length > 1 || effectiveTrayKind !== "all"}
                    {#each trayKinds as group (group.kind)}
                      <button
                        type="button"
                        class="filter-chip"
                        class:active={effectiveTrayKind === group.kind}
                        data-autonomous-filter-kind={group.kind}
                        aria-pressed={effectiveTrayKind === group.kind}
                        onclick={() =>
                          (trayKindFilter =
                            effectiveTrayKind === group.kind ? "all" : group.kind)}
                      >
                        <span class="kind-dot kind-{group.kind}" aria-hidden="true"></span>
                        <span>{kindLabel(group.kind)}</span>
                        <span class="filter-count tabular">{group.count}</span>
                      </button>
                    {/each}
                  {/if}
                  {#if trayUnreadCount > 0 || trayUnreadOnly}
                    <button
                      type="button"
                      class="filter-chip"
                      class:active={trayUnreadOnly}
                      data-autonomous-filter-unread
                      aria-pressed={trayUnreadOnly}
                      onclick={() => (trayUnreadOnly = !trayUnreadOnly)}
                    >
                      <span>{t("autonomous.tray.filterUnread")}</span>
                      <span class="filter-count tabular">{trayUnreadCount}</span>
                    </button>
                  {/if}
                </div>
              {/if}

              {#if showTraySearch}
                <div class="drawer-search">
                  <Search size={12} class="drawer-search-icon" aria-hidden="true" />
                  <input
                    use:protectComposition
                    type="search"
                    class="drawer-search-input"
                    bind:value={trayQuery}
                    placeholder={t("autonomous.tray.searchPlaceholder")}
                    aria-label={t("autonomous.tray.searchLabel")}
                    data-autonomous-tray-search
                  />
                  {#if trayQuery}
                    <button
                      type="button"
                      class="icon-btn drawer-search-clear"
                      data-autonomous-tray-search-clear
                      aria-label={t("autonomous.tray.clearSearch")}
                      title={t("autonomous.tray.clearSearch")}
                      onclick={() => (trayQuery = "")}
                    >
                      <X size={11} />
                    </button>
                  {/if}
                </div>
              {/if}

              {#if filteredTrayItems.length === 0}
                <div class="tray-empty">
                  <span>{t("autonomous.tray.filteredEmpty")}</span>
                  {#if trayFiltersActive}
                    <button
                      type="button"
                      class="ghost sm"
                      data-autonomous-tray-reset
                      onclick={() => {
                        trayWorkspaceFilter = "all";
                        trayKindFilter = "all";
                        trayUnreadOnly = false;
                        trayQuery = "";
                      }}
                    >
                      {t("autonomous.filter.reset")}
                    </button>
                  {/if}
                </div>
              {:else}
                <div class="tray-list">
                  {#each filteredTrayItems as item (item.id)}
                    {@const timeText = formatRelativeTime(item.created_at, nowMs)}
                    <div
                      class="tray-row"
                      class:is-unread={item.unread}
                      class:is-ask={item.kind === "ask"}
                      data-autonomous-tray-row={item.id}
                    >
                      <button
                        type="button"
                        class="tray-item"
                        class:is-unread={item.unread}
                        title={itemTooltip(item)}
                        onclick={() => {
                          trayOpen = false;
                          openItemModal(item, filteredTrayItems.map((entry) => entry.id));
                        }}
                      >
                        <span class="kind-dot kind-{item.kind}" aria-hidden="true"></span>
                        {#if item.kind === "ask"}
                          <span class="tray-kind-tag">{t("autonomous.kind.ask")}</span>
                        {/if}
                        <span class="tray-item-title">{item.title}</span>
                        {#if item.workspace}
                          <span class="tray-item-meta">{workspaceShortName(item.workspace)}</span>
                        {/if}
                        {#if timeText}
                          <span class="tray-item-time tabular" data-autonomous-tray-time>
                            {timeText}
                          </span>
                        {/if}
                      </button>
                      {#if item.kind === "done"}
                        <button
                          type="button"
                          class="icon-btn tray-ack"
                          data-autonomous-done-ack={item.id}
                          aria-label={t("autonomous.action.acknowledge")}
                          title={t("autonomous.action.acknowledge")}
                          onclick={(event) => void handleAcknowledgeDone(item, event)}
                        >
                          <Check size={12} />
                        </button>
                      {:else}
                        <button
                          type="button"
                          class="icon-btn tray-dismiss"
                          data-autonomous-tray-dismiss={item.id}
                          aria-label={t("autonomous.action.dismiss")}
                          title={t("autonomous.action.dismiss")}
                          onclick={(event) => handleQuickDismissItem(item, event)}
                        >
                          <X size={12} />
                        </button>
                      {/if}
                    </div>
                  {/each}
                </div>
              {/if}

              {#if filteredTrayItems.length > 0 && (batchDismissableItems.length > 0 || batchDoneItems.length > 0 || filteredTrayItems.length !== trayItems.length)}
                <footer class="tray-drawer-foot">
                  <span class="tray-foot-summary tabular">
                    {t("autonomous.tray.summary", {
                      shown: filteredTrayItems.length,
                      total: trayItems.length,
                    })}
                  </span>
                  <div class="tray-foot-actions">
                    {#if batchDoneItems.length > 0}
                      <button
                        type="button"
                        class="ghost sm tray-batch-btn"
                        data-autonomous-batch-ack-done
                        onclick={() => queueSoftAction(batchDoneItems, "accept")}
                      >
                        {t("autonomous.tray.batchAckDone", { count: batchDoneItems.length })}
                      </button>
                    {/if}
                    {#if batchDismissableItems.length > 0}
                      <button
                        type="button"
                        class="ghost sm tray-batch-btn danger-soft"
                        data-autonomous-batch-dismiss
                        title={t("autonomous.tray.batchDismissTitle", { count: batchDismissableItems.length })}
                        onclick={() => queueSoftAction(batchDismissableItems, "dismiss")}
                      >
                        {t("autonomous.tray.batchDismiss", { count: batchDismissableItems.length })}
                      </button>
                    {/if}
                  </div>
                </footer>
              {/if}
            </div>
          {/if}

          {#if layoutStyle === "orbit"}
            <button
              type="button"
              class="tray-trigger orbit-overflow-trigger"
              class:open={trayOpen}
              data-autonomous-orbit-overflow
              aria-label={t("autonomous.orbit.overflowLabel", {
                count: orbitOverflowCount,
                total: trayItems.length,
              })}
              title={t("autonomous.orbit.overflowLabel", {
                count: orbitOverflowCount,
                total: trayItems.length,
              })}
              aria-expanded={trayOpen}
              onclick={toggleTray}
            >
              <span class="tray-dots" aria-hidden="true">
                {#each trayItems.slice(0, 3) as item (item.id)}
                  <span class="kind-dot kind-{item.kind}"></span>
                {/each}
              </span>
              <span class="orbit-overflow-label tabular">
                {orbitOverflowCount > 0
                  ? t("autonomous.orbit.overflow", { count: orbitOverflowCount })
                  : trayItems.length}
              </span>
            </button>
          {:else}
            <button
              type="button"
              class="tray-trigger"
              class:open={trayOpen}
              data-autonomous-tray-trigger
              aria-label={t("autonomous.tray.open", { count: trayItems.length })}
              title={t("autonomous.tray.open", { count: trayItems.length })}
              aria-expanded={trayOpen}
              onclick={toggleTray}
            >
              <span class="tray-dots" aria-hidden="true">
                {#each trayItems.slice(0, 4) as item (item.id)}
                  <span class="kind-dot kind-{item.kind}"></span>
                {/each}
              </span>
              <span class="tray-count tabular">{trayItems.length}</span>
            </button>
          {/if}
        </div>
      {/if}

      {#if pendingSigning.length > 0}
        <div class="history-anchor" bind:this={signingAnchorEl}>
          {#if signingOpen}
            <div
              class="history-drawer signing-drawer"
              data-autonomous-signing-drawer
              role="dialog"
              aria-label={t("autonomous.signing.title")}
            >
              <header class="history-drawer-head">
                <div class="history-drawer-title-group">
                  <KeyRound size={13} />
                  <span class="history-drawer-title">{t("autonomous.signing.title")}</span>
                </div>
                <div class="signing-drawer-head-actions">
                  <button
                    type="button"
                    class="primary sm signing-all-btn"
                    data-autonomous-sign-all
                    data-autonomous-signing-scope={signingFilterActive ? "filtered" : "all"}
                    disabled={signingBusy || (signingFilterActive && filteredSigning.length === 0)}
                    onclick={(event) =>
                      void handleRetrySigning(
                        signingFilterActive ? filteredSigning.map((e) => e.task_id) : [],
                        event,
                      )}
                  >
                    {#if signingBusy && !signingBusyId}
                      <LoaderCircle size={12} class="spin" />
                    {/if}
                    <span>
                      {signingFilterActive
                        ? t("autonomous.signing.signFiltered", { count: filteredSigning.length })
                        : t("autonomous.signing.signAll", { count: pendingSigning.length })}
                    </span>
                  </button>
                  <button
                    type="button"
                    class="icon-btn history-close-btn"
                    aria-label={t("common.close")}
                    title={t("common.close")}
                    onclick={() => (signingOpen = false)}
                  >
                    <X size={13} />
                  </button>
                </div>
              </header>

              {#if signingWorkspaces.length > 1}
                <div class="tray-filters" role="group" aria-label={t("autonomous.signing.title")}>
                  <button
                    type="button"
                    class="filter-chip"
                    class:active={effectiveSigningWorkspace === "all"}
                    data-autonomous-signing-ws="all"
                    aria-pressed={effectiveSigningWorkspace === "all"}
                    onclick={() => (signingWorkspaceFilter = "all")}
                  >
                    <span>{t("autonomous.tray.filterAll")}</span>
                    <span class="filter-count tabular">{pendingSigning.length}</span>
                  </button>
                  {#each signingWorkspaces as ws (ws.key)}
                    <button
                      type="button"
                      class="filter-chip"
                      class:active={effectiveSigningWorkspace === ws.key}
                      data-autonomous-signing-ws={ws.key}
                      aria-pressed={effectiveSigningWorkspace === ws.key}
                      onclick={() => (signingWorkspaceFilter = ws.key)}
                    >
                      <span>{ws.label}</span>
                      <span class="filter-count tabular">{ws.count}</span>
                    </button>
                  {/each}
                </div>
              {/if}

              {#if showSigningSearch}
                <div class="drawer-search">
                  <Search size={12} class="drawer-search-icon" aria-hidden="true" />
                  <input
                    use:protectComposition
                    type="search"
                    class="drawer-search-input"
                    bind:value={signingQuery}
                    placeholder={t("autonomous.signing.searchPlaceholder")}
                    aria-label={t("autonomous.signing.searchLabel")}
                    data-autonomous-signing-search
                  />
                  {#if signingQuery}
                    <button
                      type="button"
                      class="icon-btn drawer-search-clear"
                      data-autonomous-signing-search-clear
                      aria-label={t("autonomous.tray.clearSearch")}
                      title={t("autonomous.tray.clearSearch")}
                      onclick={() => (signingQuery = "")}
                    >
                      <X size={11} />
                    </button>
                  {/if}
                </div>
              {/if}

              {#if filteredSigning.length === 0}
                <div class="tray-empty">
                  <span>{t("autonomous.signing.filteredEmpty")}</span>
                  {#if signingFilterActive}
                    <button
                      type="button"
                      class="ghost sm"
                      data-autonomous-signing-reset
                      onclick={() => {
                        signingWorkspaceFilter = "all";
                        signingQuery = "";
                      }}
                    >
                      {t("autonomous.filter.reset")}
                    </button>
                  {/if}
                </div>
              {:else}
                <div class="history-list" role="list" aria-label={t("autonomous.signing.title")}>
                  {#each filteredSigning as entry (entry.task_id)}
                    {@const timeText = formatRelativeTime(entry.queued_at, nowMs)}
                    <div
                      class="history-row"
                      data-autonomous-signing-row={entry.task_id}
                      role="listitem"
                    >
                      <button
                        type="button"
                        class="history-item"
                        title={entry.detail ? `${entry.title}\n${entry.detail}` : entry.title}
                        onclick={() => {
                          signingOpen = false;
                          onOpen(entry.task_id);
                        }}
                      >
                        <span class="status-dot halted" aria-hidden="true"></span>
                        <span class="history-item-copy">
                          <span class="history-item-title">{entry.title}</span>
                          <span class="history-item-meta">
                            <span>{workspaceShortName(entry.workspace)}</span>
                            {#if entry.target_branch}
                              <span aria-hidden="true">·</span>
                              <span>{entry.target_branch}</span>
                            {/if}
                            {#if timeText}
                              <span aria-hidden="true">·</span>
                              <span class="tabular">{timeText}</span>
                            {/if}
                          </span>
                          {#if entry.detail?.trim()}
                            <span
                              class="signing-item-detail"
                              data-autonomous-signing-detail
                              title={entry.detail}
                            >
                              {entry.detail}
                            </span>
                          {/if}
                        </span>
                      </button>
                      <button
                        type="button"
                        class="icon-btn history-row-action"
                        data-autonomous-sign-one={entry.task_id}
                        disabled={signingBusy}
                        aria-label={t("autonomous.signing.signOne")}
                        title={t("autonomous.signing.signOne")}
                        onclick={(event) => void handleRetrySigning([entry.task_id], event)}
                      >
                        {#if signingBusyId === entry.task_id}
                          <LoaderCircle size={12} class="spin" />
                        {:else}
                          <RotateCcw size={12} />
                        {/if}
                      </button>
                    </div>
                  {/each}
                </div>
              {/if}
            </div>
          {/if}

          <button
            type="button"
            class="history-trigger signing-trigger"
            class:open={signingOpen}
            data-autonomous-signing-trigger
            aria-label={t("autonomous.signing.open", { count: pendingSigning.length })}
            title={t("autonomous.signing.open", { count: pendingSigning.length })}
            aria-expanded={signingOpen}
            onclick={toggleSigning}
          >
            <span class="status-dot halted history-trigger-dot" aria-hidden="true"></span>
            <KeyRound size={12} />
            <span class="history-count tabular">{pendingSigning.length}</span>
          </button>
        </div>
      {/if}

      {#if showHistoryButton}
        <div class="history-anchor" bind:this={historyAnchorEl}>
          {#if historyOpen}
            <div
              class="history-drawer"
              data-autonomous-history-drawer
              role="dialog"
              aria-label={t("autonomous.history.title")}
            >
              <header class="history-drawer-head">
                <div class="history-drawer-title-group">
                  <History size={13} />
                  <span class="history-drawer-title">{t("autonomous.history.title")}</span>
                  {#if backgroundRunningCount > 0}
                    <span class="history-running-pill tabular">
                      {t("autonomous.history.running", { count: backgroundRunningCount })}
                    </span>
                  {/if}
                </div>
                <button
                  type="button"
                  class="icon-btn history-close-btn"
                  aria-label={t("common.close")}
                  title={t("common.close")}
                  onclick={() => (historyOpen = false)}
                >
                  <X size={13} />
                </button>
              </header>

              {#if historyTasks.length === 0}
                <div class="history-empty">{t("autonomous.history.empty")}</div>
              {:else}
                {#if historyStatuses.length > 1 || historyWorkspaces.length > 1}
                  <div class="drawer-filter-stack" role="group" aria-label={t("autonomous.history.title")}>
                    {#if historyStatuses.length > 1}
                      <div class="drawer-filter-row">
                        <button
                          type="button"
                          class="filter-chip"
                          class:active={effectiveHistoryStatus === "all"}
                          data-autonomous-history-status="all"
                          aria-pressed={effectiveHistoryStatus === "all"}
                          onclick={() => (historyStatusFilter = "all")}
                        >
                          <span>{t("autonomous.tray.filterAll")}</span>
                          <span class="filter-count tabular">{historyTasks.length}</span>
                        </button>
                        {#each historyStatuses as group (group.status)}
                          <button
                            type="button"
                            class="filter-chip"
                            class:active={effectiveHistoryStatus === group.status}
                            data-autonomous-history-status={group.status}
                            aria-pressed={effectiveHistoryStatus === group.status}
                            onclick={() =>
                              (historyStatusFilter =
                                effectiveHistoryStatus === group.status ? "all" : group.status)}
                          >
                            <span class="status-dot {group.status}" aria-hidden="true"></span>
                            <span>{historyStatusLabel(group.status)}</span>
                            <span class="filter-count tabular">{group.count}</span>
                          </button>
                        {/each}
                      </div>
                    {/if}
                    {#if historyWorkspaces.length > 1}
                      <div class="drawer-filter-row">
                        <button
                          type="button"
                          class="filter-chip"
                          class:active={effectiveHistoryWorkspace === "all"}
                          data-autonomous-history-ws="all"
                          aria-pressed={effectiveHistoryWorkspace === "all"}
                          onclick={() => (historyWorkspaceFilter = "all")}
                        >
                          <span>{t("autonomous.tray.filterAll")}</span>
                          <span class="filter-count tabular">{historyTasks.length}</span>
                        </button>
                        {#each historyWorkspaces as ws (ws.key)}
                          <button
                            type="button"
                            class="filter-chip"
                            class:active={effectiveHistoryWorkspace === ws.key}
                            data-autonomous-history-ws={ws.key}
                            aria-pressed={effectiveHistoryWorkspace === ws.key}
                            onclick={() =>
                              (historyWorkspaceFilter =
                                effectiveHistoryWorkspace === ws.key ? "all" : ws.key)}
                          >
                            <span>{ws.label}</span>
                            <span class="filter-count tabular">{ws.count}</span>
                          </button>
                        {/each}
                      </div>
                    {/if}
                  </div>
                {/if}

                {#if showHistorySearch}
                  <div class="drawer-search">
                    <Search size={12} class="drawer-search-icon" aria-hidden="true" />
                    <input
                      use:protectComposition
                      type="search"
                      class="drawer-search-input"
                      bind:value={historyQuery}
                      placeholder={t("autonomous.history.searchPlaceholder")}
                      aria-label={t("autonomous.history.searchLabel")}
                      data-autonomous-history-search
                    />
                    {#if historyQuery}
                      <button
                        type="button"
                        class="icon-btn drawer-search-clear"
                        data-autonomous-history-search-clear
                        aria-label={t("autonomous.tray.clearSearch")}
                        title={t("autonomous.tray.clearSearch")}
                        onclick={() => (historyQuery = "")}
                      >
                        <X size={11} />
                      </button>
                    {/if}
                  </div>
                {/if}

                {#if filteredHistoryTasks.length === 0}
                  <div class="tray-empty">
                    <span>{t("autonomous.history.filteredEmpty")}</span>
                    {#if historyFiltersActive}
                      <button
                        type="button"
                        class="ghost sm"
                        data-autonomous-history-reset
                        onclick={() => {
                          historyStatusFilter = "all";
                          historyWorkspaceFilter = "all";
                          historyQuery = "";
                        }}
                      >
                        {t("autonomous.filter.reset")}
                      </button>
                    {/if}
                  </div>
                {:else}
                  <div class="history-list" role="list" aria-label={t("autonomous.history.title")}>
                    {#each filteredHistoryTasks as task (task.id)}
                    {@const title = taskDisplayTitle(task)}
                    {@const running = isRunningStatus(task.status)}
                    {@const timeText = formatRelativeTime(task.updated_at, nowMs)}
                    <div
                      class="history-row"
                      data-autonomous-history-row={task.id}
                      role="listitem"
                    >
                      <button
                        type="button"
                        class="history-item"
                        title={`${title}\n${taskStatusLabel(task.status)} · ${workspaceShortName(task.workspace)}`}
                        onclick={() => {
                          historyOpen = false;
                          onOpen(task.id);
                        }}
                      >
                        <span
                          class="status-dot"
                          class:running={running}
                          class:succeeded={task.status === "succeeded"}
                          class:failed={task.status === "failed"}
                          class:halted={task.status === "halted"}
                        ></span>
                        <span class="history-item-copy">
                          <span class="history-item-title">{title}</span>
                          <span class="history-item-meta">
                            <span>{workspaceShortName(task.workspace)}</span>
                            <span aria-hidden="true">·</span>
                            <span>{taskStatusLabel(task.status)}</span>
                            {#if timeText}
                              <span aria-hidden="true">·</span>
                              <span class="tabular">{timeText}</span>
                            {/if}
                            {#if !task.autonomous_background}
                              <span class="history-promoted-pill">
                                {t("autonomous.history.promoted")}
                              </span>
                            {/if}
                          </span>
                        </span>
                      </button>
                      <button
                        type="button"
                        class="icon-btn history-row-action"
                        class:danger={!running}
                        disabled={historyBusyId === task.id}
                        aria-label={running ? t("autonomous.history.stop") : t("autonomous.history.delete")}
                        title={running ? t("autonomous.history.stop") : t("autonomous.history.delete")}
                        onclick={(event) => void handleHistoryAction(task, event)}
                      >
                        {#if running}
                          <Square size={11} />
                        {:else}
                          <Trash2 size={12} />
                        {/if}
                      </button>
                    </div>
                  {/each}
                  </div>
                {/if}
              {/if}
            </div>
          {/if}

          <button
            type="button"
            class="history-trigger"
            class:open={historyOpen}
            class:has-running={backgroundRunningCount > 0}
            data-autonomous-history-trigger
            aria-label={t("autonomous.history.open", { count: historyTasks.length })}
            title={t("autonomous.history.open", { count: historyTasks.length })}
            aria-expanded={historyOpen}
            onclick={toggleHistory}
          >
            <History size={13} />
            {#if backgroundRunningCount > 0}
              <span class="status-dot running history-trigger-dot" aria-hidden="true"></span>
            {/if}
            {#if historyTasks.length > 0}
              <span class="history-count tabular">{historyTasks.length}</span>
            {/if}
          </button>
        </div>
      {/if}

      {#if showSwitcher}
      <div class="layout-switcher" role="group" aria-label={t("autonomous.layout.switcher")}>
        <button
          type="button"
          class="switcher-btn"
          class:active={layoutStyle === "orbit"}
          aria-pressed={layoutStyle === "orbit"}
          aria-label={t("autonomous.layout.orbit")}
          title={t("autonomous.layout.orbit")}
          onclick={() => setLayout("orbit")}
        >
          <Orbit size={13} />
        </button>
        <button
          type="button"
          class="switcher-btn"
          class:active={layoutStyle === "dock"}
          aria-pressed={layoutStyle === "dock"}
          aria-label={t("autonomous.layout.dock")}
          title={t("autonomous.layout.dock")}
          onclick={() => setLayout("dock")}
        >
          <PanelBottom size={13} />
        </button>
        <button
          type="button"
          class="switcher-btn"
          class:active={layoutStyle === "tray"}
          aria-pressed={layoutStyle === "tray"}
          aria-label={t("autonomous.layout.tray")}
          title={t("autonomous.layout.tray")}
          onclick={() => setLayout("tray")}
        >
          <Layers size={13} />
        </button>
      </div>
      {/if}
    </div>
  {/if}

  {#if pendingUndo.length > 0}
    <div
      class="undo-toast"
      bind:this={undoToastEl}
      role="status"
      aria-live="polite"
      data-autonomous-undo-toast
    >
      <span class="undo-toast-text">{undoToastLabel}</span>
      <button
        type="button"
        class="undo-toast-action"
        data-autonomous-undo-btn
        onclick={undoPendingAction}
      >
        <RotateCcw size={12} />
        <span>{t("autonomous.undo.action")}</span>
      </button>
      <button
        type="button"
        class="icon-btn undo-toast-close"
        data-autonomous-undo-commit
        aria-label={t("common.close")}
        title={t("common.close")}
        onclick={() => void flushPendingUndo()}
      >
        <X size={12} />
      </button>
    </div>
  {/if}
</div>

{#if modalTarget}
  <AutonomousModal
    {session}
    target={modalTarget}
    queueIndex={modalQueueIndex}
    queueTotal={modalQueue.length}
    onStep={handleModalStep}
    onAdvanceAfterDismiss={handleModalAdvanceAfterDismiss}
    onClose={() => showModal(null)}
    {onOpen}
  />
{/if}

<style>
  .launchpad {
    position: relative;
    flex: 1;
    height: 100%;
    overflow-y: auto;
    overflow-x: hidden;
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 48px 24px 64px;
  }

  .launchpad.has-narrow-orbit {
    padding-top: 108px;
    padding-bottom: 112px;
  }

  .launchpad-inner {
    position: relative;
    z-index: 2;
    width: 100%;
    max-width: 740px;
    margin: auto 0;
    display: flex;
    flex-direction: column;
    gap: 20px;
  }

  .launchpad-hero {
    display: grid;
    justify-items: center;
    gap: 14px;
  }

  .hero-emblem {
    width: 48px;
    height: 48px;
    transition: transform 0.25s ease, filter 0.25s ease;
  }

  .hero-emblem.has-speech {
    animation: emblem-breathe 4.4s ease-in-out infinite;
  }

  /* Semantic Status Dots */
  .kind-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex-shrink: 0;
    background: var(--text-muted);
  }
  .kind-dot.kind-ask {
    background: var(--status-warn);
  }
  .kind-dot.kind-preview {
    background: var(--status-info);
  }
  .kind-dot.kind-topic {
    background: var(--status-director);
  }
  .kind-dot.kind-done {
    background: var(--status-success);
  }

  /* Speech Bubble beneath Polaris Emblem */
  .speech-bubble {
    position: relative;
    width: min(520px, 100%);
    padding: 12px 14px;
    border-radius: var(--radius-lg);
    background: var(--bg-glass);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-md);
    backdrop-filter: blur(14px);
    -webkit-backdrop-filter: blur(14px);
    display: flex;
    flex-direction: column;
    gap: 10px;
    animation: speech-enter 0.22s ease-out;
  }

  .speech-bubble::before {
    content: "";
    position: absolute;
    top: -6px;
    left: 50%;
    width: 10px;
    height: 10px;
    transform: translateX(-50%) rotate(45deg);
    background: var(--bg-surface);
    border-top: 1px solid var(--border);
    border-left: 1px solid var(--border);
  }

  .speech-queue-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding-bottom: 6px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .speech-queue-meta {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }

  .speech-queue-pill {
    padding: 1px 7px;
    border-radius: var(--radius-pill);
    background: color-mix(in srgb, var(--status-warn) 16%, transparent);
    border: 1px solid color-mix(in srgb, var(--status-warn) 35%, transparent);
    color: var(--status-warn);
    font-size: 11px;
    font-weight: 600;
    line-height: 1.45;
  }

  .speech-ws-pill {
    padding: 1px 7px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-muted);
    font-size: 11px;
    line-height: 1.45;
    max-width: 160px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .speech-queue-nav {
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }

  .speech-nav-btn {
    width: 24px;
    height: 24px;
    border-radius: var(--radius-pill);
  }

  .speech-head {
    display: flex;
    align-items: flex-start;
    gap: 9px;
  }

  .speech-dot {
    margin-top: 6px;
  }

  .speech-text {
    flex: 1;
    font-size: 13px;
    line-height: 1.55;
    color: var(--text-primary);
  }

  .speech-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .speech-title-row {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }

  .speech-title {
    font-size: 13px;
    font-weight: 600;
    line-height: 1.4;
    color: var(--text-primary);
  }

  .speech-sub {
    font-size: 12.5px;
    line-height: 1.45;
    color: var(--text-secondary);
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .speech-tools {
    display: flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
    margin: -3px -4px 0 0;
  }

  .speech-icon-btn {
    width: 26px;
    height: 26px;
  }

  .speech-actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 7px;
    padding-left: 16px;
  }

  .speech-chip {
    border-radius: var(--radius-pill);
    padding: 5px 12px;
    font-size: 12px;
  }

  /* Layout B · Organic Scattered Orbit Layer */
  .orbit-layer {
    position: absolute;
    inset: 0;
    z-index: 3;
    pointer-events: none;
  }

  .orbit-bubble {
    position: absolute;
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    text-align: left;
    white-space: normal;
    background: var(--bg-glass);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
    backdrop-filter: blur(14px);
    -webkit-backdrop-filter: blur(14px);
    color: var(--text-primary);
    cursor: grab;
    touch-action: none;
    transform: rotate(var(--rot, 0deg)) scale(var(--sc, 1));
    animation: orbit-float var(--dur, 6.4s) ease-in-out var(--delay, 0s) infinite;
    transition:
      transform 0.22s cubic-bezier(0.2, 0.8, 0.2, 1),
      border-color 0.18s ease,
      box-shadow 0.22s ease,
      background 0.18s ease;
  }

  .orbit-bubble.shape-topic {
    padding: 8px 13px;
    border-radius: var(--radius-pill);
  }

  .orbit-bubble.shape-preview {
    padding: 10px 13px;
    border-radius: 16px;
    align-items: flex-start;
  }

  .orbit-bubble.shape-preview .kind-dot {
    margin-top: 5px;
  }

  .orbit-bubble.shape-done {
    padding: 6px 11px;
    border-radius: 12px;
    opacity: 0.9;
  }

  .orbit-bubble.is-unread {
    border-color: var(--border-strong);
  }

  .orbit-bubble:hover:not(.is-dragging) {
    animation-play-state: paused;
    transform: rotate(0deg) scale(1.03);
    border-color: var(--border-strong);
    box-shadow: var(--shadow-md);
    background: var(--bg-surface);
    z-index: 8;
    opacity: 1;
  }

  .orbit-bubble.is-dragging {
    animation: none;
    cursor: grabbing;
    transform: rotate(0deg) scale(1.04);
    border-color: var(--accent-border);
    box-shadow: var(--shadow-lg);
    z-index: 12;
    opacity: 1;
    transition: border-color 0.15s ease, box-shadow 0.15s ease;
  }

  .orbit-body {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .orbit-title {
    font-size: 12.5px;
    font-weight: 520;
    line-height: 1.35;
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }

  .orbit-bubble.shape-topic .orbit-title,
  .orbit-bubble.shape-done .orbit-title {
    -webkit-line-clamp: 1;
    line-clamp: 1;
  }

  .orbit-sub {
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* Layout A · Dock beneath composer */
  .dock-section {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
  }

  .dock-filters {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: 5px;
  }

  .dock-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: 8px;
  }

  .dock-chip {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    max-width: 268px;
    padding: 2px 4px 2px 2px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
    color: var(--text-primary);
    transition: border-color 0.16s ease, background 0.16s ease;
  }

  .dock-chip.is-unread {
    border-color: var(--border-strong);
  }

  .dock-chip:hover {
    border-color: var(--border-strong);
  }

  .dock-bubble {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    min-width: 0;
    padding: 4px 6px 4px 10px;
    border: 0;
    border-radius: var(--radius-pill);
    background: transparent;
    font-size: 12.5px;
    color: inherit;
    text-align: left;
  }

  .dock-bubble:hover:not(:disabled) {
    background: transparent;
    border-color: transparent;
  }

  .dock-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .dock-chip-dismiss {
    width: 22px;
    height: 22px;
    border-radius: var(--radius-pill);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .dock-chip-dismiss:hover {
    color: var(--status-danger);
    background: var(--bg-elevated);
  }

  .dock-more {
    padding: 5px 10px;
    border-radius: var(--radius-pill);
    font-size: 12px;
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
  }

  .filter-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 8px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: 11px;
    line-height: 1.45;
    transition: border-color 0.14s ease, background 0.14s ease, color 0.14s ease;
  }

  .filter-chip:hover {
    border-color: var(--border);
    color: var(--text-primary);
  }

  .filter-chip.active {
    background: var(--accent-soft);
    border-color: var(--accent-border);
    color: var(--text-primary);
    font-weight: 560;
  }

  .filter-count {
    font-size: 10.5px;
    color: var(--text-muted);
  }

  .filter-chip.active .filter-count {
    color: inherit;
    opacity: 0.85;
  }

  /* Quiet low-profile strip for silent background completions */
  .done-strip {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: 6px;
  }

  .done-chip {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    max-width: min(360px, 100%);
    padding: 2px 4px 2px 2px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
    opacity: 0.86;
    transition: opacity 0.16s ease, border-color 0.16s ease, background 0.16s ease;
  }

  .done-chip.is-unread {
    opacity: 0.96;
    border-color: var(--border);
    color: var(--text-primary);
  }

  .done-chip:hover {
    opacity: 1;
    border-color: var(--border);
    background: var(--bg-surface);
  }

  .done-chip-main {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    padding: 3px 6px 3px 8px;
    border: 0;
    border-radius: var(--radius-pill);
    background: transparent;
    color: inherit;
    font-size: 12px;
    text-align: left;
  }

  .done-chip-main:hover:not(:disabled) {
    background: transparent;
    border-color: transparent;
  }

  .done-chip-title {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .done-chip-meta {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .done-chip-ack {
    width: 22px;
    height: 22px;
    border-radius: var(--radius-pill);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .done-chip-ack:hover {
    color: var(--text-primary);
    background: var(--bg-elevated);
  }

  /* Corner: Tray + Subtle A/B/C Switcher */
  .launchpad-corner {
    position: absolute;
    right: 16px;
    bottom: 14px;
    z-index: 20;
    display: flex;
    align-items: center;
    gap: 8px;
    pointer-events: auto;
  }

  .tray-anchor {
    position: relative;
  }

  .tray-trigger {
    height: 30px;
    padding: 0 10px;
    border-radius: var(--radius-pill);
    background: var(--bg-glass);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-sm);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    gap: 7px;
  }

  .tray-trigger.open {
    border-color: var(--border-strong);
    background: var(--bg-surface);
  }

  .orbit-overflow-trigger {
    border-color: var(--accent-border);
    color: var(--text-primary);
  }

  .orbit-overflow-label {
    font-size: 11.5px;
    font-weight: 560;
    color: var(--text-primary);
  }

  .tray-dots {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }

  .tray-count {
    font-size: 11.5px;
    color: var(--text-secondary);
  }

  .tray-drawer {
    position: absolute;
    right: 0;
    bottom: calc(100% + 8px);
    width: min(370px, 90vw);
    max-height: min(440px, 60vh);
    display: flex;
    flex-direction: column;
    border-radius: var(--radius-lg);
    background: var(--bg-glass);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-lg);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    overflow: hidden;
    animation: speech-enter 0.14s ease-out;
  }

  .tray-drawer-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 10px 8px 12px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .tray-drawer-title-group {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    color: var(--text-primary);
  }

  .tray-drawer-title {
    font-size: 12.5px;
    font-weight: 560;
    white-space: nowrap;
  }

  .tray-head-count {
    padding: 0 6px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
    font-size: 10.5px;
    line-height: 1.5;
  }

  .tray-close-btn {
    width: 24px;
    height: 24px;
  }

  .tray-filters {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
    padding: 7px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .tray-empty {
    padding: 18px 14px;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--text-muted);
  }

  .tray-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .tray-row {
    display: flex;
    align-items: center;
    gap: 2px;
    border-radius: var(--radius-sm);
    border: 1px solid transparent;
    transition: background 0.14s ease, border-color 0.14s ease;
  }

  .tray-row.is-ask {
    background: color-mix(in srgb, var(--status-warn) 8%, transparent);
    border-color: color-mix(in srgb, var(--status-warn) 26%, transparent);
  }

  .tray-row:hover {
    background: var(--bg-surface-2);
  }

  .tray-row.is-ask:hover {
    background: color-mix(in srgb, var(--status-warn) 13%, transparent);
  }

  .tray-item {
    flex: 1;
    min-width: 0;
    justify-content: flex-start;
    gap: 7px;
    padding: 7px 9px;
    border: 1px solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    font-size: 12.5px;
    text-align: left;
  }

  .tray-item:hover {
    background: transparent;
    border-color: transparent;
  }

  .tray-kind-tag {
    padding: 0 5px;
    border-radius: var(--radius-pill);
    background: color-mix(in srgb, var(--status-warn) 18%, transparent);
    color: var(--status-warn);
    font-size: 10px;
    font-weight: 600;
    line-height: 1.5;
    flex-shrink: 0;
  }

  .tray-ack,
  .tray-dismiss {
    width: 24px;
    height: 24px;
    margin-right: 4px;
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .tray-ack:hover {
    color: var(--text-primary);
  }

  .tray-dismiss:hover {
    color: var(--status-danger);
    background: color-mix(in srgb, var(--status-danger) 12%, transparent);
  }

  .tray-item-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .tray-item-meta {
    font-size: 11px;
    color: var(--text-muted);
    flex-shrink: 0;
    max-width: 108px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .tray-item-time {
    font-size: 10.5px;
    color: var(--text-muted);
    flex-shrink: 0;
    white-space: nowrap;
    opacity: 0.85;
  }

  .drawer-filter-stack {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 7px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .drawer-filter-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 5px;
  }

  .drawer-search {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .drawer-search :global(.drawer-search-icon) {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .drawer-search-input {
    flex: 1;
    min-width: 0;
    height: 24px;
    padding: 0 2px;
    border: 0;
    background: transparent;
    color: var(--text-primary);
    font-size: 12px;
    outline: none;
  }

  .drawer-search-input::placeholder {
    color: var(--text-muted);
  }

  .drawer-search-input::-webkit-search-cancel-button {
    -webkit-appearance: none;
    appearance: none;
  }

  .drawer-search-clear {
    width: 20px;
    height: 20px;
    border-radius: var(--radius-pill);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .drawer-search-clear:hover {
    color: var(--text-primary);
    background: var(--bg-elevated);
  }

  .signing-item-detail {
    font-size: 11px;
    line-height: 1.35;
    color: var(--status-warn);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .filter-chip .status-dot {
    width: 6px;
    height: 6px;
    flex-shrink: 0;
  }

  .tray-drawer-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 10px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-surface-2);
    flex-shrink: 0;
  }

  .tray-foot-summary {
    font-size: 11px;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .tray-foot-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-wrap: wrap;
    justify-content: flex-end;
  }

  .tray-batch-btn {
    padding: 3px 8px;
    font-size: 11px;
    border-radius: var(--radius-pill);
  }

  .tray-batch-btn.danger-soft:hover:not(:disabled) {
    color: var(--status-danger);
    border-color: color-mix(in srgb, var(--status-danger) 35%, transparent);
    background: color-mix(in srgb, var(--status-danger) 10%, transparent);
  }

  .undo-toast {
    position: absolute;
    left: 50%;
    bottom: 16px;
    transform: translateX(-50%);
    z-index: 25;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    max-width: min(440px, 90vw);
    padding: 6px 8px 6px 13px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--border-strong);
    box-shadow: var(--shadow-lg);
    backdrop-filter: blur(16px);
    -webkit-backdrop-filter: blur(16px);
    animation: speech-enter 0.16s ease-out;
  }

  .undo-toast-text {
    font-size: 12px;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .undo-toast-action {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--accent-border);
    background: var(--accent-soft);
    color: var(--text-primary);
    font-size: 11.5px;
    font-weight: 560;
    flex-shrink: 0;
  }

  .undo-toast-action:hover {
    border-color: var(--border-strong);
  }

  .undo-toast-close {
    width: 22px;
    height: 22px;
    border-radius: 50%;
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .history-anchor {
    position: relative;
  }

  .history-trigger {
    height: 30px;
    padding: 0 10px;
    border-radius: var(--radius-pill);
    background: var(--bg-glass);
    border: 1px solid var(--border-subtle);
    box-shadow: var(--shadow-sm);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    color: var(--text-secondary);
    display: inline-flex;
    align-items: center;
    gap: 6px;
    opacity: 0.78;
    transition: opacity 0.18s ease, border-color 0.18s ease, background 0.18s ease, color 0.18s ease;
  }

  .history-trigger:hover,
  .history-trigger:focus-visible,
  .history-trigger.open,
  .history-trigger.has-running {
    opacity: 1;
    border-color: var(--border);
    color: var(--text-primary);
  }

  .history-trigger.open {
    border-color: var(--border-strong);
    background: var(--bg-surface);
  }

  .signing-trigger {
    opacity: 0.94;
    border-color: var(--border);
    color: var(--text-primary);
  }

  .signing-drawer {
    width: min(380px, 90vw);
  }

  .signing-drawer-head-actions {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }

  .signing-all-btn {
    padding: 3px 9px;
    font-size: 11.5px;
    white-space: nowrap;
  }

  .history-trigger-dot {
    width: 6px;
    height: 6px;
  }

  .history-count {
    font-size: 11.5px;
    color: var(--text-secondary);
  }

  .history-drawer {
    position: absolute;
    right: 0;
    bottom: calc(100% + 8px);
    width: min(360px, 88vw);
    max-height: min(440px, 62vh);
    display: flex;
    flex-direction: column;
    border-radius: var(--radius-lg);
    background: var(--bg-glass);
    border: 1px solid var(--border);
    box-shadow: var(--shadow-lg);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    overflow: hidden;
    animation: speech-enter 0.14s ease-out;
  }

  .history-drawer-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 9px 10px 8px 12px;
    border-bottom: 1px solid var(--border-subtle);
    flex-shrink: 0;
  }

  .history-drawer-title-group {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    color: var(--text-primary);
  }

  .history-drawer-title {
    font-size: 12.5px;
    font-weight: 560;
    white-space: nowrap;
  }

  .history-running-pill {
    padding: 1px 6px;
    border-radius: var(--radius-pill);
    background: var(--status-running-soft);
    color: var(--status-running);
    font-size: 10.5px;
    font-weight: 600;
  }

  .history-close-btn {
    width: 24px;
    height: 24px;
  }

  .history-empty {
    padding: 18px 14px;
    text-align: center;
    font-size: 12px;
    color: var(--text-muted);
  }

  .history-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 6px;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .history-row {
    display: flex;
    align-items: center;
    gap: 4px;
    border-radius: var(--radius-sm);
    transition: background 0.14s ease;
  }

  .history-row:hover {
    background: var(--bg-surface-2);
  }

  .history-item {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: flex-start;
    justify-content: flex-start;
    gap: 8px;
    padding: 7px 8px;
    border: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    text-align: left;
    color: var(--text-primary);
  }

  .history-item:hover:not(:disabled) {
    background: transparent;
    border-color: transparent;
  }

  .history-item .status-dot {
    margin-top: 5px;
    flex-shrink: 0;
  }

  .history-item-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .history-item-title {
    font-size: 12.5px;
    font-weight: 500;
    line-height: 1.35;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .history-item-meta {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px;
    font-size: 11px;
    color: var(--text-muted);
  }

  .history-promoted-pill {
    padding: 0 5px;
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
    font-size: 10px;
    line-height: 1.5;
  }

  .history-row-action {
    width: 24px;
    height: 24px;
    margin-right: 4px;
    flex-shrink: 0;
    opacity: 0;
    transition: opacity 0.14s ease;
  }

  .history-row:hover .history-row-action,
  .history-row:focus-within .history-row-action {
    opacity: 1;
  }

  @media (hover: none) {
    .history-row-action {
      opacity: 1;
    }
  }

  .layout-switcher {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 3px;
    border-radius: var(--radius-pill);
    background: var(--bg-glass);
    border: 1px solid var(--border-subtle);
    box-shadow: var(--shadow-sm);
    backdrop-filter: blur(12px);
    -webkit-backdrop-filter: blur(12px);
    opacity: 0.72;
    transition: opacity 0.18s ease, border-color 0.18s ease;
  }

  .layout-switcher:hover,
  .layout-switcher:focus-within {
    opacity: 1;
    border-color: var(--border);
  }

  .switcher-btn {
    width: 24px;
    height: 24px;
    padding: 0;
    border: 0;
    border-radius: var(--radius-pill);
    background: transparent;
    color: var(--text-muted);
  }

  .switcher-btn:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .switcher-btn.active {
    background: var(--bg-elevated);
    color: var(--text-primary);
  }

  @keyframes orbit-float {
    0%,
    100% {
      transform: translate3d(0, 0, 0) rotate(var(--rot, 0deg)) scale(var(--sc, 1));
    }
    50% {
      transform: translate3d(var(--dx, 3px), var(--dy, -5px), 0)
        rotate(calc(var(--rot, 0deg) * 0.65))
        scale(var(--sc, 1));
    }
  }

  @keyframes emblem-breathe {
    0%,
    100% {
      transform: scale(1);
    }
    50% {
      transform: scale(1.035);
    }
  }

  @keyframes speech-enter {
    from {
      opacity: 0;
      transform: translateY(5px);
    }
    to {
      opacity: 1;
      transform: translateY(0);
    }
  }

  @media (max-width: 820px) {
    .orbit-bubble {
      padding: 6px 10px;
      gap: 6px;
    }
    .orbit-bubble.shape-preview {
      padding: 7px 10px;
      border-radius: 13px;
    }
    .orbit-title {
      font-size: 12px;
    }
  }

  @media (max-width: 600px) {
    .launchpad {
      padding: 24px 14px 40px;
    }
    .launchpad.has-narrow-orbit {
      padding-top: 96px;
      padding-bottom: 102px;
    }
    .launchpad-corner {
      left: 12px;
      right: 12px;
      justify-content: flex-end;
      flex-wrap: wrap;
      gap: 6px;
    }
    .tray-anchor,
    .history-anchor {
      position: static;
    }
    .tray-drawer,
    .history-drawer,
    .signing-drawer {
      right: 0;
      width: min(366px, calc(100vw - 24px));
      max-width: 100%;
    }
  }

  @media (prefers-reduced-motion: reduce) {
    .orbit-bubble,
    .hero-emblem.has-speech,
    .speech-bubble,
    .tray-drawer,
    .history-drawer,
    .undo-toast {
      animation: none;
    }
  }
</style>
