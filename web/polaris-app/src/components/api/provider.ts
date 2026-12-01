import type { ProviderPlugin } from "../../lib/provider-plugin";
import Editor from "./ApiProviderEditor.svelte";
import Setup from "./Setup.svelte";
import { apiProtocols } from "./protocols";

export default {
  id: "api",
  protocols: apiProtocols,
  Setup,
  Editor,
  embeddingCredentials: true,
} satisfies ProviderPlugin;
