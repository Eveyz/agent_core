import { createAsyncThunk, createSlice, type PayloadAction } from '@reduxjs/toolkit';
import { invoke } from '@tauri-apps/api/core';
import type { Edge, Node } from '@xyflow/react';
import { computeAutoLayout } from './autoLayout';
import {
  draftToReactFlow,
  normalizeDraft,
  reactFlowToDraft,
  type StudioNodeData,
} from './converters';
import {
  TERMINAL_RUN_STATUSES,
  type DraftStep,
  type NodeStatus,
  type PendingToolApproval,
  type PublishedWorkflowReceipt,
  type RunObservation,
  type RunSnapshot,
  type StreamLogItem,
  type ValidationIssue,
  type ValidationResult,
  type WorkflowDraftSpec,
  type WorkflowEvent,
  type WorkflowLibraryEntry,
  type WorkflowNodeStreamEvent,
  type WorkflowRuntimeRunSummary,
} from './types';

// ── Async Thunks ────────────────────────────────────────────────────

export const fetchWorkflowLibrary = createAsyncThunk<
  WorkflowLibraryEntry[],
  { projectId?: string | null; workspace?: string | null }
>('workflow/fetchLibrary', async ({ projectId, workspace }) => {
  return invoke<WorkflowLibraryEntry[]>('list_workflow_library', {
    projectId: projectId ?? null,
    workspace: workspace ?? null,
    includeWorkflow: false,
  });
});

export const openStudioWorkflow = createAsyncThunk<WorkflowLibraryEntry, string>(
  'workflow/open',
  async (workflowId) => {
    return invoke<WorkflowLibraryEntry>('get_workflow_library_entry', { workflowId });
  },
);

export const createStudioWorkflow = createAsyncThunk<
  WorkflowLibraryEntry,
  {
    draft: WorkflowDraftSpec;
    scope?: 'user' | 'project';
    projectId?: string | null;
    workspace?: string | null;
  }
>('workflow/createStudio', async ({ draft, scope, projectId, workspace }) => {
  return invoke<WorkflowLibraryEntry>('create_studio_workflow', {
    draft,
    scope: scope ?? (projectId && workspace ? 'project' : 'user'),
    projectId: projectId ?? null,
    workspace: workspace ?? null,
  });
});

export const saveStudioWorkflow = createAsyncThunk<
  WorkflowLibraryEntry,
  {
    workflowId: string;
    draft: WorkflowDraftSpec;
    scope?: 'user' | 'project';
    projectId?: string | null;
    workspace?: string | null;
  }
>('workflow/saveStudio', async ({ workflowId, draft, scope, projectId, workspace }) => {
  return invoke<WorkflowLibraryEntry>('save_studio_workflow', {
    workflowId,
    draft,
    scope: scope ?? null,
    projectId: projectId ?? null,
    workspace: workspace ?? null,
  });
});

export const renameStudioWorkflow = createAsyncThunk<
  WorkflowLibraryEntry,
  { workflowId: string; name: string; description?: string }
>('workflow/renameStudio', async ({ workflowId, name, description }) => {
  return invoke<WorkflowLibraryEntry>('rename_studio_workflow', {
    workflowId,
    name,
    description: description ?? null,
  });
});

export const duplicateStudioWorkflow = createAsyncThunk<
  WorkflowLibraryEntry,
  {
    workflowId: string;
    newName?: string;
    scope?: 'user' | 'project';
    projectId?: string | null;
    workspace?: string | null;
  }
>('workflow/duplicateStudio', async ({ workflowId, newName, scope, projectId, workspace }) => {
  return invoke<WorkflowLibraryEntry>('duplicate_studio_workflow', {
    workflowId,
    newName: newName ?? null,
    scope: scope ?? null,
    projectId: projectId ?? null,
    workspace: workspace ?? null,
  });
});

export const deleteStudioWorkflow = createAsyncThunk<
  string,
  { workflowId: string; expectedVersion: number }
>('workflow/deleteStudio', async ({ workflowId, expectedVersion }) => {
  await invoke('delete_workflow_library_entry', {
    workflowId,
    expectedVersion,
  });
  return workflowId;
});

export const validateStudioWorkflow = createAsyncThunk<ValidationResult, WorkflowDraftSpec>(
  'workflow/validateStudio',
  async (draft) => {
    return invoke<ValidationResult>('validate_studio_workflow', { draft });
  },
);

export const publishStudioWorkflow = createAsyncThunk<
  { receipt: PublishedWorkflowReceipt; entry: WorkflowLibraryEntry },
  {
    workflowId: string;
    draftId: string;
    expectedVersion: number;
  }
>('workflow/publishStudio', async ({ workflowId, draftId, expectedVersion }) => {
  const receipt = await invoke<PublishedWorkflowReceipt>('publish_workflow_revision', {
    draftId,
    expectedVersion,
  });
  const entry = await invoke<WorkflowLibraryEntry>('get_workflow_library_entry', {
    workflowId,
  });
  return { receipt, entry };
});

export const runStudioWorkflow = createAsyncThunk<
  { runId: string; observation: RunObservation },
  {
    workflowId: string;
    draft: WorkflowDraftSpec;
    input: unknown;
    sessionId?: string | null;
    projectId?: string | null;
    workspace?: string | null;
  }
>('workflow/runStudio', async ({ workflowId, draft, input, sessionId, projectId, workspace }) => {
  const receipt = await invoke<{ run_id: string; created: boolean }>('run_studio_workflow', {
    workflowId,
    draft,
    input,
    sessionId: sessionId ?? null,
    projectId: projectId ?? null,
    workspace: workspace ?? null,
  });
  const observation = await invoke<RunObservation>('observe_workflow_run', {
    runId: receipt.run_id,
    afterSequence: null,
  });
  return { runId: receipt.run_id, observation };
});

export const cancelWorkflowRun = createAsyncThunk<void, string>(
  'workflow/cancelRun',
  async (runId) => {
    await invoke('cancel_workflow_run', { runId });
  },
);

export const sendWorkflowSignal = createAsyncThunk<
  RunObservation,
  { runId: string; signalName: string; payload: unknown }
>('workflow/sendSignal', async ({ runId, signalName, payload }) => {
  await invoke('send_workflow_signal', { runId, signalName, payload });
  return invoke<RunObservation>('observe_workflow_run', {
    runId,
    afterSequence: null,
  });
});

export const resolveWorkflowToolApproval = createAsyncThunk<
  string,
  { promptId: string; choice: 'allow_once' | 'allow_session' | 'deny' }
>('workflow/resolveToolApproval', async ({ promptId, choice }) => {
  await invoke<boolean>('resolve_workflow_tool_approval', { promptId, choice });
  return promptId;
});

export const hydrateWorkflowRun = createAsyncThunk<RunObservation, string>(
  'workflow/hydrateRun',
  async (runId) => {
    return invoke<RunObservation>('observe_workflow_run', {
      runId,
      afterSequence: null,
    });
  },
);

export const fetchWorkflowHistory = createAsyncThunk<
  { runs: WorkflowRuntimeRunSummary[]; revisions: PublishedWorkflowReceipt[] },
  string
>('workflow/fetchHistory', async (workflowId) => {
  const [runs, revisions] = await Promise.all([
    invoke<WorkflowRuntimeRunSummary[]>('list_runtime_workflow_runs', {
      workflowId,
      limit: 25,
    }),
    invoke<PublishedWorkflowReceipt[]>('list_workflow_revision_history', {
      workflowId,
    }),
  ]);
  return { runs, revisions };
});

// ── State ───────────────────────────────────────────────────────────

export type InspectorTab = 'config' | 'run' | 'history';

interface WorkflowState {
  library: WorkflowLibraryEntry[];
  loadingLibrary: boolean;
  saving: boolean;
  publishing: boolean;
  error: string | null;
  statusBanner: { kind: 'info' | 'success' | 'error'; message: string } | null;

  // Active Studio Workflow (null = Workflow Hub view)
  activeWorkflowId: string | null;
  activeEntry: WorkflowLibraryEntry | null;
  draft: WorkflowDraftSpec | null;
  nodes: Node[];
  edges: Edge[];
  /** Monotonic counter incremented ONLY on structural / step-data edits (never on drag frames). */
  graphStructureVersion: number;
  dirty: boolean;

  // Selection & Inspector
  selectedNodeId: string | null;
  selectedEdgeId: string | null;
  inspectorTab: InspectorTab;
  validation: ValidationResult | null;
  issuesByNode: Record<string, ValidationIssue[]>;

  // Live Execution & History
  activeRunId: string | null;
  isExecuting: boolean;
  runSnapshot: RunSnapshot | null;
  /** Narrow status map updated only when a node's status string actually transitions. */
  nodeStatusById: Record<string, NodeStatus>;
  /** Short live activity label per node — only mutated when the label changes, never per token. */
  nodeLiveActivity: Record<string, string>;
  nodeStreams: Record<string, StreamLogItem[]>;
  pendingToolApprovals: PendingToolApproval[];
  runs: WorkflowRuntimeRunSummary[];
  revisions: PublishedWorkflowReceipt[];
}

const initialState: WorkflowState = {
  library: [],
  loadingLibrary: false,
  saving: false,
  publishing: false,
  error: null,
  statusBanner: null,

  activeWorkflowId: null,
  activeEntry: null,
  draft: null,
  nodes: [],
  edges: [],
  graphStructureVersion: 0,
  dirty: false,

  selectedNodeId: null,
  selectedEdgeId: null,
  inspectorTab: 'config',
  validation: null,
  issuesByNode: {},

  activeRunId: null,
  isExecuting: false,
  runSnapshot: null,
  nodeStatusById: {},
  nodeLiveActivity: {},
  nodeStreams: {},
  pendingToolApprovals: [],
  runs: [],
  revisions: [],
};

function syncNodeStatuses(state: WorkflowState, snapshot: RunSnapshot | null) {
  if (!snapshot) {
    if (Object.keys(state.nodeStatusById).length > 0) {
      state.nodeStatusById = {};
    }
    if (Object.keys(state.nodeLiveActivity).length > 0) {
      state.nodeLiveActivity = {};
    }
    return;
  }
  const prev = state.nodeStatusById;
  const nextKeys = Object.keys(snapshot.nodes);
  let changed = nextKeys.length !== Object.keys(prev).length;
  if (!changed) {
    for (const key of nextKeys) {
      if (prev[key] !== snapshot.nodes[key].status) {
        changed = true;
        break;
      }
    }
  }
  if (changed) {
    const next: Record<string, NodeStatus> = {};
    for (const key of nextKeys) {
      next[key] = snapshot.nodes[key].status;
    }
    state.nodeStatusById = next;
  }
  // Clear live activity labels once a node leaves `running`
  for (const key of Object.keys(state.nodeLiveActivity)) {
    if (snapshot.nodes[key]?.status !== 'running') {
      delete state.nodeLiveActivity[key];
    }
  }
}

function loadEntryIntoStudio(state: WorkflowState, entry: WorkflowLibraryEntry) {
  const draft = normalizeDraft(entry.workflow, entry.name, entry.description);
  const { nodes, edges } = draftToReactFlow(draft);
  state.activeWorkflowId = entry.workflow_id;
  state.activeEntry = entry;
  state.draft = draft;
  state.nodes = nodes;
  state.edges = edges;
  state.graphStructureVersion += 1;
  state.dirty = false;
  state.selectedNodeId = nodes[0]?.id ?? null;
  state.selectedEdgeId = null;
  state.validation = null;
  state.issuesByNode = {};
  state.error = null;
  state.activeRunId = null;
  state.isExecuting = false;
  state.runSnapshot = null;
  state.nodeStatusById = {};
  state.nodeLiveActivity = {};
  state.nodeStreams = {};
  state.pendingToolApprovals = [];
}

function upsertLibraryEntry(library: WorkflowLibraryEntry[], entry: WorkflowLibraryEntry) {
  const idx = library.findIndex((item) => item.workflow_id === entry.workflow_id);
  if (idx >= 0) {
    library[idx] = entry;
  } else {
    library.unshift(entry);
  }
}

const workflowSlice = createSlice({
  name: 'workflow',
  initialState,
  reducers: {
    exitToHub(state) {
      state.activeWorkflowId = null;
      state.activeEntry = null;
      state.draft = null;
      state.nodes = [];
      state.edges = [];
      state.graphStructureVersion += 1;
      state.dirty = false;
      state.selectedNodeId = null;
      state.selectedEdgeId = null;
      state.validation = null;
      state.issuesByNode = {};
      state.nodeStatusById = {};
      state.nodeLiveActivity = {};
      state.statusBanner = null;
    },
    clearWorkflowError(state) {
      state.error = null;
      state.statusBanner = null;
    },
    setInspectorTab(state, action: PayloadAction<InspectorTab>) {
      state.inspectorTab = action.payload;
    },
    setSelectedNodeId(state, action: PayloadAction<string | null>) {
      state.selectedNodeId = action.payload;
      if (action.payload) {
        state.selectedEdgeId = null;
      }
    },
    setSelectedEdgeId(state, action: PayloadAction<string | null>) {
      state.selectedEdgeId = action.payload;
      if (action.payload) {
        state.selectedNodeId = null;
      }
    },
    updateDraftMeta(
      state,
      action: PayloadAction<
        Partial<
          Pick<WorkflowDraftSpec, 'name' | 'description' | 'trust_mode' | 'policy' | 'input_schema'>
        >
      >,
    ) {
      if (!state.draft) return;
      Object.assign(state.draft, action.payload);
      state.dirty = true;
    },
    applyCanvasNodes(
      state,
      action: PayloadAction<{ nodes: Node[]; markDirty: boolean; structural?: boolean }>,
    ) {
      state.nodes = action.payload.nodes;
      if (action.payload.structural) {
        state.graphStructureVersion += 1;
      }
      if (action.payload.markDirty) {
        state.dirty = true;
      }
    },
    applyCanvasEdges(
      state,
      action: PayloadAction<{ edges: Edge[]; markDirty: boolean; structural?: boolean }>,
    ) {
      state.edges = action.payload.edges;
      if (action.payload.structural ?? action.payload.markDirty) {
        state.graphStructureVersion += 1;
      }
      if (action.payload.markDirty) {
        state.dirty = true;
      }
    },
    addStudioStep(
      state,
      action: PayloadAction<{
        step: DraftStep;
        position?: { x: number; y: number };
        connectFrom?: string[];
        autoSelect?: boolean;
      }>,
    ) {
      const { step, position, connectFrom = [], autoSelect = true } = action.payload;
      const newEdges: Edge[] = [...state.edges];
      for (const sourceId of connectFrom) {
        const edgeId = `${sourceId}->${step.key}`;
        if (!newEdges.some((e) => e.id === edgeId)) {
          newEdges.push({
            id: edgeId,
            source: sourceId,
            target: step.key,
            animated: false,
          });
        }
      }
      const fallbackPos = (() => {
        if (position) return position;
        if (connectFrom.length > 0) {
          const parent = state.nodes.find((n) => n.id === connectFrom[0]);
          if (parent) {
            const siblings = state.edges.filter((e) => e.source === connectFrom[0]).length;
            return {
              x: parent.position.x + siblings * 300,
              y: parent.position.y + 180,
            };
          }
        }
        const lowestY = state.nodes.reduce((max, n) => Math.max(max, n.position.y), -180);
        return { x: 0, y: lowestY + 180 };
      })();

      const newNode: Node = {
        id: step.key,
        type: step.kind,
        position: fallbackPos,
        data: { step } as StudioNodeData,
      };
      state.nodes.push(newNode);
      state.edges = newEdges;
      state.graphStructureVersion += 1;
      state.dirty = true;
      if (autoSelect) {
        state.selectedNodeId = step.key;
        state.selectedEdgeId = null;
        state.inspectorTab = 'config';
      }
    },
    updateStudioStep(
      state,
      action: PayloadAction<{ prevKey: string; step: DraftStep }>,
    ) {
      const { prevKey, step } = action.payload;
      const node = state.nodes.find((n) => n.id === prevKey);
      if (!node) return;
      const keyChanged = prevKey !== step.key;
      if (keyChanged && state.nodes.some((n) => n.id === step.key)) {
        return;
      }
      node.id = step.key;
      node.type = step.kind;
      node.data = { ...(node.data as Record<string, unknown>), step };

      if (keyChanged) {
        state.edges = state.edges.map((edge) => {
          const source = edge.source === prevKey ? step.key : edge.source;
          const target = edge.target === prevKey ? step.key : edge.target;
          return { ...edge, id: `${source}->${target}`, source, target };
        });
        // Update router references and branch guards pointing to prevKey
        for (const other of state.nodes) {
          const otherStep = (other.data as StudioNodeData | undefined)?.step;
          if (!otherStep) continue;
          if (otherStep.when?.router === prevKey) {
            otherStep.when = { ...otherStep.when, router: step.key };
          }
          if (otherStep.when?.branch === prevKey) {
            otherStep.when = { ...otherStep.when, branch: step.key };
          }
          if (otherStep.kind === 'router' && otherStep.config) {
            const cfg = otherStep.config as {
              rules?: Array<{ targets?: string[] }>;
              default?: string[];
            };
            if (Array.isArray(cfg.rules)) {
              cfg.rules = cfg.rules.map((r) => ({
                ...r,
                targets: Array.isArray(r.targets)
                  ? r.targets.map((t) => (t === prevKey ? step.key : t))
                  : [],
              }));
            }
            if (Array.isArray(cfg.default)) {
              cfg.default = cfg.default.map((t) => (t === prevKey ? step.key : t));
            }
          }
        }
        if (state.selectedNodeId === prevKey) {
          state.selectedNodeId = step.key;
        }
      }
      state.graphStructureVersion += 1;
      state.dirty = true;
    },
    deleteStudioStep(state, action: PayloadAction<string>) {
      const key = action.payload;
      state.nodes = state.nodes.filter((n) => n.id !== key);
      state.edges = state.edges.filter((e) => e.source !== key && e.target !== key);
      if (state.selectedNodeId === key) {
        state.selectedNodeId = null;
      }
      state.graphStructureVersion += 1;
      state.dirty = true;
    },
    autoLayoutCanvas(state) {
      if (!state.draft) return;
      const synced = reactFlowToDraft(state.draft, state.nodes, state.edges);
      const positions = computeAutoLayout(synced.steps);
      state.nodes = state.nodes.map((node) => ({
        ...node,
        position: positions[node.id] ?? node.position,
      }));
      state.dirty = true;
    },
    workflowStateReceived(
      state,
      action: PayloadAction<{ snapshot: RunSnapshot; events: WorkflowEvent[] }>,
    ) {
      const { snapshot } = action.payload;
      if (!state.activeRunId || snapshot.run_id !== state.activeRunId) return;
      if (state.runSnapshot && snapshot.last_sequence < state.runSnapshot.last_sequence) {
        return;
      }
      state.runSnapshot = snapshot;
      syncNodeStatuses(state, snapshot);
      state.isExecuting = !TERMINAL_RUN_STATUSES.has(snapshot.status);
      if (!state.isExecuting) {
        state.pendingToolApprovals = state.pendingToolApprovals.filter(
          (a) => a.run_id !== snapshot.run_id,
        );
      }
    },
    workflowStreamBatchReceived(state, action: PayloadAction<WorkflowNodeStreamEvent[]>) {
      if (!state.activeRunId) return;
      for (const ev of action.payload) {
        if (ev.run_id !== state.activeRunId) continue;
        const list = state.nodeStreams[ev.node_key] ?? [];

        if (ev.kind === 'approval_required' && ev.prompt_id) {
          if (!state.pendingToolApprovals.some((a) => a.prompt_id === ev.prompt_id)) {
            state.pendingToolApprovals.push({
              run_id: ev.run_id,
              node_key: ev.node_key,
              prompt_id: ev.prompt_id,
              tool_name: ev.tool_name,
              tool_input: ev.metadata?.tool_input ?? {},
              danger_level: String(ev.metadata?.danger_level ?? 'moderate'),
              explanation: ev.content,
            });
          }
        }

        const nextActivity =
          ev.kind === 'tool_start'
            ? `⚙ ${ev.tool_name}`
            : ev.kind === 'thinking'
              ? 'Thinking…'
              : ev.kind === 'text'
                ? 'Streaming response…'
                : ev.kind === 'tool_end'
                  ? `✓ ${ev.tool_name}`
                  : ev.content;
        if (nextActivity && state.nodeLiveActivity[ev.node_key] !== nextActivity) {
          state.nodeLiveActivity[ev.node_key] = nextActivity;
        }

        const last = list[list.length - 1];
        if (
          last &&
          (ev.kind === 'thinking' || ev.kind === 'text') &&
          last.kind === ev.kind
        ) {
          last.content += ev.content;
        } else {
          list.push({
            id: `${ev.node_key}-${ev.attempt}-${list.length}-${Date.now()}`,
            kind: ev.kind,
            content: ev.content,
            tool_name: ev.tool_name || undefined,
            tool_call_id: ev.tool_call_id || undefined,
            is_error: ev.is_error || undefined,
            timestamp: Date.now(),
          });
          if (list.length > 200) {
            list.splice(0, list.length - 200);
          }
        }
        state.nodeStreams[ev.node_key] = list;
      }
    },
  },
  extraReducers: (builder) => {
    builder
      .addCase(fetchWorkflowLibrary.pending, (state) => {
        state.loadingLibrary = true;
        state.error = null;
      })
      .addCase(fetchWorkflowLibrary.fulfilled, (state, action) => {
        state.loadingLibrary = false;
        state.library = action.payload;
      })
      .addCase(fetchWorkflowLibrary.rejected, (state, action) => {
        state.loadingLibrary = false;
        state.error = action.error.message ?? 'Failed to load workflows';
      })
      .addCase(openStudioWorkflow.fulfilled, (state, action) => {
        upsertLibraryEntry(state.library, action.payload);
        loadEntryIntoStudio(state, action.payload);
      })
      .addCase(openStudioWorkflow.rejected, (state, action) => {
        state.error = action.error.message ?? 'Failed to open workflow';
      })
      .addCase(createStudioWorkflow.fulfilled, (state, action) => {
        upsertLibraryEntry(state.library, action.payload);
        loadEntryIntoStudio(state, action.payload);
        state.statusBanner = { kind: 'success', message: `Created "${action.payload.name}"` };
      })
      .addCase(createStudioWorkflow.rejected, (state, action) => {
        state.error = action.error.message ?? 'Failed to create workflow';
      })
      .addCase(saveStudioWorkflow.pending, (state) => {
        state.saving = true;
        state.error = null;
      })
      .addCase(saveStudioWorkflow.fulfilled, (state, action) => {
        state.saving = false;
        upsertLibraryEntry(state.library, action.payload);
        state.activeEntry = action.payload;
        if (action.payload.workflow) {
          state.draft = normalizeDraft(
            action.payload.workflow,
            action.payload.name,
            action.payload.description,
          );
        }
        state.dirty = false;
        state.statusBanner = {
          kind: 'success',
          message:
            action.payload.draft_status === 'incomplete'
              ? 'Draft saved (incomplete — fix validation issues before running)'
              : 'Draft saved',
        };
      })
      .addCase(saveStudioWorkflow.rejected, (state, action) => {
        state.saving = false;
        state.error = action.error.message ?? 'Failed to save workflow';
      })
      .addCase(renameStudioWorkflow.fulfilled, (state, action) => {
        upsertLibraryEntry(state.library, action.payload);
        if (state.activeWorkflowId === action.payload.workflow_id) {
          state.activeEntry = action.payload;
          if (state.draft) {
            state.draft.name = action.payload.name;
            state.draft.description = action.payload.description;
          }
        }
      })
      .addCase(duplicateStudioWorkflow.fulfilled, (state, action) => {
        upsertLibraryEntry(state.library, action.payload);
        state.statusBanner = {
          kind: 'success',
          message: `Duplicated as "${action.payload.name}"`,
        };
      })
      .addCase(deleteStudioWorkflow.fulfilled, (state, action) => {
        state.library = state.library.filter((e) => e.workflow_id !== action.payload);
        if (state.activeWorkflowId === action.payload) {
          state.activeWorkflowId = null;
          state.activeEntry = null;
          state.draft = null;
          state.nodes = [];
          state.edges = [];
          state.dirty = false;
        }
      })
      .addCase(deleteStudioWorkflow.rejected, (state, action) => {
        state.error = action.error.message ?? 'Failed to delete workflow';
      })
      .addCase(validateStudioWorkflow.fulfilled, (state, action) => {
        state.validation = action.payload;
        const grouped: Record<string, ValidationIssue[]> = {};
        for (const issue of action.payload.issues) {
          for (const nid of issue.node_ids) {
            (grouped[nid] ??= []).push(issue);
          }
        }
        state.issuesByNode = grouped;
        const errors = action.payload.issues.filter((i) => i.severity === 'error');
        const warnings = action.payload.issues.filter((i) => i.severity === 'warning');
        if (action.payload.valid) {
          state.statusBanner = {
            kind: 'success',
            message:
              warnings.length > 0
                ? `Valid (${warnings.length} warning${warnings.length > 1 ? 's' : ''})`
                : 'Workflow is valid and ready to run',
          };
        } else {
          state.statusBanner = {
            kind: 'error',
            message: `${errors.length} validation error${errors.length > 1 ? 's' : ''}: ${errors[0]?.message ?? ''}`,
          };
        }
      })
      .addCase(publishStudioWorkflow.pending, (state) => {
        state.publishing = true;
        state.error = null;
      })
      .addCase(publishStudioWorkflow.fulfilled, (state, action) => {
        state.publishing = false;
        upsertLibraryEntry(state.library, action.payload.entry);
        if (state.activeWorkflowId === action.payload.entry.workflow_id) {
          state.activeEntry = action.payload.entry;
        }
        state.revisions.unshift(action.payload.receipt);
        state.statusBanner = {
          kind: 'success',
          message: `Published r${action.payload.receipt.revision_number} for @workflow chat reuse`,
        };
      })
      .addCase(publishStudioWorkflow.rejected, (state, action) => {
        state.publishing = false;
        state.error = action.error.message ?? 'Publish failed';
      })
      .addCase(runStudioWorkflow.pending, (state) => {
        state.isExecuting = true;
        state.error = null;
        state.nodeStreams = {};
        state.nodeLiveActivity = {};
        state.pendingToolApprovals = [];
        state.inspectorTab = 'run';
      })
      .addCase(runStudioWorkflow.fulfilled, (state, action) => {
        state.activeRunId = action.payload.runId;
        state.runSnapshot = action.payload.observation.snapshot;
        syncNodeStatuses(state, action.payload.observation.snapshot);
        state.isExecuting = !TERMINAL_RUN_STATUSES.has(
          action.payload.observation.snapshot.status,
        );
      })
      .addCase(runStudioWorkflow.rejected, (state, action) => {
        state.isExecuting = false;
        state.error = action.error.message ?? 'Failed to start workflow run';
      })
      .addCase(cancelWorkflowRun.fulfilled, (state) => {
        state.isExecuting = false;
        state.nodeLiveActivity = {};
        if (state.runSnapshot) {
          state.runSnapshot.status = 'cancelled';
        }
      })
      .addCase(sendWorkflowSignal.fulfilled, (state, action) => {
        if (action.payload.snapshot.run_id === state.activeRunId) {
          state.runSnapshot = action.payload.snapshot;
          syncNodeStatuses(state, action.payload.snapshot);
          state.isExecuting = !TERMINAL_RUN_STATUSES.has(action.payload.snapshot.status);
        }
      })
      .addCase(resolveWorkflowToolApproval.fulfilled, (state, action) => {
        state.pendingToolApprovals = state.pendingToolApprovals.filter(
          (item) => item.prompt_id !== action.payload,
        );
      })
      .addCase(hydrateWorkflowRun.fulfilled, (state, action) => {
        state.activeRunId = action.payload.snapshot.run_id;
        state.runSnapshot = action.payload.snapshot;
        syncNodeStatuses(state, action.payload.snapshot);
        state.isExecuting = !TERMINAL_RUN_STATUSES.has(action.payload.snapshot.status);
        state.nodeStreams = {};
        state.nodeLiveActivity = {};
        state.pendingToolApprovals = [];
        state.inspectorTab = 'run';
      })
      .addCase(fetchWorkflowHistory.fulfilled, (state, action) => {
        state.runs = action.payload.runs;
        state.revisions = action.payload.revisions;
      });
  },
});

export const {
  exitToHub,
  clearWorkflowError,
  setInspectorTab,
  setSelectedNodeId,
  setSelectedEdgeId,
  updateDraftMeta,
  applyCanvasNodes,
  applyCanvasEdges,
  addStudioStep,
  updateStudioStep,
  deleteStudioStep,
  autoLayoutCanvas,
  workflowStateReceived,
  workflowStreamBatchReceived,
} = workflowSlice.actions;

export default workflowSlice.reducer;
