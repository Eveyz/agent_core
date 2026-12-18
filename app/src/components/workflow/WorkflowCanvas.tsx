import { memo, useCallback, useEffect, useRef, useState } from 'react';
import {
  applyNodeChanges,
  Background,
  Controls,
  MiniMap,
  ReactFlow,
  useReactFlow,
  type Connection,
  type Edge,
  type EdgeChange,
  type Node,
  type NodeChange,
  type NodeTypes,
} from '@xyflow/react';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import { studioNodeTypes } from './nodes';
import type { DraftStepKind } from '../../features/workflow/types';

interface WorkflowCanvasProps {
  nodes: Node[];
  edges: Edge[];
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
}

const FIT_VIEW_OPTIONS = { padding: 0.28, maxZoom: 1.05 } as const;
const DELETE_KEY_CODES = ['Backspace', 'Delete'];

export const WorkflowCanvas = memo(function WorkflowCanvas({
  nodes,
  edges,
  onNodesChange,
  onEdgesChange,
  onConnect,
  onNodeClick,
  onPaneClick,
  onDropBlock,
  onQuickAddFirst,
}: WorkflowCanvasProps) {
  const { screenToFlowPosition } = useReactFlow();
  const containerRef = useRef<HTMLDivElement>(null);

  // Keep 60fps drag positions local so dragging nodes never dispatches to global Redux.
  const [localNodes, setLocalNodes] = useState<Node[]>(nodes);
  const localNodesRef = useRef<Node[]>(nodes);
  const isDraggingRef = useRef(false);

  useEffect(() => {
    if (!isDraggingRef.current) {
      localNodesRef.current = nodes;
      setLocalNodes(nodes);
    }
  }, [nodes]);

  const handleLocalNodesChange = useCallback(
    (changes: NodeChange[]) => {
      const next = applyNodeChanges(changes, localNodesRef.current);
      localNodesRef.current = next;
      setLocalNodes(next);

      const isPureActiveDrag =
        changes.length > 0 &&
        changes.every((c) => c.type === 'position' && c.dragging === true);
      if (isPureActiveDrag) {
        isDraggingRef.current = true;
        return;
      }

      if (changes.some((c) => c.type === 'position' && c.dragging === false)) {
        isDraggingRef.current = false;
      }
      onNodesChange(changes, next);
    },
    [onNodesChange],
  );

  const onDropRef = useRef(onDropBlock);
  onDropRef.current = onDropBlock;
  const screenToFlowRef = useRef(screenToFlowPosition);
  screenToFlowRef.current = screenToFlowPosition;

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const handleDragOver = (e: globalThis.DragEvent) => {
      e.preventDefault();
      if (e.dataTransfer) {
        e.dataTransfer.dropEffect = 'copy';
      }
    };

    const handleDrop = (e: globalThis.DragEvent) => {
      e.preventDefault();
      const raw =
        e.dataTransfer?.getData('application/adk-workflow') ||
        e.dataTransfer?.getData('text/plain');
      if (!raw) return;
      try {
        const parsed = JSON.parse(raw) as { kind?: DraftStepKind; agentId?: string };
        if (!parsed.kind) return;
        const pos = screenToFlowRef.current({ x: e.clientX, y: e.clientY });
        onDropRef.current({ kind: parsed.kind, agentId: parsed.agentId }, pos);
      } catch {
        // Ignore non-workflow drop payloads
      }
    };

    el.addEventListener('dragover', handleDragOver);
    el.addEventListener('drop', handleDrop);
    return () => {
      el.removeEventListener('dragover', handleDragOver);
      el.removeEventListener('drop', handleDrop);
    };
  }, []);

  return (
    <div className="wf-canvas-pane" ref={containerRef}>
      {localNodes.length === 0 && (
        <div className="wf-canvas-empty-hint">
          <span>Drag an ADK block from the left palette or start with your first agent.</span>
          <button
            type="button"
            className="wf-toolbar-btn primary"
            onClick={onQuickAddFirst}
          >
            <PlusIcon size={14} aria-hidden="true" />
            Add First LLM Agent
          </button>
        </div>
      )}

      <ReactFlow
        nodes={localNodes}
        edges={edges}
        onNodesChange={handleLocalNodesChange}
        onEdgesChange={onEdgesChange}
        onConnect={onConnect}
        onNodeClick={onNodeClick}
        onPaneClick={onPaneClick}
        nodeTypes={studioNodeTypes as unknown as NodeTypes}
        fitView
        fitViewOptions={FIT_VIEW_OPTIONS}
        deleteKeyCode={DELETE_KEY_CODES}
      >
        <Background color="var(--border-strong)" gap={22} size={1} />
        <Controls />
        <MiniMap
          pannable
          zoomable
          nodeColor="var(--accent)"
          maskColor="rgba(0, 0, 0, 0.14)"
        />
      </ReactFlow>
    </div>
  );
});
