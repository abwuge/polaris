import type { ProviderPlugin } from "../../lib/provider-plugin";
import ChatGptConnection from "./ChatGptConnection.svelte";

export default {
  id: "chatgpt",
  protocols: { chatgpt: "ChatGPT" },
  Setup: ChatGptConnection,
  Editor: ChatGptConnection,
  Pending: ChatGptConnection,
} satisfies ProviderPlugin;
