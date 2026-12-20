import type { Component } from "svelte";
import type {
  AccountPluginUi,
  AgentPluginMeta,
  PluginInfo,
  ProviderListItem,
} from "./protocol/generated";
import type { Session } from "./session.svelte";
import AccountPlugin from "../components/AccountPlugin.svelte";
import AgentPlugin from "../components/AgentPlugin.svelte";
import api from "../components/api/provider";

export type ProviderSetupProps = {
  session: Session;
  create: () => void;
  mode: "connect";
  ui?: AccountPluginUi;
  agent?: AgentPluginMeta;
};

export type ProviderEditorProps = {
  session: Session;
  item: ProviderListItem | null;
  onSaved: (id: string) => void;
  mode: "edit";
  ui?: AccountPluginUi;
  agent?: AgentPluginMeta;
};

export interface ProviderPlugin {
  id: string;
  protocols: Record<string, string>;
  Setup: Component<ProviderSetupProps>;
  Editor: Component<ProviderEditorProps>;
  Pending?: Component<{ session: Session; mode: "pending"; ui?: AccountPluginUi }>;
  ui?: AccountPluginUi;
  agent?: AgentPluginMeta;
}

export function providerPlugins(installed: PluginInfo[]): ProviderPlugin[] {
  const providers: ProviderPlugin[] = [api];
  for (const { enabled, incompatible, manifest } of installed) {
    if (!enabled || incompatible) continue;
    const ui = manifest.account;
    if (ui) {
      providers.push({
        id: manifest.id,
        protocols: { [ui.protocol]: ui.name },
        Setup: AccountPlugin,
        Editor: AccountPlugin,
        Pending: AccountPlugin,
        ui,
        agent: manifest.agent ?? undefined,
      });
    } else if (manifest.kind === "agent" && manifest.agent) {
      providers.push({
        id: manifest.id,
        protocols: { [manifest.agent.protocol]: manifest.agent.name },
        Setup: AgentPlugin,
        Editor: AgentPlugin,
        agent: manifest.agent,
      });
    }
  }
  return providers;
}

export function providerPluginFor(protocol: string, plugins: ProviderPlugin[]): ProviderPlugin | undefined {
  return plugins.find((plugin) => Object.hasOwn(plugin.protocols, protocol));
}

export function protocolLabel(protocol: string, plugins: ProviderPlugin[]): string {
  return providerPluginFor(protocol, plugins)?.protocols[protocol] ?? protocol;
}
