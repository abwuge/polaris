<script lang="ts">
  import { tick } from 'svelte';
  import { Send, ArrowLeft, X } from '@lucide/svelte';
  import type { AgentId, ChatMessage } from '../lib/protocol/generated';
  import type { Session } from '../lib/session.svelte';
  import { memberLabel } from '../lib/chat';
  let { session, messages, title, role = null, onback }: { session: Session; messages: ChatMessage[]; title: string; role?: AgentId | null; onback?: () => void } = $props();
  const roleLabel = (id: AgentId) => memberLabel(session.agents, id);
  const taskRoles = $derived(session.agents.map(n => n.id));
  let draft = $state('');
  let recipients = $state<AgentId[]>([]);
  let broadcast = $state(false);
  let busy = $state(false);
  let error = $state('');
  let failed = $state<{ id: string; content: string; recipients: AgentId[]; broadcast: boolean } | null>(null);
  let dialog: HTMLDialogElement;
  let confirmInput: HTMLInputElement;
  let confirmation = $state('');
  let viewport: HTMLDivElement;
  let follow = $state(true);
  const targets = $derived(role ? [role] : broadcast ? taskRoles : recipients.length ? recipients : session.agents.filter(n => n.role === 'assistant' && n.parent_id === null).map(n => n.id));
  const activity = $derived(role ? session.events.filter(e => e.agent_id === role).map(e => e.kind).filter(k => k.type === 'role_activity').at(-1) : null);
  $effect(() => {
    messages.length;
    if (follow) void tick().then(() => { if (viewport) viewport.scrollTop = viewport.scrollHeight; });
  });
  function toggle(id: AgentId) {
    broadcast = false;
    recipients = recipients.includes(id) ? recipients.filter(r => r !== id) : [...recipients, id];
    if (recipients.length === taskRoles.length) { recipients = []; broadcast = true; }
  }
  async function submit(confirmed = false) {
    if (!draft.trim() || busy) return;
    if (broadcast && !confirmed) {
      confirmation = ''; dialog.showModal(); await tick(); confirmInput.focus(); return;
    }
    const message = failed && failed.content === draft.trim() && failed.broadcast === broadcast && JSON.stringify(failed.recipients) === JSON.stringify(targets) ? failed : { id: crypto.randomUUID(), content: draft.trim(), recipients: [...targets], broadcast };
    busy = true; error = '';
    try {
      await session.request({ type: 'send_message', task_id: session.selected!, message_id: message.id, content: message.content, recipients: message.recipients, broadcast: message.broadcast, confirmation: confirmed ? 'YES' : null });
      draft = ''; failed = null; follow = true;
      session.send({ type: 'get_task_snapshot', task_id: session.selected! });
    } catch (e) { error = e instanceof Error ? e.message : String(e); failed = message; }
    finally { busy = false; }
  }
  function delivery(message: ChatMessage): string {
    if (!message.deliveries.length) return '';
    return message.deliveries.map(d => `${roleLabel(d.role)}：${d.status === 'pending' ? '等待接收' : d.status === 'delivered' ? '已回复' : d.error || '回复失败'}`).join(' · ');
  }
</script>
<section class="chat-thread card" aria-label={title}>
  <header class="chat-header">
    <div class="chat-heading">{#if onback}<button class="icon-button" aria-label="返回角色树" onclick={onback}><ArrowLeft size={18}/></button>{/if}<div><h3>{title}</h3>{#if activity?.type === 'role_activity'}<small>{activity.summary}</small>{/if}</div></div>
    <small>{messages.length} 条消息</small>
  </header>
  <div class="chat-messages" bind:this={viewport} onscroll={() => { follow = viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight < 80; }}>
    {#each messages as message (message.id)}
      <article class="chat-message" class:from-user={message.sender.type === 'user'} class:tool-message={message.kind === 'tool'}>
        <div class="message-meta"><strong>{message.sender.type === 'user' ? '你' : roleLabel(message.sender.role)}</strong><span>{message.kind === 'tool' ? '工具调用' : message.kind === 'handoff' ? '工作指令' : ''}</span><time datetime={message.timestamp}>{new Date(message.timestamp).toLocaleTimeString('zh-CN', {hour:'2-digit',minute:'2-digit'})}</time></div>
        <div class="message-bubble">
          {#if message.recipients.length}<div class="message-targets">{#each message.recipients as target}<span>@{roleLabel(target)}</span>{/each}</div>{/if}
          {#if message.kind === 'tool'}<details><summary>{message.content.split('\n')[0]}</summary><pre>{message.content}</pre></details>{:else}<p>{message.content}</p>{/if}
        </div>
        {#if message.deliveries.length}<small class:delivery-error={message.deliveries.some(d => d.status === 'failed')}>{delivery(message)}</small>{/if}
      </article>
    {:else}<div class="chat-empty"><p>这里显示{role ? roleLabel(role) : '任务团队'}的交流和工作记录。</p></div>{/each}
    {#if failed}<article class="chat-message from-user"><div class="message-bubble failed-message"><p>{failed.content}</p></div><small class="delivery-error">发送失败 · {error} · 可点击发送重试</small></article>{/if}
  </div>
  <form class="chat-composer" onsubmit={(e) => { e.preventDefault(); void submit(); }}>
    {#if !role}<div class="recipient-picker" aria-label="消息接收对象">
      {#each taskRoles as id}<button type="button" class:selected={recipients.includes(id) && !broadcast} aria-pressed={recipients.includes(id) && !broadcast} onclick={() => toggle(id)}> @{roleLabel(id)}</button>{/each}
      <button type="button" class:selected={broadcast} aria-pressed={broadcast} onclick={() => { broadcast = !broadcast; recipients = []; }}>@全体成员</button>
    </div>{/if}
    <textarea aria-label="聊天消息" rows="3" bind:value={draft} placeholder={role ? `发送给${roleLabel(role)}` : '发送消息；未选择 @ 对象时发给助理'} onkeydown={(e) => { if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') { e.preventDefault(); void submit(); } }}></textarea>
    <div class="row-between"><small>发送给 {broadcast ? '全体成员' : targets.map(roleLabel).join('、')}</small><button class="primary" disabled={!session.connected || !draft.trim() || busy} type="submit"><Send size={14}/>{busy ? '发送中' : '发送'}</button></div>
  </form>
</section>
<dialog bind:this={dialog} class="broadcast-dialog" onclose={() => { confirmation = ''; }}>
  <form onsubmit={(e) => { e.preventDefault(); if (confirmation !== 'YES') return; dialog.close(); void submit(true); }}>
    <div class="row-between"><h3>发送给全体成员</h3><button type="button" class="icon-button" aria-label="取消广播" onclick={() => dialog.close()}><X size={18}/></button></div>
    <p>所有角色都会接收这条消息。请输入 <strong>YES</strong> 确认发送。</p>
    <label>确认文字<input bind:this={confirmInput} bind:value={confirmation} aria-label="输入 YES 确认广播" autocomplete="off" /></label>
    <div class="dialog-actions"><button type="button" onclick={() => dialog.close()}>取消</button><button class="primary" type="submit" disabled={confirmation !== 'YES'}>确认发送</button></div>
  </form>
</dialog>
