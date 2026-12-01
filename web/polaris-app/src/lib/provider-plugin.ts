import type { Component } from "svelte";
import type { AccountPluginUi, PluginInfo, ProviderListItem } from "./protocol/generated";
import type { Session } from "./session.svelte";
import AccountPlugin from "../components/AccountPlugin.svelte";
import api from "../components/api/provider";

export type ProviderSetupProps = {
  session: Session;
  create: () => void;
  mode: "connect";
  ui?: AccountPluginUi;
};

export type ProviderEditorProps = {
  session: Session;
  item: ProviderListItem | null;
  onSaved: (id: string) => void;
  mode: "edit";
  ui?: AccountPluginUi;
};

export interface ProviderPlugin {
  id: string;
  protocols: Record<string, string>;
  Setup: Component<ProviderSetupProps>;
  Editor: Component<ProviderEditorProps>;
  Pending?: Component<{ session: Session; mode: "pending"; ui?: AccountPluginUi }>;
  ui?: AccountPluginUi;
  embeddingCredentials?: boolean;
}

export function providerPlugins(installed: PluginInfo[]): ProviderPlugin[] {
  const providers: ProviderPlugin[] = [api];
  for (const { enabled, manifest } of installed) {
    const ui = manifest.account;
    if (!enabled || !ui) continue;
    providers.push({
      id: manifest.id,
      protocols: { [ui.protocol]: ui.name },
      Setup: AccountPlugin,
      Editor: AccountPlugin,
      Pending: AccountPlugin,
      ui,
    });
  }
  return providers;
}

export function providerPluginFor(protocol: string, plugins: ProviderPlugin[]): ProviderPlugin | undefined {
  return plugins.find((plugin) => Object.hasOwn(plugin.protocols, protocol));
}

export function protocolLabel(protocol: string, plugins: ProviderPlugin[]): string {
  return providerPluginFor(protocol, plugins)?.protocols[protocol] ?? protocol;
}
