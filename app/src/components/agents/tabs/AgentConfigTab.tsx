import { useState, useEffect, useRef, useCallback } from 'react';
import { useSelector } from 'react-redux';
import { RootState } from '../../../store';
import { useAppDispatch } from '../../../hooks/useAppDispatch';
import type { AgentDef } from '../../../features/agents/types';
import { updateAgent } from '../../../features/agents/agentSlice';
import {
  AgentExecutionRulesFields,
  AgentIdentityPromptFields,
  AgentToolsPicker,
  createAgentFormState,
  useAgentCapabilities,
  type AgentFormState,
} from '../AgentFormFields';

interface AgentConfigTabProps {
  agent: AgentDef;
}

export function AgentConfigTab({ agent }: AgentConfigTabProps) {
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);
  const defaultModel = config?.default_model || '';

  const agentRef = useRef(agent);
  agentRef.current = agent;
  const defaultModelRef = useRef(defaultModel);
  defaultModelRef.current = defaultModel;

  const { skillsList, toolsList } = useAgentCapabilities(true);
  const [form, setForm] = useState<AgentFormState>(() =>
    createAgentFormState(agent, defaultModel),
  );
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [successMsg, setSuccessMsg] = useState('');
  const dirtyRef = useRef(false);
  const successTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(
    () => () => {
      if (successTimerRef.current) clearTimeout(successTimerRef.current);
    },
    [],
  );

  // Sync local state when switching agents OR when an external update arrives
  // while the form has no unsaved local edits.
  const syncedAgentRef = useRef({ id: agent.id, updatedAt: agent.updated_at });
  useEffect(() => {
    const idChanged = syncedAgentRef.current.id !== agent.id;
    const updatedChanged = syncedAgentRef.current.updatedAt !== agent.updated_at;
    if (!idChanged && (!updatedChanged || dirtyRef.current)) return;
    syncedAgentRef.current = { id: agent.id, updatedAt: agent.updated_at };
    dirtyRef.current = false;
    setForm(createAgentFormState(agentRef.current, defaultModelRef.current));
    if (idChanged) {
      setError(null);
      setSuccessMsg('');
    }
  }, [agent.id, agent.updated_at]);

  const patchForm = useCallback((patch: Partial<AgentFormState>) => {
    dirtyRef.current = true;
    setForm((prev) => ({ ...prev, ...patch }));
  }, []);

  const handleToolsChange = useCallback((selectedTools: string[]) => {
    dirtyRef.current = true;
    setForm((prev) => ({ ...prev, selectedTools }));
  }, []);

  const handleSave = async () => {
    if (!form.name.trim()) {
      setError('Agent name is required');
      return;
    }
    setSaving(true);
    setError(null);
    setSuccessMsg('');
    try {
      await dispatch(
        updateAgent({
          id: agent.id,
          name: form.name.trim(),
          description: form.description.trim(),
          system_prompt: form.prompt.trim(),
          model: form.model,
          skills: form.selectedSkills,
          tools: form.selectedTools,
          permission_mode: form.permissionMode,
          max_iterations: form.maxIterations,
          max_context_tokens: form.maxContextTokens,
          memory_enabled: form.memoryEnabled,
        }),
      ).unwrap();

      dirtyRef.current = false;
      setSuccessMsg('Configuration saved successfully.');
      if (successTimerRef.current) clearTimeout(successTimerRef.current);
      successTimerRef.current = setTimeout(() => setSuccessMsg(''), 3000);
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="agent-config-tab">
      {error && (
        <div
          style={{
            color: 'var(--danger)',
            fontSize: '13px',
            padding: '12px',
            background: 'var(--danger-bg)',
            borderRadius: '6px',
            marginBottom: '20px',
          }}
        >
          {error}
        </div>
      )}
      {successMsg && (
        <div
          style={{
            color: 'var(--success)',
            fontSize: '13px',
            padding: '12px',
            background: 'var(--success-bg)',
            borderRadius: '6px',
            marginBottom: '20px',
          }}
        >
          {successMsg}
        </div>
      )}

      <div style={{ display: 'grid', gridTemplateColumns: '2fr 1fr', gap: '40px' }}>
        <div style={{ display: 'flex', flexDirection: 'column', gap: '20px' }}>
          <AgentIdentityPromptFields
            form={form}
            config={config}
            skillsList={skillsList}
            onPatch={patchForm}
            variant="tab"
          />

          <div style={{ marginTop: '16px' }}>
            <button
              type="button"
              className="btn-primary"
              onClick={() => void handleSave()}
              disabled={saving || !form.name.trim()}
              style={{ padding: '10px 24px' }}
            >
              {saving ? 'Saving...' : 'Save Configuration'}
            </button>
          </div>
        </div>

        <div style={{ display: 'flex', flexDirection: 'column', gap: '20px' }}>
          <div
            style={{
              background: 'var(--overlay-0_02)',
              border: '1px solid var(--overlay-0_08)',
              borderRadius: '12px',
              padding: '20px',
            }}
          >
            <h3
              style={{
                fontSize: '14px',
                fontWeight: 600,
                color: 'var(--text-main)',
                margin: '0 0 16px 0',
              }}
            >
              Execution Rules
            </h3>

            <AgentExecutionRulesFields
              form={form}
              onPatch={patchForm}
              layout="stack"
              showPermissionHint
            />
          </div>

          <div
            style={{
              background: 'var(--overlay-0_02)',
              border: '1px solid var(--overlay-0_08)',
              borderRadius: '12px',
              padding: '20px',
            }}
          >
            <AgentToolsPicker
              toolsList={toolsList}
              selectedTools={form.selectedTools}
              onChange={handleToolsChange}
              variant="tab"
            />
          </div>
        </div>
      </div>
    </div>
  );
}
