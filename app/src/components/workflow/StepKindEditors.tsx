import { memo, useEffect, useRef, useState } from 'react';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import type { AgentDef } from '../../features/agents/types';
import { normalizeStep } from '../../features/workflow/converters';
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
} from '../../features/workflow/types';

export interface AvailableVar {
  token: string;
  source: string;
}

export interface DownstreamStepRef {
  key: string;
  label: string;
}

function insertTokenAtCursor(
  el: HTMLTextAreaElement | null,
  current: string,
  token: string,
  onChange: (next: string) => void,
) {
  if (!el) {
    onChange(current ? `${current} ${token}` : token);
    return;
  }
  const start = el.selectionStart ?? current.length;
  const end = el.selectionEnd ?? current.length;
  const next = current.slice(0, start) + token + current.slice(end);
  onChange(next);
  requestAnimationFrame(() => {
    el.focus();
    el.setSelectionRange(start + token.length, start + token.length);
  });
}

// ── Agent Step Editor ────────────────────────────────────────────────

export const AgentStepEditor = memo(function AgentStepEditor({
  step,
  agents,
  modelOptions,
  availableTools,
  availableSkills,
  availableVars,
  onPatch,
}: {
  step: DraftStep;
  agents: AgentDef[];
  modelOptions: string[];
  availableTools: string[];
  availableSkills: string[];
  availableVars: AvailableVar[];
  onPatch: (partial: Partial<DraftStep>) => void;
}) {
  const promptRef = useRef<HTMLTextAreaElement>(null);
  const [schemaError, setSchemaError] = useState<string | null>(null);
  useEffect(() => {
    setSchemaError(null);
  }, [step.key]);

  const isInlineAgent = step.agent?.type === 'inline';
  const inlineBp: InlineAgentBlueprint | null =
    step.agent?.type === 'inline' ? step.agent.blueprint : null;
  const savedAgentId = step.agent?.type === 'saved' ? step.agent.agent_id : '';

  const updateInlineBlueprint = (updates: Partial<InlineAgentBlueprint>) => {
    const base = inlineBp ?? makeInlineBlueprint({ name: step.label || step.key });
    onPatch({
      agent: { type: 'inline', blueprint: { ...base, ...updates } },
    });
  };

  const outputMode =
    step.output_schema == null
      ? 'text'
      : step.output_schema === 'json'
        ? 'json'
        : 'schema';

  return (
    <>
      <div className="wf-field">
        <span className="wf-label">Agent Source</span>
        <div className="wf-segmented" role="group" aria-label="Agent source">
          <button
            type="button"
            aria-pressed={isInlineAgent}
            onClick={() => {
              if (!isInlineAgent) {
                onPatch({
                  agent: {
                    type: 'inline',
                    blueprint: makeInlineBlueprint({
                      name: step.label || 'Specialist',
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
                onPatch({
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
                  name: step.label || inlineBp.name,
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
                onPatch({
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
                value={step.model_override}
                onChange={(e) => onPatch({ model_override: e.target.value })}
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
                value={step.max_iterations_override ?? ''}
                onChange={(e) =>
                  onPatch({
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
          value={step.instruction}
          placeholder="Write the task prompt. Click a variable chip below to insert {{input}} or upstream state keys."
          onChange={(e) => onPatch({ instruction: e.target.value })}
        />
        <div className="wf-var-chips" aria-label="Insert template variable">
          {availableVars.map((v) => (
            <button
              key={v.token}
              type="button"
              className="wf-var-chip"
              title={`Insert ${v.token} (from ${v.source})`}
              onClick={() =>
                insertTokenAtCursor(promptRef.current, step.instruction, v.token, (instruction) =>
                  onPatch({ instruction }),
                )
              }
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
                if (next === 'text') onPatch({ output_schema: null });
                else if (next === 'json') onPatch({ output_schema: 'json' });
                else
                  onPatch({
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
                key={step.key}
                id="step-json-schema"
                className="wf-textarea mono"
                spellCheck={false}
                aria-invalid={Boolean(schemaError)}
                defaultValue={JSON.stringify(step.output_schema, null, 2)}
                onChange={() => {
                  if (schemaError) setSchemaError(null);
                }}
                onBlur={(e) => {
                  try {
                    const parsed = JSON.parse(e.target.value);
                    setSchemaError(null);
                    onPatch({ output_schema: parsed });
                  } catch (err) {
                    setSchemaError(
                      err instanceof Error ? err.message : 'Invalid JSON schema — previous valid schema kept.',
                    );
                  }
                }}
              />
              {schemaError && (
                <div className="wf-help" role="alert" style={{ color: 'var(--danger)' }}>
                  Invalid JSON: {schemaError}
                </div>
              )}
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
              checked={step.exclusive_workspace === true}
              onChange={(e) => onPatch({ exclusive_workspace: e.target.checked })}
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
                value={step.retry.max_attempts}
                onChange={(e) =>
                  onPatch({
                    retry: {
                      ...step.retry,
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
                value={step.timeout_ms ? Math.round(step.timeout_ms / 1000) : ''}
                onChange={(e) => {
                  const sec = Number(e.target.value);
                  onPatch({
                    timeout_ms: sec > 0 ? sec * 1000 : null,
                  });
                }}
              />
            </div>
          </div>
        </div>
      </details>
    </>
  );
});

// ── Condition Router Editor ──────────────────────────────────────────

export const RouterStepEditor = memo(function RouterStepEditor({
  step,
  downstreamSteps,
  onPatch,
}: {
  step: DraftStep;
  downstreamSteps: DownstreamStepRef[];
  onPatch: (partial: Partial<DraftStep>) => void;
}) {
  const routerCfg: RouterConfig = {
    rules: Array.isArray((step.config?.router as RouterConfig | undefined)?.rules)
      ? (step.config.router as RouterConfig).rules
      : Array.isArray(step.config?.rules)
        ? (step.config.rules as RouterRule[])
        : [],
    default: Array.isArray((step.config?.router as RouterConfig | undefined)?.default)
      ? (step.config.router as RouterConfig).default
      : Array.isArray(step.config?.default)
        ? (step.config.default as string[])
        : [],
  };

  const updateRouter = (nextRouter: RouterConfig) => {
    onPatch({
      config: {
        ...step.config,
        rules: nextRouter.rules,
        default: nextRouter.default,
      },
    });
  };

  return (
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
  );
});

// ── Human Approval Step Editor ───────────────────────────────────────

export const ApprovalStepEditor = memo(function ApprovalStepEditor({
  step,
  availableVars,
  onPatch,
}: {
  step: DraftStep;
  availableVars: AvailableVar[];
  onPatch: (partial: Partial<DraftStep>) => void;
}) {
  const promptRef = useRef<HTMLTextAreaElement>(null);

  return (
    <div className="wf-subcard">
      <div className="wf-field">
        <label className="wf-label" htmlFor="approval-prompt">
          Review Prompt Shown to User
        </label>
        <textarea
          ref={promptRef}
          id="approval-prompt"
          className="wf-textarea"
          value={step.instruction}
          placeholder="Explain what the user should review. Use {{variables}} to include upstream outputs."
          onChange={(e) => onPatch({ instruction: e.target.value })}
        />
        <div className="wf-var-chips">
          {availableVars.map((v) => (
            <button
              key={v.token}
              type="button"
              className="wf-var-chip"
              onClick={() =>
                insertTokenAtCursor(promptRef.current, step.instruction, v.token, (instruction) =>
                  onPatch({ instruction }),
                )
              }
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
            value={String(step.config?.approve_label ?? 'Approve & Continue')}
            onChange={(e) =>
              onPatch({
                config: { ...step.config, approve_label: e.target.value },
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
            value={String(step.config?.reject_label ?? 'Reject')}
            onChange={(e) =>
              onPatch({
                config: { ...step.config, reject_label: e.target.value },
              })
            }
          />
        </div>
      </div>
      <div className="wf-help">
        When the workflow reaches this gate, an interactive Approval card appears in{' '}
        <strong>Test &amp; Run</strong>. The user&apos;s decision (<code>approved</code>,{' '}
        <code>feedback</code>) is written to{' '}
        <code>{`{{${step.output_key || step.key}}}`}</code>.
      </div>
    </div>
  );
});

// ── Loop Agent Step Editor ───────────────────────────────────────────

export const LoopStepEditor = memo(function LoopStepEditor({
  step,
  onPatch,
}: {
  step: DraftStep;
  onPatch: (partial: Partial<DraftStep>) => void;
}) {
  const loopBodySteps: DraftStep[] = Array.isArray(step.config?.body_steps)
    ? (step.config.body_steps as Partial<DraftStep>[]).map((s, idx) => normalizeStep(s, idx))
    : [];

  const updateLoopConfig = (updates: Record<string, unknown>) => {
    onPatch({
      config: {
        ...step.config,
        ...updates,
      },
    });
  };

  return (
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
            value={Number(step.config?.max_iterations ?? 3)}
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
            value={String(step.config?.exit_field ?? '')}
            onChange={(e) => updateLoopConfig({ exit_field: e.target.value })}
          />
        </div>
      </div>

      <div className="wf-help">
        Runs the body steps sequentially up to Max Iterations, passing{' '}
        <code>{'{{iteration}}'}</code> and <code>{'{{previous_output}}'}</code> each round. Stops
        early if an agent outputs <code>EXIT_LOOP</code> or the exit field matches.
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
  );
});

// ── Final Output Step Editor ─────────────────────────────────────────

export const OutputStepEditor = memo(function OutputStepEditor({
  step,
  availableVars,
  onPatch,
}: {
  step: DraftStep;
  availableVars: AvailableVar[];
  onPatch: (partial: Partial<DraftStep>) => void;
}) {
  const promptRef = useRef<HTMLTextAreaElement>(null);

  return (
    <div className="wf-subcard">
      <div className="wf-field">
        <label className="wf-label" htmlFor="output-template">
          Output Format Template (Optional)
        </label>
        <textarea
          ref={promptRef}
          id="output-template"
          className="wf-textarea"
          value={step.instruction}
          placeholder="Leave blank to return upstream output directly, or compose with {{variables}}."
          onChange={(e) => onPatch({ instruction: e.target.value })}
        />
        <div className="wf-var-chips">
          {availableVars.map((v) => (
            <button
              key={v.token}
              type="button"
              className="wf-var-chip"
              onClick={() =>
                insertTokenAtCursor(promptRef.current, step.instruction, v.token, (instruction) =>
                  onPatch({ instruction }),
                )
              }
            >
              {v.token}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
});
