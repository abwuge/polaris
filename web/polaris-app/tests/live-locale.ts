import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import ts from 'typescript';
import type { PluginManifest } from '../src/lib/protocol/generated';

export function loadLiveChineseLocalePlugin(): { manifest: PluginManifest; source: string } {
  const repoRoot = resolve(import.meta.dirname, '../../..');
  const manifest = JSON.parse(
    readFileSync(resolve(repoRoot, 'plugins/locale-zh-cn/plugin.json'), 'utf8'),
  ) as PluginManifest;
  const rawTs = readFileSync(resolve(repoRoot, 'plugins/locale-zh-cn/web/locale.ts'), 'utf8');
  const source = ts.transpileModule(rawTs, {
    compilerOptions: {
      module: ts.ModuleKind.ESNext,
      target: ts.ScriptTarget.ES2022,
    },
  }).outputText;
  return { manifest, source };
}
