<script lang="ts">
  import {
    Check,
    Sparkles,
    Cpu,
    BrainCircuit,
    Plug,
    Puzzle,
    FolderOpen,
    Trash2,
    ChevronDown,
    SlidersHorizontal,
    AlertTriangle,
    Monitor,
    Sun,
    Moon,
    RotateCcw,
    X,
  } from "@lucide/svelte";
  import { tick } from "svelte";
  import type { Session, SettingsTab } from "../lib/session.svelte";
  import type { AppSettings } from "../lib/protocol/generated";
  import { i18n, t } from "../lib/i18n";
  import { protocolLabel, providerPlugins, providerPluginFor } from "../lib/provider-plugin";
  import InfoHint from "./InfoHint.svelte";
  import { invalidSection } from "../lib/runtime-settings";
  import RuntimeSettings from "./RuntimeSettings.svelte";
  import PluginSettings from "./PluginSettings.svelte";
  import PrimaryModel from "./PrimaryModel.svelte";
  import RoleBinding from "./RoleBinding.svelte";
  import MemorySettings from "./MemorySettings.svelte";
  import ConnectionSettings from "./ConnectionSettings.svelte";
  import ContextSettings from "./ContextSettings.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";
  import type { Theme, ThemeMode } from "../lib/theme.svelte";
  import { uiPreferences } from "../lib/ui-preferences.svelte";

  let {
    session,
    theme,
    onBack,
  }: {
    session: Session;
    theme: Theme;
    onBack?: () => void;
  } = $props();

  let draft = $state<AppSettings | null>(null);
  const invalid = $derived(draft && invalidSection(draft));
  const cappedRoles = $derived(session.cappedAgentRoles(draft));
  let draftProfileId = $state("");
  let selected = $state("");
  let editorPluginId = $state("");
  let busy = $state(false);

  const tab = $derived(session.settingsTab);
  const effectiveTab = $derived<SettingsTab>(
    !session.connected && tab !== "plugins" ? "connection" : tab,
  );

  let rail: HTMLElement;
  let pane: HTMLDivElement;
  $effect(() => {
    rail.querySelector(`[data-settings-tab="${effectiveTab}"]`)?.scrollIntoView({ block: "nearest", inline: "center" });
    pane.scrollTop = 0;
  });

  async function reviewInvalid() {
    if (!invalid) return;
    setTab(invalid);
    await tick();
    pane.querySelector<HTMLInputElement>('input[aria-invalid="true"]')?.focus();
  }

  const item = $derived(
    session.providers.find((p) => p.profile.id === selected) ?? null,
  );

  const availablePlugins = $derived(providerPlugins(session.plugins));
  const enabledPlugins = $derived(
    availablePlugins.filter((plugin) =>
      session.enabledProtocols.some((protocol) => Object.hasOwn(plugin.protocols, protocol)),
    ),
  );
  const editorPlugin = $derived(enabledPlugins.find((plugin) => plugin.id === editorPluginId));
  const pendingPlugin = $derived(
    providerPluginFor(session.pendingLogin?.protocol ?? "", enabledPlugins),
  );

  $effect(() => {
    const profileId = session.connectionProfileId;
    if (!session.settings) {
      draft = null;
      draftProfileId = "";
      return;
    }
    if (!draft || draftProfileId !== profileId) {
      draft = structuredClone($state.snapshot(session.settings));
      draftProfileId = profileId;
    }
  });

  const isDirty = $derived.by(() => {
    if (!draft || !session.settings) return false;
    return (
      JSON.stringify($state.snapshot(draft)) !==
      JSON.stringify($state.snapshot(session.settings))
    );
  });

  function setTab(next: SettingsTab): void {
    session.settingsTab = next;
  }

  function choose(id: string): void {
    selected = id;
    const provider = session.providers.find((entry) => entry.profile.id === id);
    editorPluginId = provider
      ? (providerPluginFor(provider.profile.protocol, enabledPlugins)?.id ?? "")
      : "";
  }

  function discard(): void {
    if (!session.settings) return;
    draft = structuredClone($state.snapshot(session.settings));
  }

  async function save(): Promise<void> {
    if (!draft || invalid) return;
    busy = true;
    const ok = await session.perform(
      () => session.saveSettings($state.snapshot(draft!)),
      t("settings.notice.saved"),
    );
    if (ok && session.settings) {
      draft = structuredClone($state.snapshot(session.settings));
    }
    busy = false;
  }

  async function restoreDefaults(): Promise<void> {
    busy = true;
    const ok = await session.perform(
      () => session.request({ type: "restore_default_settings" }),
      t("settings.notice.restored"),
    );
    if (ok) draft = null;
    busy = false;
  }

  async function remove(id: string, agent: boolean): Promise<void> {
    busy = true;
    let revocationConfirmed = true;
    const ok = await session.perform(async () => {
      const result = await session.request({ type: "delete_provider", id });
      if (result.type === "account_signed_out") {
        revocationConfirmed = result.revocation_confirmed;
      }
      await session.request({ type: "list_providers" });
      await session.request({ type: "get_settings" });
    }, t("settings.notice.providerRemoved"));
    if (ok) {
      if (!agent && !revocationConfirmed) {
        session.notice = t("settings.notice.accountRemovedUnconfirmed");
      }
      selected = "";
      editorPluginId = "";
      draft = structuredClone($state.snapshot(session.settings));
    }
    busy = false;
  }

  const showSaveFooter = $derived(
    session.connected &&
      !session.settingsError &&
      Boolean(draft) &&
      isDirty &&
      (effectiveTab === "models" ||
        effectiveTab === "execution" ||
        effectiveTab === "runtime" ||
        effectiveTab === "memory"),
  );

  const navItems = $derived<Array<{ id: SettingsTab; label: string }>>([
    { id: "models", label: t("settings.tab.models") },
    { id: "execution", label: t("settings.tab.execution") },
    { id: "memory", label: t("settings.tab.memory") },
    { id: "runtime", label: t("settings.tab.runtime") },
    { id: "plugins", label: t("settings.tab.plugins") },
    { id: "connection", label: t("settings.tab.connection") },
  ]);

  const activeNavLabel = $derived(
    navItems.find((item) => item.id === effectiveTab)?.label ?? t("settings.title"),
  );

  const themeOptions = $derived<Array<{ mode: ThemeMode; title: string }>>([
    { mode: "system", title: t("settings.theme.system") },
    { mode: "dark", title: t("settings.theme.dark") },
    { mode: "light", title: t("settings.theme.light") },
  ]);
</script>

<div class="settings-studio">
  <div class="settings-body">
    <aside class="settings-sidebar">
      <div class="rail-heading">{t("settings.title")}</div>
      <nav bind:this={rail} class="settings-rail" aria-label={t("settings.navLabel")}>
        {#each navItems as nav}
          <button
            type="button"
            class="settings-nav-btn"
            data-settings-tab={nav.id}
            aria-current={effectiveTab === nav.id ? "page" : undefined}
            class:active={effectiveTab === nav.id}
            onclick={() => setTab(nav.id)}
          >
            {#if nav.id === "models"}
              <Sparkles size={15} />
            {:else if nav.id === "execution"}
              <Cpu size={15} />
            {:else if nav.id === "memory"}
              <BrainCircuit size={15} />
            {:else if nav.id === "runtime"}
              <SlidersHorizontal size={15} />
            {:else if nav.id === "plugins"}
              <Puzzle size={15} />
            {:else}
              <Plug size={15} />
            {/if}
            <span>{nav.label}</span>
          </button>
        {/each}
      </nav>
    </aside>

    <div class="settings-pane">
      <div bind:this={pane} class="settings-scroll">
        <div class="settings-stack">
          <div class="pane-head">
            <h1>{activeNavLabel}</h1>
            {#if onBack}
              <button
                type="button"
                class="icon-btn"
                aria-label={t("common.back")}
                title={t("settings.closeTitle")}
                onclick={onBack}
              >
                <X size={16} />
              </button>
            {/if}
          </div>
          {#if effectiveTab === "plugins"}
            <PluginSettings {session} />
          {:else if effectiveTab === "connection"}
            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>{t("settings.theme.title")}</h2>
              </div>

              <div class="theme-grid" role="radiogroup" aria-label={t("settings.theme.aria")}>
                {#each themeOptions as opt}
                  <button
                    type="button"
                    class="theme-card"
                    class:active={theme.mode === opt.mode}
                    onclick={() => theme.setMode(opt.mode)}
                  >
                    <div class="theme-preview" data-preview={opt.mode}>
                      <span class="pv-rail"></span>
                      <span class="pv-stage">
                        <span class="pv-bar"></span>
                        <span class="pv-card"></span>
                        <span class="pv-pill"></span>
                      </span>
                    </div>
                    <div class="theme-card-foot">
                      <div class="row-gap">
                        {#if opt.mode === "system"}
                          <Monitor size={14} />
                        {:else if opt.mode === "dark"}
                          <Moon size={14} />
                        {:else}
                          <Sun size={14} />
                        {/if}
                        <strong>{opt.title}</strong>
                      </div>
                    </div>
                  </button>
                {/each}
              </div>
            </section>

            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>{t("settings.language.title")}</h2>
              </div>
              <div class="field">
                <label class="field-label" for="ui-language">{t("settings.language.label")}</label>
                <select
                  id="ui-language"
                  value={i18n.locale}
                  onchange={(event) => i18n.setLocale(event.currentTarget.value)}
                >
                  <option value="en">{t("settings.language.english")}</option>
                  {#each i18n.installedLocales as loc (loc.locale)}
                    <option value={loc.locale}>{loc.nativeName}</option>
                  {/each}
                </select>
                <p class="field-hint">{t("settings.language.hint")}</p>
              </div>
            </section>

            <section class="surface-card settings-card">
              <div class="card-head">
                <h2>{t("settings.steps.title")}</h2>
              </div>

              <div class="setting-rows">
                <label class="setting-row">
                  <div class="setting-info">
                    <span class="setting-title">
                      <strong>{t("settings.steps.cascadeCollapse")}</strong>
                      <InfoHint
                        text={t("settings.steps.cascadeCollapseHint")}
                        label={t("common.helpFor", { label: t("settings.steps.cascadeCollapse") })}
                      />
                    </span>
                  </div>
                  <span class="switch-row">
                    <input
                      id="cascade-collapse-steps"
                      type="checkbox"
                      role="switch"
                      checked={uiPreferences.cascadeCollapse}
                      onchange={(event) => uiPreferences.setCascadeCollapse(event.currentTarget.checked)}
                    />
                  </span>
                </label>
              </div>
            </section>

            <ConnectionSettings {session} />
          {:else if session.settingsError}
            <section class="surface-card settings-card error-recovery">
              <div class="row-gap">
                <AlertTriangle size={18} />
                <h2>{t("settings.loadError.title")}</h2>
              </div>
              <p class="secondary">
                {t("settings.loadError.desc")}
              </p>
              <div>
                <button class="primary" disabled={busy} onclick={restoreDefaults}>
                  {t("settings.loadError.restore")}
                </button>
              </div>
            </section>
          {:else if effectiveTab === "models"}
            {#if draft && session.providers.some((p) => p.ready)}
              <PrimaryModel
                {session}
                onSaved={(id) => {
                  if (draft) draft.primary_provider = id;
                }}
              />
            {/if}

            <section class="surface-card settings-card">
              <div class="setup-actions">
                {#each enabledPlugins as plugin (plugin.id)}
                  <plugin.Setup
                    {session}
                    mode="connect"
                    ui={plugin.ui}
                    create={() => {
                      selected = "";
                      editorPluginId = plugin.id;
                    }}
                  />
                {/each}
              </div>

              {#if pendingPlugin?.Pending}
                <pendingPlugin.Pending {session} mode="pending" ui={pendingPlugin.ui} />
              {/if}

              <div class="provider-list">
                {#each session.providers as p (p.profile.id)}
                  {@const agent = session.isAgent(p.profile.protocol)}
                  {@const protocol = protocolLabel(p.profile.protocol, availablePlugins)}
                  {@const model = session.modelCatalogs[p.profile.id]?.models.find((m) => m.id === p.profile.default_model)}
                  <div
                    class="provider-card"
                    class:selected={selected === p.profile.id}
                  >
                    <button
                      type="button"
                      class="provider-main"
                      onclick={() => choose(p.profile.id)}
                    >
                      <div class="provider-title-row">
                        <strong>{p.profile.name}</strong>
                        {#if protocol !== p.profile.name}
                          <span class="pill sm-pill">{protocol}</span>
                        {/if}
                        {#if p.account}
                          <span
                            class="pill sm-pill"
                            class:success={agent ? p.ready : p.account.authorized}
                            class:warn={p.account.signed_in && !p.account.authorized}
                          >
                            {agent
                              ? (p.ready ? t("settings.provider.connected") : t("settings.provider.disconnected"))
                              : p.account.authorized
                                ? t("settings.provider.authorized")
                                : p.account.signed_in
                                  ? t("settings.provider.unauthorized")
                                  : t("settings.provider.signedOut")}
                          </span>
                        {:else if p.has_key}
                          <span class="pill sm-pill success">{t("settings.provider.keyConfigured")}</span>
                        {/if}
                      </div>
                      <span class="provider-sub" title={p.profile.default_model}>
                        {model?.name || p.profile.default_model || t("settings.provider.noDefaultModel")}
                        {#if p.account?.email}
                          · {p.account.email}
                        {/if}
                      </span>
                    </button>

                    <button
                      type="button"
                      class="sm ghost danger-hover"
                      aria-label={t("settings.provider.removeLabel", { name: p.profile.name })}
                      disabled={busy}
                      onclick={() => remove(p.profile.id, agent)}
                    >
                      <Trash2 size={14} />
                    </button>
                  </div>
                {:else}
                  <div class="empty-providers">{t("settings.provider.empty")}</div>
                {/each}
              </div>
            </section>

            {#if editorPlugin}
              {#key `${editorPlugin.id}:${selected}`}
                <editorPlugin.Editor
                  {session}
                  {item}
                  mode="edit"
                  ui={editorPlugin.ui}
                  onSaved={(id) => {
                    selected = id;
                  }}
                />
              {/key}
            {/if}

            {#if draft}
              <details class="disclosure">
                <summary>
                  <span>{t("settings.advancedRoles")}</span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  {#if !session.primaryIsAgent}
                    <div class="field">
                      <label class="field-label" for="model-preference">{t("settings.modelPreference")}</label>
                      <textarea
                        id="model-preference"
                        rows="2"
                        bind:value={draft.model_preference}
                        placeholder={t("settings.modelPreferencePlaceholder")}
                      ></textarea>
                    </div>
                  {/if}
                  <div class="binding-list">
                    <RoleBinding
                      label={t("role.tech_director")}
                      description={t("settings.role.techDirector.desc")}
                      icon="tech_director"
                      bind:binding={draft.tech_director}
                      {session}
                    />
                    <RoleBinding
                      label={t("role.executor")}
                      description={t("settings.role.executor.desc")}
                      icon="executor"
                      bind:binding={draft.executor}
                      {session}
                    />
                    <RoleBinding
                      label={t("role.quality_gate")}
                      description={t("settings.role.qualityGate.desc")}
                      icon="quality_gate"
                      bind:binding={draft.quality_gate}
                      {session}
                    />
                    <RoleBinding
                      label={t("role.reflection")}
                      description={t("settings.role.reflection.desc")}
                      icon="reflection"
                      bind:binding={draft.memory.reflection}
                      {session}
                    />
                  </div>
                </div>
              </details>
            {/if}
          {:else if draft}
            {#if effectiveTab === "execution"}
              <section class="surface-card settings-card">
                <div class="card-head">
                  <h2>{t("settings.workspace.title")}</h2>
                </div>
                <div class="field">
                  <label class="field-label" for="default-ws">
                    <FolderOpen size={13} />
                    {t("settings.workspace.defaultDir")}
                  </label>
                  <input
                    id="default-ws"
                    class="mono-input"
                    bind:value={draft.default_workspace}
                    placeholder="/Users/name/project/repo"
                  />
                </div>
              </section>

              <ContextSettings bind:config={draft.context} bind:files={draft.files} />

              <details class="disclosure" open={session.settings?.task_budget.max_tokens != null &&
                (session.primaryIsAgent || Boolean(session.cappedAgentRoles(session.settings)))}>
                <summary>
                  <span class="row-gap">
                    <SlidersHorizontal size={14} />
                    <span>{t("settings.limits.title")}</span>
                    <InfoHint
                      text={t("settings.limits.hint")}
                      label={t("settings.limits.hintLabel")}
                    />
                  </span>
                  <ChevronDown size={14} />
                </summary>
                <div class="disclosure-body">
                  {#if session.primaryIsAgent}
                    <p class="field-hint">{t("settings.limits.primaryAgentWarn")}</p>
                  {:else if cappedRoles}
                    <p class="field-hint">{t("settings.limits.cappedRolesWarn", { roles: cappedRoles })}</p>
                  {/if}
                  <div class="field-grid">
                    <OptionalNumber
                      label={t("settings.limits.tokens")}
                      bind:value={draft.task_budget.max_tokens}
                    />
                    <OptionalNumber
                      label={t("settings.limits.duration")}
                      unit={t("settings.limits.seconds")}
                      bind:value={draft.task_budget.max_wall_clock_secs}
                    />
                    <OptionalNumber
                      label={t("settings.limits.steps")}
                      bind:value={draft.task_budget.max_steps}
                    />
                    <OptionalNumber
                      label={t("settings.limits.retries")}
                      min={0}
                      bind:value={draft.default_max_revisions}
                    />
                  </div>
                </div>
              </details>
            {:else if effectiveTab === "runtime"}
              <RuntimeSettings {session} bind:settings={draft} />
            {:else}
              <MemorySettings
                bind:config={draft.memory}
                agentConflict={session.reflectionBudgetConflict(draft.memory)}
                providers={session.providers}
                embeddingPlugins={session.plugins
                  .filter((plugin) => plugin.enabled && plugin.manifest.kind === "embedding")
                  .map((plugin) => plugin.manifest)}
              />
            {/if}
          {:else}
            <div class="loading-box">{t("settings.loading")}</div>
          {/if}
        </div>
      </div>

      {#if showSaveFooter}
        <footer class="settings-footer">
          {#if invalid}
            <button class="sm ghost invalid" type="button" onclick={reviewInvalid}>
              {t("settings.invalidSection", { section: t(`settings.tab.${invalid}`) })}
            </button>
          {:else}
            <span class="dirty-label">{t("settings.unsaved")}</span>
          {/if}
          <div class="row-gap">
            <button type="button" class="sm ghost" disabled={busy} onclick={discard}>
              <RotateCcw size={13} />
              <span>{t("settings.discard")}</span>
            </button>
            <button type="button" class="primary sm" disabled={busy || Boolean(invalid)} onclick={save}>
              <Check size={14} />
              <span>{busy ? t("common.saving") : t("settings.save")}</span>
            </button>
          </div>
        </footer>
      {/if}
    </div>
  </div>
</div>

<style>
  .settings-studio {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }

  .settings-body {
    flex: 1;
    min-height: 0;
    display: grid;
    grid-template-columns: 244px minmax(0, 1fr);
    overflow: hidden;
  }

  .settings-sidebar {
    padding: 12px 10px;
    border-right: 1px solid var(--border-subtle);
    background: var(--bg-rail);
    display: flex;
    flex-direction: column;
    gap: 4px;
    overflow-y: auto;
  }

  .rail-heading {
    padding: 2px 10px 4px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.05em;
    color: var(--text-muted);
    text-transform: uppercase;
  }

  .settings-rail {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .pane-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding-bottom: 2px;
  }

  .pane-head h1 {
    font-size: 18px;
    font-weight: 650;
  }

  details.disclosure {
    overflow: visible;
  }

  details.disclosure > summary {
    border-radius: var(--radius-md);
  }

  details.disclosure[open] > summary {
    border-radius: var(--radius-md) var(--radius-md) 0 0;
  }

  .settings-nav-btn {
    justify-content: flex-start;
    padding: 8px 11px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-secondary);
    border-radius: 8px;
    font-size: 13px;
  }

  .settings-nav-btn:hover:not(:disabled) {
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .settings-nav-btn.active {
    background: var(--bg-surface-2);
    border-color: var(--border);
    color: var(--text-primary);
    font-weight: 600;
  }

  .settings-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .settings-scroll {
    flex: 1;
    overflow-y: auto;
    padding: 22px 28px 36px;
  }

  .settings-stack {
    width: 100%;
    max-width: 920px;
    margin: 0 auto;
    display: flex;
    flex-direction: column;
    gap: 16px;
  }

  .settings-card {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  .card-head {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }

  .setting-rows {
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
  }

  .setting-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 12px 14px;
    cursor: pointer;
  }

  .setting-info {
    flex: 1 1 180px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .setting-title {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }

  .setting-info strong {
    font-size: 13px;
    font-weight: 600;
  }

  .settings-footer .invalid { color: var(--status-danger); white-space: normal; }

  .settings-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    padding: 10px 26px;
    border-top: 1px solid var(--border);
    background: var(--bg-surface);
    box-shadow: 0 -6px 20px rgba(0, 0, 0, 0.14);
    flex-shrink: 0;
  }

  .dirty-label {
    font-size: 12.5px;
    color: var(--text-secondary);
    font-weight: 500;
  }

  /* Appearance Theme Cards */
  .theme-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px;
  }

  .theme-card {
    display: flex;
    flex-direction: column;
    align-items: stretch;
    padding: 9px;
    gap: 8px;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    text-align: left;
    white-space: normal;
  }

  .theme-card.active {
    border-color: var(--link-color);
    background: var(--link-soft);
  }

  .theme-preview {
    height: 68px;
    border-radius: 7px;
    border: 1px solid var(--border);
    display: grid;
    grid-template-columns: 28% 1fr;
    overflow: hidden;
    background: var(--bg-canvas);
  }

  .pv-rail,
  .pv-stage {
    height: 100%;
  }

  .pv-rail {
    background: var(--bg-rail);
    border-right: 1px solid var(--border);
  }

  .theme-preview[data-preview="system"] {
    background: #ffffff;
  }

  .theme-preview[data-preview="system"] .pv-rail {
    background: #1b1b1e;
  }

  .theme-preview[data-preview="system"] .pv-stage {
    --bg-surface: #ffffff;
    --bg-surface-2: #e7e8ec;
    --border: #d6d8df;
    --link-color: #2563eb;
  }

  .pv-stage {
    padding: 7px;
    display: flex;
    flex-direction: column;
    gap: 5px;
  }

  .pv-bar {
    background: var(--bg-surface-2);
    height: 7px;
    border-radius: 3px;
    width: 65%;
  }

  .pv-card {
    background: var(--bg-surface);
    border: 1px solid var(--border);
    flex: 1;
    border-radius: 4px;
  }

  .pv-pill {
    background: var(--link-color);
    height: 5px;
    width: 34%;
    border-radius: 99px;
    align-self: flex-end;
  }

  .theme-card-foot strong {
    font-size: 12.5px;
    font-weight: 600;
  }

  /* Models & Providers */
  .setup-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
  }

  .provider-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .provider-card {
    display: flex;
    align-items: center;
    border-radius: var(--radius-md);
    background: var(--bg-surface-2);
    border: 1px solid var(--border-subtle);
    padding-right: 10px;
    transition: border-color 0.15s ease;
  }

  .provider-card:hover {
    border-color: var(--border);
  }

  .provider-card.selected {
    border-color: var(--link-color);
    background: var(--link-soft);
  }

  .provider-main {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: 4px;
    padding: 11px 13px;
    border: 0;
    background: transparent;
    text-align: left;
    white-space: normal;
  }

  .provider-main:hover:not(:disabled) {
    background: transparent;
  }

  .provider-title-row {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
  }

  .provider-title-row strong {
    font-size: 13.5px;
    font-weight: 600;
  }

  .sm-pill {
    font-size: 10.5px;
    padding: 1px 7px;
  }

  .provider-sub {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  .danger-hover:hover:not(:disabled) {
    color: var(--status-danger);
    background: var(--status-danger-soft);
  }

  .empty-providers {
    padding: 20px;
    text-align: center;
    font-size: 13px;
    color: var(--text-muted);
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
  }

  .binding-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }

  .mono-input {
    font-family: var(--font-mono);
    font-size: 12.5px !important;
  }

  .error-recovery {
    border-color: color-mix(in srgb, var(--status-warn) 38%, transparent);
  }

  .loading-box {
    padding: 40px 20px;
    text-align: center;
    color: var(--text-muted);
  }

  @media (max-width: 900px) {
    .settings-body {
      grid-template-columns: 1fr;
    }
    .settings-sidebar {
      border-right: 0;
      border-bottom: 1px solid var(--border-subtle);
      padding: 8px 12px;
      gap: 6px;
    }
    .rail-heading {
      display: none;
    }
    .settings-nav-btn { flex-shrink: 0; }
    .settings-rail {
      flex-direction: row;
      overflow-x: auto;
    }
    .settings-scroll {
      padding: 16px 14px 28px;
    }
    .settings-footer {
      padding: 10px 14px;
    }
  }

  @media (max-width: 560px) {
    .theme-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
