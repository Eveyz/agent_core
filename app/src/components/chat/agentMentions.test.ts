import { describe, expect, it } from 'vitest';
import { insertAgentMentionToken, insertAllMentionToken, resolveAgentMentions, resolveChannelMentions } from './agentMentions';
import type { AgentDef } from '../../features/agents/types';

const coder: AgentDef = {
  id: 'agent-coder',
  name: 'coder',
  description: 'Writes code',
  system_prompt: 'Write code',
  model: 'test/model',
  tools: [],
  skills: [],
  permission_mode: 'standard',
  permission_rules: {},
  max_iterations: 20,
  max_context_tokens: 32_000,
  memory_enabled: 0,
  memory_group: '',
  icon: '',
  color: '',
  created_at: '2026-07-24T00:00:00Z',
  updated_at: 'rev-coder',
};

describe('resolveAgentMentions', () => {
  it('turns a manually typed unique saved-agent mention into a structured payload', () => {
    expect(resolveAgentMentions('@coder 你可以干嘛', [], [coder])).toEqual([
      { agent_id: 'agent-coder', revision_id: 'rev-coder' },
    ]);
  });

  it('does not bind unknown or ambiguous mention text', () => {
    const duplicate = { ...coder, id: 'agent-coder-2' };
    expect(resolveAgentMentions('@unknown hello', [], [coder])).toEqual([]);
    expect(resolveAgentMentions('@coder hello', [], [coder, duplicate])).toEqual([]);
    expect(resolveAgentMentions('@coder2 hello', [], [coder])).toEqual([]);
  });
});

describe('insertAgentMentionToken', () => {
  it('starts a new coordination mention from a contact shortcut', () => {
    expect(insertAgentMentionToken('', coder)).toBe('@coder ');
    expect(insertAgentMentionToken('Please investigate', coder)).toBe('Please investigate @coder ');
  });

  it('completes an active mention query without replacing earlier text', () => {
    expect(insertAgentMentionToken('Please ask @co', coder)).toBe('Please ask @coder ');
  });

  it('completes @all from a partial mention', () => {
    expect(insertAllMentionToken('hey @a')).toBe('hey @all ');
  });
});

describe('resolveChannelMentions', () => {
  it('expands @all to every channel member', () => {
    expect(resolveChannelMentions('@all ship it', [], [coder], ['agent-coder', 'reviewer'])).toEqual([
      { agent_id: 'agent-coder', revision_id: 'rev-coder' },
      { agent_id: 'reviewer', revision_id: '' },
    ]);
  });

  it('does not expand ordinary room talk into member mentions', () => {
    expect(resolveChannelMentions('ship it', [], [coder], ['agent-coder'])).toEqual([]);
  });
});
