import "../styles.css";
import { mount } from "svelte";
import previewPluginSource from "virtual:artifact-preview-source";
import { installMockWire } from "./mock-wire";
import PreviewShell from "./PreviewShell.svelte";
import { PREVIEW_SCENES, type PreviewSceneId } from "./scenes";

// Polyfill crypto.randomUUID when running inside an opaque-origin sandboxed iframe.
if (typeof globalThis.crypto !== "undefined" && typeof globalThis.crypto.randomUUID !== "function") {
  Object.defineProperty(globalThis.crypto, "randomUUID", {
    configurable: true,
    value: () =>
      "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (c) => {
        const r = (Math.random() * 16) | 0;
        const v = c === "x" ? r : (r & 0x3) | 0x8;
        return v.toString(16);
      }),
  });
}

const params = new URLSearchParams(window.location.search);
const requestedScene = params.get("scene");
const initialScene: PreviewSceneId = PREVIEW_SCENES.some((s) => s.id === requestedScene)
  ? (requestedScene as PreviewSceneId)
  : "workspace";
const initialTheme: "dark" | "light" = params.get("theme") === "light" ? "light" : "dark";
const initialTab = params.get("tab") ?? "execution";
const showBar = params.get("bar") !== "0";

document.documentElement.dataset.themeMode = initialTheme;
document.documentElement.dataset.theme = initialTheme;

installMockWire(previewPluginSource || undefined);

const target = document.getElementById("app");
if (!target) {
  throw new Error("missing #app root");
}

mount(PreviewShell, {
  target,
  props: {
    initialScene,
    initialTheme,
    initialTab,
    showBar,
  },
});
