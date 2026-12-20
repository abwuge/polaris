import type { Page } from '@playwright/test';
import type { ModelOption, PluginInfo, ProviderListItem } from '../src/lib/protocol/generated';

export const providerId = 'layout-provider';
export const plugin: PluginInfo = {
  enabled: true, incompatible: false, config: {}, error: null,
  manifest: {
    id: 'team', name: 'Team', description: 'Agent fixture', version: 3, kind: 'agent',
    agent: {
      protocol: 'team', name: 'Team profile', cost_description: 'subscription',
      native_resume: true, native_fork: true, local_memory_isolated: true,
    },
    embedding_space: null, preview: null, locale: null, tool: null, settings: [], browser_extension: false,
    account: {
      protocol: 'team', name: 'Team profile', login: '连接本机账号', pending: '正在连接本机账号',
      usage_url: null, cost_description: 'subscription',
    },
  },
};

export const agentModels: ModelOption[] = [
  { id: 'suite', name: 'Team Suite', capabilities: null, cost_hint: null, reasoning_efforts: ['fast', 'careful'], default_reasoning_effort: 'fast' },
  { id: 'special', name: 'Specialized model', capabilities: null, cost_hint: null, reasoning_efforts: ['focused', 'thorough'], default_reasoning_effort: 'thorough' },
];

export function provider(ready: boolean): ProviderListItem {
  return {
    profile: { id: providerId, name: 'Team profile', protocol: 'team', endpoint: '', default_model: 'suite' },
    ready, has_key: false,
    account: { email: 'team-account@example.invalid', client_id: 'fixture', signed_in: ready, authorized: ready },
  };
}

export async function openModels(page: Page) {
  if (await page.getByRole('button', { name: 'Open sidebar' }).isVisible()) {
    await page.getByRole('button', { name: 'Open sidebar' }).click();
  }
  await page.locator('.sidebar').getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Models & Accounts', exact: true }).click();
}
