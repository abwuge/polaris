const STORAGE_CASCADE_COLLAPSE = "polaris.ui.cascadeCollapse";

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

class UiPreferences {
  cascadeCollapse = $state(readBoolean(STORAGE_CASCADE_COLLAPSE, true));

  setCascadeCollapse(enabled: boolean): void {
    this.cascadeCollapse = enabled;
    writeBoolean(STORAGE_CASCADE_COLLAPSE, enabled);
  }
}

export const uiPreferences = new UiPreferences();
