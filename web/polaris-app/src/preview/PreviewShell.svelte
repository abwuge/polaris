<script lang="ts">
  import { onMount } from "svelte";
  import App from "../App.svelte";
  import { PREVIEW_MAIN_TASK_TITLE, PREVIEW_SCENES, type PreviewSceneId } from "./scenes";

  let {
    initialScene = "workspace",
    initialTheme = "dark",
    initialTab = "execution",
    showBar = true,
  }: {
    initialScene?: PreviewSceneId;
    initialTheme?: "dark" | "light";
    initialTab?: string;
    showBar?: boolean;
  } = $props();

  let scene = $state<PreviewSceneId>("workspace");
  let theme = $state<"dark" | "light">("dark");
  let collapsed = $state(false);

  function applyTheme(next: "dark" | "light"): void {
    theme = next;
    document.documentElement.dataset.themeMode = next;
    document.documentElement.dataset.theme = next;
  }

  function clickWhenReady(selector: string, index = 0, attempts = 25): Promise<boolean> {
    return new Promise((resolve) => {
      const tryClick = (left: number) => {
        const list = document.querySelectorAll<HTMLElement>(selector);
        const el = list[index];
        if (el) {
          el.click();
          resolve(true);
          return;
        }
        if (left <= 0) {
          resolve(false);
          return;
        }
        window.setTimeout(() => tryClick(left - 1), 24);
      };
      tryClick(attempts);
    });
  }

  async function navigateScene(next: PreviewSceneId, settingsTab?: string): Promise<void> {
    scene = next;
    if (next === "launchpad") {
      await clickWhenReady(".new-task-cta");
    } else if (next === "workspace") {
      await clickWhenReady(".nav-tabs button", 0);
      await clickWhenReady(`.task-item[title^="${CSS.escape(PREVIEW_MAIN_TASK_TITLE)}"]`);
    } else if (next === "archive") {
      await clickWhenReady(".sidebar:has(.task-item) .nav-tabs button", 2);
      await clickWhenReady('[data-section="archive"] .task-item');
      if (document.querySelector<HTMLElement>(".mobile-topbar")?.offsetHeight) {
        await clickWhenReady(".mobile-topbar .icon-btn");
      }
    } else if (next === "memory") {
      await clickWhenReady(".brand-memory-btn");
    } else if (next === "todos") {
      await clickWhenReady(".nav-tabs button", 1);
    } else if (next === "settings") {
      await clickWhenReady(".footer-settings-btn");
      await clickWhenReady(`[data-settings-tab="${CSS.escape(settingsTab ?? initialTab)}"]`);
    }
  }

  onMount(() => {
    scene = initialScene;
    applyTheme(initialTheme);
    void navigateScene(initialScene, initialTab);
  });
</script>

<div class="preview-host">
  <App />
</div>

{#if showBar}
  <aside class="preview-dock" class:collapsed aria-label="Preview controls">
    {#if collapsed}
      <button
        type="button"
        class="dock-toggle"
        title="Show preview switcher"
        aria-label="Show preview switcher"
        onclick={() => (collapsed = false)}
      >
        Preview · {scene}
      </button>
    {:else}
      <div class="dock-scenes" role="tablist" aria-label="Preview scenes">
        {#each PREVIEW_SCENES as item (item.id)}
          <button
            type="button"
            role="tab"
            class="dock-btn"
            class:active={scene === item.id}
            aria-selected={scene === item.id}
            title={item.description}
            onclick={() => void navigateScene(item.id)}
          >
            {item.label}
          </button>
        {/each}
      </div>
      <span class="dock-sep" aria-hidden="true"></span>
      <button
        type="button"
        class="dock-btn"
        title="Switch color theme"
        onclick={() => applyTheme(theme === "dark" ? "light" : "dark")}
      >
        {theme === "dark" ? "Dark" : "Light"}
      </button>
      <button
        type="button"
        class="dock-btn"
        title="Collapse preview bar"
        aria-label="Collapse preview bar"
        onclick={() => (collapsed = true)}
      >
        ×
      </button>
    {/if}
  </aside>
{/if}

<style>
  .preview-host {
    width: 100%;
    height: 100%;
  }

  .preview-dock {
    position: fixed;
    right: 14px;
    bottom: 14px;
    z-index: 9999;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 5px 7px;
    border-radius: 999px;
    background: color-mix(in srgb, var(--bg-surface) 92%, transparent);
    border: 1px solid var(--border);
    box-shadow: 0 8px 26px rgba(0, 0, 0, 0.3);
    backdrop-filter: blur(10px);
    font-size: 11.5px;
  }

  .dock-scenes {
    display: inline-flex;
    align-items: center;
    gap: 2px;
  }

  .dock-btn,
  .dock-toggle {
    height: 24px;
    padding: 0 9px;
    border: 1px solid transparent;
    border-radius: 999px;
    background: transparent;
    color: var(--text-secondary);
    font-size: 11.5px;
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .dock-btn:hover,
  .dock-toggle:hover {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .dock-btn.active {
    background: var(--link-soft);
    color: var(--link-color);
    border-color: color-mix(in srgb, var(--link-color) 35%, transparent);
    font-weight: 600;
  }

  .dock-sep {
    width: 1px;
    height: 14px;
    background: var(--border);
    margin: 0 2px;
  }
</style>
