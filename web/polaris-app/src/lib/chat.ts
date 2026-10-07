import type { AgentRole, ChatMessage } from './protocol/generated';

export const taskRoles: AgentRole[] = ['goal_keeper', 'tech_director', 'executor', 'quality_gate'];
export const roleParent: Partial<Record<AgentRole, AgentRole>> = { tech_director: 'goal_keeper', executor: 'tech_director', quality_gate: 'goal_keeper' };
export function participants(message: ChatMessage): AgentRole[] {
  return [...new Set([...message.recipients, ...(message.sender.type === 'role' ? [message.sender.role] : [])])].sort();
}
export function inRole(message: ChatMessage, role: AgentRole): boolean {
  return message.recipients.includes(role) || (message.sender.type === 'role' && message.sender.role === role);
}
export function conversationKey(message: ChatMessage): string {
  return participants(message).join(',');
}
