// @vitest-environment jsdom
(globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
import { act, Profiler } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { ReactFlowProvider, type NodeProps } from '@xyflow/react';
import { afterEach, describe, expect, it } from 'vitest';
import { WorkflowHub } from './WorkflowHub';
import { WorkflowToolbar } from './WorkflowToolbar';
import { BlockPalette } from './BlockPalette';
import { StudioNodeCard } from './nodes';
import workflowReducer, {
  applyCanvasNodes,
  workflowStateReceived,
  workflowStreamMetaBatchReceived,
} from '../../features/workflow/workflowSlice';
import { workflowStreamStore } from '../../features/workflow/workflowStreamStore';
import agentReducer from '../../features/agents/agentSlice';
import { getAdkTemplates } from '../../features/workflow/templates';
import type { WorkflowLibraryEntry } from '../../features/workflow/types';

const sampleEntry: WorkflowLibraryEntry = {
  workflow_id: 'wf-1',
  name: 'Research Pipeline',
  description: 'Sequential research flow',
  scope: { kind: 'project', project_id: 'p1', workspace: '/tmp/project' },
  lifecycle: 'published',
  source_kind: 'runtime',
  draft_id: 'd1',
  draft_version: 2,
  draft_status: 'published',
  program_hash: 'abcdef1234567890',
  latest_revision: {
    workflow_id: 'wf-1',
    draft_id: 'd1',
    draft_version: 2,
    revision_id: 'wf-1:r2:abcdef1234567890',
    revision_number: 2,
    program_hash: 'abcdef1234567890',
    published_at: '2026-12-08T10:00:00Z',
  },
  updated_at: '2026-12-08T10:00:00Z',
  workflow: getAdkTemplates()[0].draft,
};

describe('WorkflowHub', () => {
  it('renders ADK starter templates and unified library cards with delete & duplicate actions', () => {
    const html = renderToStaticMarkup(
      <WorkflowHub
        entries={[sampleEntry]}
        loading={false}
        onCreateBlank={() => {}}
        onCreateFromTemplate={() => {}}
        onOpenWorkflow={() => {}}
        onDuplicateWorkflow={() => {}}
        onRequestDelete={() => {}}
      />,
    );

    expect(html).toContain('ADK Starter Templates');
    expect(html).toContain('Sequential Pipeline');
    expect(html).toContain('Iterative Loop');
    expect(html).toContain('Research Pipeline');
    expect(html).toContain('Published r2');
    expect(html).toContain('Delete Research Pipeline');
    expect(html).toContain('Duplicate Research Pipeline');
  });
});

describe('WorkflowToolbar', () => {
  it('uses semantic toolbar roles and shows Test Run / Stop states', () => {
    const idleHtml = renderToStaticMarkup(
      <WorkflowToolbar
        name="Research Pipeline"
        onNameChange={() => {}}
        dirty={false}
        saving={false}
        publishing={false}
        isExecuting={false}
        latestRevision={sampleEntry.latest_revision}
        draftStatus="published"
        showPalette={true}
        onTogglePalette={() => {}}
        onBackToHub={() => {}}
        onAutoLayout={() => {}}
        onValidate={() => {}}
        onSave={() => {}}
        onPublish={() => {}}
        onRun={() => {}}
        onStop={() => {}}
      />,
    );
    expect(idleHtml).toContain('role="toolbar"');
    expect(idleHtml).toContain('Test Run');
    expect(idleHtml).toContain('Publish');

    const runningHtml = renderToStaticMarkup(
      <WorkflowToolbar
        name="Research Pipeline"
        onNameChange={() => {}}
        dirty={false}
        saving={false}
        publishing={false}
        isExecuting={true}
        showPalette={false}
        onTogglePalette={() => {}}
        onBackToHub={() => {}}
        onAutoLayout={() => {}}
        onValidate={() => {}}
        onSave={() => {}}
        onPublish={() => {}}
        onRun={() => {}}
        onStop={() => {}}
      />,
    );
    expect(runningHtml).toContain('Stop');
  });
});

describe('workflowSlice live stream and dirty state', () => {
  it('does not flip dirty when applying non-structural canvas changes', () => {
    const initial = workflowReducer(undefined, { type: '@@INIT' });
    const next = workflowReducer(
      initial,
      applyCanvasNodes({ nodes: [], markDirty: false }),
    );
    expect(next.dirty).toBe(false);
  });

  it('coalesces consecutive thinking deltas and tracks pending tool approvals', () => {
    const initial = workflowReducer(undefined, { type: '@@INIT' });
    const withRun = {
      ...initial,
      activeRunId: 'run-42',
      isExecuting: true,
    };

    workflowStreamStore.clear();
    const events = [
      {
        run_id: 'run-42',
        node_key: 'researcher',
        attempt: 1,
        kind: 'thinking' as const,
        content: 'Step 1 ',
        tool_name: '',
        tool_call_id: '',
        prompt_id: '',
        is_error: false,
        metadata: null,
      },
      {
        run_id: 'run-42',
        node_key: 'researcher',
        attempt: 1,
        kind: 'thinking' as const,
        content: 'Step 2',
        tool_name: '',
        tool_call_id: '',
        prompt_id: '',
        is_error: false,
        metadata: null,
      },
      {
        run_id: 'run-42',
        node_key: 'researcher',
        attempt: 1,
        kind: 'approval_required' as const,
        content: 'Write report.md',
        tool_name: 'write_file',
        tool_call_id: '',
        prompt_id: 'perm-1',
        is_error: false,
        metadata: { danger_level: 'moderate', tool_input: { path: 'report.md' } },
      },
    ];

    workflowStreamStore.appendBatch('run-42', events);
    const afterStream = workflowReducer(
      withRun,
      workflowStreamMetaBatchReceived(events),
    );

    const stream = workflowStreamStore.getNodeStream('researcher');
    expect(stream).toHaveLength(2);
    expect(stream[0].content).toBe('Step 1 Step 2');
    expect(afterStream.pendingToolApprovals).toHaveLength(1);
    expect(afterStream.pendingToolApprovals[0].prompt_id).toBe('perm-1');

    const afterTerminal = workflowReducer(
      afterStream,
      workflowStateReceived({
        snapshot: {
          run_id: 'run-42',
          request_id: 'req-42',
          status: 'succeeded',
          last_sequence: 5,
          nodes: {},
          state: { research_notes: 'Done' },
          output: 'Done',
          error: '',
        },
      }),
    );

    expect(afterTerminal.isExecuting).toBe(false);
    expect(afterTerminal.runSnapshot?.state.research_notes).toBe('Done');
    expect(afterTerminal.pendingToolApprovals).toHaveLength(0);
  });

  it('keeps graphStructureVersion constant across 120 60fps node drag updates', () => {
    const initial = workflowReducer(undefined, { type: '@@INIT' });
    const baseVersion = initial.graphStructureVersion;
    let state = initial;
    for (let frame = 0; frame < 120; frame++) {
      state = workflowReducer(
        state,
        applyCanvasNodes({
          nodes: [
            {
              id: 'n1',
              type: 'agent',
              position: { x: frame * 2, y: frame },
              data: { step: getAdkTemplates()[0].draft.steps[0] },
            },
          ],
          markDirty: false,
          structural: false,
        }),
      );
    }
    expect(state.graphStructureVersion).toBe(baseVersion);
    expect(state.dirty).toBe(false);
  });
});

describe('60fps streaming render isolation', () => {
  let root: Root | null = null;
  let container: HTMLDivElement | null = null;

  afterEach(() => {
    if (root) {
      act(() => {
        root?.unmount();
      });
      root = null;
    }
    container?.remove();
    container = null;
  });

  it('causes 0 re-renders on unrelated nodes/toolbar/palette and <=1 re-render on active node across 500 streaming batches', () => {
    const templateSteps = getAdkTemplates()[0].draft.steps;
    const store = configureStore({
      reducer: {
        workflow: workflowReducer,
        agents: agentReducer,
      },
    });

    // Seed an active running workflow
    store.dispatch(
      workflowStateReceived({
        snapshot: {
          run_id: 'perf-run',
          request_id: 'perf-req',
          status: 'running',
          last_sequence: 1,
          nodes: {},
          state: {},
          output: null,
          error: '',
        },
      }),
    );

    // Manually activate run via preloaded state for clean test setup
    const perfStore = configureStore({
      reducer: {
        workflow: workflowReducer,
        agents: agentReducer,
      },
      preloadedState: {
        workflow: {
          ...store.getState().workflow,
          activeRunId: 'perf-run',
          isExecuting: true,
          nodeStatusById: {
            [templateSteps[0].key]: 'running' as const,
            [templateSteps[1].key]: 'pending' as const,
          },
          runSnapshot: {
            run_id: 'perf-run',
            request_id: 'perf-req',
            status: 'running' as const,
            last_sequence: 1,
            nodes: {
              [templateSteps[0].key]: {
                status: 'running' as const,
                attempt: 1,
                output: null,
                artifacts: [],
                error: '',
                retryable: false,
                metrics: {
                  token_input: 0,
                  token_output: 0,
                  latency_ms: 0,
                  iterations: 0,
                  model_used: '',
                },
                waiting_signal: '',
                waiting_prompt: '',
              },
              [templateSteps[1].key]: {
                status: 'pending' as const,
                attempt: 0,
                output: null,
                artifacts: [],
                error: '',
                retryable: false,
                metrics: {
                  token_input: 0,
                  token_output: 0,
                  latency_ms: 0,
                  iterations: 0,
                  model_used: '',
                },
                waiting_signal: '',
                waiting_prompt: '',
              },
            },
            state: {},
            output: null,
            error: '',
          },
        },
      },
    });

    const renderCounts = {
      activeNode: 0,
      idleNode: 0,
      toolbar: 0,
      palette: 0,
    };

    const activeNodeData = { step: templateSteps[0] };
    const idleNodeData = { step: templateSteps[1] };
    const noop = () => {};
    const emptyAgents: never[] = [];

    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    act(() => {
      root!.render(
        <Provider store={perfStore}>
          <ReactFlowProvider>
            <Profiler
              id="toolbar"
              onRender={() => {
                renderCounts.toolbar += 1;
              }}
            >
              <WorkflowToolbar
                name="Perf Flow"
                onNameChange={noop}
                dirty={false}
                saving={false}
                publishing={false}
                isExecuting={true}
                showPalette={true}
                onTogglePalette={noop}
                onBackToHub={noop}
                onAutoLayout={noop}
                onValidate={noop}
                onSave={noop}
                onPublish={noop}
                onRun={noop}
                onStop={noop}
              />
            </Profiler>
            <Profiler
              id="palette"
              onRender={() => {
                renderCounts.palette += 1;
              }}
            >
              <BlockPalette
                agents={emptyAgents}
                onQuickAddKind={noop}
                onQuickAddAgent={noop}
              />
            </Profiler>
            <Profiler
              id="active-node"
              onRender={() => {
                renderCounts.activeNode += 1;
              }}
            >
              <StudioNodeCard
                {...({
                  id: templateSteps[0].key,
                  data: activeNodeData,
                  selected: false,
                } as unknown as NodeProps)}
              />
            </Profiler>
            <Profiler
              id="idle-node"
              onRender={() => {
                renderCounts.idleNode += 1;
              }}
            >
              <StudioNodeCard
                {...({
                  id: templateSteps[1].key,
                  data: idleNodeData,
                  selected: false,
                } as unknown as NodeProps)}
              />
            </Profiler>
          </ReactFlowProvider>
        </Provider>,
      );
    });

    // Reset counts after initial mount
    renderCounts.activeNode = 0;
    renderCounts.idleNode = 0;
    renderCounts.toolbar = 0;
    renderCounts.palette = 0;

    // Route 500 streaming text token chunks through external workflowStreamStore (0 Redux dispatches after first activity label!)
    workflowStreamStore.clear();
    act(() => {
      for (let i = 0; i < 500; i++) {
        const chunk = {
          run_id: 'perf-run',
          node_key: templateSteps[0].key,
          attempt: 1,
          kind: 'text' as const,
          content: `tok_${i} `,
          tool_name: '',
          tool_call_id: '',
          prompt_id: '',
          is_error: false,
          metadata: null,
        };
        workflowStreamStore.appendBatch('perf-run', [chunk]);
        if (i === 0) {
          perfStore.dispatch(workflowStreamMetaBatchReceived([chunk]));
        }
      }
    });

    // Unrelated node, toolbar, and palette MUST experience 0 re-renders!
    expect(renderCounts.idleNode).toBe(0);
    expect(renderCounts.toolbar).toBe(0);
    expect(renderCounts.palette).toBe(0);
    // Active node renders AT MOST ONCE (undefined -> 'Streaming response…'), then 0 times for the next 499 chunks!
    expect(renderCounts.activeNode).toBeLessThanOrEqual(1);
    const streamed = workflowStreamStore.getNodeStream(templateSteps[0].key);
    expect(streamed).toHaveLength(1);
    expect(streamed[0].content).toContain('tok_499');
  });
});
