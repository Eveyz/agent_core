import { useState, useEffect, useCallback, useId, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useSelector } from 'react-redux';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import { RootState } from '../../store';
import type { AgentDef } from '../../features/agents/types';
import {
  AgentExecutionRulesFields,
  AgentIdentityPromptFields,
  AgentToolsPicker,
  createAgentFormState,
  useAgentCapabilities,
  type AgentFormState,
} from '../agents/AgentFormFields';
import { ModalDialog } from './ModalDialog';

export function NewAgentModal({
  isOpen,
  onClose,
  editingAgent,
  onSaved,
}: {
  isOpen: boolean;
  onClose: () => void;
  /** When provided, the modal edits an existing agent instead of creating one. */
  editingAgent?: AgentDef | null;
  onSaved?: (agent?: AgentDef) => void;
}) {
  const config = useSelector((state: RootState) => state.settings.config);
  const defaultModel = config?.default_model || '';
  const defaultModelRef = useRef(defaultModel);
  defaultModelRef.current = defaultModel;
  const editingAgentRef = useRef(editingAgent);
  editingAgentRef.current = editingAgent;

  const { skillsList, toolsList } = useAgentCapabilities(isOpen);
  const [form, setForm] = useState<AgentFormState>(() =>
    createAgentFormState(editingAgent, defaultModel),
  );
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const titleId = useId();

  const isEditing = !!editingAgent;
  const editingAgentId = editingAgent?.id ?? null;

  // Reset form only when opening or switching target agent (not on unrelated config refreshes).
  useEffect(() => {
    if (!isOpen) return;
    setForm(createAgentFormState(editingAgentRef.current, defaultModelRef.current));
    setError(null);
  }, [isOpen, editingAgentId]);

  const patchForm = useCallback((patch: Partial<AgentFormState>) => {
    setForm((prev) => ({ ...prev, ...patch }));
  }, []);

  const handleToolsChange = useCallback((selectedTools: string[]) => {
    setForm((prev) => ({ ...prev, selectedTools }));
  }, []);

  if (!isOpen) return null;

  const handleSave = async () => {
    if (!form.name.trim()) {
      setError('Agent name is required');
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const payload = {
        name: form.name.trim(),
        description: form.description.trim(),
        systemPrompt: form.prompt.trim(),
        model: form.model,
        skills: form.selectedSkills,
        tools: form.selectedTools,
        permissionMode: form.permissionMode,
        maxIterations: form.maxIterations,
        maxContextTokens: form.maxContextTokens,
        memoryEnabled: form.memoryEnabled,
      };
      if (isEditing && editingAgent) {
        await invoke('update_agent', { id: editingAgent.id, ...payload });
        onSaved?.();
      } else {
        const created = await invoke<AgentDef>('create_agent', payload);
        onSaved?.(created);
      }
      onClose();
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <ModalDialog
      open={isOpen}
      onClose={onClose}
      variant="modal"
      ariaLabelledBy={titleId}
      className="settings-modal"
      style={{ width: '620px', maxHeight: '85vh', overflowY: 'auto' }}
    >
      <div className="settings-modal-header">
        <h2 id={titleId} className="settings-modal-title">
          {isEditing ? 'Edit Agent' : 'New Agent'}
        </h2>
        <button type="button" className="settings-modal-close" onClick={onClose} aria-label="Close">
          <XIcon size={16} />
        </button>
      </div>

      <div
        className="settings-modal-body"
        style={{ display: 'block', padding: '20px 24px', overflowY: 'auto' }}
      >
        {error && (
          <div style={{ color: 'var(--danger)', fontSize: '13px', marginBottom: '12px' }}>
            {error}
          </div>
        )}

        <div style={{ display: 'flex', flexDirection: 'column', gap: '14px' }}>
          <AgentIdentityPromptFields
            form={form}
            config={config}
            skillsList={skillsList}
            onPatch={patchForm}
            variant="modal"
            autoFocusName
          />

          <div
            style={{
              borderTop: '1px solid var(--border-color)',
              paddingTop: '14px',
              marginTop: '4px',
            }}
          >
            <div
              style={{
                fontSize: '12px',
                fontWeight: 600,
                color: 'var(--text-muted)',
                marginBottom: '10px',
                textTransform: 'uppercase',
                letterSpacing: '0.5px',
              }}
            >
              Configuration
            </div>

            <AgentExecutionRulesFields form={form} onPatch={patchForm} layout="grid" />

            <div style={{ marginTop: '12px' }}>
              <AgentToolsPicker
                toolsList={toolsList}
                selectedTools={form.selectedTools}
                onChange={handleToolsChange}
                variant="modal"
              />
            </div>
          </div>
        </div>

        <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '8px', marginTop: '20px' }}>
          <button type="button" className="btn-secondary" onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className="btn-primary"
            onClick={() => void handleSave()}
            disabled={saving || !form.name.trim()}
          >
            {saving ? 'Saving...' : isEditing ? 'Save Changes' : 'Create Agent'}
          </button>
        </div>
      </div>
    </ModalDialog>
  );
}
