import type { AgentId, AgentNode, ChatMessage } from './protocol/generated';
export function participants(message: ChatMessage): AgentId[] {
  return [...new Set([...message.recipients, ...(message.sender.type === 'role' ? [message.sender.role] : [])])].sort();
}
export function inRole(message: ChatMessage, role: AgentId): boolean {
  return message.recipients.includes(role) || (message.sender.type === 'role' && message.sender.role === role);
}
export function conversationKey(message: ChatMessage): string {
  return participants(message).join(',');
}

export function memberLabel(nodes: AgentNode[], id: AgentId): string {
  return nodes.find(n => n.id === id)?.title ?? '成员';
}
