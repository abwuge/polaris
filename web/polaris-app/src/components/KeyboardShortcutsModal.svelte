<script lang="ts">
  import { tick } from "svelte";
  import { Keyboard, X } from "@lucide/svelte";
  import { t } from "../lib/i18n";
  import { uiPreferences } from "../lib/ui-preferences.svelte";

  interface ShortcutRow {
    id: string;
    label: string;
    keys: string[];
    separator?: "or" | "slash" | "then";
  }

  interface ShortcutGroup {
    id: string;
    title: string;
    rows: ShortcutRow[];
  }

  let {
    open = false,
    shortcutMod = "⌘",
    sendWithModifier,
    onClose,
  }: {
    open: boolean;
    shortcutMod?: string;
    sendWithModifier?: boolean;
    onClose: () => void;
  } = $props();

  const titleId = $props.id();
  let dialogEl = $state<HTMLDivElement>();
  let closeBtnEl = $state<HTMLButtonElement>();
  let previousFocus: HTMLElement | null = null;
  let wasOpen = false;
  let sendPrefSnapshot = $state(false);

  const isMac = $derived(shortcutMod === "⌘");
  const modEnter = $derived(isMac ? "⌘↵" : "Ctrl+Enter");
  const shiftEnter = $derived(isMac ? "⇧↵" : "Shift+Enter");
  const copyLatestKey = $derived(isMac ? "⌘⇧C" : "Ctrl+Shift+C");
  const effectiveSendWithModifier = $derived(
    sendWithModifier !== undefined ? sendWithModifier : sendPrefSnapshot,
  );

  function readSendWithModifierPreference(): boolean {
    const prefs = uiPreferences as unknown as Record<string, unknown>;
    if (typeof prefs.sendWithModifier === "boolean") return prefs.sendWithModifier;
    if (typeof prefs.sendKey === "string") {
      return (
        prefs.sendKey === "mod-enter" ||
        prefs.sendKey === "cmd-enter" ||
        prefs.sendKey === "ctrl-enter"
      );
    }
    try {
      const stored = localStorage.getItem("polaris.ui.sendKey");
      if (stored === "mod-enter" || stored === "cmd-enter" || stored === "ctrl-enter") {
        return true;
      }
    } catch {
      // Storage may be unavailable in private mode.
    }
    return false;
  }

  const groups = $derived.by<ShortcutGroup[]>(() => [
    {
      id: "global",
      title: t("shortcuts.group.global"),
      rows: [
        {
          id: "command-palette",
          label: t("shortcuts.item.commandPalette"),
          keys: [`${shortcutMod}K`],
        },
        {
          id: "new-task",
          label: t("shortcuts.item.newTask"),
          keys: [`${shortcutMod}N`],
        },
        {
          id: "toggle-sidebar",
          label: t("shortcuts.item.toggleSidebar"),
          keys: [`${shortcutMod}B`],
        },
        {
          id: "nav-back",
          label: t("shortcuts.item.navBack"),
          keys: [`${shortcutMod}[`],
        },
        {
          id: "nav-forward",
          label: t("shortcuts.item.navForward"),
          keys: [`${shortcutMod}]`],
        },
        {
          id: "toggle-guide",
          label: t("shortcuts.item.toggleGuide"),
          keys: [`${shortcutMod}/`, "?"],
          separator: "or",
        },
        {
          id: "escape",
          label: t("shortcuts.item.escape"),
          keys: ["Esc"],
        },
      ],
    },
    {
      id: "conversation",
      title: t("shortcuts.group.conversation"),
      rows: [
        {
          id: "find-in-conversation",
          label: t("shortcuts.item.findInConversation"),
          keys: [`${shortcutMod}F`],
        },
        {
          id: "find-step",
          label: t("shortcuts.item.findStep"),
          keys: ["Enter", shiftEnter],
          separator: "slash",
        },
        {
          id: "copy-latest-reply",
          label: t("shortcuts.item.copyLatestReply"),
          keys: [copyLatestKey],
        },
        {
          id: "send-message",
          label: t("shortcuts.item.sendMessage"),
          keys: [effectiveSendWithModifier ? modEnter : "Enter"],
        },
        {
          id: "insert-newline",
          label: t("shortcuts.item.insertNewline"),
          keys: [effectiveSendWithModifier ? "Enter" : shiftEnter],
        },
        {
          id: "start-new-task",
          label: t("shortcuts.item.startNewTask"),
          keys: [modEnter],
        },
      ],
    },
    {
      id: "reading",
      title: t("shortcuts.group.reading"),
      rows: [
        {
          id: "palette-navigate",
          label: t("shortcuts.item.paletteNavigate"),
          keys: ["↑↓", "Enter"],
          separator: "then",
        },
        {
          id: "palette-find-in-chat",
          label: t("shortcuts.item.paletteFindInChat"),
          keys: [shiftEnter],
        },
        {
          id: "lightbox-step",
          label: t("shortcuts.item.lightboxStep"),
          keys: ["←", "→"],
          separator: "slash",
        },
        {
          id: "close-preview",
          label: t("shortcuts.item.closePreview"),
          keys: ["Esc"],
        },
      ],
    },
  ]);

  export function close(restoreFocus = true): void {
    const target = restoreFocus ? previousFocus : null;
    previousFocus = null;
    wasOpen = false;
    onClose();
    if (target && target.isConnected) {
      queueMicrotask(() => target.focus());
    }
  }

  $effect(() => {
    if (open && !wasOpen) {
      wasOpen = true;
      sendPrefSnapshot = readSendWithModifierPreference();
      previousFocus =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      void tick().then(() => {
        closeBtnEl?.focus();
      });
    } else if (!open && wasOpen) {
      const target = previousFocus;
      previousFocus = null;
      wasOpen = false;
      if (target && target.isConnected) {
        queueMicrotask(() => target.focus());
      }
    }
  });

  function handleKeydown(event: KeyboardEvent): void {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close(true);
      return;
    }
    if (event.key === "Tab" && dialogEl) {
      const focusables = [
        ...dialogEl.querySelectorAll<HTMLElement>(
          'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      ];
      if (focusables.length === 0) {
        event.preventDefault();
        dialogEl.focus();
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    }
  }
</script>

{#if open}
  <div
    class="shortcuts-backdrop"
    role="presentation"
    onclick={(event) => {
      if (event.target === event.currentTarget) close(true);
    }}
  >
    <div
      bind:this={dialogEl}
      class="shortcuts-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      tabindex="-1"
      data-shortcuts-modal
      onkeydown={handleKeydown}
    >
      <header class="shortcuts-head">
        <div class="shortcuts-head-main">
          <span class="shortcuts-head-icon" aria-hidden="true">
            <Keyboard size={16} />
          </span>
          <div class="shortcuts-head-text">
            <h2 id={titleId} class="shortcuts-title">{t("shortcuts.title")}</h2>
            <p class="shortcuts-subtitle">{t("shortcuts.subtitle")}</p>
          </div>
        </div>
        <button
          bind:this={closeBtnEl}
          type="button"
          class="icon-btn shortcuts-close-btn"
          aria-label={t("shortcuts.close")}
          title={t("shortcuts.close")}
          onclick={() => close(true)}
        >
          <X size={15} />
        </button>
      </header>

      <div class="shortcuts-body">
        {#each groups as group (group.id)}
          <section class="shortcuts-group" data-shortcuts-group={group.id}>
            <h3 class="shortcuts-group-title">{group.title}</h3>
            <ul class="shortcuts-list">
              {#each group.rows as row (row.id)}
                <li class="shortcuts-row" data-shortcut-id={row.id}>
                  <span class="shortcuts-label">{row.label}</span>
                  <span class="shortcuts-keys">
                    {#each row.keys as key, idx (idx)}
                      {#if idx > 0}
                        <span class="shortcuts-sep" aria-hidden="true">
                          {#if row.separator === "or"}
                            {t("shortcuts.key.or")}
                          {:else if row.separator === "slash"}
                            /
                          {:else}
                            ·
                          {/if}
                        </span>
                      {/if}
                      <kbd class="kbd shortcut-kbd">{key}</kbd>
                    {/each}
                  </span>
                </li>
              {/each}
            </ul>
          </section>
        {/each}
      </div>

      <footer class="shortcuts-footer">
        <span>{t("shortcuts.footerHint", { shortcut: `${shortcutMod}/` })}</span>
      </footer>
    </div>
  </div>
{/if}

<style>
  .shortcuts-backdrop {
    position: fixed;
    inset: 0;
    z-index: 95;
    background: rgba(8, 10, 15, 0.48);
    backdrop-filter: blur(4px);
    -webkit-backdrop-filter: blur(4px);
    display: flex;
    align-items: flex-start;
    justify-content: center;
    padding: min(10vh, 80px) 16px 24px;
  }

  .shortcuts-dialog {
    width: min(620px, 100%);
    max-height: min(78vh, 660px);
    display: flex;
    flex-direction: column;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    border-radius: 14px;
    box-shadow: var(--shadow-lg);
    overflow: hidden;
    outline: none;
  }

  .shortcuts-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
    padding: 14px 14px 12px 16px;
    border-bottom: 1px solid var(--border-subtle);
  }

  .shortcuts-head-main {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    min-width: 0;
  }

  .shortcuts-head-icon {
    width: 28px;
    height: 28px;
    border-radius: 8px;
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    color: var(--text-secondary);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    margin-top: 1px;
  }

  .shortcuts-head-text {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .shortcuts-title {
    margin: 0;
    font-size: 14.5px;
    font-weight: 620;
    color: var(--text-primary);
    line-height: 1.3;
  }

  .shortcuts-subtitle {
    margin: 0;
    font-size: 12px;
    color: var(--text-muted);
    line-height: 1.4;
  }

  .shortcuts-close-btn {
    padding: 4px;
    flex-shrink: 0;
  }

  .shortcuts-body {
    flex: 1;
    overflow-y: auto;
    padding: 12px 16px 14px;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .shortcuts-group {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .shortcuts-group-title {
    margin: 0;
    font-size: 11px;
    font-weight: 620;
    color: var(--text-muted);
    text-transform: uppercase;
    letter-spacing: 0.03em;
  }

  .shortcuts-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    border: 1px solid var(--border-subtle);
    border-radius: 10px;
    background: var(--bg-rail);
    overflow: hidden;
  }

  .shortcuts-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 8px 12px;
    font-size: 12.5px;
  }

  .shortcuts-row + .shortcuts-row {
    border-top: 1px solid color-mix(in srgb, var(--border-subtle) 85%, transparent);
  }

  .shortcuts-label {
    color: var(--text-primary);
    line-height: 1.35;
    min-width: 0;
  }

  .shortcuts-keys {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex-shrink: 0;
  }

  .shortcuts-sep {
    font-size: 11px;
    color: var(--text-muted);
  }

  .shortcut-kbd {
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 560;
    padding: 2px 6px;
    min-width: 22px;
    text-align: center;
    border-radius: 5px;
    background: var(--bg-surface);
    border: 1px solid var(--border);
    color: var(--text-primary);
    box-shadow: 0 1px 0 var(--border-subtle);
  }

  .shortcuts-footer {
    padding: 9px 16px;
    border-top: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    font-size: 11.5px;
    color: var(--text-muted);
  }

  @media (max-width: 560px) {
    .shortcuts-backdrop {
      padding: 12px;
      align-items: center;
    }

    .shortcuts-row {
      padding: 8px 10px;
      gap: 8px;
    }
  }
</style>
