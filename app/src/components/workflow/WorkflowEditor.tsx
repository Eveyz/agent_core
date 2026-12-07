import { useCallback, useEffect, useState, useMemo, useRef } from "react";
import { useStore } from "react-redux";
import {
  applyNodeChanges,
  applyEdgeChanges,
  addEdge,
  ReactFlowProvider,
  type Node,
  type Edge,
  type NodeChange,
  type EdgeChange,
  type Connection,
} from "@xyflow/react";
import "@xyflow/react/dist/style.css";
import type { RootState } from "../../store";
import { useAppDispatch, useAppSelector } from "../../hooks/useAppDispatch";
import {
  saveWorkflow,
  runWorkflow,
  fetchWorkflows,
  createWorkflow,
  setActiveWorkflow,
  updateActiveWorkflowNodes,
  setInspectedNodeId,
  setNodes,
  setEdges,
  setSelectedNodeId,
  setSelectedEdgeId,
  setShowRunView,
  addNode,
  deleteNode,
  updateNodeData,
  updateEdgeData,
} from "../../features/workflow/workflowSlice";
import { fetchAgents } from "../../features/agents/agentSlice";
import type { WorkflowDef, WorkflowLibraryEntry } from "../../features/workflow/types";
import { EdgeConfigPanel } from "./EdgeConfigPanel";
import { WorkflowRunView } from "./WorkflowRunView";
import { invoke } from "@tauri-apps/api/core";
import { rfToNodeDef, rfToEdgeDef } from "../../features/workflow/converters";
import "./WorkflowEditor.css";

// ── Components ──────────────────────────────────────────────────────────
import { WorkflowToolbar } from "./WorkflowToolbar";
import { WorkflowSidebar } from "./WorkflowSidebar";
import { WorkflowCanvas } from "./WorkflowCanvas";
import { NodePropertiesPanel } from "./NodePropertiesPanel";
import { NodeInspectorDrawer } from "./NodeInspectorDrawer";
import { RuntimeWorkflowDetail } from "./RuntimeWorkflowDetail";

// ── Conversion helpers ──────────────────────────────────────────────
// Now inside converters.ts

interface WorkflowEditorProps {
  onContinueInChat?: (entry: WorkflowLibraryEntry) => void;
}

export function WorkflowEditor({ onContinueInChat }: WorkflowEditorProps) {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  const handleNodesChange = useCallback(
    (changes: NodeChange[]) => {
      const current = store.getState().workflow.nodes;
      dispatch(setNodes(applyNodeChanges(changes, current)));
    },
    [dispatch, store],
  );

  const handleEdgesChange = useCallback(
    (changes: EdgeChange[]) => {
      const current = store.getState().workflow.edges;
      dispatch(setEdges(applyEdgeChanges(changes, current)));
    },
    [dispatch, store],
  );

  const handleConnect = useCallback(
    (params: Connection) => {
      const current = store.getState().workflow.edges;
      dispatch(setEdges(addEdge({ ...params, animated: true }, current)));
    },
    [dispatch, store],
  );
  const activeWorkflow = useAppSelector((s) => s.workflow.activeWorkflow);
  const agents = useAppSelector((s) => s.agents.agents);
  const isExecuting = useAppSelector((s) => s.workflow.isExecuting);
  const isReduxDirty = useAppSelector((s) => s.workflow.dirty);
  const workflows = useAppSelector((s) => s.workflow.workflows);
  const activeNodeResults = useAppSelector((s) => s.workflow.activeNodeResults);
  const inspectedNodeId = useAppSelector((s) => s.workflow.inspectedNodeId);
  const activeProjectId = useAppSelector((s) => s.project.activeProjectId);
  const activeSessionId = useAppSelector((s) => s.project.activeSessionId);
  const projects = useAppSelector((s) => s.project.projects);
  
  const nodes = useAppSelector((s) => s.workflow.nodes);
  const edges = useAppSelector((s) => s.workflow.edges);
  const selectedNodeId = useAppSelector((s) => s.workflow.selectedNodeId);
  const selectedEdgeId = useAppSelector((s) => s.workflow.selectedEdgeId);
  const showRunView = useAppSelector((s) => s.workflow.showRunView);

  const [wfName, setWfName] = useState("");
  const [validationMsg, setValidationMsg] = useState<string | null>(null);
  const [nameFocusKey, setNameFocusKey] = useState(0);
  const [creatingWorkflow, setCreatingWorkflow] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [isPublishing, setIsPublishing] = useState(false);
  const [libraryEntries, setLibraryEntries] = useState<WorkflowLibraryEntry[]>([]);
  const [activeLibraryId, setActiveLibraryId] = useState<string>();
  const activeLibraryEntry = libraryEntries.find((entry) => entry.workflow_id === activeLibraryId);
  const workspace = projects.find((project) => project.id === activeProjectId)?.path;

  const refreshLibrary = useCallback(async () => {
    try {
      const entries = await invoke<WorkflowLibraryEntry[]>("list_workflow_library", {
        projectId: activeProjectId,
        workspace: workspace ?? null,
        includeWorkflow: true,
      });
      setLibraryEntries(entries);
    } catch (error) {
      setCreateError(`Failed to load workflow library: ${error}`);
    }
  }, [activeProjectId, workspace]);

  const dirty = isReduxDirty || (activeWorkflow && wfName !== activeWorkflow.name) || false;

  useEffect(() => {
    dispatch(fetchWorkflows());
    dispatch(fetchAgents());
  }, [dispatch]);

  useEffect(() => {
    void refreshLibrary();
  }, [refreshLibrary]);

  // Only reset the title when switching to a different workflow.
  useEffect(() => {
    if (activeWorkflow) {
      setWfName(activeWorkflow.name);
    } else {
      setWfName("");
    }
  }, [activeWorkflow?.id]);

  // Sync back to Redux for save (debounced to avoid drag stutter)
  const syncTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const activeWorkflowId = activeWorkflow?.id;
  useEffect(() => {
    if (!activeWorkflowId || isExecuting) return;
    if (nodes.length === 0 && edges.length === 0) return;

    if (syncTimerRef.current) clearTimeout(syncTimerRef.current);
    syncTimerRef.current = setTimeout(() => {
      dispatch(updateActiveWorkflowNodes({
        nodes: nodes.map(n => rfToNodeDef(n, activeWorkflowId)),
        edges: edges.map(e => rfToEdgeDef(e, activeWorkflowId))
      }));
    }, 500);

    return () => {
      if (syncTimerRef.current) clearTimeout(syncTimerRef.current);
    };
  }, [nodes, edges, activeWorkflowId, dispatch, isExecuting]);

  // Bug 1 Fix: Automatically open Inspector Drawer on failure
  useEffect(() => {
    if (isExecuting) {
      const failedNodeId = Object.keys(activeNodeResults).find(
        (id) => activeNodeResults[id].status === "failed"
      );
      if (failedNodeId && inspectedNodeId !== failedNodeId) {
        dispatch(setInspectedNodeId(failedNodeId));
        dispatch(setSelectedNodeId(failedNodeId)); 
      }
    }
  }, [isExecuting, activeNodeResults, inspectedNodeId, dispatch]);

  // Inject runtime statuses directly before passing to canvas
  const displayNodes = useMemo(() => {
    return nodes.map(n => {
      if (activeNodeResults[n.id]) {
        return { ...n, data: { ...n.data, status: activeNodeResults[n.id].status } };
      }
      return n;
    });
  }, [nodes, activeNodeResults]);

  const displayWorkflows = useMemo(() => {
    return workflows.map((w) => {
      if (activeWorkflow && w.id === activeWorkflow.id) {
        return { ...w, name: wfName || w.name };
      }
      return w;
    });
  }, [workflows, activeWorkflow, wfName]);

  const handleSave = async () => {
    if (!activeWorkflow) return;
    const nodeDefs = nodes.map((n) => rfToNodeDef(n, activeWorkflow.id));
    const edgeDefs = edges.map((e) => rfToEdgeDef(e, activeWorkflow.id));
    return dispatch(saveWorkflow({
      id: activeWorkflow.id,
      name: wfName || activeWorkflow.name,
      nodes: nodeDefs,
      edges: edgeDefs,
      trust_mode: activeWorkflow.trust_mode,
      max_concurrent: activeWorkflow.max_concurrent,
      on_node_failure: activeWorkflow.on_node_failure,
    })).unwrap();
  };

  const validateActiveWorkflow = async () => {
    if (!activeWorkflow) return null;
    const nodeDefs = nodes.map((n) => rfToNodeDef(n, activeWorkflow.id));
    const edgeDefs = edges.map((e) => rfToEdgeDef(e, activeWorkflow.id));
    const result = await invoke<{
      valid: boolean;
      issues: { severity: string; code: string; message: string }[];
    }>("validate_workflow", { nodes: nodeDefs, edges: edgeDefs });
    if (result.valid) {
      const warnings = result.issues.filter((issue) => issue.severity === "warning");
      setValidationMsg(warnings.length > 0 ? `Valid (${warnings.length} warning(s))` : "Valid");
    } else {
      const errors = result.issues.filter((issue) => issue.severity === "error");
      setValidationMsg(`${errors.length} error(s): ${errors.map((error) => error.message).join("; ")}`);
    }
    return result;
  };

  const handleValidate = async () => {
    try {
      await validateActiveWorkflow();
    } catch (error) {
      setValidationMsg(`Validation failed: ${error}`);
    }
  };

  const handleRun = async () => {
    const workflowId = activeWorkflow?.id;
    if (!workflowId) return;

    if (dirty) {
      try {
        await handleSave();
      } catch (e) {
        setCreateError(`Failed to save before run: ${e}`);
        return;
      }
    }

    dispatch(runWorkflow({ workflowId, input: { task: "Run workflow" } }));
  };

  const handleNewWorkflow = async () => {
    setCreateError(null);
    setCreatingWorkflow(true);
    try {
      const action = await dispatch(createWorkflow({ name: "New Workflow" }));
      if (createWorkflow.fulfilled.match(action)) {
        setWfName("New Workflow");
        setNameFocusKey((k) => k + 1);
      } else if (createWorkflow.rejected.match(action)) {
        setCreateError(action.error.message ?? "Failed to create workflow");
      }
    } finally {
      setCreatingWorkflow(false);
    }
  };

  const selectWorkflow = (wf: WorkflowDef) => {
    setActiveLibraryId(undefined);
    dispatch(setActiveWorkflow(wf));
  };

  const selectLibrary = (entry: WorkflowLibraryEntry) => {
    setActiveLibraryId(entry.workflow_id);
    dispatch(setActiveWorkflow(null));
    dispatch(setSelectedNodeId(null));
    dispatch(setSelectedEdgeId(null));
    dispatch(setInspectedNodeId(null));
  };

  const publishLegacy = async () => {
    if (!activeWorkflow) return;
    if (!activeProjectId || !workspace) {
      setCreateError("Select a project before publishing a canvas workflow.");
      return;
    }
    setCreateError(null);
    setIsPublishing(true);
    try {
      const validation = await validateActiveWorkflow();
      if (!validation?.valid) {
        setCreateError("Publishing stopped because the canvas workflow has validation errors.");
        return;
      }
      if (dirty) {
        await handleSave();
      }
      const receipt = await invoke<{ revision_number: number }>("publish_legacy_workflow_for_chat", {
        legacyWorkflowId: activeWorkflow.id,
        projectId: activeProjectId,
        workspace,
      });
      await refreshLibrary();
      setValidationMsg(`Published revision ${receipt.revision_number} for chat reuse`);
    } catch (error) {
      setCreateError(`Canvas publish failed: ${error}`);
    } finally {
      setIsPublishing(false);
    }
  };

  const handleNodeClick = useCallback((_: unknown, node: Node) => { 
    dispatch(setSelectedNodeId(node.id)); 
    dispatch(setSelectedEdgeId(null));
    dispatch(setInspectedNodeId(node.id));
  }, [dispatch]);
  
  const handleEdgeClick = useCallback((_: unknown, edge: Edge) => { 
    dispatch(setSelectedEdgeId(edge.id)); 
    dispatch(setSelectedNodeId(null));
    dispatch(setInspectedNodeId(null));
  }, [dispatch]);
  
  const handlePaneClick = useCallback(() => {
    dispatch(setSelectedNodeId(null));
    dispatch(setSelectedEdgeId(null));
    dispatch(setInspectedNodeId(null));
  }, [dispatch]);

  const handleUpdateNode = useCallback((nodeId: string, data: any) => {
    dispatch(updateNodeData({ nodeId, data }));
  }, [dispatch]);

  const handleDeleteNode = useCallback((nodeId: string) => {
    dispatch(deleteNode(nodeId));
  }, [dispatch]);

  const selectedNode = nodes.find((n) => n.id === selectedNodeId);
  const selectedEdge = edges.find((e) => e.id === selectedEdgeId);

  return (
    <div className="workflow-editor-container">
      <WorkflowSidebar 
        workflows={displayWorkflows} 
        libraryEntries={libraryEntries}
        activeWorkflowId={activeWorkflow?.id} 
        activeLibraryId={activeLibraryId}
        creatingWorkflow={creatingWorkflow}
        onNewWorkflow={handleNewWorkflow} 
        onSelectWorkflow={selectWorkflow} 
        onSelectLibrary={selectLibrary}
      />

      <div className="workflow-editor-main">
        {createError && (
          <div className="workflow-create-error">{createError}</div>
        )}
        {!activeLibraryEntry && (
          <WorkflowToolbar
            wfName={wfName}
            setWfName={setWfName}
            hasActiveWorkflow={!!activeWorkflow}
            dirty={dirty}
            validationMsg={validationMsg}
            nameFocusKey={nameFocusKey}
            onSave={handleSave}
            onValidate={handleValidate}
            onPublish={publishLegacy}
            onRun={handleRun}
            onShowResults={() => dispatch(setShowRunView(true))}
            isPublishing={isPublishing}
          />
        )}

        {activeLibraryEntry ? (
          <RuntimeWorkflowDetail
            entry={activeLibraryEntry}
            sessionId={activeSessionId ?? undefined}
            projectId={activeProjectId ?? undefined}
            workspace={workspace}
            onChanged={refreshLibrary}
            onContinueInChat={(entry) => onContinueInChat?.(entry)}
          />
        ) : activeWorkflow ? (
          <ReactFlowProvider key={activeWorkflow.id}>
            <WorkflowCanvas 
              nodes={displayNodes}
              edges={edges}
              onNodesChange={handleNodesChange}
              onEdgesChange={handleEdgesChange}
              onConnect={handleConnect}
              onNodeClick={handleNodeClick}
              onEdgeClick={handleEdgeClick}
              onPaneClick={handlePaneClick}
              onDropNode={(node) => dispatch(addNode(node))}
            />
          </ReactFlowProvider>
        ) : (
          <div className="workflow-empty-state">
            Select or create a workflow to begin.
          </div>
        )}
      </div>

      {!activeLibraryEntry && selectedNode && (
        <NodePropertiesPanel 
          selectedNode={selectedNode}
          edges={edges}
          nodes={nodes}
          agents={agents}
          isExecuting={isExecuting}
          onUpdateNode={handleUpdateNode}
          onDeleteNode={handleDeleteNode}
        />
      )}

      {!activeLibraryEntry && selectedEdge && (
        <EdgeConfigPanel
          edge={selectedEdge}
          onClose={() => dispatch(setSelectedEdgeId(null))}
          onUpdate={(updates) => {
            dispatch(updateEdgeData({ edgeId: selectedEdge.id, updates }));
          }}
        />
      )}

      {!activeLibraryEntry && showRunView && activeWorkflow && (
        <WorkflowRunView workflowId={activeWorkflow.id} onClose={() => dispatch(setShowRunView(false))} />
      )}

      {!activeLibraryEntry && inspectedNodeId && (
        <NodeInspectorDrawer 
          nodeId={inspectedNodeId}
          nodeLabel={(displayNodes.find(n => n.id === inspectedNodeId)?.data.label as string) || inspectedNodeId}
          result={activeNodeResults[inspectedNodeId]}
          onClose={() => dispatch(setInspectedNodeId(null))}
        />
      )}
    </div>
  );
}
