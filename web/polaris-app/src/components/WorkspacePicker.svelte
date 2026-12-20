<script lang="ts">
  import { protectComposition } from "../lib/composition";
  import { ChevronDown, FolderOpen } from "@lucide/svelte";
  import { t } from "../lib/i18n";
  import type { Session } from "../lib/session.svelte";
  import { DEFAULT_SETTINGS } from "../lib/protocol/generated";

  let { session, current, onChoose }: { session: Session; current: string; onChoose: (path: string) => void } = $props();
  let root: HTMLDivElement;
  let trigger: HTMLButtonElement;
  let busy = $state(false);
  let open = $state(false);
  let enteringPath = $state(false);
  let path = $state("");
  const name = $derived(current.replace(/[\\/]+$/, "").split(/[\\/]/).at(-1) || current);
  const recent = $derived.by(() => {
    const limit = (session.settings ?? DEFAULT_SETTINGS).tuning.recent_workspaces_limit;
    const paths = new Set<string>();
    if (current) paths.add(current);
    const home = session.settings?.default_workspace;
    if (home && paths.size < limit) paths.add(home);
    for (const task of session.tasks) {
      if (paths.size >= limit) break;
      if (!task.owner && !task.archived_at && !task.temporary && task.workspace) paths.add(task.workspace);
    }
    return [...paths];
  });

  function choose(value: string): void {
    if (!value.trim()) return;
    onChoose(value.trim());
    open = false;
    trigger.focus();
  }

  async function pick(): Promise<void> {
    const native = session.connectionProfileId === "desktop-local" && window.__POLARIS_PICK_WORKSPACE__;
    if (!native) {
      open = !open;
      enteringPath = recent.length === 0;
      path = current;
      return;
    }
    busy = true;
    try {
      const directory = await native(current);
      if (directory) choose(directory);
    } finally {
      busy = false;
    }
  }
</script>

<svelte:window onclick={(event) => { if (open && !event.composedPath().includes(root)) open = false; }}
  onkeydown={(event) => {
    if (open && event.key === "Escape") { open = false; trigger.focus(); }
  }} />
<div class="task-control" bind:this={root}>
  <button class="task-control-trigger" type="button" bind:this={trigger}
    aria-label={current ? t("workspace.change") : t("workspace.select")} title={current || undefined}
    disabled={!session.connected || busy} onclick={pick}>
    <FolderOpen size={14} /> <span>{name || t("workspace.chooseFolder")}</span> <ChevronDown size={12} />
  </button>
  {#if open}
    <div class="task-control-popup workspace-popup">
      {#each recent as folder (folder)}
        <button type="button" class="task-control-option" onclick={() => choose(folder)}><span>{folder}</span></button>
      {/each}
      {#if enteringPath}
        <div class="workspace-entry">
          <input use:protectComposition aria-label={t("workspace.directory")} placeholder={t("workspace.directory")} bind:value={path}
            onkeydown={(event) => { if (event.key === "Enter") { event.preventDefault(); choose(path); } }} />
          <button type="button" onclick={() => choose(path)}>{t("workspace.choose")}</button>
        </div>
      {:else}
        <button type="button" class="task-control-option" onclick={() => { enteringPath = true; }}>{t("workspace.enterPath")}</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .workspace-popup { min-width: min(300px, 75vw); }
  .workspace-entry { display: flex; align-items: center; gap: 6px; padding: 4px; }
  .workspace-entry input { min-width: 0; }
</style>
