import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import SendIcon from 'lucide-react/dist/esm/icons/send.mjs';
import type { Edge } from '@xyflow/react';
import type { AgentDef } from '../../features/agents/types';
import { useAppSelector } from '../../hooks/useAppDispatch';
import {
  extractAvailableVariables,
  normalizeStep,
} from '../../features/workflow/converters';
import {
  createDefaultStep,
  makeInlineBlueprint,
} from '../../features/workflow/templates';
import {
  ROUTER_OPERATORS,
  type DraftStep,
  type InlineAgentBlueprint,
  type RouterConfig,
  type RouterRule,
  type TrustMode,
  type WorkflowDraftSpec,
  type WorkflowLibraryEntry,
} from '../../features/workflow/types';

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

// Module-level cache for static runtime tool/skill catalogs so switching workflows
// or remounting the inspector never triggers redundant Tauri IPC calls.
let cachedToolsPromise: Promise<string[]> | null = null;
let cachedToolsValue: string[] | null = null;
let cachedSkillsPromise: Promise<string[]> | null = null;
let cachedSkillsValue: string[] | null = null;

function loadAvailableToolsOnce(): Promise<string[]> {
  if (cachedToolsValue) return Promise.resolve(cachedToolsValue);
  if (!cachedToolsPromise) {
    cachedToolsPromise = invoke<string[]>('list_available_tools')
      .then((list) => {
        cachedToolsValue = list;
        return list;
      })
      .catch(() => {
        cachedToolsPromise = null;
        return [];
      });
  }
  return cachedToolsPromise;
}

function loadAvailableSkillsOnce(): Promise<string[]> {
  if (cachedSkillsValue) return Promise.resolve(cachedSkillsValue);
  if (!cachedSkillsPromise) {
    cachedSkillsPromise = invoke<Array<{ name: string }>>('get_skills', {
      sessionId: null,
      workspace: null,
    })
      .then((list) => {
        const names = list.map((s) => s.name);
        cachedSkillsValue = names;
        return names;
      })
      .catch(() => {
        cachedSkillsPromise = null;
        return [];
      });
  }
  return cachedSkillsPromise;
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
  const promptRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    let active = true;
    if (!cachedToolsValue) {
      void loadAvailableToolsOnce().then((list) => {
        if (active && list.length > 0) setAvailableTools(list);
      });
    }
    if (!cachedSkillsValue) {
      void loadAvailableSkillsOnce().then((list) => {
        if (active && list.length > 0) setAvailableSkills(list);
      });
    }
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

  // ── Selected Step Config ─────────────────────────────────────────
  const patchStep = (partial: Partial<DraftStep>) => {
    onUpdateStep(selectedStep.key, { ...selectedStep, ...partial });
  };

  const insertVariable = (token: string) => {
    const el = promptRef.current;
    const current = selectedStep.instruction;
    if (!el) {
      patchStep({ instruction: current ? `${current} ${token}` : token });
      return;
    }
    const start = el.selectionStart ?? current.length;
    const end = el.selectionEnd ?? current.length;
    const next = current.slice(0, start) + token + current.slice(end);
    patchStep({ instruction: next });
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(start + token.length, start + token.length);
    });
  };

  const isInlineAgent = selectedStep.agent?.type === 'inline';
  const inlineBp: InlineAgentBlueprint | null =
    selectedStep.agent?.type === 'inline' ? selectedStep.agent.blueprint : null;
  const savedAgentId =
    selectedStep.agent?.type === 'saved' ? selectedStep.agent.agent_id : '';

  const updateInlineBlueprint = (updates: Partial<InlineAgentBlueprint>) => {
    const base =
      inlineBp ??
      makeInlineBlueprint({ name: selectedStep.label || selectedStep.key });
    patchStep({
      agent: { type: 'inline', blueprint: { ...base, ...updates } },
    });
  };

  const outputMode =
    selectedStep.output_schema == null
      ? 'text'
      : selectedStep.output_schema === 'json'
        ? 'json'
        : 'schema';

  const routerCfg: RouterConfig = {
    rules: Array.isArray((selectedStep.config?.router as RouterConfig | undefined)?.rules)
      ? ((selectedStep.config.router as RouterConfig).rules)
      : Array.isArray(selectedStep.config?.rules)
        ? (selectedStep.config.rules as RouterRule[])
        : [],
    default: Array.isArray((selectedStep.config?.router as RouterConfig | undefined)?.default)
      ? ((selectedStep.config.router as RouterConfig).default)
      : Array.isArray(selectedStep.config?.default)
        ? (selectedStep.config.default as string[])
        : [],
  };

  const updateRouter = (nextRouter: RouterConfig) => {
    patchStep({
      config: {
        ...selectedStep.config,
        rules: nextRouter.rules,
        default: nextRouter.default,
      },
    });
  };

  const loopBodySteps: DraftStep[] = Array.isArray(selectedStep.config?.body_steps)
    ? (selectedStep.config.body_steps as Partial<DraftStep>[]).map((s, idx) =>
        normalizeStep(s, idx),
      )
    : [];

  const updateLoopConfig = (updates: Record<string, unknown>) => {
    patchStep({
      config: {
        ...selectedStep.config,
        ...updates,
      },
    });
  };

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

      {/* ── LLM AGENT CONFIG ── */}
      {selectedStep.kind === 'agent' && (
        <>
          <div className="wf-field">
            <span className="wf-label">Agent Source</span>
            <div className="wf-segmented" role="group" aria-label="Agent source">
              <button
                type="button"
                aria-pressed={isInlineAgent}
                onClick={() => {
                  if (!isInlineAgent) {
                    patchStep({
                      agent: {
                        type: 'inline',
                        blueprint: makeInlineBlueprint({
                          name: selectedStep.label || 'Specialist',
                        }),
                      },
                    });
                  }
                }}
              >
                Inline Agent (Fast)
              </button>
              <button
                type="button"
                aria-pressed={!isInlineAgent}
                onClick={() => {
                  if (isInlineAgent) {
                    patchStep({
                      agent: {
                        type: 'saved',
                        agent_id: agents[0]?.id ?? '',
                        revision_id: '',
                      },
                    });
                  }
                }}
              >
                Saved Agent
              </button>
            </div>
          </div>

          {isInlineAgent && inlineBp ? (
            <div className="wf-subcard">
              <div className="wf-field">
                <label className="wf-label" htmlFor="inline-sys-prompt">
                  System Instructions (Persona)
                </label>
                <textarea
                  id="inline-sys-prompt"
                  className="wf-textarea"
                  style={{ minHeight: 72 }}
                  value={inlineBp.system_prompt}
                  placeholder="Define this agent's role, expertise, and rules..."
                  onChange={(e) =>
                    updateInlineBlueprint({
                      name: selectedStep.label || inlineBp.name,
                      system_prompt: e.target.value,
                    })
                  }
                />
              </div>

              <div className="wf-field-row">
                <div className="wf-field">
                  <label className="wf-label" htmlFor="inline-model">
                    Model
                  </label>
                  <select
                    id="inline-model"
                    className="wf-select"
                    value={inlineBp.model}
                    onChange={(e) => updateInlineBlueprint({ model: e.target.value })}
                  >
                    <option value="">Global Default</option>
                    {modelOptions.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                </div>

                <div className="wf-field">
                  <label className="wf-label" htmlFor="inline-max-iter">
                    Max Steps
                  </label>
                  <input
                    id="inline-max-iter"
                    type="number"
                    min={1}
                    max={100}
                    className="wf-input"
                    value={inlineBp.max_iterations}
                    onChange={(e) =>
                      updateInlineBlueprint({
                        max_iterations: Math.max(1, Number(e.target.value) || 10),
                      })
                    }
                  />
                </div>
              </div>

              {availableTools.length > 0 && (
                <details className="wf-details">
                  <summary>
                    Tools ({inlineBp.tools.length === 0 ? 'All' : inlineBp.tools.length})
                  </summary>
                  <div className="wf-details-body">
                    <div className="wf-help">
                      Select specific tools to restrict this agent, or leave none selected to inherit all tools.
                    </div>
                    <div className="wf-tool-grid">
                      {availableTools.map((tool) => {
                        const active = inlineBp.tools.includes(tool);
                        return (
                          <button
                            key={tool}
                            type="button"
                            className="wf-tool-toggle"
                            aria-pressed={active}
                            onClick={() => {
                              const next = active
                                ? inlineBp.tools.filter((t) => t !== tool)
                                : [...inlineBp.tools, tool];
                              updateInlineBlueprint({ tools: next });
                            }}
                          >
                            {tool}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                </details>
              )}

              {availableSkills.length > 0 && (
                <details className="wf-details">
                  <summary>Skills ({inlineBp.skills.length})</summary>
                  <div className="wf-details-body">
                    <div className="wf-tool-grid">
                      {availableSkills.map((skill) => {
                        const active = inlineBp.skills.includes(skill);
                        return (
                          <button
                            key={skill}
                            type="button"
                            className="wf-tool-toggle"
                            aria-pressed={active}
                            onClick={() => {
                              const next = active
                                ? inlineBp.skills.filter((s) => s !== skill)
                                : [...inlineBp.skills, skill];
                              updateInlineBlueprint({ skills: next });
                            }}
                          >
                            {skill}
                          </button>
                        );
                      })}
                    </div>
                  </div>
                </details>
              )}
            </div>
          ) : (
            <div className="wf-subcard">
              <div className="wf-field">
                <label className="wf-label" htmlFor="saved-agent-select">
                  Select Saved Agent
                </label>
                <select
                  id="saved-agent-select"
                  className="wf-select"
                  value={savedAgentId}
                  onChange={(e) =>
                    patchStep({
                      agent: {
                        type: 'saved',
                        agent_id: e.target.value,
                        revision_id: '',
                      },
                    })
                  }
                >
                  <option value="">— Choose an agent —</option>
                  {agents.map((a) => (
                    <option key={a.id} value={a.id}>
                      {a.name}
                    </option>
                  ))}
                </select>
              </div>

              <div className="wf-field-row">
                <div className="wf-field">
                  <label className="wf-label" htmlFor="saved-model-override">
                    Model Override
                  </label>
                  <select
                    id="saved-model-override"
                    className="wf-select"
                    value={selectedStep.model_override}
                    onChange={(e) => patchStep({ model_override: e.target.value })}
                  >
                    <option value="">Agent Default</option>
                    {modelOptions.map((m) => (
                      <option key={m} value={m}>
                        {m}
                      </option>
                    ))}
                  </select>
                </div>

                <div className="wf-field">
                  <label className="wf-label" htmlFor="saved-iter-override">
                    Max Steps Override
                  </label>
                  <input
                    id="saved-iter-override"
                    type="number"
                    min={1}
                    max={100}
                    className="wf-input"
                    placeholder="Default"
                    value={selectedStep.max_iterations_override ?? ''}
                    onChange={(e) =>
                      patchStep({
                        max_iterations_override: e.target.value
                          ? Math.max(1, Number(e.target.value))
                          : null,
                      })
                    }
                  />
                </div>
              </div>
            </div>
          )}

          <div className="wf-field">
            <label className="wf-label" htmlFor="step-instruction">
              Task Prompt
            </label>
            <textarea
              ref={promptRef}
              id="step-instruction"
              className="wf-textarea"
              style={{ minHeight: 112 }}
              value={selectedStep.instruction}
              placeholder="Write the task prompt. Click a variable chip below to insert {{input}} or upstream state keys."
              onChange={(e) => patchStep({ instruction: e.target.value })}
            />
            <div className="wf-var-chips" aria-label="Insert template variable">
              {availableVars.map((v) => (
                <button
                  key={v.token}
                  type="button"
                  className="wf-var-chip"
                  title={`Insert ${v.token} (from ${v.source})`}
                  onClick={() => insertVariable(v.token)}
                >
                  {v.token}
                </button>
              ))}
            </div>
          </div>

          <details className="wf-details">
            <summary>Structured Output, Concurrency &amp; Limits</summary>
            <div className="wf-details-body">
              <div className="wf-field">
                <label className="wf-label" htmlFor="step-output-format">
                  Output Format Enforcement
                </label>
                <select
                  id="step-output-format"
                  className="wf-select"
                  value={outputMode}
                  onChange={(e) => {
                    const next = e.target.value;
                    if (next === 'text') patchStep({ output_schema: null });
                    else if (next === 'json') patchStep({ output_schema: 'json' });
                    else
                      patchStep({
                        output_schema: {
                          type: 'object',
                          properties: { summary: { type: 'string' } },
                          required: ['summary'],
                        },
                      });
                  }}
                >
                  <option value="text">Free-form Text</option>
                  <option value="json">Valid JSON Object</option>
                  <option value="schema">Strict JSON Schema</option>
                </select>
              </div>

              {outputMode === 'schema' && (
                <div className="wf-field">
                  <label className="wf-label" htmlFor="step-json-schema">
                    JSON Schema
                  </label>
                  <textarea
                    id="step-json-schema"
                    className="wf-textarea mono"
                    spellCheck={false}
                    defaultValue={JSON.stringify(selectedStep.output_schema, null, 2)}
                    onBlur={(e) => {
                      try {
                        const parsed = JSON.parse(e.target.value);
                        patchStep({ output_schema: parsed });
                      } catch {
                        // Keep previous valid schema until JSON is valid
                      }
                    }}
                  />
                </div>
              )}

              <label
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 8,
                  fontSize: 12,
                  cursor: 'pointer',
                }}
              >
                <input
                  type="checkbox"
                  checked={selectedStep.exclusive_workspace === true}
                  onChange={(e) =>
                    patchStep({ exclusive_workspace: e.target.checked })
                  }
                />
                Lock workspace exclusively (prevent parallel edits)
              </label>

              <div className="wf-field-row">
                <div className="wf-field">
                  <label className="wf-label" htmlFor="step-retries">
                    Max Attempts
                  </label>
                  <input
                    id="step-retries"
                    type="number"
                    min={1}
                    max={5}
                    className="wf-input"
                    value={selectedStep.retry.max_attempts}
                    onChange={(e) =>
                      patchStep({
                        retry: {
                          ...selectedStep.retry,
                          max_attempts: Math.max(1, Number(e.target.value) || 1),
                        },
                      })
                    }
                  />
                </div>
                <div className="wf-field">
                  <label className="wf-label" htmlFor="step-timeout">
                    Timeout (sec)
                  </label>
                  <input
                    id="step-timeout"
                    type="number"
                    min={0}
                    className="wf-input"
                    placeholder="None"
                    value={
                      selectedStep.timeout_ms
                        ? Math.round(selectedStep.timeout_ms / 1000)
                        : ''
                    }
                    onChange={(e) => {
                      const sec = Number(e.target.value);
                      patchStep({
                        timeout_ms: sec > 0 ? sec * 1000 : null,
                      });
                    }}
                  />
                </div>
              </div>
            </div>
          </details>
        </>
      )}

      {/* ── CONDITION ROUTER CONFIG ── */}
      {selectedStep.kind === 'router' && (
        <div className="wf-subcard">
          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
            }}
          >
            <span className="wf-label">Conditional Routing Rules</span>
            <button
              type="button"
              className="wf-toolbar-btn"
              onClick={() =>
                updateRouter({
                  ...routerCfg,
                  rules: [
                    ...routerCfg.rules,
                    {
                      field: 'approved',
                      op: '==',
                      value: 'true',
                      targets: downstreamSteps[0] ? [downstreamSteps[0].key] : [],
                    },
                  ],
                })
              }
            >
              <PlusIcon size={12} aria-hidden="true" />
              Rule
            </button>
          </div>
          <div className="wf-help">
            Matches upstream output or shared state fields (e.g. <code>approved</code>,{' '}
            <code>output</code>, <code>state.score</code>). Unchosen branches are automatically skipped.
          </div>

          {downstreamSteps.length === 0 ? (
            <div className="wf-help">
              Connect at least two downstream steps from this router to configure branches.
            </div>
          ) : (
            <>
              {routerCfg.rules.map((rule, idx) => (
                <div key={idx} className="wf-subcard" style={{ background: 'var(--bg-app)' }}>
                  <div style={{ display: 'flex', gap: 6 }}>
                    <input
                      className="wf-input mono"
                      placeholder="field (e.g. approved)"
                      value={rule.field}
                      onChange={(e) => {
                        const rules = [...routerCfg.rules];
                        rules[idx] = { ...rules[idx], field: e.target.value };
                        updateRouter({ ...routerCfg, rules });
                      }}
                    />
                    <select
                      className="wf-select"
                      style={{ width: 120, flexShrink: 0 }}
                      value={rule.op}
                      onChange={(e) => {
                        const rules = [...routerCfg.rules];
                        rules[idx] = {
                          ...rules[idx],
                          op: e.target.value as RouterRule['op'],
                        };
                        updateRouter({ ...routerCfg, rules });
                      }}
                    >
                      {ROUTER_OPERATORS.map((op) => (
                        <option key={op.value} value={op.value}>
                          {op.label}
                        </option>
                      ))}
                    </select>
                    <button
                      type="button"
                      className="wf-icon-btn danger"
                      aria-label="Remove rule"
                      onClick={() => {
                        updateRouter({
                          ...routerCfg,
                          rules: routerCfg.rules.filter((_, i) => i !== idx),
                        });
                      }}
                    >
                      <TrashIcon size={12} aria-hidden="true" />
                    </button>
                  </div>

                  {rule.op !== 'exists' && rule.op !== 'empty' && (
                    <input
                      className="wf-input"
                      placeholder="expected value (e.g. true)"
                      value={rule.value}
                      onChange={(e) => {
                        const rules = [...routerCfg.rules];
                        rules[idx] = { ...rules[idx], value: e.target.value };
                        updateRouter({ ...routerCfg, rules });
                      }}
                    />
                  )}

                  <div className="wf-help">Run targets when matched:</div>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                    {downstreamSteps.map((ds) => {
                      const checked = rule.targets.includes(ds.key);
                      return (
                        <label
                          key={ds.key}
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            gap: 6,
                            fontSize: 12,
                            cursor: 'pointer',
                          }}
                        >
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={() => {
                              const nextTargets = checked
                                ? rule.targets.filter((t) => t !== ds.key)
                                : [...rule.targets, ds.key];
                              const rules = [...routerCfg.rules];
                              rules[idx] = { ...rules[idx], targets: nextTargets };
                              updateRouter({ ...routerCfg, rules });
                            }}
                          />
                          {ds.label}
                        </label>
                      );
                    })}
                  </div>
                </div>
              ))}

              <div className="wf-field">
                <span className="wf-label">Default Branch (when no rule matches)</span>
                {downstreamSteps.map((ds) => {
                  const checked = routerCfg.default.includes(ds.key);
                  return (
                    <label
                      key={ds.key}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        gap: 6,
                        fontSize: 12,
                        cursor: 'pointer',
                      }}
                    >
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => {
                          const nextDefault = checked
                            ? routerCfg.default.filter((t) => t !== ds.key)
                            : [...routerCfg.default, ds.key];
                          updateRouter({ ...routerCfg, default: nextDefault });
                        }}
                      />
                      {ds.label}
                    </label>
                  );
                })}
              </div>
            </>
          )}
        </div>
      )}

      {/* ── HUMAN APPROVAL CONFIG ── */}
      {selectedStep.kind === 'approval' && (
        <div className="wf-subcard">
          <div className="wf-field">
            <label className="wf-label" htmlFor="approval-prompt">
              Review Prompt Shown to User
            </label>
            <textarea
              ref={promptRef}
              id="approval-prompt"
              className="wf-textarea"
              value={selectedStep.instruction}
              placeholder="Explain what the user should review. Use {{variables}} to include upstream outputs."
              onChange={(e) => patchStep({ instruction: e.target.value })}
            />
            <div className="wf-var-chips">
              {availableVars.map((v) => (
                <button
                  key={v.token}
                  type="button"
                  className="wf-var-chip"
                  onClick={() => insertVariable(v.token)}
                >
                  {v.token}
                </button>
              ))}
            </div>
          </div>

          <div className="wf-field-row">
            <div className="wf-field">
              <label className="wf-label" htmlFor="approval-ok-label">
                Approve Label
              </label>
              <input
                id="approval-ok-label"
                className="wf-input"
                value={String(selectedStep.config?.approve_label ?? 'Approve & Continue')}
                onChange={(e) =>
                  patchStep({
                    config: { ...selectedStep.config, approve_label: e.target.value },
                  })
                }
              />
            </div>
            <div className="wf-field">
              <label className="wf-label" htmlFor="approval-rej-label">
                Reject Label
              </label>
              <input
                id="approval-rej-label"
                className="wf-input"
                value={String(selectedStep.config?.reject_label ?? 'Reject')}
                onChange={(e) =>
                  patchStep({
                    config: { ...selectedStep.config, reject_label: e.target.value },
                  })
                }
              />
            </div>
          </div>
          <div className="wf-help">
            When the workflow reaches this gate, an interactive Approval card appears in{' '}
            <strong>Test &amp; Run</strong>. The user&apos;s decision (<code>approved</code>,{' '}
            <code>feedback</code>) is written to{' '}
            <code>{`{{${selectedStep.output_key || selectedStep.key}}}`}</code>.
          </div>
        </div>
      )}

      {/* ── LOOP AGENT CONFIG ── */}
      {selectedStep.kind === 'loop' && (
        <div className="wf-subcard">
          <div className="wf-field-row">
            <div className="wf-field">
              <label className="wf-label" htmlFor="loop-max-iter">
                Max Iterations
              </label>
              <input
                id="loop-max-iter"
                type="number"
                min={1}
                max={12}
                className="wf-input"
                value={Number(selectedStep.config?.max_iterations ?? 3)}
                onChange={(e) =>
                  updateLoopConfig({
                    max_iterations: Math.max(1, Math.min(12, Number(e.target.value) || 1)),
                  })
                }
              />
            </div>

            <div className="wf-field">
              <label className="wf-label" htmlFor="loop-exit-field">
                Early Exit Field (opt.)
              </label>
              <input
                id="loop-exit-field"
                className="wf-input mono"
                placeholder="e.g. approved"
                value={String(selectedStep.config?.exit_field ?? '')}
                onChange={(e) => updateLoopConfig({ exit_field: e.target.value })}
              />
            </div>
          </div>

          <div className="wf-help">
            Runs the body steps sequentially up to Max Iterations, passing{' '}
            <code>{'{{iteration}}'}</code> and <code>{'{{previous_output}}'}</code> each round. Stops early if an agent outputs <code>EXIT_LOOP</code> or the exit field matches.
          </div>

          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              marginTop: 4,
            }}
          >
            <span className="wf-label">Loop Body Steps ({loopBodySteps.length})</span>
            <button
              type="button"
              className="wf-toolbar-btn"
              onClick={() => {
                const existing = new Set(loopBodySteps.map((s) => s.key));
                const prev = loopBodySteps[loopBodySteps.length - 1];
                const newStep = createDefaultStep('agent', existing, {
                  label: `Loop Agent ${loopBodySteps.length + 1}`,
                  after: prev ? [prev.key] : [],
                });
                updateLoopConfig({ body_steps: [...loopBodySteps, newStep] });
              }}
            >
              <PlusIcon size={12} aria-hidden="true" />
              Add Step
            </button>
          </div>

          {loopBodySteps.map((bodyStep, idx) => (
            <div key={bodyStep.key} className="wf-subcard" style={{ background: 'var(--bg-app)' }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <span className="wf-badge">{idx + 1}</span>
                <input
                  className="wf-input"
                  value={bodyStep.label}
                  onChange={(e) => {
                    const next = [...loopBodySteps];
                    next[idx] = { ...bodyStep, label: e.target.value };
                    updateLoopConfig({ body_steps: next });
                  }}
                />
                {loopBodySteps.length > 1 && (
                  <button
                    type="button"
                    className="wf-icon-btn danger"
                    aria-label={`Remove ${bodyStep.label}`}
                    onClick={() => {
                      const remaining = loopBodySteps
                        .filter((_, i) => i !== idx)
                        .map((s, i, arr) => ({
                          ...s,
                          after: i === 0 ? [] : [arr[i - 1].key],
                        }));
                      updateLoopConfig({ body_steps: remaining });
                    }}
                  >
                    <TrashIcon size={12} aria-hidden="true" />
                  </button>
                )}
              </div>
              <textarea
                className="wf-textarea"
                style={{ minHeight: 64 }}
                value={bodyStep.instruction}
                placeholder="Step prompt inside loop (use {{iteration}}, {{previous_output}}, {{input}})"
                onChange={(e) => {
                  const next = [...loopBodySteps];
                  next[idx] = { ...bodyStep, instruction: e.target.value };
                  updateLoopConfig({ body_steps: next });
                }}
              />
            </div>
          ))}
        </div>
      )}

      {/* ── FINAL OUTPUT CONFIG ── */}
      {selectedStep.kind === 'output' && (
        <div className="wf-subcard">
          <div className="wf-field">
            <label className="wf-label" htmlFor="output-template">
              Output Format Template (Optional)
            </label>
            <textarea
              ref={promptRef}
              id="output-template"
              className="wf-textarea"
              value={selectedStep.instruction}
              placeholder="Leave blank to return upstream output directly, or compose with {{variables}}."
              onChange={(e) => patchStep({ instruction: e.target.value })}
            />
            <div className="wf-var-chips">
              {availableVars.map((v) => (
                <button
                  key={v.token}
                  type="button"
                  className="wf-var-chip"
                  onClick={() => insertVariable(v.token)}
                >
                  {v.token}
                </button>
              ))}
            </div>
          </div>
        </div>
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
