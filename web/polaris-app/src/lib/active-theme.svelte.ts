export type ActiveTheme = "dark" | "light";

function detectTheme(): ActiveTheme {
  if (typeof document === "undefined") return "dark";
  return document.documentElement.dataset.theme === "light" ? "light" : "dark";
}

class ActiveThemeState {
  current = $state<ActiveTheme>(detectTheme());
  private started = false;

  constructor() {
    this.ensureListening();
  }

  private ensureListening(): void {
    if (this.started || typeof document === "undefined" || typeof MutationObserver === "undefined") {
      return;
    }
    this.started = true;
    const sync = () => {
      const next = detectTheme();
      if (next !== this.current) {
        this.current = next;
      }
    };
    const observer = new MutationObserver(sync);
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
  }
}

export const activeTheme = new ActiveThemeState();
