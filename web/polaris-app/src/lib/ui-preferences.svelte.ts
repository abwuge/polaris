const STORAGE_CASCADE_COLLAPSE = "polaris.ui.cascadeCollapse";
const STORAGE_ARTIFACT_PANEL_WIDTH = "polaris.ui.artifactPanelWidth";
const STORAGE_SIDEBAR_COLLAPSED = "polaris.ui.sidebarCollapsed";

export const DEFAULT_ARTIFACT_PANEL_WIDTH = 520;
export const MIN_ARTIFACT_PANEL_WIDTH = 360;
export const MAX_ARTIFACT_PANEL_WIDTH = 960;

function readBoolean(key: string, fallback: boolean): boolean {
  try {
    const raw = localStorage.getItem(key);
    if (raw === "true") return true;
    if (raw === "false") return false;
    return fallback;
  } catch {
    return fallback;
  }
}

function writeBoolean(key: string, value: boolean): void {
  try {
    localStorage.setItem(key, value ? "true" : "false");
  } catch {
    // Storage can be unavailable in a WebView or private browser session.
  }
}

function clampPanelWidth(value: number): number {
  if (!Number.isFinite(value)) return DEFAULT_ARTIFACT_PANEL_WIDTH;
  return Math.round(Math.min(MAX_ARTIFACT_PANEL_WIDTH, Math.max(MIN_ARTIFACT_PANEL_WIDTH, value)));
}

function readNumber(key: string, fallback: number): number {
  try {
    const raw = localStorage.getItem(key);
    if (raw === null) return fallback;
    const parsed = Number(raw);
    return Number.isFinite(parsed) ? clampPanelWidth(parsed) : fallback;
  } catch {
    return fallback;
  }
}

function writeNumber(key: string, value: number): void {
  try {
    localStorage.setItem(key, String(clampPanelWidth(value)));
  } catch {
    // Storage can be unavailable in a WebView or private browser session.
  }
}

class UiPreferences {
  cascadeCollapse = $state(readBoolean(STORAGE_CASCADE_COLLAPSE, true));
  artifactPanelWidth = $state(readNumber(STORAGE_ARTIFACT_PANEL_WIDTH, DEFAULT_ARTIFACT_PANEL_WIDTH));
  sidebarCollapsed = $state(readBoolean(STORAGE_SIDEBAR_COLLAPSED, false));

  setCascadeCollapse(enabled: boolean): void {
    this.cascadeCollapse = enabled;
    writeBoolean(STORAGE_CASCADE_COLLAPSE, enabled);
  }

  setArtifactPanelWidth(width: number): void {
    const clamped = clampPanelWidth(width);
    this.artifactPanelWidth = clamped;
    writeNumber(STORAGE_ARTIFACT_PANEL_WIDTH, clamped);
  }

  resetArtifactPanelWidth(): void {
    this.setArtifactPanelWidth(DEFAULT_ARTIFACT_PANEL_WIDTH);
  }

  setSidebarCollapsed(collapsed: boolean): void {
    this.sidebarCollapsed = collapsed;
    writeBoolean(STORAGE_SIDEBAR_COLLAPSED, collapsed);
  }

  toggleSidebarCollapsed(): void {
    this.setSidebarCollapsed(!this.sidebarCollapsed);
  }
}

export const uiPreferences = new UiPreferences();
