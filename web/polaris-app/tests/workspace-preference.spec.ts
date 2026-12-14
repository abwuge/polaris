import { expect, test } from '@playwright/test';
import type { Command, TaskRow } from '../src/lib/protocol/generated';
import { openFixtureApp } from './app-fixture';

test('recent and opened temporary tasks do not change the project workspace', async ({ page }) => {
  const seen: Command[] = [];
  const tasks: TaskRow[] = [
    {id:'layout-task-0',owner:null,title:'Temporary acceptance',goal_text:'Temporary acceptance',status:'succeeded',workspace:'/private/tmp/acceptance',temporary:false,archived_at:null,unread:null,updated_at:'2026-12-12T12:00:00Z'},
    {id:'layout-task-1',owner:{task_id:'layout-task-0',agent_id:'owner'},title:'Owned fixture',goal_text:'Owned fixture',status:'succeeded',workspace:'/private/tmp/child',temporary:false,archived_at:null,unread:null,updated_at:'2026-12-12T11:59:00Z'},
    {id:'layout-task-2',owner:null,title:'Normal project',goal_text:'Normal project',status:'succeeded',workspace:'/workspace/layout',temporary:false,archived_at:null,unread:null,updated_at:'2026-12-12T11:58:00Z'},
  ];
  await openFixtureApp(page, {command(command) {
    seen.push(command);
    if (command.type==='list_tasks') return {type:'task_list',tasks};
    if (command.type==='list_project_todos') return {type:'project_todos',todos:[]};
  }});
  const picker=page.getByRole('button',{name:'Change workspace directory',exact:true});
  const nav=page.getByRole('navigation',{name:'Main navigation'});
  await expect(picker).toHaveAttribute('title','/workspace/layout');
  await page.locator('[data-section="recent"] .task-item').filter({hasText:'Temporary acceptance'}).click();
  await nav.getByRole('button',{name:'Todos',exact:true}).click();
  await expect(picker).toHaveAttribute('title','/workspace/layout');
  await picker.click();
  await expect(page.getByRole('button',{name:'/private/tmp/child',exact:true})).toHaveCount(0);
  await page.getByRole('button',{name:'Enter path',exact:true}).click();
  await page.getByRole('textbox',{name:'Workspace directory',exact:true}).fill('/workspace/another');
  await page.getByRole('button',{name:'Select',exact:true}).click();
  await expect(picker).toHaveAttribute('title','/workspace/another');
  await expect.poll(()=>seen.filter(c=>c.type==='list_project_todos').at(-1)?.workspace).toBe('/workspace/another');
  await page.getByRole('button',{name:/^New Task/}).click();
  await expect(picker).toHaveAttribute('title','/workspace/another');
  const queried=seen.filter(c=>c.type==='list_project_todos').map(c=>c.workspace);
  expect(queried).toContain('/workspace/layout');
  expect(queried).not.toContain('/private/tmp/acceptance');
  expect(queried).not.toContain('/private/tmp/child');
});
