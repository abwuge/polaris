<script lang="ts">
  import { Plus, Check, ExternalLink } from "@lucide/svelte";
  import type { Session } from "../lib/session.svelte";
  import { openExternal } from "../lib/session.svelte";
  import type { AppSettings, ModelOption } from "../lib/protocol/generated";
  import ApiProviderEditor from "./ApiProviderEditor.svelte";
  import RoleBinding from "./RoleBinding.svelte";
  import MemorySettings from "./MemorySettings.svelte";
  import ConnectionSettings from "./ConnectionSettings.svelte";
  import ContextSettings from "./ContextSettings.svelte";
  import OptionalNumber from "./OptionalNumber.svelte";
  import type { Theme, ThemeMode } from "../lib/theme.svelte";
  let { session, theme }: { session: Session; theme: Theme } = $props();
  let tab = $state<"models" | "execution" | "context" | "memory" | "appearance" | "connection">("models");
  let draft = $state<AppSettings | null>(null);
  let selected = $state("");
  let editing = $state(false);
  let models = $state<ModelOption[]>([]);
  let model = $state("");
  let busy = $state(false);
  const item = $derived(
    session.providers.find((p) => p.profile.id === selected) ?? null,
  );
  $effect(() => {
    if (!draft && session.settings)
      draft = structuredClone($state.snapshot(session.settings));
  });
  async function choose(id: string): Promise<void> {
    selected = id;
    editing = true;
    models = [];
    model =
      session.providers.find((p) => p.profile.id === id)?.profile
        .default_model || "";
    if (
      session.providers.find((p) => p.profile.id === id)?.account?.plan_enabled
    )
      await session.perform(async () => {
        const result = await session.request({
          type: "list_provider_models",
          provider_id: id,
        });
        if (result.type === "provider_models" && selected === id)
          models = result.models;
      });
  }
  async function save(): Promise<void> {
    if (!draft) return;
    busy = true;
    await session.perform(
      () => session.saveSettings($state.snapshot(draft!)),
      "设置已保存",
    );
    busy = false;
  }
  async function restoreDefaults(): Promise<void> {
    busy = true;
    const ok = await session.perform(
      () => session.request({ type: "restore_default_settings" }),
      "设置已恢复默认",
    );
    if (ok) draft = null;
    busy = false;
  }
  async function remove(id: string): Promise<void> {
    busy = true;
    let revocationConfirmed = true;
    const ok = await session.perform(async () => {
      const result = await session.request({ type: "delete_provider", id });
      if (result.type === "chat_gpt_signed_out")
        revocationConfirmed = result.revocation_confirmed;
      await session.request({ type: "list_providers" });
      await session.request({ type: "get_settings" });
    }, "模型配置已移除");
    if (ok) {
      if (!revocationConfirmed)
        session.notice =
          "账号已移除；远程撤销未确认，可在 ChatGPT 设置中断开 Polaris。";
      selected = "";
      editing = false;
      draft = structuredClone($state.snapshot(session.settings));
    }
    busy = false;
  }
  async function signOut(id: string): Promise<void> {
    await session.perform(() =>
      session.request({ type: "sign_out_chat_gpt", provider_id: id }),
    );
  }
  async function saveModel(): Promise<void> {
    if (!item) return;
    busy = true;
    await session.perform(
      () =>
        session.request({
          type: "upsert_provider",
          ...item.profile,
          default_model: model,
        }),
      "模型已保存",
    );
    busy = false;
  }
</script>

<div class="page settings-page">
  <header class="page-header">
    <div>
      <span class="eyebrow">PREFERENCES</span>
      <h1>设置</h1>
    </div>
  </header>
  <div class="settings-layout">
    <nav class="settings-nav" aria-label="设置分类">
      <button class:active={tab === "models"} onclick={() => (tab = "models")}
        >模型与账号</button
      ><button
        class:active={tab === "execution"}
        onclick={() => (tab = "execution")}>执行</button
      ><button class:active={tab === "context"} onclick={() => (tab = "context")}>上下文</button
      ><button class:active={tab === "memory"} onclick={() => (tab = "memory")}
        >记忆</button
      ><button class:active={tab === "appearance"} onclick={() => (tab = "appearance")}
        >外观</button
      ><button
        class:active={tab === "connection"}
        onclick={() => (tab = "connection")}>连接</button
      >
    </nav>
    <div class="settings-content">
      {#if tab === "appearance"}
        <section class="settings-section">
          <h2>外观</h2>
          <label>界面颜色
            <select value={theme.mode} onchange={(event) => theme.setMode(event.currentTarget.value as ThemeMode)}>
              <option value="system">跟随系统</option>
              <option value="light">浅色</option>
              <option value="dark">深色</option>
            </select>
          </label>
        </section>
      {:else if tab === "connection" || !session.connected}<ConnectionSettings
          {session}
        />
      {:else if session.settingsError}<section class="settings-section">
          <h2>设置无法载入</h2>
          <p>恢复默认设置会重置角色绑定、预算和记忆策略。</p>
          <button class="primary" disabled={busy} onclick={restoreDefaults}
            >恢复默认设置</button
          >
        </section>
      {:else if tab === "models"}
        <section class="settings-section">
          <h2>模型与账号</h2>
          <div class="setup-options">
            <button
              class="chatgpt-button"
              disabled={session.loginPending}
              onclick={() => session.login()}>Continue with ChatGPT</button
            ><button
              onclick={() => {
                selected = "";
                editing = true;
              }}><Plus size={16} />添加 API</button
            >
          </div>
          {#if session.loginPending}<div class="login-status">
              <p>在浏览器中完成 ChatGPT 授权</p>
              {#if !window.__POLARIS_BOOTSTRAP__}<small
                  >请在运行 Polaris 服务的电脑上打开登录页。</small
                >{/if}
              <div class="button-row">
                <button onclick={() => openExternal(session.loginUrl)}
                  >打开登录页<ExternalLink size={14} /></button
                ><button onclick={() => session.cancelLogin()}>取消登录</button>
              </div>
            </div>{/if}
          <div class="provider-list">
            {#each session.providers as p (p.profile.id)}<div
                class="provider-item"
                class:selected={selected === p.profile.id}
              >
                <button
                  class="provider-select"
                  onclick={() => choose(p.profile.id)}
                  ><strong>{p.profile.name}</strong><small
                    >{p.account
                      ? p.account.plan_enabled
                        ? "订阅已授权"
                        : p.account.signed_in
                          ? "订阅未授权"
                          : "已退出"
                      : p.profile.default_model}</small
                  ></button
                ><button
                  class="text-button"
                  disabled={busy}
                  onclick={() => remove(p.profile.id)}>移除</button
                >
              </div>{/each}
          </div>
          {#if draft && session.providers.length}<label
              >默认配置<select
                bind:value={draft.executor.profile_id}
                onchange={() => save()}
                ><option value="">自动选择</option
                >{#each session.providers as p}<option value={p.profile.id}
                    >{p.profile.name}</option
                  >{/each}</select
              ></label
            >{/if}
        </section>
        {#if editing}
          {#if item?.profile.protocol === "chat_gpt"}<section
              class="settings-section"
            >
              <h2>{item.profile.name}</h2>
              <div class="button-row">
                <button
                  disabled={session.loginPending}
                  onclick={() => session.login(item!.profile.id)}
                  >{item.account?.plan_enabled
                    ? "重新登录"
                    : "登录并授权订阅"}</button
                >{#if item.account?.signed_in}<button
                    onclick={() => signOut(item!.profile.id)}>退出账号</button
                  >{/if}<button
                  onclick={() =>
                    openExternal("https://chatgpt.com/settings/usage")}
                  >用量与额度<ExternalLink size={14} /></button
                >
              </div>
              {#if item.account?.plan_enabled}<label
                  >模型<select bind:value={model}
                    >{#if model && !models.some((m) => m.id === model)}<option
                        value={model}>{model}</option
                      >{/if}{#each models as m}<option value={m.id}
                        >{m.name}</option
                      >{/each}</select
                  ></label
                >
                <div class="button-row">
                  <button onclick={() => choose(item!.profile.id)}
                    >刷新模型</button
                  ><button
                    class="primary"
                    disabled={!model || busy}
                    onclick={saveModel}>保存模型</button
                  >
                </div>{/if}
            </section>
          {:else}{#key selected}<ApiProviderEditor
                {session}
                {item}
                onSaved={(id) => {
                  selected = id;
                }}
              />{/key}{/if}
        {/if}
      {:else if draft}
        {#if tab === "execution"}<section class="settings-section">
            <h2>工作目录</h2>
            <label
              >默认工作目录<input
                bind:value={draft.default_workspace}
                placeholder="每次任务也可以指定"
              /></label
            >
          </section>
          <section class="settings-section">
            <h2>角色模型</h2>
            <RoleBinding
              label="执行"
              binding={draft.executor}
              providers={session.providers}
            /><RoleBinding
              label="目标守护"
              binding={draft.goal_keeper}
              providers={session.providers}
            /><RoleBinding
              label="质检"
              binding={draft.quality_gate}
              providers={session.providers}
            /><RoleBinding
              label="技术指导"
              binding={draft.tech_director}
              providers={session.providers}
            />
          </section>
          <section class="settings-section">
            <details>
            <summary>任务限额与运行细节</summary>
            <p class="muted">默认持续运行到完成或停止。填写限额后，达到限额会停止继续调用；token 用量以接口返回值为准。</p>
            <div class="field-grid">
              <OptionalNumber label="任务 token 限额" bind:value={draft.task_budget.max_tokens} />
              <OptionalNumber label="任务时长限额（秒）" bind:value={draft.task_budget.max_wall_clock_secs} />
              <OptionalNumber label="任务步数限额" bind:value={draft.task_budget.max_steps} />
              <OptionalNumber label="最多补做次数" min={0} bind:value={draft.default_max_revisions} />
              <label
                >监管间隔（步）<input
                  type="number"
                  min="1"
                  bind:value={draft.default_supervise_every}
                /></label
              ><label
                >检查点间隔（步）<input
                  type="number"
                  min="1"
                  bind:value={draft.default_checkpoint_every}
                /></label
              >
            </div>
            </details>
          </section>
          <section class="settings-section">
            <h2>执行环境</h2>
            <label
              >环境<select bind:value={draft.sandbox.kind}
                ><option value="local">本机</option><option value="docker"
                  >Docker</option
                ></select
              ></label
            >{#if draft.sandbox.kind === "docker"}<label
                >镜像<input bind:value={draft.sandbox.docker_image} /></label
              >
              <div class="field-grid">
                <label
                  >内存（MB）<input
                    type="number"
                    min="128"
                    bind:value={draft.sandbox.docker_memory_mb}
                  /></label
                ><label
                  >CPU 核数<input
                    type="number"
                    min="0.1"
                    step="0.1"
                    bind:value={draft.sandbox.docker_cpus}
                  /></label
                >
              </div>{/if}
          </section>
        {:else if tab === "context"}<ContextSettings bind:config={draft.context} />
        {:else}<MemorySettings
            bind:config={draft.memory}
            providers={session.providers}
          />{/if}
        <div class="settings-save">
          <button class="primary" disabled={busy} onclick={save}
            ><Check size={16} />{busy ? "正在保存" : "保存设置"}</button
          >
        </div>
      {:else}<p class="empty">正在载入设置…</p>{/if}
    </div>
  </div>
</div>
