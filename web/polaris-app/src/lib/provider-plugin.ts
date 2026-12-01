import type { Component } from "svelte";
import type { ProviderListItem } from "./protocol/generated";
import type { Session } from "./session.svelte";

export type ProviderSetupProps = {
  session: Session;
  create: () => void;
  mode: "connect";
};

export type ProviderEditorProps = {
  session: Session;
  item: ProviderListItem | null;
  onSaved: (id: string) => void;
  mode: "edit";
};

export interface ProviderPlugin {
  id: string;
  protocols: Record<string, string>;
  Setup: Component<ProviderSetupProps>;
  Editor: Component<ProviderEditorProps>;
  Pending?: Component<{ session: Session; mode: "pending" }>;
  embeddingCredentials?: boolean;
}

export const providerPlugins = Object.values(
  import.meta.glob<ProviderPlugin>("../plugins/*/provider.ts", {
    eager: true,
    import: "default",
  }),
);

export function providerPluginFor(protocol: string): ProviderPlugin | undefined {
  return providerPlugins.find((plugin) => Object.hasOwn(plugin.protocols, protocol));
}

export function protocolLabel(protocol: string): string {
  return providerPluginFor(protocol)?.protocols[protocol] ?? protocol;
}
