<script lang="ts">
  import { tick } from "svelte";
  import {
    Check,
    ChevronDown,
    FolderOpen,
    FolderSearch,
    Pin,
    Search,
    Terminal,
  } from "@lucide/svelte";
  import { protectComposition } from "../lib/composition";
  import {
    buildWorkspacePickerItems,
    loadPinnedWorkspaces,
    savePinnedWorkspaces,
    splitWorkspacePath,
    togglePinnedWorkspace,
  } from "../lib/chat-interaction";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import { DEFAULT_SETTINGS } from "../lib/protocol/generated";

  let {
    session,
    current,
    onChoose,
  }: {
    session: Session;
    current: string;
    onChoose: (path: string) => void;
  } = $props();

  let root: HTMLDivElement;
  let trigger: HTMLButtonElement;
  let popupEl = $state<HTMLDivElement>();
  let filterInput = $state<HTMLInputElement>();
  let pathInput = $state<HTMLInputElement>();
  let listEl = $state<HTMLDivElement>();

  let busy = $state(false);
  let open = $state(false);
  let enteringPath = $state(false);
  let path = $state("");
  let filterQuery = $state("");
  let highlightedIndex = $state(0);
  let pinnedPaths = $state<string[]>(loadPinnedWorkspaces());

  const currentParts = $derived(splitWorkspacePath(current));
  const name = $derived(currentParts.name || current);

  const hasNativePicker = $derived(
    Boolean(
      session.connectionProfileId === "desktop-local" &&
        typeof window !== "undefined" &&
        window.__POLARIS_PICK_WORKSPACE__,
    ),
  );

  const recent = $derived.by(() => {
    const limit = (session.settings ?? DEFAULT_SETTINGS).tuning.recent_workspaces_limit;
    const paths = new Set<string>();
    if (current) paths.add(current);
    const home = session.settings?.default_workspace;
    if (home && paths.size < limit) paths.add(home);
    for (const task of session.tasks) {
      if (paths.size >= limit) break;
      if (!task.owner && !task.archived_at && !task.temporary && task.workspace) {
        paths.add(task.workspace);
      }
    }
    return [...paths];
  });

  const allItems = $derived(
    buildWorkspacePickerItems({
      recent,
      current,
      pinned: pinnedPaths,
    }),
  );

  const showFilter = $derived(allItems.length > 3);

  const filteredItems = $derived(
    showFilter && filterQuery.trim()
      ? buildWorkspacePickerItems({
          recent,
          current,
          pinned: pinnedPaths,
          query: filterQuery,
        })
      : allItems,
  );

  const hasPinnedAndRecent = $derived(
    filteredItems.some((item) => item.pinned) &&
      filteredItems.some((item) => !item.pinned),
  );

  const firstUnpinnedIndex = $derived(
    hasPinnedAndRecent ? filteredItems.findIndex((item) => !item.pinned) : -1,
  );

  $effect(() => {
    if (highlightedIndex >= filteredItems.length) {
      highlightedIndex = Math.max(0, filteredItems.length - 1);
    }
  });

  function scrollHighlightedIntoView(index: number): void {
    const row = listEl?.querySelector<HTMLElement>(`[data-workspace-index="${index}"]`);
    row?.scrollIntoView({ block: "nearest" });
  }

  function closeMenu(restoreFocus = false): void {
    open = false;
    enteringPath = false;
    filterQuery = "";
    if (restoreFocus) {
      trigger?.focus();
    }
  }

  function choose(value: string): void {
    const trimmed = value.trim();
    if (!trimmed) return;
    onChoose(trimmed);
    closeMenu(true);
  }

  function togglePin(targetPath: string): void {
    const next = togglePinnedWorkspace(pinnedPaths, targetPath);
    pinnedPaths = next;
    savePinnedWorkspaces(next);
  }

  async function openPopup(): Promise<void> {
    if (open) {
      closeMenu(true);
      return;
    }
    pinnedPaths = loadPinnedWorkspaces();
    filterQuery = "";
    path = current;
    enteringPath = allItems.length === 0 && !hasNativePicker;
    const activeIdx = allItems.findIndex((item) => item.active);
    highlightedIndex = activeIdx >= 0 ? activeIdx : 0;
    open = true;
    await tick();
    if (enteringPath) {
      pathInput?.focus();
      pathInput?.select();
    } else if (showFilter) {
      filterInput?.focus();
    } else {
      popupEl?.focus();
    }
  }

  async function openManualEntry(): Promise<void> {
    enteringPath = true;
    path = current;
    await tick();
    pathInput?.focus();
    pathInput?.select();
  }

  async function pickNativeDialog(): Promise<void> {
    const native =
      session.connectionProfileId === "desktop-local" && window.__POLARIS_PICK_WORKSPACE__;
    if (!native || busy) return;
    busy = true;
    try {
      const directory = await native(current);
      if (directory) choose(directory);
    } finally {
      busy = false;
    }
  }

  function handlePopupKeydown(event: KeyboardEvent): void {
    if (!open) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeMenu(true);
      return;
    }
    if (enteringPath || filteredItems.length === 0) return;

    if (event.key === "ArrowDown") {
      event.preventDefault();
      highlightedIndex = (highlightedIndex + 1) % filteredItems.length;
      scrollHighlightedIntoView(highlightedIndex);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      highlightedIndex = (highlightedIndex - 1 + filteredItems.length) % filteredItems.length;
      scrollHighlightedIntoView(highlightedIndex);
    } else if (event.key === "Enter") {
      const activeEl = document.activeElement;
      if (
        activeEl instanceof HTMLButtonElement &&
        activeEl.closest(".workspace-footer, .workspace-pin-btn")
      ) {
        return;
      }
      event.preventDefault();
      const target = filteredItems[highlightedIndex];
      if (target) choose(target.path);
    }
  }
</script>

<svelte:window
  onclick={(event) => {
    if (open && !event.composedPath().includes(root)) closeMenu(false);
  }}
  onkeydown={(event) => {
    if (open && event.key === "Escape") {
      event.preventDefault();
      closeMenu(true);
    }
  }}
/>

<div class="task-control" bind:this={root}>
  <button
    class="task-control-trigger"
    type="button"
    bind:this={trigger}
    aria-label={current ? t("workspace.change") : t("workspace.select")}
    aria-haspopup="listbox"
    aria-expanded={open}
    title={current || undefined}
    disabled={!session.connected || busy}
    onclick={() => void openPopup()}
  >
    <FolderOpen size={14} />
    <span>{name || t("workspace.chooseFolder")}</span>
    <ChevronDown size={12} />
  </button>

  {#if open}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="task-control-popup workspace-popup"
      bind:this={popupEl}
      tabindex="-1"
      role="dialog"
      aria-label={t("workspace.listLabel")}
      onkeydown={handlePopupKeydown}
    >
      {#if showFilter && !enteringPath}
        <div class="workspace-search">
          <Search size={13} class="workspace-search-icon" />
          <input
            use:protectComposition
            bind:this={filterInput}
            type="text"
            class="workspace-filter-input"
            aria-label={t("workspace.filterPlaceholder")}
            placeholder={t("workspace.filterPlaceholder")}
            bind:value={filterQuery}
            oninput={() => {
              highlightedIndex = 0;
            }}
          />
        </div>
      {/if}

      {#if !enteringPath}
        <div
          class="workspace-list"
          bind:this={listEl}
          role="listbox"
          aria-label={t("workspace.listLabel")}
        >
          {#if filteredItems.length === 0}
            <div class="workspace-empty" role="status">{t("workspace.noMatches")}</div>
          {:else}
            {#each filteredItems as item, idx (item.normalized)}
              {#if hasPinnedAndRecent && idx === 0}
                <div class="workspace-group-label">{t("workspace.pinnedGroup")}</div>
              {/if}
              {#if hasPinnedAndRecent && idx === firstUnpinnedIndex}
                <div class="workspace-group-label">{t("workspace.recentGroup")}</div>
              {/if}
              <div
                class="workspace-row"
                class:highlighted={idx === highlightedIndex}
                class:active={item.active}
                data-workspace-index={idx}
                data-workspace-path={item.path}
                data-active={item.active ? "true" : undefined}
                data-pinned={item.pinned ? "true" : undefined}
              >
                <button
                  type="button"
                  role="option"
                  aria-selected={item.active}
                  class="workspace-select-btn"
                  title={item.path}
                  onpointerenter={() => {
                    highlightedIndex = idx;
                  }}
                  onclick={() => choose(item.path)}
                >
                  <span class="workspace-item-main">
                    <span class="workspace-item-name">{item.name}</span>
                    {#if item.parent}
                      <span class="workspace-item-parent">{item.parent}</span>
                    {/if}
                  </span>
                  {#if item.active}
                    <span class="workspace-active-check" aria-hidden="true">
                      <Check size={13} />
                    </span>
                  {/if}
                </button>
                <button
                  type="button"
                  class="workspace-pin-btn"
                  class:is-pinned={item.pinned}
                  aria-label={item.pinned ? t("workspace.unpin") : t("workspace.pin")}
                  title={item.pinned ? t("workspace.unpin") : t("workspace.pin")}
                  aria-pressed={item.pinned}
                  onclick={(event) => {
                    event.stopPropagation();
                    togglePin(item.path);
                  }}
                >
                  <Pin size={12} />
                </button>
              </div>
            {/each}
          {/if}
        </div>
      {/if}

      <div class="workspace-footer">
        {#if enteringPath}
          <div class="workspace-entry">
            <input
              use:protectComposition
              bind:this={pathInput}
              aria-label={t("workspace.directory")}
              placeholder={t("workspace.directory")}
              bind:value={path}
              onkeydown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  choose(path);
                }
              }}
            />
            <button type="button" class="sm primary" onclick={() => choose(path)}>
              {t("workspace.choose")}
            </button>
            {#if allItems.length > 0}
              <button
                type="button"
                class="sm ghost"
                onclick={() => {
                  enteringPath = false;
                }}
              >
                {t("workspace.cancelEntry")}
              </button>
            {/if}
          </div>
        {:else}
          {#if hasNativePicker}
            <button
              type="button"
              class="workspace-action-btn"
              disabled={busy}
              onclick={() => void pickNativeDialog()}
            >
              <FolderSearch size={13} />
              <span>{t("workspace.chooseViaDialog")}</span>
            </button>
          {/if}
          <button
            type="button"
            class="workspace-action-btn"
            onclick={() => void openManualEntry()}
          >
            <Terminal size={13} />
            <span>{t("workspace.enterPath")}</span>
          </button>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .workspace-popup {
    display: flex;
    flex-direction: column;
    min-width: min(330px, 82vw);
    max-width: min(390px, 86vw);
    max-height: min(360px, 60vh);
    overflow: hidden;
    padding: 0;
    z-index: 20;
    outline: none;
  }

  .workspace-search {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 7px 10px;
    border-bottom: 1px solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .workspace-search :global(.workspace-search-icon) {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .workspace-filter-input {
    flex: 1;
    min-width: 0;
    border: 0 !important;
    background: transparent !important;
    box-shadow: none !important;
    padding: 2px 0 !important;
    height: auto;
    font-size: 12.5px;
    color: var(--text-primary);
  }

  .workspace-list {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 4px;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }

  .workspace-group-label {
    padding: 4px 8px 2px;
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.02em;
    color: var(--text-muted);
    user-select: none;
  }

  .workspace-empty {
    padding: 14px 10px;
    text-align: center;
    font-size: 12px;
    color: var(--text-muted);
  }

  .workspace-row {
    display: flex;
    align-items: center;
    gap: 2px;
    border-radius: var(--radius-xs);
    transition: background 0.1s ease;
  }

  .workspace-row.highlighted,
  .workspace-row:hover {
    background: var(--bg-surface-2);
  }

  .workspace-row.active .workspace-item-name {
    color: var(--accent);
  }

  .workspace-select-btn {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 6px 8px;
    border: 0;
    border-radius: var(--radius-xs);
    background: transparent;
    text-align: left;
    cursor: pointer;
    height: auto;
    min-height: 0;
  }

  .workspace-select-btn:hover {
    background: transparent;
  }

  .workspace-item-main {
    display: flex;
    flex-direction: column;
    min-width: 0;
    flex: 1;
    gap: 1px;
  }

  .workspace-item-name {
    font-size: 12.5px;
    font-weight: 560;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .workspace-item-parent {
    font-size: 11px;
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .workspace-active-check {
    display: inline-flex;
    align-items: center;
    color: var(--accent);
    flex-shrink: 0;
  }

  .workspace-pin-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    margin-right: 4px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--text-muted);
    opacity: 0.45;
    cursor: pointer;
    flex-shrink: 0;
    transition: opacity 0.12s ease, background 0.12s ease, color 0.12s ease;
  }

  .workspace-row:hover .workspace-pin-btn,
  .workspace-row.highlighted .workspace-pin-btn,
  .workspace-pin-btn:focus-visible,
  .workspace-pin-btn.is-pinned {
    opacity: 1;
  }

  .workspace-pin-btn:hover {
    background: var(--bg-surface-3, var(--bg-surface));
    color: var(--text-primary);
  }

  .workspace-pin-btn.is-pinned {
    color: var(--accent);
  }

  .workspace-footer {
    border-top: 1px solid var(--border-subtle);
    padding: 4px;
    background: var(--bg-surface);
    display: flex;
    flex-direction: column;
    gap: 2px;
    flex-shrink: 0;
  }

  .workspace-action-btn {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 6px 8px;
    border: 0;
    border-radius: var(--radius-xs);
    background: transparent;
    color: var(--text-secondary);
    font-size: 12px;
    font-weight: 500;
    text-align: left;
    cursor: pointer;
    height: auto;
    min-height: 0;
  }

  .workspace-action-btn:hover:not(:disabled) {
    background: var(--bg-surface-2);
    color: var(--text-primary);
  }

  .workspace-entry {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px;
  }

  .workspace-entry input {
    flex: 1;
    min-width: 0;
    font-size: 12.5px;
  }
</style>
