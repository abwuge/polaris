import type { Page } from '@playwright/test';
import type { PluginInfo, ProviderListItem } from '../src/lib/protocol/generated';

export const providerId = 'layout-provider';
export const plugin: PluginInfo = {
  enabled: true, config: {}, error: null,
  manifest: {
    id: 'team', name: 'Team', description: 'Agent fixture', version: 3, kind: 'agent',
    embedding_space: null, settings: [], browser_extension: false,
    account: {
      protocol: 'team', name: 'Team', login: '连接本机账号', pending: '正在连接本机账号',
      usage_url: null, cost_description: 'subscription',
    },
  },
};

export function provider(ready: boolean): ProviderListItem {
  return {
    profile: { id: providerId, name: 'Team profile', protocol: 'team', endpoint: '', default_model: 'suite' },
    ready, has_key: false,
    account: { email: 'team-account@example.invalid', client_id: 'fixture', signed_in: ready, authorized: ready },
  };
}

export async function openModels(page: Page) {
  if (await page.getByRole('button', { name: '打开侧边栏' }).isVisible()) {
    await page.getByRole('button', { name: '打开侧边栏' }).click();
  }
  await page.locator('.sidebar').getByRole('button', { name: '设置', exact: true }).click();
  await page.getByRole('button', { name: '模型与账号', exact: true }).click();
}
