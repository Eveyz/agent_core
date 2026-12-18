import { memo, useCallback, useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import SendIcon from 'lucide-react/dist/esm/icons/send.mjs';
import type { Edge } from '@xyflow/react';
import type { AgentDef } from '../../features/agents/types';
import { useAppSelector } from '../../hooks/useAppDispatch';
import { extractAvailableVariables } from '../../features/workflow/converters';
import type {
  DraftStep,
  TrustMode,
  WorkflowDraftSpec,
  WorkflowLibraryEntry,
} from '../../features/workflow/types';
import {
  AgentStepEditor,
  ApprovalStepEditor,
  LoopStepEditor,
  OutputStepEditor,
  RouterStepEditor,
} from './StepKindEditors';

interface StepConfigPanelProps {
  entry: WorkflowLibraryEntry;
  draft: WorkflowDraftSpec;
  allSteps: DraftStep[];
  edges: Edge[];
  selectedStep: DraftStep | null;
  agents: AgentDef[];
  isExecuting: boolean;
  onUpdateStep: (prevKey: string, nextStep: DraftStep) => void;
  onDeleteStep: (key: string) => void;
  onUpdateDraftMeta: (
    updates: Partial<
      Pick<WorkflowDraftSpec, 'name' | 'description' | 'trust_mode' | 'policy'>
    >,
  ) => void;
  onContinueInChat?: (entry: WorkflowLibraryEntry) => void;
  onRequestDeleteWorkflow: () => void;
}

// Stale-while-revalidate cache: renders instant initial options on remount,
// while still refreshing on mount so newly installed skills or MCP tools appear
// without requiring an app restart.
let cachedToolsValue: string[] | null = null;
let cachedSkillsValue: string[] | null = null;

function stringArraysEqual(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

export const StepConfigPanel = memo(function StepConfigPanel({
  entry,
  draft,
  allSteps,
  edges,
  selectedStep,
  agents,
  isExecuting,
  onUpdateStep,
  onDeleteStep,
  onUpdateDraftMeta,
  onContinueInChat,
  onRequestDeleteWorkflow,
}: StepConfigPanelProps) {
  const providers = useAppSelector((s) => s.settings.config?.providers);
  const [availableTools, setAvailableTools] = useState<string[]>(
    () => cachedToolsValue ?? [],
  );
  const [availableSkills, setAvailableSkills] = useState<string[]>(
    () => cachedSkillsValue ?? [],
  );

  useEffect(() => {
    let active = true;
    void invoke<string[]>('list_available_tools')
      .then((list) => {
        if (!active || !Array.isArray(list)) return;
        cachedToolsValue = list;
        setAvailableTools((prev) => (stringArraysEqual(prev, list) ? prev : list));
      })
      .catch(() => {});
    void invoke<Array<{ name: string }>>('get_skills', {
      sessionId: null,
      workspace: null,
    })
      .then((list) => {
        if (!active || !Array.isArray(list)) return;
        const names = list.map((s) => s.name);
        cachedSkillsValue = names;
        setAvailableSkills((prev) => (stringArraysEqual(prev, names) ? prev : names));
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  const modelOptions = useMemo(() => {
    const list: string[] = [];
    for (const [providerName, provider] of Object.entries(providers ?? {})) {
      for (const modelKey of Object.keys(provider.models ?? {})) {
        list.push(`${providerName}/${modelKey}`);
      }
    }
    return list;
  }, [providers]);

  const availableVars = useMemo(() => {
    if (!selectedStep) return [];
    return extractAvailableVariables(allSteps, selectedStep.key, false);
  }, [allSteps, selectedStep]);

  const downstreamSteps = useMemo(() => {
    if (!selectedStep) return [];
    const targetIds = edges
      .filter((e) => e.source === selectedStep.key)
      .map((e) => e.target);
    return targetIds.map((id) => {
      const target = allSteps.find((s) => s.key === id);
      return { key: id, label: target?.label || id };
    });
  }, [edges, allSteps, selectedStep]);

  const patchStep = useCallback(
    (partial: Partial<DraftStep>) => {
      if (!selectedStep) return;
      onUpdateStep(selectedStep.key, { ...selectedStep, ...partial });
    },
    [onUpdateStep, selectedStep],
  );

  if (isExecuting) {
    return (
      <div className="wf-panel-inner">
        <div className="wf-help">
          Configuration is locked while this workflow is running. Switch to{' '}
          <strong>Test &amp; Run</strong> to inspect live streaming output or stop the run.
        </div>
      </div>
    );
  }

  // ── No step selected: Workflow-level Settings ────────────────────
  if (!selectedStep) {
    return (
      <div className="wf-panel-inner">
        <div>
          <div className="wf-hub-section-title" style={{ marginBottom: 4 }}>
            Workflow Settings
          </div>
          <div className="wf-help">
            Click any block on the canvas to configure it, or adjust workflow-wide execution settings below.
          </div>
        </div>

        <div className="wf-field">
          <label className="wf-label" htmlFor="wf-meta-desc">
            Description
          </label>
          <textarea
            id="wf-meta-desc"
            className="wf-textarea"
            style={{ minHeight: 68 }}
            value={draft.description}
            placeholder="Describe what this workflow accomplishes..."
            onChange={(e) => onUpdateDraftMeta({ description: e.target.value })}
          />
        </div>

        <div className="wf-field-row">
          <div className="wf-field">
            <label className="wf-label" htmlFor="wf-meta-trust">
              Permission Policy
            </label>
            <select
              id="wf-meta-trust"
              className="wf-select"
              value={draft.trust_mode}
              onChange={(e) =>
                onUpdateDraftMeta({ trust_mode: e.target.value as TrustMode })
              }
            >
              <option value="inherit">Inherit App Policy</option>
              <option value="readonly">Read-only Safe</option>
              <option value="trusted">Trusted Automation</option>
            </select>
          </div>

          <div className="wf-field">
            <label className="wf-label" htmlFor="wf-meta-concurrency">
              Max Parallel Steps
            </label>
            <input
              id="wf-meta-concurrency"
              type="number"
              min={1}
              max={16}
              className="wf-input"
              value={draft.policy.max_concurrency}
              onChange={(e) =>
                onUpdateDraftMeta({
                  policy: {
                    ...draft.policy,
                    max_concurrency: Math.max(1, Number(e.target.value) || 1),
                  },
                })
              }
            />
          </div>
        </div>

        <div className="wf-field">
          <label className="wf-label" htmlFor="wf-meta-failure">
            On Step Failure
          </label>
          <select
            id="wf-meta-failure"
            className="wf-select"
            value={draft.policy.on_failure}
            onChange={(e) =>
              onUpdateDraftMeta({
                policy: {
                  ...draft.policy,
                  on_failure: e.target.value === 'continue' ? 'continue' : 'abort',
                },
              })
            }
          >
            <option value="abort">Abort workflow immediately</option>
            <option value="continue">Continue other branches</option>
          </select>
        </div>

        <div className="wf-subcard">
          <div className="wf-label">Chat Integration (@workflow)</div>
          <div className="wf-help">
            {entry.latest_revision
              ? `Published revision r${entry.latest_revision.revision_number} is callable in chat via @workflow:${entry.name.replace(/\s+/g, '-')}.`
              : 'Click Publish in the toolbar to expose an immutable revision for @workflow in chat.'}
          </div>
          {onContinueInChat && (
            <button
              type="button"
              className="wf-toolbar-btn"
              onClick={() => onContinueInChat(entry)}
            >
              <SendIcon size={13} aria-hidden="true" />
              Edit or Run in Chat
            </button>
          )}
        </div>

        <button
          type="button"
          className="wf-danger-btn"
          onClick={onRequestDeleteWorkflow}
        >
          Delete Workflow
        </button>
      </div>
    );
  }

  return (
    <div className="wf-panel-inner">
      <div className="wf-field-row">
        <div className="wf-field">
          <label className="wf-label" htmlFor="step-label">
            Step Label
          </label>
          <input
            id="step-label"
            className="wf-input"
            value={selectedStep.label}
            onChange={(e) => patchStep({ label: e.target.value })}
          />
        </div>

        <div className="wf-field">
          <label className="wf-label" htmlFor="step-output-key">
            Output State Key
          </label>
          <input
            id="step-output-key"
            className="wf-input mono"
            placeholder="e.g. research_notes"
            value={selectedStep.output_key}
            onChange={(e) =>
              patchStep({
                output_key: e.target.value.replace(/[^a-zA-Z0-9_]/g, '_'),
              })
            }
          />
        </div>
      </div>

      {selectedStep.kind === 'agent' && (
        <AgentStepEditor
          step={selectedStep}
          agents={agents}
          modelOptions={modelOptions}
          availableTools={availableTools}
          availableSkills={availableSkills}
          availableVars={availableVars}
          onPatch={patchStep}
        />
      )}

      {selectedStep.kind === 'router' && (
        <RouterStepEditor
          step={selectedStep}
          downstreamSteps={downstreamSteps}
          onPatch={patchStep}
        />
      )}

      {selectedStep.kind === 'approval' && (
        <ApprovalStepEditor
          step={selectedStep}
          availableVars={availableVars}
          onPatch={patchStep}
        />
      )}

      {selectedStep.kind === 'loop' && (
        <LoopStepEditor step={selectedStep} onPatch={patchStep} />
      )}

      {selectedStep.kind === 'output' && (
        <OutputStepEditor
          step={selectedStep}
          availableVars={availableVars}
          onPatch={patchStep}
        />
      )}

      <button
        type="button"
        className="wf-danger-btn"
        onClick={() => onDeleteStep(selectedStep.key)}
      >
        Delete Step
      </button>
    </div>
  );
});
