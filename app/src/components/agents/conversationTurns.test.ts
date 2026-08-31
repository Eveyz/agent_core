import { describe, expect, it } from 'vitest';
import {
  applyConversationAgentEvent,
  applyOverlayEvent,
  appendFinishedLiveTurn,
  createLiveTurn,
  groupChannelEntries,
  groupConversationItems,
  overlayHidesTimelineTurn,
  parkedTurnsStillNeeded,
  placeOutboundReplyReceipts,
  shouldClearLiveTurn,
  shouldParkLiveTurn,
  trailingUserContent,
} from './conversationTurns';
import type { AgentConversationMessage } from '../../features/agents/types';

function msg(partial: Partial<AgentConversationMessage> & Pick<AgentConversationMessage, 'role' | 'content'>): AgentConversationMessage {
  return partial;
}

describe('groupConversationItems', () => {
  it('splits thinking and visible text, and folds tool calls into one turn', () => {
    const items = groupConversationItems([
      msg({ role: 'user', content: 'add 1+1' }),
      msg({
        role: 'assistant',
        content: '<think>write a tiny script</think>\nI will create demo.py',
        tool_calls: [{ id: 'call-1', function: { name: 'write_file', arguments: '{"path":"demo.py"}' } }],
      }),
      msg({ role: 'tool', content: 'wrote demo.py', tool_call_id: 'call-1', name: 'write_file' }),
      msg({ role: 'assistant', content: '<think>run it next</think>\nIt prints 2.' }),
    ]);

    expect(items.map((item) => item.type)).toEqual(['user', 'turn']);
    const turn = items[1];
    expect(turn.type).toBe('turn');
    if (turn.type !== 'turn') return;
    expect(turn.entry.blocks?.map((block) => block.type)).toEqual([
      'thinking',
      'assistant',
      'tool',
      'thinking',
      'assistant',
    ]);
    const tool = turn.entry.blocks?.find((block) => block.type === 'tool');
    expect(tool).toMatchObject({ type: 'tool', name: 'write_file', result: 'wrote demo.py' });
  });

  it('keeps inbound peer messages out of the agent turn', () => {
    const items = groupConversationItems([
      msg({
        role: 'user',
        content: 'envelope',
        metadata: {
          agent_messaging: {
            direction: 'inbound_reply',
            display_content: 'Looks correct',
            from_display_name: 'Debugger',
          },
        },
      }),
      msg({ role: 'assistant', content: 'Debugger confirmed the script.' }),
    ]);
    expect(items.map((item) => item.type)).toEqual(['peer', 'turn']);
  });
});

describe('groupChannelEntries', () => {
  it('keeps each agent post under its own author', () => {
    const items = groupChannelEntries([
      {
        id: 'e1',
        channel_id: 'ch-1',
        entry_type: 'user_post',
        author: 'user',
        payload: { text: 'what can we do' },
        sequence: 1,
        created_at: '',
        updated_at: '',
      },
      {
        id: 'e2',
        channel_id: 'ch-1',
        entry_type: 'agent_post',
        author: 'coder',
        payload: { text: 'I can write the patch.' },
        sequence: 2,
        created_at: '',
        updated_at: '',
      },
      {
        id: 'e3',
        channel_id: 'ch-1',
        entry_type: 'agent_post',
        author: 'reviewer',
        payload: { text: 'I can check it after.' },
        sequence: 3,
        created_at: '',
        updated_at: '',
      },
      {
        id: 'e4',
        channel_id: 'ch-1',
        entry_type: 'membership_event',
        author: 'system',
        payload: { text: 'Debugger joined' },
        sequence: 4,
        created_at: '',
        updated_at: '',
      },
    ]);
    expect(items.map((item) => item.type)).toEqual(['user', 'turn', 'turn', 'system']);
    expect(items[1]).toMatchObject({ type: 'turn', agentId: 'coder' });
    expect(items[2]).toMatchObject({ type: 'turn', agentId: 'reviewer' });
    expect(items[3]).toMatchObject({ type: 'system', text: 'Debugger joined' });
  });

  it('renders all seven entry types including failed posts and cards', () => {
    const items = groupChannelEntries([
      {
        id: 'e1', channel_id: 'ch-1', entry_type: 'user_post', author: 'user',
        payload: { text: 'go' }, sequence: 1, created_at: '', updated_at: '',
      },
      {
        id: 'e2', channel_id: 'ch-1', entry_type: 'agent_post', author: 'coder',
        payload: { text: 'patch ready' }, sequence: 2, created_at: '', updated_at: '',
      },
      {
        id: 'e3', channel_id: 'ch-1', entry_type: 'agent_post', author: 'reviewer',
        payload: { text: '', error: 'lint failed' }, sequence: 3, created_at: '', updated_at: '',
      },
      {
        id: 'e4', channel_id: 'ch-1', entry_type: 'delegation_card', author: 'coder',
        payload: { title: 'Review', text: 'Please review the patch' }, sequence: 4, created_at: '', updated_at: '',
      },
      {
        id: 'e5', channel_id: 'ch-1', entry_type: 'approval_request', author: 'coder',
        payload: { tool_name: 'shell', explanation: 'run tests' }, sequence: 5, created_at: '', updated_at: '',
      },
      {
        id: 'e6', channel_id: 'ch-1', entry_type: 'input_request', author: 'coder',
        payload: { prompt: 'Which file?' }, sequence: 6, created_at: '', updated_at: '',
      },
      {
        id: 'e7', channel_id: 'ch-1', entry_type: 'run_status', author: 'system',
        payload: { text: '1 replies, 1 failed' }, sequence: 7, created_at: '', updated_at: '',
      },
      {
        id: 'e8', channel_id: 'ch-1', entry_type: 'membership_event', author: 'system',
        payload: { text: 'Reviewer joined' }, sequence: 8, created_at: '', updated_at: '',
      },
    ]);
    expect(items.map((item) => item.type)).toEqual([
      'user', 'turn', 'turn', 'card', 'card', 'card', 'system', 'system',
    ]);
    expect(items[2]).toMatchObject({ type: 'turn', agentId: 'reviewer', error: 'lint failed' });
    expect(items[3]).toMatchObject({ type: 'card', kind: 'delegation' });
    expect(items[4]).toMatchObject({ type: 'card', kind: 'approval' });
    expect(items[5]).toMatchObject({ type: 'card', kind: 'input' });
  });

  it('does not repeat a failed post as both error banner and assistant copy', () => {
    const items = groupChannelEntries([
      {
        id: 'e1',
        channel_id: 'ch-1',
        entry_type: 'agent_post',
        author: 'coder',
        payload: {
          text: 'swarm turn budget exhausted',
          error: 'swarm turn budget exhausted',
          success: false,
        },
        sequence: 1,
        created_at: '',
        updated_at: '',
      },
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({
      type: 'turn',
      agentId: 'coder',
      error: 'swarm turn budget exhausted',
    });
    if (items[0].type !== 'turn') return;
    const assistant = items[0].entry.blocks?.filter((block) => block.type === 'assistant') ?? [];
    expect(assistant).toEqual([]);
  });

  it('rebuilds tool blocks from a persisted agent transcript', () => {
    const items = groupChannelEntries([
      {
        id: 'e1',
        channel_id: 'ch-1',
        entry_type: 'agent_post',
        author: 'coder',
        payload: {
          text: 'Python 3.11.7',
          messages: [
            {
              role: 'assistant',
              content: '<think>check python</think>',
              tool_calls: [{ id: 'call-1', function: { name: 'shell', arguments: '{"command":"python --version"}' } }],
            },
            { role: 'tool', content: 'Python 3.11.7', tool_call_id: 'call-1', name: 'shell' },
            { role: 'assistant', content: 'Python 3.11.7 via anaconda' },
          ],
        },
        sequence: 1,
        created_at: '',
        updated_at: '',
      },
    ]);
    expect(items).toHaveLength(1);
    if (items[0].type !== 'turn') return;
    expect(items[0].entry.blocks?.map((block) => block.type)).toEqual([
      'thinking',
      'tool',
      'assistant',
    ]);
    const tool = items[0].entry.blocks?.find((block) => block.type === 'tool');
    expect(tool).toMatchObject({ type: 'tool', name: 'shell', result: 'Python 3.11.7', active: false });
  });
});

describe('placeOutboundReplyReceipts', () => {
  it('pins a reply receipt under the turn that called send_agent_message, not a later turn', () => {
    const items = groupConversationItems([
      msg({
        role: 'user',
        content: 'envelope',
        metadata: {
          agent_messaging: {
            direction: 'inbound',
            from_display_name: 'Coder',
            display_content: 'Please review demo.py',
          },
        },
      }),
      msg({
        role: 'assistant',
        content: 'Review looks good.',
        tool_calls: [{
          id: 'call-reply',
          function: { name: 'send_agent_message', arguments: '{"to":"coder","message":"Looks correct"}' },
        }],
      }),
      msg({ role: 'tool', content: 'sent', tool_call_id: 'call-reply', name: 'send_agent_message' }),
      msg({ role: 'user', content: 'keep going on tests' }),
      msg({ role: 'assistant', content: 'I will write more tests.' }),
    ]);

    const turns = items.filter((item) => item.type === 'turn');
    const replyTurn = turns[0];
    const laterTurn = turns[turns.length - 1];
    expect(replyTurn?.type).toBe('turn');
    expect(laterTurn?.type).toBe('turn');
    if (replyTurn?.type !== 'turn' || laterTurn?.type !== 'turn') return;

    const placed = placeOutboundReplyReceipts(items, [
      { message_id: 'reply-1', payload: { to: 'coder' } },
    ]);

    expect(placed.byTurnKey.get(replyTurn.key)?.map((receipt) => receipt.message_id)).toEqual(['reply-1']);
    expect(placed.byTurnKey.get(laterTurn.key)).toBeUndefined();
    expect(placed.leftover).toEqual([]);
  });
});

describe('applyConversationAgentEvent', () => {
  it('streams thinking, then a tool call, into chat blocks', () => {
    let turn = createLiveTurn('turn-1', 1);
    turn = applyConversationAgentEvent(turn, {
      SubagentMessageUpdate: {
        subagent_id: 'coder',
        message_id: 'm1',
        delta: { Thinking: 'need a script' },
      },
    });
    turn = applyConversationAgentEvent(turn, {
      SubagentToolStart: {
        subagent_id: 'coder',
        tool_call_id: 'call-1',
        tool_name: 'write_file',
        args: { path: 'demo.py' },
      },
    });
    turn = applyConversationAgentEvent(turn, {
      SubagentToolEnd: {
        subagent_id: 'coder',
        tool_call_id: 'call-1',
        tool_name: 'write_file',
        result: 'ok',
        is_error: false,
      },
    });
    turn = applyConversationAgentEvent(turn, { SubagentEnd: { subagent_id: 'coder', success: true, iterations_used: 1 } });

    expect(turn.blocks[0]).toMatchObject({ type: 'thinking', text: 'need a script', isStreaming: false });
    expect(turn.blocks[1]).toMatchObject({
      type: 'tool',
      name: 'write_file',
      result: 'ok',
      active: false,
    });
    expect(turn.endTime).toBeDefined();
  });
});

describe('shouldClearLiveTurn', () => {
  it('keeps an in-flight overlay even after the run later goes idle', () => {
    expect(
      shouldClearLiveTurn({
        liveTurn: { endTime: undefined },
        runActive: false,
      }),
    ).toBe(false);
  });

  it('drops a finished overlay only after the run is no longer active', () => {
    expect(
      shouldClearLiveTurn({
        liveTurn: { endTime: 1 },
        runActive: true,
      }),
    ).toBe(false);
    expect(
      shouldClearLiveTurn({
        liveTurn: { endTime: 1 },
        runActive: false,
      }),
    ).toBe(true);
  });
});

describe('shouldParkLiveTurn', () => {
  it('parks a finished speaker when a different agent starts', () => {
    expect(
      shouldParkLiveTurn(
        { turnId: 'turn-coder', agentId: 'coder', blocks: [{ type: 'tool', call_id: 'c1', name: 'write_file' }], startTime: 1 },
        { agentId: 'debugger', turnId: 'turn-debugger' },
      ),
    ).toBe(true);
  });

  it('does not park a pending placeholder or an empty overlay', () => {
    expect(shouldParkLiveTurn(createLiveTurn('pending'), { agentId: 'debugger', turnId: 'turn-debugger' })).toBe(false);
    expect(shouldParkLiveTurn(createLiveTurn('turn-coder', 1, 'coder'), { agentId: 'debugger', turnId: 'turn-debugger' })).toBe(false);
  });
});

describe('appendFinishedLiveTurn', () => {
  it('does not park the same speaker turn twice', () => {
    const parked = {
      turnId: 'turn-coder',
      agentId: 'coder',
      blocks: [{ type: 'tool' as const, call_id: 'c1', name: 'write_file' }],
      startTime: 1,
      endTime: 2,
    };
    const once = appendFinishedLiveTurn([], parked);
    expect(appendFinishedLiveTurn(once, parked)).toEqual(once);
  });
});

describe('applyOverlayEvent', () => {
  it('holds the next speaker until the current turn ends', () => {
    let state = {
      live: null as ReturnType<typeof createLiveTurn> | null,
      parked: [] as ReturnType<typeof createLiveTurn>[],
      queued: [],
    };
    state = applyOverlayEvent(state, {
      agentId: 'coder',
      turnId: 'turn-coder',
      event: {
        SubagentToolStart: { subagent_id: 'coder', tool_call_id: 'call-1', tool_name: 'shell' },
      },
    });
    state = applyOverlayEvent(state, {
      agentId: 'debugger',
      turnId: 'turn-debugger',
      event: { AgentStart: {} },
    });
    expect(state.live?.agentId).toBe('coder');
    expect(state.live?.endTime).toBeUndefined();
    expect(state.queued).toHaveLength(1);

    state = applyOverlayEvent(state, {
      agentId: 'coder',
      turnId: 'turn-coder',
      event: { SubagentEnd: { subagent_id: 'coder', success: true, iterations_used: 1 } },
    });
    expect(state.parked).toHaveLength(1);
    expect(state.parked[0]?.agentId).toBe('coder');
    expect(state.live?.agentId).toBe('debugger');
    expect(state.queued).toHaveLength(0);
  });
});

describe('parkedTurnsStillNeeded', () => {
  it('drops a parked overlay once the timeline post already has the tools', () => {
    const parked = [{
      turnId: 'turn-coder',
      agentId: 'coder',
      blocks: [{ type: 'tool' as const, call_id: 'c1', name: 'shell', result: 'ok', active: false, is_error: false }],
      startTime: 1,
      endTime: 2,
    }];
    const items = groupChannelEntries([
      {
        id: 'e2',
        channel_id: 'ch-1',
        entry_type: 'agent_post',
        author: 'coder',
        payload: {
          text: 'done',
          messages: [
            { role: 'assistant', content: '', tool_calls: [{ id: 'c1', function: { name: 'shell', arguments: '{}' } }] },
            { role: 'tool', content: 'ok', tool_call_id: 'c1', name: 'shell' },
          ],
        },
        sequence: 1,
        created_at: '',
        updated_at: '',
      },
    ]);
    expect(parkedTurnsStillNeeded(parked, items)).toEqual([]);
  });
});

describe('overlayHidesTimelineTurn', () => {
  it('hides the persisted agent post only while that speaker is still streaming', () => {
    expect(
      overlayHidesTimelineTurn(
        {
          type: 'turn',
          key: 'e2',
          agentId: 'coder',
          runId: 'run-1',
          entry: { id: 'e2', type: 'turn', blocks: [] },
        },
        { agentId: 'coder' },
        'run-1',
      ),
    ).toBe(true);
    expect(
      overlayHidesTimelineTurn(
        {
          type: 'turn',
          key: 'e2',
          agentId: 'coder',
          runId: 'run-1',
          entry: { id: 'e2', type: 'turn', blocks: [] },
        },
        { agentId: 'coder', endTime: 1 },
        'run-1',
      ),
    ).toBe(false);
  });
});

describe('trailingUserContent', () => {
  it('returns the last user bubble even if a system line follows', () => {
    expect(
      trailingUserContent([
        { type: 'user', key: 'u1', message: { role: 'user', content: 'ship it' } },
        { type: 'system', key: 's1', text: 'Queued #1' },
      ]),
    ).toBe('ship it');
  });

  it('does not treat an older user bubble as trailing after an agent reply', () => {
    expect(
      trailingUserContent([
        { type: 'user', key: 'u1', message: { role: 'user', content: 'ship it' } },
        { type: 'turn', key: 't1', entry: { id: 't1', type: 'turn', blocks: [] } },
      ]),
    ).toBeNull();
  });
});
