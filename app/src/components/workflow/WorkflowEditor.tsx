import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useStore } from 'react-redux';
import {
  addEdge,
  applyEdgeChanges,
  applyNodeChanges,
  ReactFlowProvider,
  type Connection,
  type Edge,
  type EdgeChange,
  type Node,
  type NodeChange,
} from '@xyflow/react';
import '@xyflow/react/dist/style.css';
import SettingsIcon from 'lucide-react/dist/esm/icons/sliders-horizontal.mjs';
import PlayIcon from 'lucide-react/dist/esm/icons/play.mjs';
import HistoryIcon from 'lucide-react/dist/esm/icons/history.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import type { RootState } from '../../store';
import { useAppDispatch, useAppSelector } from '../../hooks/useAppDispatch';
import { fetchAgents } from '../../features/agents/agentSlice';
import type { AgentDef } from '../../features/agents/types';
import {
  addStudioStep,
  applyCanvasEdges,
  applyCanvasNodes,
  autoLayoutCanvas,
  cancelWorkflowRun,
  clearWorkflowError,
  createStudioWorkflow,
  deleteStudioStep,
  deleteStudioWorkflow,
  duplicateStudioWorkflow,
  exitToHub,
  fetchWorkflowHistory,
  fetchWorkflowLibrary,
  hydrateWorkflowRun,
  openStudioWorkflow,
  publishStudioWorkflow,
  resolveWorkflowToolApproval,
  runStudioWorkflow,
  saveStudioWorkflow,
  sendWorkflowSignal,
  setInspectorTab,
  setSelectedNodeId,
  updateDraftMeta,
  updateStudioStep,
  validateStudioWorkflow,
  workflowStateReceived,
  type InspectorTab,
} from '../../features/workflow/workflowSlice';
import { workflowStreamStore } from '../../features/workflow/workflowStreamStore';
import {
  reactFlowToDraft,
  type StudioNodeData,
} from '../../features/workflow/converters';
import {
  createBlankDraft,
  createDefaultStep,
} from '../../features/workflow/templates';
import { useWorkflowEventListener } from '../../features/workflow/useWorkflowEventListener';
import type {
  DraftStep,
  DraftStepKind,
  RunObservation,
  WorkflowDraftSpec,
  WorkflowLibraryEntry,
  WorkflowTemplate,
} from '../../features/workflow/types';
import { StudioCanvasActionsContext } from './nodes';
import { WorkflowHub } from './WorkflowHub';
import { WorkflowToolbar } from './WorkflowToolbar';
import { BlockPalette } from './BlockPalette';
import { WorkflowCanvas } from './WorkflowCanvas';
import { StepConfigPanel } from './StepConfigPanel';
import { TestRunSandbox } from './TestRunSandbox';
import { RunHistoryPanel } from './RunHistoryPanel';
import './WorkflowStudio.css';

interface WorkflowEditorProps {
  onContinueInChat?: (entry: WorkflowLibraryEntry) => void;
}

const INSPECTOR_TABS: Array<{
  id: InspectorTab;
  label: string;
  Icon: typeof SettingsIcon;
}> = [
  { id: 'config', label: 'Config', Icon: SettingsIcon },
  { id: 'run', label: 'Test & Run', Icon: PlayIcon },
  { id: 'history', label: 'History', Icon: HistoryIcon },
];

/**
 * Tiny isolated subscriber for the "Test & Run" tab approval badge.
 * Returns a primitive count so WorkflowEditor never subscribes to runSnapshot or pendingToolApprovals.
 */
const RunTabApprovalBadge = memo(function RunTabApprovalBadge() {
  const count = useAppSelector((s) => {
    let waiting = 0;
    const statuses = s.workflow.nodeStatusById;
    for (const key in statuses) {
      if (statuses[key] === 'waiting') waiting += 1;
    }
    return s.workflow.pendingToolApprovals.length + waiting;
  });
  if (count <= 0) return null;
  return <span className="wf-badge draft">{count}</span>;
});

/**
 * Isolated canvas wrapper that subscribes to nodes, edges, and nodeStatusById.
 * - Passes `nodes` directly without cloning `node.data` (zero node re-renders on streaming!)
 * - Computes `displayEdges` in O(N + E) keyed on `graphStructureVersion` + `nodeStatusById`
 *   (zero edge recalculations during 60fps node dragging!).
 */
const ConnectedWorkflowCanvas = memo(function ConnectedWorkflowCanvas({
  onNodesChange,
  onEdgesChange,
  onConnect,
  onNodeClick,
  onPaneClick,
  onDropBlock,
  onQuickAddFirst,
  onQuickAddNext,
  onQuickAddParallel,
}: {
  onNodesChange: (changes: NodeChange[], latestNodes?: Node[]) => void;
  onEdgesChange: (changes: EdgeChange[]) => void;
  onConnect: (params: Connection) => void;
  onNodeClick: (_: unknown, node: Node) => void;
  onPaneClick: () => void;
  onDropBlock: (
    payload: { kind: DraftStepKind; agentId?: string },
    position: { x: number; y: number },
  ) => void;
  onQuickAddFirst: () => void;
  onQuickAddNext: (sourceKey: string) => void;
  onQuickAddParallel: (sourceKey: string) => void;
}) {
  const store = useStore<RootState>();
  const nodes = useAppSelector((s) => s.workflow.nodes);
  const edges = useAppSelector((s) => s.workflow.edges);
  const topologyVersion = useAppSelector((s) => s.workflow.topologyVersion);
  const nodeStatusById = useAppSelector((s) => s.workflow.nodeStatusById);

  const canvasActions = useMemo(
    () => ({ onQuickAddNext, onQuickAddParallel }),
    [onQuickAddNext, onQuickAddParallel],
  );

  // Recomputed ONLY on topology edits (add/delete/rename/kind), never on drag frames or prompt typing!
  const routerNodeIds = useMemo(() => {
    const ids = new Set<string>();
    const currentNodes = store.getState().workflow.nodes;
    for (const n of currentNodes) {
      if ((n.data as StudioNodeData | undefined)?.step?.kind === 'router') {
        ids.add(n.id);
      }
    }
    return ids;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [topologyVersion, store]);

  const displayEdges: Edge[] = useMemo(() => {
    return edges.map((edge) => {
      const isRouterEdge = routerNodeIds.has(edge.source);
      const targetStatus = nodeStatusById[edge.target];
      const sourceStatus = nodeStatusById[edge.source];
      const isRunningEdge = sourceStatus === 'succeeded' && targetStatus === 'running';
      const isSkippedEdge = targetStatus === 'skipped';
      return {
        ...edge,
        animated: isRunningEdge,
        style: {
          stroke: isRunningEdge
            ? 'var(--warning)'
            : isSkippedEdge
              ? 'var(--border-default)'
              : isRouterEdge
                ? 'var(--warning)'
                : 'var(--border-strong)',
          strokeWidth: isRunningEdge ? 2.5 : 1.75,
          strokeDasharray: isRouterEdge || isSkippedEdge ? '5 4' : undefined,
          opacity: isSkippedEdge ? 0.45 : 1,
        },
      };
    });
  }, [edges, nodeStatusById, routerNodeIds]);

  return (
    <StudioCanvasActionsContext.Provider value={canvasActions}>
      <WorkflowCanvas
        nodes={nodes}
        edges={displayEdges}
        onNodesChange={onNodesChange}
        onEdgesChange={onEdgesChange}
        onConnect={onConnect}
        onNodeClick={onNodeClick}
        onPaneClick={onPaneClick}
        onDropBlock={onDropBlock}
        onQuickAddFirst={onQuickAddFirst}
      />
    </StudioCanvasActionsContext.Provider>
  );
});

/**
 * Isolated Config inspector panel that only recomputes `allSteps` when
 * `graphStructureVersion` changes — zero work during 60fps drags or streaming.
 */
const ConnectedStepConfigPanel = memo(function ConnectedStepConfigPanel({
  entry,
  draft,
  agents,
  isExecuting,
  onUpdateStep,
  onDeleteStep,
  onUpdateDraftMeta,
  onContinueInChat,
  onRequestDeleteWorkflow,
}: {
  entry: WorkflowLibraryEntry;
  draft: WorkflowDraftSpec;
  agents: AgentDef[];
  isExecuting: boolean;
  onUpdateStep: (prevKey: string, nextStep: DraftStep) => void;
  onDeleteStep: (key: string) => void;
  onUpdateDraftMeta: (
    updates: Partial<Pick<WorkflowDraftSpec, 'name' | 'description' | 'trust_mode' | 'policy'>>,
  ) => void;
  onContinueInChat?: (entry: WorkflowLibraryEntry) => void;
  onRequestDeleteWorkflow: () => void;
}) {
  const store = useStore<RootState>();
  const graphStructureVersion = useAppSelector((s) => s.workflow.graphStructureVersion);
  const selectedNodeId = useAppSelector((s) => s.workflow.selectedNodeId);
  const edges = useAppSelector((s) => s.workflow.edges);

  const allSteps: DraftStep[] = useMemo(() => {
    const state = store.getState().workflow;
    return reactFlowToDraft(draft, state.nodes, state.edges).steps;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft, graphStructureVersion, store]);

  const selectedStep: DraftStep | null = useMemo(() => {
    if (!selectedNodeId) return null;
    const found = store.getState().workflow.nodes.find((n) => n.id === selectedNodeId);
    return (found?.data as StudioNodeData | undefined)?.step ?? null;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedNodeId, graphStructureVersion, store]);

  return (
    <StepConfigPanel
      entry={entry}
      draft={draft}
      allSteps={allSteps}
      edges={edges}
      selectedStep={selectedStep}
      agents={agents}
      isExecuting={isExecuting}
      onUpdateStep={onUpdateStep}
      onDeleteStep={onDeleteStep}
      onUpdateDraftMeta={onUpdateDraftMeta}
      onContinueInChat={onContinueInChat}
      onRequestDeleteWorkflow={onRequestDeleteWorkflow}
    />
  );
});

const ConnectedTestRunSandbox = memo(function ConnectedTestRunSandbox({
  draft,
  isActive,
  onSelectNode,
  projects,
  selectedProjectId,
  onChangeProjectId,
  testPrompt,
  onChangeTestPrompt,
  onRun,
  onStop,
  onSendApproval,
  onResolveToolApproval,
}: {
  draft: WorkflowDraftSpec;
  isActive: boolean;
  onSelectNode: (key: string) => void;
  projects: Array<{ id: string; name: string; path: string }>;
  selectedProjectId: string;
  onChangeProjectId: (projectId: string) => void;
  testPrompt: string;
  onChangeTestPrompt: (value: string) => void;
  onRun: () => void;
  onStop: () => void;
  onSendApproval: (
    runId: string,
    signalName: string,
    approved: boolean,
    feedback: string,
  ) => void;
  onResolveToolApproval: (
    promptId: string,
    choice: 'allow_once' | 'allow_session' | 'deny',
  ) => void;
}) {
  const store = useStore<RootState>();
  const graphStructureVersion = useAppSelector((s) => s.workflow.graphStructureVersion);

  const allSteps: DraftStep[] = useMemo(() => {
    const state = store.getState().workflow;
    return reactFlowToDraft(draft, state.nodes, state.edges).steps;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft, graphStructureVersion, store]);

  return (
    <TestRunSandbox
      steps={allSteps}
      isActive={isActive}
      onSelectNode={onSelectNode}
      projects={projects}
      selectedProjectId={selectedProjectId}
      onChangeProjectId={onChangeProjectId}
      testPrompt={testPrompt}
      onChangeTestPrompt={onChangeTestPrompt}
      onRun={onRun}
      onStop={onStop}
      onSendApproval={onSendApproval}
      onResolveToolApproval={onResolveToolApproval}
    />
  );
});

export function WorkflowEditor({ onContinueInChat }: WorkflowEditorProps) {
  useWorkflowEventListener();

  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  const library = useAppSelector((s) => s.workflow.library);
  const loadingLibrary = useAppSelector((s) => s.workflow.loadingLibrary);
  const saving = useAppSelector((s) => s.workflow.saving);
  const publishing = useAppSelector((s) => s.workflow.publishing);
  const error = useAppSelector((s) => s.workflow.error);
  const statusBanner = useAppSelector((s) => s.workflow.statusBanner);

  const activeWorkflowId = useAppSelector((s) => s.workflow.activeWorkflowId);
  const activeEntry = useAppSelector((s) => s.workflow.activeEntry);
  const draft = useAppSelector((s) => s.workflow.draft);
  const dirty = useAppSelector((s) => s.workflow.dirty);
  const inspectorTab = useAppSelector((s) => s.workflow.inspectorTab);
  const isExecuting = useAppSelector((s) => s.workflow.isExecuting);

  const agents = useAppSelector((s) => s.agents.agents);
  const activeProjectId = useAppSelector((s) => s.project.activeProjectId);
  const projects = useAppSelector((s) => s.project.projects);

  const [showPalette, setShowPalette] = useState(true);
  const [testPromptsByWorkflow, setTestPromptsByWorkflow] = useState<Record<string, string>>({});
  const testPromptsByWorkflowRef = useRef(testPromptsByWorkflow);
  testPromptsByWorkflowRef.current = testPromptsByWorkflow;
  const [runProjectId, setRunProjectId] = useState<string>(activeProjectId ?? '');
  const [pendingDelete, setPendingDelete] = useState<WorkflowLibraryEntry | null>(null);
  const deleteDialogRef = useRef<HTMLDialogElement>(null);
  const deleteTitleId = useId();
  const tabIdPrefix = useId();

  const activeWorkspace = useMemo(
    () => projects.find((p) => p.id === activeProjectId)?.path ?? null,
    [projects, activeProjectId],
  );

  useEffect(() => {
    if (activeProjectId && !runProjectId) {
      setRunProjectId(activeProjectId);
    }
  }, [activeProjectId, runProjectId]);

  useEffect(() => {
    void dispatch(fetchAgents());
    // Re-sync active run snapshot if user navigated away from Workflows while executing and returned.
    const wf = store.getState().workflow;
    if (wf.activeRunId && wf.isExecuting) {
      let active = true;
      void invoke<RunObservation>('observe_workflow_run', {
        runId: wf.activeRunId,
        afterSequence: null,
      })
        .then((obs) => {
          if (active && obs?.snapshot) {
            dispatch(workflowStateReceived({ snapshot: obs.snapshot }));
          }
        })
        .catch(() => {});
      return () => {
        active = false;
      };
    }
  }, [dispatch, store]);

  useEffect(() => {
    void dispatch(
      fetchWorkflowLibrary({
        projectId: activeProjectId,
        workspace: activeWorkspace,
      }),
    );
  }, [dispatch, activeProjectId, activeWorkspace]);

  useEffect(() => {
    if (activeWorkflowId) {
      void dispatch(fetchWorkflowHistory(activeWorkflowId));
    }
  }, [dispatch, activeWorkflowId, isExecuting]);

  // Open/close native <dialog> for delete confirmation cleanly
  useEffect(() => {
    const dialog = deleteDialogRef.current;
    if (!dialog) return;
    if (pendingDelete && !dialog.open) {
      dialog.showModal();
    } else if (!pendingDelete && dialog.open) {
      dialog.close();
    }
  }, [pendingDelete]);

  // Compute canonical current draft from live ReactFlow nodes & edges
  const buildCurrentDraft = useCallback(() => {
    const state = store.getState().workflow;
    if (!state.draft) return null;
    return reactFlowToDraft(state.draft, state.nodes, state.edges);
  }, [store]);

  // ── Canvas Interaction Handlers (NO ghost dirty on dimensions/select!) ──
  const handleNodesChange = useCallback(
    (changes: NodeChange[], latestNodes?: Node[]) => {
      const next = latestNodes ?? applyNodeChanges(changes, store.getState().workflow.nodes);
      const structural = changes.some((c) => c.type === 'remove' || c.type === 'add');
      const moved = changes.some((c) => c.type === 'position' && c.dragging === false);
      dispatch(
        applyCanvasNodes({
          nodes: next,
          markDirty: structural || moved,
          structural,
        }),
      );
    },
    [dispatch, store],
  );

  const handleEdgesChange = useCallback(
    (changes: EdgeChange[]) => {
      const current = store.getState().workflow.edges;
      const next = applyEdgeChanges(changes, current);
      const structural = changes.some((c) => c.type === 'remove' || c.type === 'add');
      dispatch(applyCanvasEdges({ edges: next, markDirty: structural, structural }));
    },
    [dispatch, store],
  );

  const handleConnect = useCallback(
    (params: Connection) => {
      if (!params.source || !params.target || params.source === params.target) return;
      const current = store.getState().workflow.edges;
      const next = addEdge(
        {
          ...params,
          id: `${params.source}->${params.target}`,
          animated: false,
        },
        current,
      );
      dispatch(applyCanvasEdges({ edges: next, markDirty: true, structural: true }));
    },
    [dispatch, store],
  );

  // Clicking a node ONLY selects it (never pops a full-screen overlay!).
  const handleNodeClick = useCallback(
    (_: unknown, node: Node) => {
      dispatch(setSelectedNodeId(node.id));
    },
    [dispatch],
  );

  const handlePaneClick = useCallback(() => {
    dispatch(setSelectedNodeId(null));
  }, [dispatch]);

  const getExistingKeys = useCallback(
    () => new Set(store.getState().workflow.nodes.map((n) => n.id)),
    [store],
  );

  const handleQuickAddKind = useCallback(
    (kind: DraftStepKind) => {
      const state = store.getState().workflow;
      const existing = getExistingKeys();
      const parentId =
        state.selectedNodeId ?? state.nodes[state.nodes.length - 1]?.id ?? null;
      const step = createDefaultStep(kind, existing, {
        after: parentId ? [parentId] : [],
      });
      dispatch(
        addStudioStep({
          step,
          connectFrom: parentId ? [parentId] : [],
        }),
      );
    },
    [dispatch, getExistingKeys, store],
  );

  const handleQuickAddAgent = useCallback(
    (agent: AgentDef) => {
      const state = store.getState().workflow;
      const existing = getExistingKeys();
      const parentId =
        state.selectedNodeId ?? state.nodes[state.nodes.length - 1]?.id ?? null;
      const step = createDefaultStep('agent', existing, {
        savedAgent: agent,
        after: parentId ? [parentId] : [],
      });
      dispatch(
        addStudioStep({
          step,
          connectFrom: parentId ? [parentId] : [],
        }),
      );
    },
    [dispatch, getExistingKeys, store],
  );

  const handleQuickAddNextFromNode = useCallback(
    (sourceKey: string) => {
      const existing = getExistingKeys();
      const step = createDefaultStep('agent', existing, {
        after: [sourceKey],
      });
      dispatch(addStudioStep({ step, connectFrom: [sourceKey] }));
    },
    [dispatch, getExistingKeys],
  );

  const handleQuickAddParallelFromNode = useCallback(
    (siblingKey: string) => {
      const state = store.getState().workflow;
      const existing = getExistingKeys();
      const sibling = state.nodes.find((n) => n.id === siblingKey);
      const parentEdges = state.edges
        .filter((e) => e.target === siblingKey)
        .map((e) => e.source);
      const step = createDefaultStep('agent', existing, {
        label: 'Parallel Agent',
        after: parentEdges,
      });
      const position = sibling
        ? { x: sibling.position.x + 310, y: sibling.position.y }
        : undefined;
      dispatch(
        addStudioStep({
          step,
          position,
          connectFrom: parentEdges,
        }),
      );
    },
    [dispatch, getExistingKeys, store],
  );

  const handleDropBlock = useCallback(
    (
      payload: { kind: DraftStepKind; agentId?: string },
      position: { x: number; y: number },
    ) => {
      const existing = getExistingKeys();
      const savedAgent = payload.agentId
        ? store.getState().agents.agents.find((a) => a.id === payload.agentId)
        : undefined;
      const step = createDefaultStep(payload.kind, existing, { savedAgent });
      dispatch(addStudioStep({ step, position }));
    },
    [dispatch, getExistingKeys, store],
  );

  // ── Lifecycle Actions ────────────────────────────────────────────
  const handleSave = useCallback(async () => {
    if (!activeWorkflowId) return null;
    const synced = buildCurrentDraft();
    if (!synced) return null;
    return dispatch(
      saveStudioWorkflow({
        workflowId: activeWorkflowId,
        draft: synced,
      }),
    ).unwrap();
  }, [activeWorkflowId, buildCurrentDraft, dispatch]);

  const handleValidate = useCallback(async () => {
    const synced = buildCurrentDraft();
    if (!synced) return null;
    return dispatch(validateStudioWorkflow(synced)).unwrap();
  }, [buildCurrentDraft, dispatch]);

  const handlePublish = useCallback(async () => {
    if (!activeWorkflowId) return;
    const synced = buildCurrentDraft();
    if (!synced) return;
    try {
      const validationResult = await dispatch(validateStudioWorkflow(synced)).unwrap();
      if (!validationResult.valid) return;
      const saved = await dispatch(
        saveStudioWorkflow({
          workflowId: activeWorkflowId,
          draft: synced,
        }),
      ).unwrap();
      await dispatch(
        publishStudioWorkflow({
          workflowId: saved.workflow_id,
          draftId: saved.draft_id,
          expectedVersion: saved.draft_version,
        }),
      ).unwrap();
    } catch {
      // Slice rejected handlers already populate status/error banners.
    }
  }, [activeWorkflowId, buildCurrentDraft, dispatch]);

  const currentTestPrompt = activeWorkflowId
    ? testPromptsByWorkflow[activeWorkflowId] ?? ''
    : '';

  const handleRun = useCallback(async () => {
    if (!activeWorkflowId) return;
    const synced = buildCurrentDraft();
    if (!synced) return;

    try {
      // Validate & auto-save before running so history & definitions stay consistent
      const validationResult = await dispatch(validateStudioWorkflow(synced)).unwrap();
      if (!validationResult.valid) return;

      if (store.getState().workflow.dirty) {
        await dispatch(
          saveStudioWorkflow({
            workflowId: activeWorkflowId,
            draft: synced,
          }),
        ).unwrap();
      }
    } catch {
      return;
    }

    const promptText =
      (testPromptsByWorkflowRef.current[activeWorkflowId] ?? '').trim() ||
      'Execute this workflow and produce a concise result.';

    // Allow users to enter raw JSON object OR plain natural-language text
    let inputPayload: unknown = { task: promptText };
    if (promptText.startsWith('{') && promptText.endsWith('}')) {
      try {
        inputPayload = JSON.parse(promptText);
      } catch {
        inputPayload = { task: promptText };
      }
    }

    const selectedProject = store.getState().project.projects.find((p) => p.id === runProjectId);

    void dispatch(
      runStudioWorkflow({
        workflowId: activeWorkflowId,
        draft: synced,
        input: inputPayload,
        sessionId: store.getState().project.activeSessionId,
        projectId: selectedProject?.id ?? null,
        workspace: selectedProject?.path ?? null,
      }),
    );
  }, [
    activeWorkflowId,
    buildCurrentDraft,
    dispatch,
    runProjectId,
    store,
  ]);

  const handleStop = useCallback(() => {
    const runId = store.getState().workflow.activeRunId;
    if (runId) {
      void dispatch(cancelWorkflowRun(runId));
    }
  }, [dispatch, store]);

  const handleQuickAddFirst = useCallback(
    () => handleQuickAddKind('agent'),
    [handleQuickAddKind],
  );

  const handleTogglePalette = useCallback(() => setShowPalette((v) => !v), []);
  const handleBackToHub = useCallback(() => {
    workflowStreamStore.clear();
    dispatch(exitToHub());
  }, [dispatch]);
  const handleAutoLayout = useCallback(() => dispatch(autoLayoutCanvas()), [dispatch]);
  const handleNameChange = useCallback(
    (name: string) => dispatch(updateDraftMeta({ name })),
    [dispatch],
  );
  const handleToolbarValidate = useCallback(() => void handleValidate(), [handleValidate]);
  const handleToolbarSave = useCallback(() => void handleSave(), [handleSave]);
  const handleToolbarPublish = useCallback(() => void handlePublish(), [handlePublish]);
  const handleToolbarRun = useCallback(() => {
    dispatch(setInspectorTab('run'));
    void handleRun();
  }, [dispatch, handleRun]);
  const handleSandboxRun = useCallback(() => void handleRun(), [handleRun]);
  const handleSelectNode = useCallback(
    (key: string) => dispatch(setSelectedNodeId(key)),
    [dispatch],
  );
  const handleUpdateStep = useCallback(
    (prevKey: string, nextStep: DraftStep) =>
      dispatch(updateStudioStep({ prevKey, step: nextStep })),
    [dispatch],
  );
  const handleDeleteStep = useCallback(
    (key: string) => dispatch(deleteStudioStep(key)),
    [dispatch],
  );
  const handleUpdateDraftMeta = useCallback(
    (
      updates: Partial<
        Pick<WorkflowDraftSpec, 'name' | 'description' | 'trust_mode' | 'policy'>
      >,
    ) => dispatch(updateDraftMeta(updates)),
    [dispatch],
  );
  const handleRequestDeleteActive = useCallback(() => {
    if (activeEntry) setPendingDelete(activeEntry);
  }, [activeEntry]);
  const handleChangeTestPrompt = useCallback(
    (val: string) => {
      if (!activeWorkflowId) return;
      setTestPromptsByWorkflow((prev) => ({
        ...prev,
        [activeWorkflowId]: val,
      }));
    },
    [activeWorkflowId],
  );
  const handleSendApproval = useCallback(
    (runId: string, signalName: string, approved: boolean, feedback: string) => {
      void dispatch(
        sendWorkflowSignal({
          runId,
          signalName,
          payload: { approved, feedback },
        }),
      );
    },
    [dispatch],
  );
  const handleResolveToolApproval = useCallback(
    (promptId: string, choice: 'allow_once' | 'allow_session' | 'deny') => {
      void dispatch(resolveWorkflowToolApproval({ promptId, choice }));
    },
    [dispatch],
  );
  const handleRefreshHistory = useCallback(() => {
    if (activeWorkflowId) void dispatch(fetchWorkflowHistory(activeWorkflowId));
  }, [activeWorkflowId, dispatch]);
  const handleSelectRun = useCallback(
    (runId: string) => void dispatch(hydrateWorkflowRun(runId)),
    [dispatch],
  );

  const handleCreateBlank = useCallback(() => {
    void dispatch(
      createStudioWorkflow({
        draft: createBlankDraft(),
        projectId: activeProjectId,
        workspace: activeWorkspace,
      }),
    );
  }, [activeProjectId, activeWorkspace, dispatch]);

  const handleCreateFromTemplate = useCallback(
    (tpl: WorkflowTemplate) => {
      void dispatch(
        createStudioWorkflow({
          draft: structuredClone(tpl.draft),
          projectId: activeProjectId,
          workspace: activeWorkspace,
        }),
      );
    },
    [activeProjectId, activeWorkspace, dispatch],
  );

  const handleOpenWorkflow = useCallback(
    (id: string) => {
      void dispatch(openStudioWorkflow(id));
    },
    [dispatch],
  );

  const handleDuplicateWorkflow = useCallback(
    (entry: WorkflowLibraryEntry) => {
      void dispatch(
        duplicateStudioWorkflow({
          workflowId: entry.workflow_id,
          projectId: activeProjectId,
          workspace: activeWorkspace,
        }),
      );
    },
    [activeProjectId, activeWorkspace, dispatch],
  );

  const handleConfirmDelete = async () => {
    if (!pendingDelete) return;
    const target = pendingDelete;
    setPendingDelete(null);
    await dispatch(
      deleteStudioWorkflow({
        workflowId: target.workflow_id,
        expectedVersion: target.draft_version,
      }),
    );
  };

  // Keyboard navigation for Inspector tablist
  const handleTabKeyDown = (e: React.KeyboardEvent, idx: number) => {
    if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
      e.preventDefault();
      const nextIdx =
        (idx + (e.key === 'ArrowRight' ? 1 : -1) + INSPECTOR_TABS.length) %
        INSPECTOR_TABS.length;
      const nextTab = INSPECTOR_TABS[nextIdx];
      dispatch(setInspectorTab(nextTab.id));
      document.getElementById(`${tabIdPrefix}-tab-${nextTab.id}`)?.focus();
    }
  };

  return (
    <div className="wf-root">
      {/* ── Hub View vs Three-Pane Studio ── */}
      {!activeWorkflowId || !draft || !activeEntry ? (
        <>
          {error && (
            <div className="wf-status-bar error" role="alert">
              <span>{error}</span>
              <button
                type="button"
                className="wf-icon-btn"
                aria-label="Dismiss error"
                onClick={() => dispatch(clearWorkflowError())}
              >
                <XIcon size={13} aria-hidden="true" />
              </button>
            </div>
          )}
          <WorkflowHub
            entries={library}
            loading={loadingLibrary}
            onCreateBlank={handleCreateBlank}
            onCreateFromTemplate={handleCreateFromTemplate}
            onOpenWorkflow={handleOpenWorkflow}
            onDuplicateWorkflow={handleDuplicateWorkflow}
            onRequestDelete={setPendingDelete}
          />
        </>
      ) : (
        <>
          <WorkflowToolbar
            name={draft.name}
            onNameChange={handleNameChange}
            dirty={dirty}
            saving={saving}
            publishing={publishing}
            isExecuting={isExecuting}
            latestRevision={activeEntry.latest_revision}
            draftStatus={activeEntry.draft_status}
            showPalette={showPalette}
            onTogglePalette={handleTogglePalette}
            onBackToHub={handleBackToHub}
            onAutoLayout={handleAutoLayout}
            onValidate={handleToolbarValidate}
            onSave={handleToolbarSave}
            onPublish={handleToolbarPublish}
            onRun={handleToolbarRun}
            onStop={handleStop}
          />

          {(error || statusBanner) && (
            <div
              className={`wf-status-bar ${error ? 'error' : statusBanner?.kind ?? 'info'}`}
              role="status"
            >
              <span>{error ?? statusBanner?.message}</span>
              <button
                type="button"
                className="wf-icon-btn"
                aria-label="Dismiss status"
                onClick={() => dispatch(clearWorkflowError())}
              >
                <XIcon size={13} aria-hidden="true" />
              </button>
            </div>
          )}

          <div className="wf-studio-body">
            {showPalette && (
              <BlockPalette
                agents={agents}
                onQuickAddKind={handleQuickAddKind}
                onQuickAddAgent={handleQuickAddAgent}
              />
            )}

            <ReactFlowProvider key={activeWorkflowId}>
              <ConnectedWorkflowCanvas
                onNodesChange={handleNodesChange}
                onEdgesChange={handleEdgesChange}
                onConnect={handleConnect}
                onNodeClick={handleNodeClick}
                onPaneClick={handlePaneClick}
                onDropBlock={handleDropBlock}
                onQuickAddFirst={handleQuickAddFirst}
                onQuickAddNext={handleQuickAddNextFromNode}
                onQuickAddParallel={handleQuickAddParallelFromNode}
              />
            </ReactFlowProvider>

            {/* ── Unified Right Inspector (Tabbed) ── */}
            <aside className="wf-inspector" aria-label="Workflow Inspector">
              <div
                className="wf-tablist"
                role="tablist"
                aria-label="Inspector views"
              >
                {INSPECTOR_TABS.map(({ id, label, Icon }, idx) => {
                  const selected = inspectorTab === id;
                  return (
                    <button
                      key={id}
                      id={`${tabIdPrefix}-tab-${id}`}
                      type="button"
                      role="tab"
                      className="wf-tab"
                      aria-selected={selected}
                      tabIndex={selected ? 0 : -1}
                      onClick={() => dispatch(setInspectorTab(id))}
                      onKeyDown={(e) => handleTabKeyDown(e, idx)}
                    >
                      <Icon size={13} aria-hidden="true" />
                      <span>{label}</span>
                      {id === 'run' && <RunTabApprovalBadge />}
                    </button>
                  );
                })}
              </div>

              {inspectorTab === 'config' && (
                <div
                  role="tabpanel"
                  aria-labelledby={`${tabIdPrefix}-tab-config`}
                  className="wf-tabpanel"
                >
                  <ConnectedStepConfigPanel
                    entry={activeEntry}
                    draft={draft}
                    agents={agents}
                    isExecuting={isExecuting}
                    onUpdateStep={handleUpdateStep}
                    onDeleteStep={handleDeleteStep}
                    onUpdateDraftMeta={handleUpdateDraftMeta}
                    onContinueInChat={onContinueInChat}
                    onRequestDeleteWorkflow={handleRequestDeleteActive}
                  />
                </div>
              )}

              {inspectorTab === 'run' && (
                <div
                  role="tabpanel"
                  aria-labelledby={`${tabIdPrefix}-tab-run`}
                  className="wf-tabpanel"
                >
                  <ConnectedTestRunSandbox
                    draft={draft}
                    isActive={true}
                    onSelectNode={handleSelectNode}
                    projects={projects}
                    selectedProjectId={runProjectId}
                    onChangeProjectId={setRunProjectId}
                    testPrompt={currentTestPrompt}
                    onChangeTestPrompt={handleChangeTestPrompt}
                    onRun={handleSandboxRun}
                    onStop={handleStop}
                    onSendApproval={handleSendApproval}
                    onResolveToolApproval={handleResolveToolApproval}
                  />
                </div>
              )}

              {inspectorTab === 'history' && (
                <div
                  role="tabpanel"
                  aria-labelledby={`${tabIdPrefix}-tab-history`}
                  className="wf-tabpanel"
                >
                  <RunHistoryPanel
                    entry={activeEntry}
                    onRefresh={handleRefreshHistory}
                    onSelectRun={handleSelectRun}
                    onContinueInChat={onContinueInChat}
                  />
                </div>
              )}
            </aside>
          </div>
        </>
      )}

      {/* ── Native Modal Confirmation Dialog for Destructive Deletion ── */}
      <dialog
        ref={deleteDialogRef}
        className="wf-confirm-dialog"
        aria-labelledby={deleteTitleId}
        onCancel={(e) => {
          e.preventDefault();
          setPendingDelete(null);
        }}
      >
        {pendingDelete && (
          <div className="wf-dialog-body">
            <h1 id={deleteTitleId} className="wf-dialog-title">
              Delete &ldquo;{pendingDelete.name || 'Untitled Workflow'}&rdquo;?
            </h1>
            <p className="wf-dialog-text">
              This permanently removes the workflow draft, all published revisions, and any synced project package.
            </p>
            <div className="wf-dialog-actions">
              <button
                type="button"
                className="wf-toolbar-btn"
                autoFocus
                onClick={() => setPendingDelete(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className="wf-toolbar-btn stop"
                onClick={() => void handleConfirmDelete()}
              >
                Delete Permanently
              </button>
            </div>
          </div>
        )}
      </dialog>
    </div>
  );
}
