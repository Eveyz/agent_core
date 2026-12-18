import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import WandIcon from 'lucide-react/dist/esm/icons/wand-2.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import ZapIcon from 'lucide-react/dist/esm/icons/zap.mjs';
import {
  MEMORY_MODES,
  PERMISSION_MODES,
  type AgentDef,
} from '../../features/agents/types';
import type { AppConfig } from '../../features/settings/settingsSlice';
import { useDropdownMenu } from '../../hooks/useDropdownMenu';
import { ModelPickerPopover } from '../ui/ModelPickerPopover';

interface SkillInfo {
  name: string;
  description: string;
  version?: string;
}

export interface AgentFormState {
  name: string;
  description: string;
  model: string;
  prompt: string;
  selectedSkills: string[];
  selectedTools: string[];
  permissionMode: string;
  memoryEnabled: number;
  maxIterations: number;
  maxContextTokens: number;
}

export function createAgentFormState(
  agent: AgentDef | null | undefined,
  defaultModel: string,
): AgentFormState {
  if (!agent) {
    return {
      name: '',
      description: '',
      model: defaultModel,
      prompt: '',
      selectedSkills: [],
      selectedTools: [],
      permissionMode: 'standard',
      memoryEnabled: 1,
      maxIterations: 50,
      maxContextTokens: 32000,
    };
  }
  return {
    name: agent.name,
    description: agent.description,
    model: agent.model ?? '',
    prompt: agent.system_prompt,
    selectedSkills: agent.skills || [],
    selectedTools: agent.tools || [],
    permissionMode: agent.permission_mode || 'standard',
    memoryEnabled: agent.memory_enabled ?? 1,
    maxIterations: agent.max_iterations || 50,
    maxContextTokens: agent.max_context_tokens || 32000,
  };
}

export function useAgentCapabilities(enabled = true) {
  const [skillsList, setSkillsList] = useState<Array<{ id: string; name: string }>>([]);
  const [toolsList, setToolsList] = useState<string[]>([]);

  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;

    void invoke<SkillInfo[]>('get_skills', { sessionId: null, workspace: null })
      .then((data) => {
        if (!cancelled) {
          setSkillsList(data.map((s) => ({ id: s.name, name: s.name })));
        }
      })
      .catch((e) => console.error(e));

    void invoke<string[]>('list_available_tools')
      .then((data) => {
        if (!cancelled) {
          setToolsList(data);
        }
      })
      .catch((e) => console.error(e));

    return () => {
      cancelled = true;
    };
  }, [enabled]);

  return { skillsList, toolsList };
}

function CheckboxIndicator({ checked, size = 14 }: { checked: boolean; size?: number }) {
  return (
    <div
      style={{
        width: `${size}px`,
        height: `${size}px`,
        borderRadius: size >= 14 ? '3px' : '2px',
        border: `1px solid ${checked ? 'var(--accent)' : 'var(--border-color)'}`,
        background: checked ? 'var(--accent)' : 'transparent',
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        flexShrink: 0,
      }}
    >
      {checked && (
        <svg
          width="10"
          height="10"
          viewBox="0 0 24 24"
          fill="none"
          stroke="white"
          strokeWidth="3"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <polyline points="20 6 9 17 4 12" />
        </svg>
      )}
    </div>
  );
}

export const AgentIdentityPromptFields = memo(function AgentIdentityPromptFields({
  form,
  config,
  skillsList,
  onPatch,
  variant = 'modal',
  autoFocusName = false,
}: {
  form: AgentFormState;
  config: AppConfig | null;
  skillsList: Array<{ id: string; name: string }>;
  onPatch: (patch: Partial<AgentFormState>) => void;
  variant?: 'modal' | 'tab';
  autoFocusName?: boolean;
}) {
  const [skillSearch, setSkillSearch] = useState('');
  const searchRef = useRef<HTMLInputElement>(null);

  const clearSkillSearch = useCallback(() => setSkillSearch(''), []);
  const skillMenu = useDropdownMenu({
    onClose: clearSkillSearch,
    closeOnFocusOut: true,
  });

  useEffect(() => {
    if (!skillMenu.open) return;
    const rafId = requestAnimationFrame(() =>
      searchRef.current?.focus({ preventScroll: true }),
    );
    return () => cancelAnimationFrame(rafId);
  }, [skillMenu.open]);

  const filteredSkills = useMemo(() => {
    const q = skillSearch.trim().toLowerCase();
    if (!q) return skillsList;
    return skillsList.filter((s) => s.name.toLowerCase().includes(q));
  }, [skillSearch, skillsList]);

  const toggleSkill = useCallback(
    (skillId: string) => {
      const exists = form.selectedSkills.includes(skillId);
      onPatch({
        selectedSkills: exists
          ? form.selectedSkills.filter((id) => id !== skillId)
          : [...form.selectedSkills, skillId],
      });
    },
    [form.selectedSkills, onPatch],
  );

  const handleModelChange = useCallback(
    (model: string) => onPatch({ model }),
    [onPatch],
  );

  const isTab = variant === 'tab';
  const labelStyle: React.CSSProperties = isTab
    ? { display: 'block', marginBottom: '8px', fontWeight: 500 }
    : { display: 'block', marginBottom: '4px' };

  return (
    <>
      <div>
        <label style={labelStyle}>
          Agent Name <span style={{ color: 'var(--danger)' }}>*</span>
        </label>
        <input
          className="settings-input"
          value={form.name}
          onChange={(e) => onPatch({ name: e.target.value })}
          placeholder="e.g. Code Reviewer"
          style={{ width: '100%' }}
          autoFocus={autoFocusName}
        />
      </div>

      <div>
        <label style={labelStyle}>Description</label>
        <input
          className="settings-input"
          value={form.description}
          onChange={(e) => onPatch({ description: e.target.value })}
          placeholder="What this agent does..."
          style={{ width: '100%' }}
        />
      </div>

      <div>
        <label style={labelStyle}>System Prompt</label>
        <div
          className="input-container"
          style={{ position: 'relative', marginTop: isTab ? undefined : '4px' }}
        >
          {form.selectedSkills.length > 0 && (
            <div
              style={{
                display: 'flex',
                gap: '6px',
                flexWrap: 'wrap',
                padding: '10px 14px',
                borderBottom: '1px solid var(--overlay-0_06)',
              }}
            >
              {form.selectedSkills.map((s) => (
                <div
                  key={s}
                  style={
                    isTab
                      ? {
                          display: 'flex',
                          alignItems: 'center',
                          gap: '4px',
                          background: 'rgba(139, 92, 246, 0.12)',
                          color: 'var(--violet-500)',
                          border: '1px solid rgba(139, 92, 246, 0.25)',
                          padding: '3px 8px',
                          borderRadius: '6px',
                          fontSize: '12px',
                          userSelect: 'none',
                        }
                      : {
                          display: 'flex',
                          alignItems: 'center',
                          gap: '4px',
                          background: 'var(--accent-subtle)',
                          color: 'var(--accent)',
                          padding: '3px 8px',
                          borderRadius: '6px',
                          fontSize: '12px',
                          userSelect: 'none',
                        }
                  }
                >
                  <span style={{ fontWeight: 500 }}>{s}</span>
                  <XIcon
                    size={14}
                    style={{ cursor: 'pointer', opacity: 0.7 }}
                    onClick={() => toggleSkill(s)}
                  />
                </div>
              ))}
            </div>
          )}

          <textarea
            className="chat-input"
            value={form.prompt}
            onChange={(e) => onPatch({ prompt: e.target.value })}
            placeholder="Instructions for the agent..."
            style={{
              color: 'var(--text-main)',
              minHeight: isTab ? '240px' : '100px',
              resize: 'none',
              borderTopLeftRadius: form.selectedSkills.length ? 0 : undefined,
              borderTopRightRadius: form.selectedSkills.length ? 0 : undefined,
            }}
          />

          <div
            className="input-actions"
            style={isTab ? { background: 'transparent' } : undefined}
          >
            <div className="input-actions-left">
              <ModelPickerPopover
                config={config}
                value={form.model}
                onChange={handleModelChange}
                defaultOptionLabel="Default Model"
                ariaLabel="Agent model"
              />

              <div className="skill-selector-wrapper" ref={skillMenu.wrapRef}>
                <button
                  ref={skillMenu.triggerRef}
                  type="button"
                  className="icon-btn"
                  onClick={skillMenu.toggle}
                  onKeyDown={skillMenu.handleTriggerKeyDown}
                  title="Attach skills"
                  aria-haspopup="menu"
                  aria-expanded={skillMenu.open}
                >
                  {isTab ? (
                    <ZapIcon size={16} style={{ color: 'var(--violet-500)' }} />
                  ) : (
                    <WandIcon size={16} />
                  )}
                </button>

                {skillMenu.open && (
                  <div className="model-dropdown-shell" style={{ zIndex: 101 }}>
                    <div
                      ref={skillMenu.menuRef}
                      role="menu"
                      aria-label="Attach skills"
                      className="model-dropdown"
                      style={{ width: '320px', overflow: 'hidden', padding: 0 }}
                      onKeyDown={skillMenu.handleMenuKeyDown}
                    >
                      <div className="model-dropdown-search" style={{ maxWidth: 'none' }}>
                        <SearchIcon size={14} aria-hidden="true" />
                        <input
                          ref={searchRef}
                          type="text"
                          className="model-dropdown-search-input"
                          placeholder="Search skills..."
                          value={skillSearch}
                          onChange={(e) => setSkillSearch(e.target.value)}
                          onKeyDown={(e) => {
                            if (e.key === 'Escape') {
                              e.preventDefault();
                              e.stopPropagation();
                              skillMenu.close(true);
                            }
                          }}
                        />
                      </div>
                      <div className="model-dropdown-list" style={{ maxHeight: '200px' }}>
                        {filteredSkills.map((s) => {
                          const isSelected = form.selectedSkills.includes(s.id);
                          return (
                            <button
                              key={s.id}
                              type="button"
                              role="menuitemcheckbox"
                              aria-checked={isSelected}
                              className={`model-dropdown-item${isSelected ? ' selected' : ''}`}
                              title={s.name}
                              onClick={() => toggleSkill(s.id)}
                              style={{ display: 'flex', gap: '8px', alignItems: 'center' }}
                            >
                              <CheckboxIndicator checked={isSelected} />
                              <span
                                className="model-dropdown-item-key"
                                style={{
                                  color: isSelected ? 'var(--accent)' : 'var(--text-main)',
                                  whiteSpace: 'nowrap',
                                  overflow: 'hidden',
                                  textOverflow: 'ellipsis',
                                  textAlign: 'left',
                                  flex: 1,
                                }}
                              >
                                {s.name}
                              </span>
                            </button>
                          );
                        })}
                        {filteredSkills.length === 0 && (
                          <div className="model-dropdown-empty">No skills found</div>
                        )}
                      </div>
                    </div>
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
    </>
  );
});

export const AgentExecutionRulesFields = memo(function AgentExecutionRulesFields({
  form,
  onPatch,
  layout = 'grid',
  showPermissionHint = false,
}: {
  form: AgentFormState;
  onPatch: (patch: Partial<AgentFormState>) => void;
  layout?: 'grid' | 'stack';
  showPermissionHint?: boolean;
}) {
  const labelStyle: React.CSSProperties =
    layout === 'stack'
      ? { display: 'block', marginBottom: '6px', fontSize: '13px', color: 'var(--text-muted)' }
      : { display: 'block', marginBottom: '4px', fontSize: '13px' };

  const containerStyle: React.CSSProperties =
    layout === 'stack'
      ? { display: 'flex', flexDirection: 'column', gap: '16px' }
      : { display: 'grid', gridTemplateColumns: '1fr 1fr', gap: '12px' };

  return (
    <div style={containerStyle}>
      <div>
        <label style={labelStyle}>Permission Mode</label>
        <select
          className="settings-input"
          value={form.permissionMode}
          onChange={(e) => onPatch({ permissionMode: e.target.value })}
          style={{ width: '100%' }}
        >
          {PERMISSION_MODES.map((m) => (
            <option key={m} value={m}>
              {m}
            </option>
          ))}
        </select>
        {showPermissionHint && (
          <p
            style={{
              margin: '7px 0 0',
              fontSize: '12px',
              color: 'var(--text-muted)',
              lineHeight: 1.45,
            }}
          >
            Controls when this agent asks for tool approval. Paranoid and standard ask more often;
            developer and permissive allow more operations; yolo runs without prompts.
          </p>
        )}
      </div>

      <div>
        <label style={labelStyle}>{layout === 'stack' ? 'Memory Strategy' : 'Memory'}</label>
        <select
          className="settings-input"
          value={form.memoryEnabled}
          onChange={(e) => onPatch({ memoryEnabled: Number(e.target.value) })}
          style={{ width: '100%' }}
        >
          {MEMORY_MODES.map((m) => (
            <option key={m.value} value={m.value}>
              {m.label}
            </option>
          ))}
        </select>
      </div>

      <div>
        <label style={labelStyle}>Max Iterations</label>
        <input
          className="settings-input"
          type="number"
          value={form.maxIterations}
          onChange={(e) => onPatch({ maxIterations: Number(e.target.value) })}
          min={1}
          style={{ width: '100%' }}
        />
      </div>

      <div>
        <label style={labelStyle}>Max Context Tokens</label>
        <input
          className="settings-input"
          type="number"
          value={form.maxContextTokens}
          onChange={(e) => onPatch({ maxContextTokens: Number(e.target.value) })}
          min={1000}
          step={1000}
          style={{ width: '100%' }}
        />
      </div>
    </div>
  );
});

export const AgentToolsPicker = memo(function AgentToolsPicker({
  toolsList,
  selectedTools,
  onChange,
  variant = 'modal',
}: {
  toolsList: string[];
  selectedTools: string[];
  onChange: (next: string[]) => void;
  variant?: 'modal' | 'tab';
}) {
  const [open, setOpen] = useState(false);
  const [toolSearch, setToolSearch] = useState('');

  const filteredTools = useMemo(() => {
    const q = toolSearch.trim().toLowerCase();
    if (!q) return toolsList;
    return toolsList.filter((t) => t.toLowerCase().includes(q));
  }, [toolSearch, toolsList]);

  const toggleTool = useCallback(
    (tool: string) => {
      if (selectedTools.includes(tool)) {
        onChange(selectedTools.filter((x) => x !== tool));
      } else {
        onChange([...selectedTools, tool]);
      }
    },
    [onChange, selectedTools],
  );

  const isTab = variant === 'tab';

  return (
    <>
      {isTab ? (
        <div
          style={{
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            margin: '0 0 16px 0',
          }}
        >
          <h3 style={{ fontSize: '14px', fontWeight: 600, color: 'var(--text-main)', margin: 0 }}>
            Tools Integration
          </h3>
          <button
            type="button"
            className="icon-btn"
            onClick={() => setOpen((v) => !v)}
            style={{ padding: '4px 10px', fontSize: '12px', background: 'var(--overlay-0_05)' }}
          >
            {open ? 'Done' : 'Manage'}
          </button>
        </div>
      ) : (
        <label
          style={{
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            marginBottom: '4px',
            fontSize: '13px',
          }}
        >
          <span>
            Tools{' '}
            {selectedTools.length === 0 && (
              <span style={{ color: 'var(--text-muted)' }}>(empty = inherit all)</span>
            )}
          </span>
          <button
            type="button"
            className="icon-btn"
            onClick={() => setOpen((v) => !v)}
            style={{ padding: '2px 8px', fontSize: '12px' }}
          >
            {open ? 'Done' : 'Select…'}
          </button>
        </label>
      )}

      {selectedTools.length === 0 ? (
        isTab ? (
          <div style={{ fontSize: '13px', color: 'var(--text-muted)', fontStyle: 'italic' }}>
            Inheriting all globally available tools.
          </div>
        ) : null
      ) : (
        <div
          style={{
            display: 'flex',
            gap: isTab ? '8px' : '6px',
            flexWrap: 'wrap',
            marginBottom: isTab ? undefined : '6px',
          }}
        >
          {selectedTools.map((t) => (
            <div
              key={t}
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: isTab ? '6px' : '4px',
                background: 'var(--accent-subtle)',
                color: 'var(--accent)',
                padding: isTab ? '4px 10px' : '3px 7px',
                borderRadius: isTab ? '6px' : '5px',
                fontSize: isTab ? '13px' : '12px',
              }}
            >
              <span>{t}</span>
              <XIcon
                size={12}
                style={{ cursor: 'pointer', opacity: 0.7 }}
                onClick={() => toggleTool(t)}
              />
            </div>
          ))}
        </div>
      )}

      {open && (
        <div
          style={
            isTab
              ? {
                  border: '1px solid var(--overlay-0_1)',
                  borderRadius: '8px',
                  maxHeight: '200px',
                  overflowY: 'auto',
                  padding: '8px',
                  marginTop: '12px',
                  background: 'var(--bg-main)',
                }
              : {
                  border: '1px solid var(--border-color)',
                  borderRadius: '6px',
                  maxHeight: '160px',
                  overflowY: 'auto',
                  padding: '4px',
                }
          }
        >
          <input
            type="text"
            className="settings-input"
            placeholder="Search tools..."
            value={toolSearch}
            onChange={(e) => setToolSearch(e.target.value)}
            style={{ width: '100%', marginBottom: isTab ? '8px' : '4px' }}
          />
          {filteredTools.map((t) => {
            const isSelected = selectedTools.includes(t);
            return (
              <button
                key={t}
                type="button"
                className={`model-dropdown-item${isSelected ? ' selected' : ''}`}
                onClick={() => toggleTool(t)}
                style={{
                  display: 'flex',
                  gap: isTab ? '10px' : '8px',
                  alignItems: 'center',
                  width: '100%',
                  padding: isTab ? '8px' : undefined,
                }}
              >
                <CheckboxIndicator checked={isSelected} size={isTab ? 14 : 12} />
                <span style={{ fontSize: isTab ? '13px' : '12px', textAlign: 'left' }}>{t}</span>
              </button>
            );
          })}
        </div>
      )}
    </>
  );
});
