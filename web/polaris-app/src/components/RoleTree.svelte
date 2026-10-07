<script lang="ts">
  import RoleCard from './RoleCard.svelte';
  import type { AgentRole, Event } from '../lib/protocol/generated';
  let { events, selected, onselect }: { events: Event[]; selected: AgentRole | null; onselect: (role: AgentRole) => void } = $props();
</script>
<section class="card organization" aria-label="角色组织树">
  <div class="row-between"><h3>任务团队</h3><small>点击角色进入聊天</small></div>
  <div class="org-root"><RoleCard id="goal_keeper" {events} selected={selected === 'goal_keeper'} onclick={() => onselect('goal_keeper')} /></div>
  <div class="org-branches">
    <div class="org-branch technical"><RoleCard id="tech_director" {events} selected={selected === 'tech_director'} onclick={() => onselect('tech_director')} />
      <div class="org-leaf"><RoleCard id="executor" {events} selected={selected === 'executor'} onclick={() => onselect('executor')} /></div>
    </div>
    <div class="org-branch"><RoleCard id="quality_gate" {events} selected={selected === 'quality_gate'} onclick={() => onselect('quality_gate')} /></div>
  </div>
</section>
