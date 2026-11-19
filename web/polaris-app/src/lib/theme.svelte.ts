export type ThemeMode = "system" | "light" | "dark";

export class Theme {
  mode = $state<ThemeMode>(
    document.documentElement.dataset.themeMode as ThemeMode,
  );
  private system = window.matchMedia("(prefers-color-scheme: dark)");

  private apply(): void {
    document.documentElement.dataset.themeMode = this.mode;
    document.documentElement.dataset.theme =
      this.mode === "system" ? (this.system.matches ? "dark" : "light") : this.mode;
  }

  setMode(mode: ThemeMode): void {
    document.documentElement.dataset.themeSwitching = "true";
    this.mode = mode;
    this.apply();
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        delete document.documentElement.dataset.themeSwitching;
      });
    });
    try {
      localStorage.setItem("polaris.theme", mode);
    } catch {
      // Storage can be unavailable in a WebView or private browser session.
    }
  }

  listen(): () => void {
    const update = () => this.apply();
    this.system.addEventListener("change", update);
    this.apply();
    return () => this.system.removeEventListener("change", update);
  }
}
