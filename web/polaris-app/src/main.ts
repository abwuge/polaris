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
