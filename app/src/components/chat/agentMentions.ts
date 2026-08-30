import type { AgentDef } from '../../features/agents/types';
import type { AgentMentionPayload } from './imageAttachments';

export type SelectedAgentMention = AgentMentionPayload & { token: string };

export const ALL_MENTION_TOKEN = '@all';

function tokenForAgent(agent: AgentDef): string {
  return `@${agent.name.trim().replace(/\s+/g, '_')}`;
}

export function insertMentionToken(input: string, token: string): string {
  const mention = token.startsWith('@') ? token : `@${token}`;
  if (/(?:^|\s)@[^\s]*$/u.test(input)) {
    return input.replace(/@[^\s]*$/u, `${mention} `);
  }
  const separator = input.length > 0 && !/\s$/u.test(input) ? " " : "";
  return `${input}${separator}${mention} `;
}

export function insertAgentMentionToken(input: string, agent: AgentDef): string {
  return insertMentionToken(input, tokenForAgent(agent));
}

export function insertAllMentionToken(input: string): string {
  return insertMentionToken(input, ALL_MENTION_TOKEN);
}

function containsMentionToken(input: string, token: string): boolean {
  const escaped = token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return new RegExp(
    `(^|\\s)${escaped}(?=\\s|$|[.,!?，。！？:：;；])`,
    'u',
  ).test(input);
}

export function containsAllMention(input: string): boolean {
  return containsMentionToken(input, ALL_MENTION_TOKEN);
}

/**
 * Resolve composer state into the structured manifest sent to Tauri.
 *
 * Autocomplete selections remain authoritative. A manually typed token is
 * accepted only when it maps to exactly one saved agent, so a visible
 * `@Agent` never silently degrades into an ordinary text mention.
 */
export function resolveAgentMentions(
  input: string,
  selected: SelectedAgentMention[],
  agents: AgentDef[],
): AgentMentionPayload[] {
  const resolved = new Map<string, AgentMentionPayload>();

  for (const mention of selected) {
    if (containsMentionToken(input, mention.token)) {
      resolved.set(mention.agent_id, {
        agent_id: mention.agent_id,
        revision_id: mention.revision_id,
        optional: mention.optional,
      });
    }
  }

  const agentsByToken = new Map<string, AgentDef[]>();
  for (const agent of agents) {
    const token = tokenForAgent(agent);
    const matches = agentsByToken.get(token) ?? [];
    matches.push(agent);
    agentsByToken.set(token, matches);
  }
  for (const [token, matches] of agentsByToken) {
    if (matches.length !== 1 || !containsMentionToken(input, token)) continue;
    const agent = matches[0];
    resolved.set(agent.id, {
      agent_id: agent.id,
      revision_id: agent.updated_at,
    });
  }

  return [...resolved.values()];
}

export function resolveChannelMentions(
  input: string,
  selected: SelectedAgentMention[],
  agents: AgentDef[],
  memberIds: string[],
): AgentMentionPayload[] {
  const mentioned = resolveAgentMentions(input, selected, agents);
  if (!containsAllMention(input)) return mentioned;
  const resolved = new Map(mentioned.map((item) => [item.agent_id, item]));
  const agentsById = new Map(agents.map((agent) => [agent.id, agent]));
  for (const agentId of memberIds) {
    if (resolved.has(agentId)) continue;
    resolved.set(agentId, {
      agent_id: agentId,
      revision_id: agentsById.get(agentId)?.updated_at ?? '',
    });
  }
  return [...resolved.values()];
}
