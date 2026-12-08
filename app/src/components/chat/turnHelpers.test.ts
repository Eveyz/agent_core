import { describe, expect, it } from 'vitest';
import type { TurnBlock } from '../../features/chat/types';
import { groupBlocksIntoItems } from './turnHelpers';

describe('groupBlocksIntoItems duplicate collapse', () => {
  it('collapses consecutive no-tool retry echoes of thinking and intermediate prose', () => {
    const blocks: TurnBlock[] = [
      {
        type: 'thinking',
        text: 'The user wants me to continue the plan - specifically to create the comprehensive Linear Algebra learning outline document in Markdown with LaTeX.',
        isStreaming: false,
      },
      {
        type: 'assistant',
        text: '# 线性代数完整学习大线 (Comprehensive Linear Algebra)\n*设计目标：系统复习/查漏补缺，涵盖 Jordan 标准型、张量积、谱理论、矩阵函数、Kronecker 积、主子式定理等高阶内容。*',
        isStreaming: false,
      },
      {
        type: 'thinking',
        text: 'The user wants me to continue the plan - specifically to create the comprehensive Linear Algebra learning outline document in Markdown with LaTeX.',
        isStreaming: false,
      },
      {
        type: 'assistant',
        text: '# 线性代数完整学习大纲 (Comprehensive Linear Algebra)\n*设计目标：系统复习/查漏补缺，涵盖 Jordan 标准型、张量积、谱理论、矩阵函数、Kronecker 积、主子式定理等高阶内容。*',
        isStreaming: false,
      },
      {
        type: 'thinking',
        text: 'The user wants me to continue the plan - specifically to create the comprehensive Linear Algebra learning outline document in Markdown with LaTeX.',
        isStreaming: false,
      },
      {
        type: 'assistant',
        text: '# 线性代数完整学习大纲 (Comprehensive Linear Algebra)\n*设计目标：系统复习/查漏补缺，涵盖 Jordan 标准型、张量积、谱理论、矩阵函数、Kronecker 积、主子式定理等高阶内容。*',
        isStreaming: false,
      },
      {
        type: 'thinking',
        text: 'Now let me update todo step 1 to completed.',
        isStreaming: false,
      },
      {
        type: 'tool',
        call_id: 'call-1',
        name: 'todo_update',
        args: { id: '1', status: 'completed' },
        result: 'ok',
        active: false,
        is_error: false,
      },
      {
        type: 'assistant',
        text: 'Looking at the plan progress, step 1 is completed and step 2 is now in progress.',
        isStreaming: false,
      },
    ];

    const items = groupBlocksIntoItems(blocks);
    const assistants = items.filter((item) => item.type === 'assistant');
    const iterations = items.filter((item) => item.type === 'iteration');

    expect(assistants).toHaveLength(2);
    expect(assistants[0].data.text).toContain('线性代数完整学习大纲');
    expect(assistants[1].data.text).toContain('Looking at the plan progress');
    expect(iterations).toHaveLength(2);
    expect(iterations[1].data.toolBlocks).toHaveLength(1);
  });

  it('preserves distinct thinking blocks separated by tool executions', () => {
    const repeatedThought =
      'Now I have the full skill context loaded and active. Let me fetch the next data point using tools.';
    const blocks: TurnBlock[] = [
      { type: 'thinking', text: repeatedThought, isStreaming: false },
      {
        type: 'tool',
        call_id: 'call-1',
        name: 'web_search',
        result: 'result 1',
        active: false,
        is_error: false,
      },
      { type: 'thinking', text: repeatedThought, isStreaming: false },
      {
        type: 'tool',
        call_id: 'call-2',
        name: 'web_search',
        result: 'result 2',
        active: false,
        is_error: false,
      },
    ];

    const items = groupBlocksIntoItems(blocks);
    const iterations = items.filter((item) => item.type === 'iteration');
    expect(iterations).toHaveLength(2);
    expect(iterations[0].data.thinkingBlock?.text).toBe(repeatedThought);
    expect(iterations[1].data.thinkingBlock?.text).toBe(repeatedThought);
  });
});
