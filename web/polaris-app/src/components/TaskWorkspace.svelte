<script lang="ts">
  import { Square } from '@lucide/svelte';
  import type { Session } from '../lib/session.svelte';
  import type { AgentId } from '../lib/protocol/generated';
  import { taskStatusLabel } from '../lib/i18n';
  import { inRole, conversationKey, memberLabel } from '../lib/chat';
  import RoleTree from './RoleTree.svelte';
  import ChatThread from './ChatThread.svelte';
  let { session }: { session: Session } = $props();
  const taskRoles = $derived(session.agents.map(n => n.id));
  const roleLabel = (id: AgentId) => memberLabel(session.agents, id);
  let selected = $state<AgentId | null>(null);
  let channel = $state('all');
  $effect(() => { if (selected && !session.agents.some(n => n.id === selected)) selected = null; });
  const conversations = $derived([...new Set(session.messages.map(conversationKey).filter(key => key.includes(',')))]);
  const groupMessages = $derived(channel.startsWith('role:') ? session.messages.filter(m => inRole(m,channel.slice(5) as AgentId)) : channel === 'all' ? session.messages : session.messages.filter(m => conversationKey(m) === channel || (m.reply_to && conversationKey(session.messages.find(p => p.id === m.reply_to) ?? m) === channel)));
  function channelLabel(key: string) { if (key.startsWith('role:')) return `私聊 · ${roleLabel(key.slice(5))}`; const roles = key.split(',') as AgentId[]; return roles.length === session.agents.length ? '全体成员交流' : roles.length === 2 ? `角色私聊 · ${roles.map(roleLabel).join(' ↔ ')}` : `工作群 · ${roles.map(roleLabel).join('、')}`; }
</script>
<section class="card task-overview">
  <div class="row-between"><span class:running={session.status === 'running'} class="status-badge">{taskStatusLabel(session.status)}</span>{#if session.status === 'running'}<button onclick={() => session.send({ type: 'stop_task', task_id: session.selected! })}><Square size={13}/>停止</button>{/if}</div>
  <h2>{session.goal}</h2>
  <details><summary>运行详情</summary><div class="task-meta"><code>{session.branch}</code><span>{session.progress.steps} 步</span><span>{session.progress.tokens_used.toLocaleString()} tokens</span><span>{session.progress.wall_clock_secs} 秒</span></div>
    <label class="toggle"><input type="checkbox" checked={session.taskMemory} onchange={e => session.send({ type: 'set_task_memory', task_id: session.selected!, enabled: e.currentTarget.checked })}/>使用长期记忆</label>
  </details>
</section>
{#if selected}
  {#key selected}<ChatThread {session} role={selected} title={roleLabel(selected)} messages={session.messages.filter(m => inRole(m,selected!))} onback={() => selected = null}/>{/key}
{:else}
  <RoleTree nodes={session.agents} events={session.events} {selected} onselect={role => selected = role}/>
{/if}
<details class="task-conversations">
  <summary>任务群聊 <span class="muted">{session.messages.length} 条消息</span></summary>
  <div class="conversation-tabs" aria-label="任务会话">
    <button class:selected={channel === 'all'} onclick={() => channel = 'all'}>全体角色群 · 所有消息</button>
    {#each taskRoles as role}<button class:selected={channel === `role:${role}`} onclick={() => channel = `role:${role}`}>私聊 · {roleLabel(role)}</button>{/each}
    {#each conversations as key}<button class:selected={channel === key} onclick={() => channel = key}>{channelLabel(key)}</button>{/each}
  </div>
  {#key channel}<ChatThread {session} role={channel.startsWith('role:') ? channel.slice(5) as AgentId : null} title={channel === 'all' ? '全体角色群' : channelLabel(channel)} messages={groupMessages}/>{/key}
</details>
