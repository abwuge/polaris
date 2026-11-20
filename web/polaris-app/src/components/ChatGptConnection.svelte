<script lang="ts">
  import { Check, ExternalLink, LogOut, RefreshCw, Sparkles } from "@lucide/svelte";
  import { openExternal, type Session } from "../lib/session.svelte";
  import type { ModelOption, ProviderListItem } from "../lib/protocol/generated";

  let {
    session, item = null, mode,
  }: {
    session: Session;
    item?: ProviderListItem | null;
    mode: "connect" | "pending" | "edit";
  } = $props();

  let models = $state<ModelOption[]>([]);
  let model = $state("");
  let busy = $state(false);

  $effect(() => {
    if (item?.account?.plan_enabled) void loadModels(item.profile.id);
  });

  async function loadModels(id: string): Promise<void> {
    await session.perform(async () => {
      const result = await session.request({ type: "list_provider_models", provider_id: id });
      if (result.type === "provider_models" && item?.profile.id === id) {
        models = result.models;
        model = item.profile.default_model;
      }
    });
  }

  async function signOut(id: string): Promise<void> {
    await session.perform(() => session.request({ type: "sign_out_account", provider_id: id }));
  }

  async function saveModel(): Promise<void> {
    if (!item) return;
    const profile = item.profile;
    busy = true;
    await session.perform(
      () => session.request({ type: "upsert_provider", ...profile, default_model: model }),
      "模型已保存",
    );
    busy = false;
  }
</script>

{#if mode === "connect"}
{#if session.enabledProtocols.includes("chatgpt")}
<button
  type="button"
  class="chatgpt-cta"
  disabled={session.loginPending}
  onclick={() => session.login("chatgpt")}
>
  <Sparkles size={15} />
  <span>Continue with ChatGPT</span>
</button>
{/if}
{:else if mode === "pending"}
{#if session.loginPending}
  <div class="oauth-banner">
    <div>
      <strong>等待在浏览器中完成 ChatGPT 授权</strong>
      {#if !window.__POLARIS_BOOTSTRAP__}
        <p class="field-hint">
          请在运行 Polaris 服务的电脑上打开登录页完成回调。
        </p>
      {/if}
    </div>
    <div class="row-gap">
      <button
        type="button"
        class="sm primary"
        onclick={() => openExternal(session.loginUrl)}
      >
        打开登录页
        <ExternalLink size={13} />
      </button>
      <button
        type="button"
        class="sm"
        onclick={() => session.cancelLogin()}
      >
        取消登录
      </button>
    </div>
  </div>
{/if}
{:else if item}
<section class="surface-card settings-card">
  <div class="row-between">
    <div>
      <h2>{item.profile.name}</h2>
      <p class="field-hint">
        {item.account?.email || "ChatGPT 订阅授权账号"}
      </p>
    </div>
    <div class="row-gap">
      <button
        type="button"
        class="sm"
        disabled={session.loginPending}
        onclick={() => session.login(item!.profile.protocol, item!.profile.id)}
      >
        {item.account?.plan_enabled
          ? "重新授权"
          : "登录并授权订阅"}
      </button>
      {#if item.account?.signed_in}
        <button
          type="button"
          class="sm"
          onclick={() => signOut(item!.profile.id)}
        >
          <LogOut size={13} />
          退出账号
        </button>
      {/if}
      <button
        type="button"
        class="sm ghost"
        onclick={() =>
          openExternal("https://chatgpt.com/settings/usage")}
      >
        用量与额度
        <ExternalLink size={13} />
      </button>
    </div>
  </div>

  {#if item.account?.plan_enabled}
    <div class="field">
      <label class="field-label" for="chatgpt-model">
        默认推理模型
      </label>
      <select id="chatgpt-model" bind:value={model}>
        {#if model && !models.some((m) => m.id === model)}
          <option value={model}>{model}</option>
        {/if}
        {#each models as m}
          <option value={m.id}>{m.name}</option>
        {/each}
      </select>
    </div>
    <div class="form-actions">
      <button
        type="button"
        class="sm"
        onclick={() => loadModels(item!.profile.id)}
      >
        <RefreshCw size={13} />
        刷新模型列表
      </button>
      <button
        type="button"
        class="primary sm"
        disabled={!model || busy}
        onclick={saveModel}
      >
        <Check size={13} />
        保存模型
      </button>
    </div>
  {/if}
</section>
{/if}

<style>
  .settings-card { display: flex; flex-direction: column; gap: 16px; }
  .chatgpt-cta {
    background: var(--text-primary);
    border-color: var(--text-primary);
    color: var(--bg-canvas);
    font-weight: 600;
    padding: 9px 16px;
  }
  .chatgpt-cta:hover:not(:disabled) {
    opacity: 0.9;
    background: var(--text-primary);
    border-color: var(--text-primary);
  }
  .oauth-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    padding: 13px 15px;
    border-radius: var(--radius-md);
    background: var(--accent-soft);
    border: 1px solid var(--accent-border);
  }
  .form-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }
</style>
