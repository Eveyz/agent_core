// @vitest-environment jsdom
import { act, memo } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  buildLiveStreamKey,
  liveStreamStore,
  useLiveStreamText,
} from './chat/liveStreamStore';
import { RelativeTime } from '../components/schedules/RelativeTime';
import workflowReducer from './workflow/workflowSlice';
import {
  useWorkflowNodeStream,
  workflowStreamStore,
} from './workflow/workflowStreamStore';
import type { WorkflowNodeStreamEvent } from './workflow/types';
import { resolveProviderApiKey } from './settings/providerUtils';
import type { ProviderPresetInfo } from './settings/settingsSlice';
import {
  applyConversationAgentEvent,
  createLiveTurn,
} from '../components/agents/conversationTurns';
import chatReducer from './chat/chatSlice';
import projectReducer from './project/projectSlice';
import settingsReducer from './settings/settingsSlice';
import uiReducer from './ui/uiSlice';
import agentsReducer from './agents/agentSlice';
import previewReducer from './preview/previewSlice';
import schedulesReducer from './schedules/schedulesSlice';

const renderCounts = vi.hoisted(() => ({
  addContextMenu: 0,
  modelSelector: 0,
  permissionSelector: 0,
  modeSelector: 0,
  contextUsagePopover: 0,
  todoPanel: 0,
  goalBanner: 0,
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(async () => []),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(async () => null),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? key,
    i18n: { language: 'en' },
  }),
}));

vi.mock('../components/chat/AddContextMenu', () => ({
  AddContextMenu: memo(function MockAddContextMenu() {
    renderCounts.addContextMenu += 1;
    return <div data-testid="mock-add-context" />;
  }),
}));

vi.mock('../components/chat/ModelSelector', () => ({
  ModelSelector: memo(function MockModelSelector() {
    renderCounts.modelSelector += 1;
    return <div data-testid="mock-model-selector" />;
  }),
}));

vi.mock('../components/chat/PermissionSelector', () => ({
  PermissionSelector: memo(function MockPermissionSelector() {
    renderCounts.permissionSelector += 1;
    return <div data-testid="mock-permission-selector" />;
  }),
}));

vi.mock('../components/chat/ModeSelector', () => ({
  default: memo(function MockModeSelector() {
    renderCounts.modeSelector += 1;
    return <div data-testid="mock-mode-selector" />;
  }),
}));

vi.mock('../components/chat/ContextUsagePopover', () => ({
  ContextUsagePopover: memo(function MockContextUsagePopover() {
    renderCounts.contextUsagePopover += 1;
    return <div data-testid="mock-context-usage" />;
  }),
}));

vi.mock('../components/chat/TodoPanel', () => ({
  default: memo(function MockTodoPanel() {
    renderCounts.todoPanel += 1;
    return <div data-testid="mock-todo-panel" />;
  }),
}));

vi.mock('../components/chat/GoalBanner', () => ({
  default: memo(function MockGoalBanner() {
    renderCounts.goalBanner += 1;
    return <div data-testid="mock-goal-banner" />;
  }),
}));

import { ChatInput } from '../components/chat/ChatInput';

function setTextareaValue(el: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
  setter?.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
}

describe('Frontend architecture & render-isolation regressions', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    liveStreamStore.clearAll();
    workflowStreamStore.clear();
    renderCounts.addContextMenu = 0;
    renderCounts.modelSelector = 0;
    renderCounts.permissionSelector = 0;
    renderCounts.modeSelector = 0;
    renderCounts.contextUsagePopover = 0;
    renderCounts.todoPanel = 0;
    renderCounts.goalBanner = 0;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('keeps a single liveStreamStore subscription across 100 token deltas (zero listener churn)', () => {
    const subscribeSpy = vi.spyOn(liveStreamStore, 'subscribe');
    const key = buildLiveStreamKey('sess-1', undefined, 'msg-1', 'assistant');

    function StreamLeaf() {
      const text = useLiveStreamText(key);
      return <div data-testid="stream-leaf">{text}</div>;
    }

    act(() => {
      root.render(<StreamLeaf />);
    });

    expect(subscribeSpy).toHaveBeenCalledTimes(1);

    for (let i = 0; i < 100; i++) {
      act(() => {
        liveStreamStore.append({
          runId: 'run-1',
          sessionId: 'sess-1',
          messageId: 'msg-1',
          kind: 'assistant',
          chunk: `t${i} `,
          seq: i + 1,
        });
      });
    }

    expect(subscribeSpy).toHaveBeenCalledTimes(1);
    const leafText = container.querySelector('[data-testid="stream-leaf"]')?.textContent ?? '';
    expect(leafText).toContain('t0 ');
    expect(leafText).toContain('t99 ');
  });

  it('ticks RelativeTime leaves without re-rendering parent containers', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-13T12:00:00.000Z'));

    let parentRenders = 0;
    const targetIso = new Date('2026-12-13T12:00:30.000Z').toISOString();

    function ParentShell() {
      parentRenders += 1;
      return (
        <div>
          <span data-testid="rel-time">
            <RelativeTime iso={targetIso} direction="future" />
          </span>
        </div>
      );
    }

    act(() => {
      root.render(<ParentShell />);
    });

    expect(parentRenders).toBe(1);
    const beforeText = container.querySelector('[data-testid="rel-time"]')?.textContent;

    act(() => {
      vi.advanceTimersByTime(5_000);
    });

    const afterText = container.querySelector('[data-testid="rel-time"]')?.textContent;
    expect(afterText).not.toBe(beforeText);
    expect(parentRenders).toBe(1);
  });

  it('isolates ChatInput keystrokes inside ComposerEditor with 0 toolbar/panel re-renders', async () => {
    const store = configureStore({
      reducer: {
        chat: chatReducer,
        project: projectReducer,
        settings: settingsReducer,
        ui: uiReducer,
        agents: agentsReducer,
        workflow: workflowReducer,
        preview: previewReducer,
        schedules: schedulesReducer,
      },
    });
    const onSend = vi.fn();
    const onAbort = vi.fn();

    await act(async () => {
      root.render(
        <Provider store={store}>
          <ChatInput
            onSend={onSend}
            onAbort={onAbort}
            isProcessing={false}
            currentModel="openai/gpt-4o"
          />
        </Provider>,
      );
      await Promise.resolve();
    });

    const textarea = container.querySelector<HTMLTextAreaElement>('textarea');
    expect(textarea).not.toBeNull();

    // First character transitions empty -> non-empty (enables Send button once).
    act(() => {
      setTextareaValue(textarea!, 'H');
    });

    const baseline = { ...renderCounts };

    // Subsequent keystrokes while non-empty must cause ZERO re-renders of sibling pickers/panels.
    const typed = ['He', 'Hel', 'Hell', 'Hello', 'Hello ', 'Hello w', 'Hello wo', 'Hello wor', 'Hello worl', 'Hello world'];
    for (const next of typed) {
      act(() => {
        setTextareaValue(textarea!, next);
      });
    }

    expect(renderCounts.addContextMenu).toBe(baseline.addContextMenu);
    expect(renderCounts.modelSelector).toBe(baseline.modelSelector);
    expect(renderCounts.permissionSelector).toBe(baseline.permissionSelector);
    expect(renderCounts.modeSelector).toBe(baseline.modeSelector);
    expect(renderCounts.contextUsagePopover).toBe(baseline.contextUsagePopover);
    expect(renderCounts.todoPanel).toBe(baseline.todoPanel);
    expect(renderCounts.goalBanner).toBe(baseline.goalBanner);
  });

  it('streams 100 workflow node chunks via workflowStreamStore with 0 Redux dispatches and node-level isolation', () => {
    const store = configureStore({
      reducer: { workflow: workflowReducer },
    });
    let reduxUpdates = 0;
    store.subscribe(() => {
      reduxUpdates += 1;
    });

    let nodeARenders = 0;
    let nodeBRenders = 0;

    function NodeStreamViewer({
      nodeKey,
      onRender,
    }: {
      nodeKey: string;
      onRender: () => void;
    }) {
      onRender();
      const items = useWorkflowNodeStream(nodeKey, true);
      return (
        <div data-testid={`wf-${nodeKey}`}>
          {items.map((item) => item.content).join('')}
        </div>
      );
    }

    act(() => {
      root.render(
        <Provider store={store}>
          <NodeStreamViewer nodeKey="node-a" onRender={() => { nodeARenders += 1; }} />
          <NodeStreamViewer nodeKey="node-b" onRender={() => { nodeBRenders += 1; }} />
        </Provider>,
      );
    });

    expect(nodeARenders).toBe(1);
    expect(nodeBRenders).toBe(1);

    for (let i = 0; i < 100; i++) {
      act(() => {
        workflowStreamStore.appendBatch('wf-run-1', [
          {
            run_id: 'wf-run-1',
            node_key: 'node-a',
            attempt: 1,
            kind: 'text',
            content: `chunk${i} `,
            tool_name: '',
            tool_call_id: '',
            prompt_id: '',
            is_error: false,
            metadata: null,
          },
        ]);
      });
    }

    expect(reduxUpdates).toBe(0);
    expect(nodeBRenders).toBe(1);
    expect(nodeARenders).toBe(101);
    const nodeAText = container.querySelector('[data-testid="wf-node-a"]')?.textContent ?? '';
    expect(nodeAText).toContain('chunk0 ');
    expect(nodeAText).toContain('chunk99 ');
  });

  it('never leaks a prior cloud API key onto local no-key presets in resolveProviderApiKey', () => {
    const ollamaPreset: ProviderPresetInfo = {
      id: 'ollama',
      display_name: 'Ollama (Local)',
      description: 'Local Ollama runtime',
      category: 'local',
      default_base_url: 'http://localhost:11434/v1',
      regional_urls: [],
      default_api_mode: 'chat_completions',
      auth_kind: 'none',
      env_var_hint: '',
      requires_api_key: false,
      discovery_mode: 'ollama',
      thinking_wire: 'none',
      key_url: '',
      docs_url: '',
      host_patterns: ['localhost'],
      recommended_models: [],
    };
    expect(resolveProviderApiKey('sk-secret-openai-key', ollamaPreset)).toBe('ollama');
    expect(resolveProviderApiKey('', ollamaPreset)).toBe('ollama');
  });

  it('keeps workflow retry attempts separated and buffers early events until run binds', () => {
    const earlyEvt: WorkflowNodeStreamEvent = {
      run_id: 'wf-early',
      node_key: 'step-1',
      attempt: 1,
      kind: 'text',
      content: 'first-attempt ',
      tool_name: '',
      tool_call_id: '',
      prompt_id: '',
      is_error: false,
      metadata: null,
    };
    workflowStreamStore.bufferEarlyEvents([earlyEvt]);
    const drained = workflowStreamStore.drainEarlyEvents('wf-early');
    expect(drained).toHaveLength(1);
    expect(workflowStreamStore.drainEarlyEvents('wf-early')).toHaveLength(0);

    workflowStreamStore.appendBatch('wf-early', [
      ...drained,
      { ...earlyEvt, attempt: 1, content: 'tail' },
      { ...earlyEvt, attempt: 2, content: 'second-attempt' },
    ]);

    const items = workflowStreamStore.getNodeStream('step-1');
    expect(items).toHaveLength(2);
    expect(items[0].content).toBe('first-attempt tail');
    expect(items[0].attempt).toBe(1);
    expect(items[1].content).toBe('second-attempt');
    expect(items[1].attempt).toBe(2);
  });

  it('appends incremental ToolExecutionUpdate and SubagentToolUpdate chunks instead of overwriting', () => {
    let live = createLiveTurn('turn-1', 1000, 'agent-1');
    live = applyConversationAgentEvent(live, {
      ToolExecutionStart: {
        tool_call_id: 'tc-1',
        tool_name: 'bash',
        args: { command: 'ls' },
      },
    });
    live = applyConversationAgentEvent(live, {
      ToolExecutionUpdate: {
        tool_call_id: 'tc-1',
        tool_name: 'bash',
        partial_result: 'line 1\n',
      },
    });
    live = applyConversationAgentEvent(live, {
      SubagentToolUpdate: {
        tool_call_id: 'tc-1',
        tool_name: 'bash',
        partial_result: 'line 2\n',
      },
    });

    const toolBlock = live.blocks.find((b) => b.type === 'tool');
    expect(toolBlock && toolBlock.type === 'tool' ? toolBlock.result : '').toBe('line 1\nline 2\n');
  });
});
