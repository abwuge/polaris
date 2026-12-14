import { expect, test } from '@playwright/test';
import { openFixtureApp } from './app-fixture';
import type { AgentNode, TaskRow } from '../src/lib/protocol/generated';

test('owned tasks appear under their creating role and not in recent tasks', async ({ page }) => {
  const parent = '550e8400-e29b-41d4-a716-446655440001';
  const child = '550e8400-e29b-41d4-a716-446655440002';
  const root = '550e8400-e29b-41d4-a716-446655440003';
  const tasks: TaskRow[] = [
    {id:parent,owner:null,title:'Parent task',goal_text:'Parent task',status:'running',workspace:'/workspace/layout',temporary:false,archived_at:null,unread:null,updated_at:'2026-12-12T12:00:00Z'},
    {id:child,owner:{task_id:parent,agent_id:root},title:'Owned child',goal_text:'Owned child',status:'succeeded',workspace:'/workspace/layout',temporary:false,archived_at:null,unread:null,updated_at:'2026-12-12T11:59:00Z'},
  ];
  const agent: AgentNode = {id:root,task_id:parent,parent_id:null,role:'assistant',model_binding:null,title:'Root role',instruction:'',verification:null,status:'waiting',result:''};
  const usage = {metered_events:1,input_tokens:10,output_tokens:5,cached_input_tokens:0,input_tokens_without_cache_breakdown:0};
  await openFixtureApp(page, {command(command) {
    if (command.type === 'list_tasks') return {type:'task_list',tasks};
    if (command.type === 'subscribe_task') {
      const task = tasks.find(t=>t.id===command.task_id)!;
      return {type:'task_snapshot',task_id:task.id,title:task.title,goal_text:task.goal_text,status:task.status,can_resume:false,
        agents:task.id===parent?[agent]:[],messages:[],recent_events:[],models:[],use_memory:false,decisions:[],initial_images:[],
        progress:{steps:0,tokens_used:0,wall_clock_secs:0,pct_used:0,recorded_usage:usage,subtree_usage:{...usage,input_tokens:20}}};
    }
  }});
  const recent = page.locator('[data-section="recent"]');
  await expect(recent.locator('.task-item')).toHaveCount(1);
  await recent.locator('.task-item').filter({hasText:'Parent task'}).click();
  await expect(page.getByRole('heading',{name:'Parent task'})).toBeVisible();
  const owned = page.locator('.child-task').filter({hasText:'Owned child'});
  if (!(await owned.isVisible())) {
    await page.getByRole('button',{name:'Members',exact:true}).click();
  }
  await expect(owned).toBeVisible();
  await owned.click();
  await expect(page.getByRole('heading',{name:'Owned child'})).toBeVisible();
  await expect(recent.locator('.task-item')).toHaveCount(1);
  await expect(recent.locator('.subtask-item').filter({hasText:'Owned child'})).toHaveClass(/\bselected\b/);
  await page.getByRole('button',{name:'↖ Parent',exact:true}).click();
  await expect(page.getByRole('heading',{name:'Parent task'})).toBeVisible();
});
