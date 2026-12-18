import "./styles.css";
import App from "./App.svelte";
import { mount } from "svelte";
import { restoreLocalePlugins } from "./lib/i18n";

const target = document.getElementById("app");

if (!target) {
  throw new Error("missing #app root");
}

void restoreLocalePlugins().finally(() => {
  mount(App, { target });
});

if (
  typeof window !== "undefined" &&
  !window.__POLARIS_BOOTSTRAP__ &&
  "serviceWorker" in navigator &&
  (window.location.protocol === "https:" || window.location.hostname === "localhost" || window.location.hostname === "127.0.0.1")
) {
  void navigator.serviceWorker.register("./sw.js").catch(() => {
    // Service Worker registration is optional (e.g. non-HTTPS LAN origins).
  });
}
