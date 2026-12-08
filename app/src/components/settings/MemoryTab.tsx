import { useState, useEffect, useRef, useMemo, useCallback } from 'react';
import { useSelector, useDispatch } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import { RootState, AppDispatch } from '../../store';
import { saveConfig, type MemoryConfig } from '../../features/settings/settingsSlice';
import { parseMarkdown } from '../chat/MarkdownContent';
import DatabaseIcon from 'lucide-react/dist/esm/icons/database.mjs';
import BrainIcon from 'lucide-react/dist/esm/icons/brain.mjs';
import LayersIcon from 'lucide-react/dist/esm/icons/layers.mjs';
import TypeIcon from 'lucide-react/dist/esm/icons/type.mjs';
import MergeIcon from 'lucide-react/dist/esm/icons/merge.mjs';
import ZapIcon from 'lucide-react/dist/esm/icons/zap.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import StarIcon from 'lucide-react/dist/esm/icons/star.mjs';
import ServerIcon from 'lucide-react/dist/esm/icons/server.mjs';
import FileTextIcon from 'lucide-react/dist/esm/icons/file-text.mjs';
import RefreshIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import PlayIcon from 'lucide-react/dist/esm/icons/play.mjs';
import FastForwardIcon from 'lucide-react/dist/esm/icons/fast-forward.mjs';
import AlertTriangleIcon from 'lucide-react/dist/esm/icons/alert-triangle.mjs';
import HistoryIcon from 'lucide-react/dist/esm/icons/history.mjs';
import PinIcon from 'lucide-react/dist/esm/icons/pin.mjs';
import RotateCcwIcon from 'lucide-react/dist/esm/icons/rotate-ccw.mjs';
import SparklesIcon from 'lucide-react/dist/esm/icons/sparkles.mjs';

interface ReflectionStatus {
  enabled: boolean;
  configured_enabled: boolean;
  effective_model: string;
  config_error: string;
  status: string;
  pending_messages: number;
  summaries_created: number;
  durable_facts_created: number;
  pinned_conflicts: number;
  last_success_at: string;
  last_error: string;
}

interface FlushReport {
  batches_processed: number;
  remaining_pending: number;
}

interface ReorganizeReport {
  before_chars: number;
  after_chars: number;
  backup_available: boolean;
  content: string;
}

interface MemoryChangeEntry {
  id: string;
  action: 'add' | 'update' | 'delete' | 'conflict_pinned' | string;
  fact_key: string;
  short_id: string;
  section: string;
  scope: string;
  old_content: string;
  new_content: string;
  reason: string;
  source_session: string;
  undone: boolean;
  pinned: boolean;
  created_at: string;
}

interface DurableFactEntry {
  fact_key: string;
  short_id: string;
  content: string;
  section: string;
  scope: string;
  status: string;
  pinned: boolean;
  source_session: string;
  updated_at: string;
  created_at: string;
}

function resolveReflectionEnabled(memory: MemoryConfig): boolean {
  const mode = (memory.mode ?? 'standard').toLowerCase();
  if (mode === 'stateless') return false;
  if (typeof memory.reflection?.enabled === 'boolean') {
    return memory.reflection.enabled;
  }
  return mode === 'deep' && Boolean(memory.reflection?.reflection_model?.trim());
}

function resolveProactiveRecall(memory: MemoryConfig): boolean {
  const mode = (memory.mode ?? 'standard').toLowerCase();
  if (mode === 'stateless') return false;
  if (typeof memory.proactive_recall === 'boolean') {
    return memory.proactive_recall;
  }
  return mode === 'deep';
}

export default function MemoryTab() {
  const config = useSelector((state: RootState) => state.settings.config);
  const dispatch = useDispatch<AppDispatch>();

  const [agverseContent, setAgverseContent] = useState<string>('');
  const [loadingMd, setLoadingMd] = useState(true);
  const [hasBackup, setHasBackup] = useState(false);
  const [reorganizing, setReorganizing] = useState(false);
  const [agverseNotice, setAgverseNotice] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [flushing, setFlushing] = useState(false);
  const [flushNotice, setFlushNotice] = useState<string | null>(null);
  const [reflectionStatus, setReflectionStatus] = useState<ReflectionStatus | null>(null);
  const [changes, setChanges] = useState<MemoryChangeEntry[]>([]);
  const [durableFacts, setDurableFacts] = useState<DurableFactEntry[]>([]);
  const [historyView, setHistoryView] = useState<'changes' | 'facts'>('changes');

  const loadAgverseMd = useCallback(async () => {
    setLoadingMd(true);
    try {
      const [content, backupExists] = await Promise.all([
        invoke<string>('get_agverse_md'),
        invoke<boolean>('has_agverse_md_backup').catch(() => false),
      ]);
      setAgverseContent(content);
      setHasBackup(backupExists);
    } catch (err) {
      console.error('Failed to load agverse.md', err);
      setAgverseContent('');
    } finally {
      setLoadingMd(false);
    }
  }, []);

  const loadReflectionStatus = useCallback(async () => {
    try {
      setReflectionStatus(await invoke<ReflectionStatus>('get_reflection_status'));
    } catch (err) {
      console.error('Failed to load reflection status', err);
    }
  }, []);

  const loadHistoryData = useCallback(async () => {
    try {
      const [changeRows, factRows] = await Promise.all([
        invoke<MemoryChangeEntry[]>('get_memory_changes', { limit: 40 }),
        invoke<DurableFactEntry[]>('list_durable_facts', { limit: 100 }),
      ]);
      setChanges(changeRows);
      setDurableFacts(factRows);
    } catch (err) {
      console.error('Failed to load memory history', err);
    }
  }, []);

  const refreshAll = useCallback(async () => {
    await Promise.all([loadReflectionStatus(), loadHistoryData(), loadAgverseMd()]);
  }, [loadReflectionStatus, loadHistoryData, loadAgverseMd]);

  useEffect(() => {
    refreshAll();
    const timer = window.setInterval(loadReflectionStatus, 10_000);
    return () => window.clearInterval(timer);
  }, [refreshAll, loadReflectionStatus]);

  const validModelKeys = useMemo(() => {
    const set = new Set<string>();
    if (!config) return set;
    Object.entries(config.providers).forEach(([providerKey, provider]) => {
      Object.keys(provider.models ?? {}).forEach((modelKey) => {
        set.add(`${providerKey}/${modelKey}`);
      });
    });
    return set;
  }, [config]);

  if (!config) {
    return (
      <div className="settings-tab-content">
        <div className="settings-empty">No configuration loaded.</div>
      </div>
    );
  }

  const memory = config.memory;

  const persistMemoryPatch = async (patch: Partial<MemoryConfig>) => {
    if (!config || !memory) return;
    setSaving(true);
    setFlushNotice(null);
    const updatedMemory: MemoryConfig = {
      ...memory,
      ...patch,
    };
    try {
      await dispatch(saveConfig({ ...config, memory: updatedMemory })).unwrap();
      await loadReflectionStatus();
    } catch (e) {
      console.error('Failed to update memory settings', e);
    } finally {
      setSaving(false);
    }
  };

  const handleEnableMemory = async () => {
    const newConfig = {
      ...config,
      memory: {
        db_path: '~/.agverse/memory.db',
        embedding_model: 'BAAI/bge-small-en-v1.5',
        max_core_blocks: 5,
        default_block_max_chars: 2000,
        consolidation_enabled: true,
        embedding_enabled: true,
        mode: 'standard',
        proactive_recall: false,
        reflection: {
          enabled: false,
          trigger_message_count: 20,
          reflection_model: undefined,
        },
      },
    };
    setSaving(true);
    try {
      await dispatch(saveConfig(newConfig)).unwrap();
      await refreshAll();
    } catch (e) {
      console.error('Failed to enable memory', e);
    } finally {
      setSaving(false);
    }
  };

  if (!memory) {
    return (
      <div className="settings-tab-content">
        <div className="settings-empty">
          <BrainIcon size={32} style={{ marginBottom: '12px', opacity: 0.5 }} />
          <p>Memory is not configured.</p>
          <p style={{ fontSize: '12px', marginTop: '8px', opacity: 0.6 }}>
            Enable it to give your agent durable cross-session memory.
          </p>
          <button
            className="btn btn-primary"
            style={{ marginTop: '16px' }}
            onClick={handleEnableMemory}
            disabled={saving}
          >
            Enable Memory
          </button>
        </div>
      </div>
    );
  }

  const isStateless = (memory.mode ?? 'standard').toLowerCase() === 'stateless';
  const reflectionEnabled = resolveReflectionEnabled(memory);
  const proactiveRecallEnabled = resolveProactiveRecall(memory);
  const configuredReflectionModel = memory.reflection?.reflection_model?.trim() ?? '';
  const isModelMissing =
    Boolean(configuredReflectionModel) &&
    configuredReflectionModel.toLowerCase() !== 'default' &&
    !validModelKeys.has(configuredReflectionModel);

  const pinnedConflicts = changes.filter((c) => c.action === 'conflict_pinned' && !c.undone);
  const regularChanges = changes.filter((c) => c.action !== 'conflict_pinned');
  const hasLegacyPendingSection = agverseContent.includes('# Pending Notes');

  const handleToggleMemoryEnabled = async (enabled: boolean) => {
    if (enabled) {
      await persistMemoryPatch({
        mode: 'standard',
        proactive_recall: memory.proactive_recall ?? false,
      });
      await refreshAll();
    } else {
      await persistMemoryPatch({ mode: 'stateless' });
    }
  };

  const handleToggleReflection = async (enabled: boolean) => {
    const modelToKeep = isModelMissing ? undefined : memory.reflection?.reflection_model;
    await persistMemoryPatch({
      mode: 'standard',
      proactive_recall: proactiveRecallEnabled,
      reflection: {
        trigger_message_count: memory.reflection?.trigger_message_count ?? 20,
        reflection_model: modelToKeep,
        enabled,
      },
    });
  };

  const handleReflectionModelChange = async (modelKey: string) => {
    await persistMemoryPatch({
      mode: 'standard',
      proactive_recall: proactiveRecallEnabled,
      reflection: {
        trigger_message_count: memory.reflection?.trigger_message_count ?? 20,
        reflection_model: modelKey || undefined,
        enabled: true,
      },
    });
  };

  const handleRunReflectionNow = async () => {
    setFlushing(true);
    setFlushNotice(null);
    try {
      const report = await invoke<FlushReport>('trigger_reflection_now', { maxBatches: 5 });
      setFlushNotice(
        report.batches_processed > 0
          ? `Processed ${report.batches_processed} batch(es). ${report.remaining_pending} pending message(s) remaining.`
          : report.remaining_pending > 0
            ? `No batches completed (${report.remaining_pending} pending). Check status error below.`
            : 'All caught up — no pending messages.'
      );
      await refreshAll();
    } catch (err) {
      setFlushNotice(`Run failed: ${String(err)}`);
    } finally {
      setFlushing(false);
    }
  };

  const handleSkipBacklog = async () => {
    const pending = reflectionStatus?.pending_messages ?? 0;
    if (
      !window.confirm(
        `Skip ${pending} pending message(s) in the reflection backlog? Existing durable facts and chat history are kept; only the reflection cursor advances to now.`
      )
    ) {
      return;
    }
    try {
      const skipped = await invoke<number>('skip_reflection_backlog');
      setFlushNotice(`Skipped ${skipped} pending message(s).`);
      await loadReflectionStatus();
    } catch (err) {
      setFlushNotice(`Skip backlog failed: ${String(err)}`);
    }
  };

  const handleUndoChange = async (changeId: string) => {
    try {
      await invoke<boolean>('undo_memory_change', { changeId });
      await refreshAll();
    } catch (err) {
      console.error('Failed to undo memory change', err);
    }
  };

  const handleResolvePinnedConflict = async (changeId: string, applyNew: boolean) => {
    try {
      await invoke<boolean>('resolve_pinned_conflict', { changeId, applyNew });
      await refreshAll();
    } catch (err) {
      console.error('Failed to resolve pinned conflict', err);
    }
  };

  const handleTogglePin = async (factId: string, nextPinned: boolean) => {
    try {
      await invoke<boolean>('toggle_fact_pin', { factId, pinned: nextPinned });
      await loadHistoryData();
    } catch (err) {
      console.error('Failed to toggle pin', err);
    }
  };

  const handleReorganizeAgverseMd = async () => {
    setReorganizing(true);
    setAgverseNotice(null);
    try {
      const report = await invoke<ReorganizeReport>('reorganize_agverse_md');
      setAgverseContent(report.content);
      setHasBackup(report.backup_available);
      const deltaPct =
        report.before_chars > 0
          ? Math.round(((report.before_chars - report.after_chars) / report.before_chars) * 100)
          : 0;
      const pctText = deltaPct > 0 ? ` (-${deltaPct}%)` : '';
      setAgverseNotice(
        `Reorganized: ${report.before_chars.toLocaleString()} → ${report.after_chars.toLocaleString()} chars${pctText}. Previous version saved for 1-click restore.`
      );
    } catch (err) {
      setAgverseNotice(`AI Reorganize failed: ${String(err)}`);
    } finally {
      setReorganizing(false);
    }
  };

  const handleRestorePreviousAgverseMd = async () => {
    if (!window.confirm('Restore the previous agverse.md backup before the last AI Reorganize?')) {
      return;
    }
    setAgverseNotice(null);
    try {
      const restored = await invoke<string>('restore_previous_agverse_md');
      setAgverseContent(restored);
      setAgverseNotice('Restored previous agverse.md backup.');
    } catch (err) {
      setAgverseNotice(`Restore failed: ${String(err)}`);
    }
  };

  const effectiveStatusLabel = reflectionStatus?.config_error
    ? 'misconfigured'
    : reflectionStatus?.enabled
      ? reflectionStatus.status || 'idle'
      : 'disabled';

  return (
    <div className="settings-tab-content">
      {/* 1. Top-level Memory On / Off */}
      <div className="settings-section">
        <h3 className="settings-section-title">
          <ZapIcon size={14} /> Memory
        </h3>
        <div style={{ display: 'flex', gap: '8px', marginTop: '12px' }}>
          <button
            onClick={() => handleToggleMemoryEnabled(true)}
            disabled={saving}
            style={{
              flex: 1,
              padding: '12px',
              borderRadius: '8px',
              border: `2px solid ${!isStateless ? 'var(--accent)' : 'var(--border-color)'}`,
              background: !isStateless ? 'var(--accent-bg, rgba(99, 102, 241, 0.1))' : 'var(--bg-tertiary)',
              cursor: saving ? 'wait' : 'pointer',
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'flex-start',
              gap: '4px',
              color: 'var(--text-main)',
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: '6px' }}>
              <span style={{ fontWeight: 600, fontSize: '13px' }}>Memory Enabled</span>
              {!isStateless && <CheckIcon size={14} style={{ color: 'var(--accent)' }} />}
            </div>
            <span style={{ fontSize: '11px', color: 'var(--text-secondary)', textAlign: 'left', lineHeight: '1.35' }}>
              Persists core memory, agverse.md, and hybrid BM25/vector recall across sessions. Applies live.
            </span>
          </button>

          <button
            onClick={() => handleToggleMemoryEnabled(false)}
            disabled={saving}
            style={{
              flex: 1,
              padding: '12px',
              borderRadius: '8px',
              border: `2px solid ${isStateless ? 'var(--accent)' : 'var(--border-color)'}`,
              background: isStateless ? 'var(--accent-bg, rgba(99, 102, 241, 0.1))' : 'var(--bg-tertiary)',
              cursor: saving ? 'wait' : 'pointer',
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'flex-start',
              gap: '4px',
              color: 'var(--text-main)',
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: '6px' }}>
              <span style={{ fontWeight: 600, fontSize: '13px' }}>Stateless (Off)</span>
              {isStateless && <CheckIcon size={14} style={{ color: 'var(--accent)' }} />}
            </div>
            <span style={{ fontSize: '11px', color: 'var(--text-secondary)', textAlign: 'left', lineHeight: '1.35' }}>
              No memory persisted or injected. Every conversation starts completely fresh.
            </span>
          </button>
        </div>
      </div>

      {!isStateless && (
        <>
          {/* 2. Background Reflection — explicit toggle + model + live activity */}
          <div className="settings-section" style={{ marginTop: '20px' }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: '12px' }}>
              <h3 className="settings-section-title" style={{ marginBottom: 0 }}>
                <SparklesIcon size={14} /> Background Reflection
              </h3>
              <button
                onClick={() => handleToggleReflection(!reflectionEnabled)}
                disabled={saving}
                className={`badge badge-${reflectionEnabled ? 'enabled' : 'disabled'}`}
                style={{ cursor: saving ? 'wait' : 'pointer', border: 0, padding: '4px 10px', fontSize: '11px' }}
                title="Toggle automatic background memory extraction and updates"
              >
                {reflectionEnabled ? 'Enabled' : 'Disabled'}
              </button>
            </div>
            <p style={{ fontSize: '12px', marginTop: '8px', color: 'var(--text-secondary)', lineHeight: '1.4' }}>
              Automatically summarizes conversations and applies semantic memory patches (add / update / delete) to agverse.md. All changes are logged below with 1-click Undo and Pin protection.
            </p>

            {/* Missing / broken reflection_model warning */}
            {(reflectionStatus?.config_error || (reflectionEnabled && isModelMissing)) && (
              <div
                style={{
                  marginTop: '10px',
                  padding: '10px 12px',
                  borderRadius: '8px',
                  border: '1px solid var(--danger, #ef4444)',
                  background: 'rgba(239, 68, 68, 0.08)',
                  fontSize: '12px',
                  color: 'var(--text-main)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: '8px',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'flex-start', gap: '8px', color: 'var(--danger, #ef4444)' }}>
                  <AlertTriangleIcon size={15} style={{ flexShrink: 0, marginTop: '1px' }} />
                  <span>
                    {reflectionStatus?.config_error ||
                      `Configured reflection model "${configuredReflectionModel}" was not found in your providers.`}
                  </span>
                </div>
                <div>
                  <button
                    onClick={() => handleReflectionModelChange('')}
                    disabled={saving}
                    style={{
                      padding: '4px 10px',
                      borderRadius: '6px',
                      border: '1px solid var(--danger, #ef4444)',
                      background: 'transparent',
                      color: 'var(--danger, #ef4444)',
                      fontSize: '11px',
                      fontWeight: 600,
                      cursor: 'pointer',
                    }}
                  >
                    Switch to Default Model
                  </button>
                </div>
              </div>
            )}

            {reflectionEnabled && (
              <div style={{ marginTop: '12px' }}>
                <ReflectionModelSelector
                  config={config}
                  currentModel={configuredReflectionModel}
                  isModelMissing={isModelMissing}
                  onChange={handleReflectionModelChange}
                />
              </div>
            )}

            {reflectionStatus && (
              <div style={{ marginTop: '14px' }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: '8px' }}>
                  <span style={{ fontSize: '11px', fontWeight: 600, color: 'var(--text-secondary)' }}>
                    Reflection Activity
                  </span>
                  <div style={{ display: 'flex', alignItems: 'center', gap: '6px' }}>
                    {reflectionEnabled && reflectionStatus.enabled && (
                      <button
                        onClick={handleRunReflectionNow}
                        disabled={flushing}
                        style={miniBtnStyle}
                        title="Immediately process pending batches now"
                      >
                        <PlayIcon size={11} />
                        {flushing ? 'Running…' : 'Run Now'}
                      </button>
                    )}
                    {reflectionStatus.pending_messages > 0 && (
                      <button
                        onClick={handleSkipBacklog}
                        disabled={flushing}
                        style={miniBtnStyle}
                        title="Advance reflection cursor to skip stale backlog messages"
                      >
                        <FastForwardIcon size={11} />
                        Skip Backlog
                      </button>
                    )}
                    <button
                      onClick={refreshAll}
                      style={miniBtnStyle}
                      title="Refresh status"
                    >
                      <RefreshIcon size={11} />
                    </button>
                  </div>
                </div>

                <div style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: '8px' }}>
                  <ReflectionMetric label="Pending Messages" value={reflectionStatus.pending_messages} />
                  <ReflectionMetric label="Summaries" value={reflectionStatus.summaries_created} />
                  <ReflectionMetric label="Durable Facts" value={reflectionStatus.durable_facts_created} />
                </div>

                <div style={{ marginTop: '8px', fontSize: '11px', color: 'var(--text-secondary)', lineHeight: 1.4 }}>
                  Status: <strong>{effectiveStatusLabel}</strong>
                  {reflectionStatus.effective_model && ` · Model: ${reflectionStatus.effective_model}`}
                  {reflectionStatus.last_success_at &&
                    ` · Last success: ${new Date(reflectionStatus.last_success_at).toLocaleString()}`}
                </div>
                {flushNotice && (
                  <div style={{ marginTop: '6px', fontSize: '11px', color: 'var(--accent)' }}>
                    {flushNotice}
                  </div>
                )}
                {reflectionStatus.status === 'error' && reflectionStatus.last_error && (
                  <div style={{ marginTop: '6px', fontSize: '11px', color: 'var(--danger, #ef4444)' }}>
                    Last error: {reflectionStatus.last_error}
                  </div>
                )}
              </div>
            )}
          </div>

          {/* 3. Pinned Rule Conflicts (only shown when background reflection hit a pinned rule) */}
          {pinnedConflicts.length > 0 && (
            <div
              className="settings-section"
              style={{
                marginTop: '20px',
                border: '1px solid rgba(245, 158, 11, 0.45)',
                borderRadius: '8px',
                padding: '12px',
                background: 'rgba(245, 158, 11, 0.06)',
              }}
            >
              <h3 className="settings-section-title" style={{ color: '#d97706', marginBottom: '8px' }}>
                <AlertTriangleIcon size={14} /> Pinned Rule Conflicts ({pinnedConflicts.length})
              </h3>
              <p style={{ fontSize: '11px', color: 'var(--text-secondary)', marginBottom: '10px' }}>
                Background reflection noticed a potential change to a pinned rule and kept your pinned version safe. Choose whether to update or dismiss.
              </p>
              <div style={{ display: 'flex', flexDirection: 'column', gap: '8px' }}>
                {pinnedConflicts.map((c) => (
                  <div
                    key={c.id}
                    style={{
                      padding: '10px',
                      borderRadius: '6px',
                      background: 'var(--bg-tertiary)',
                      border: '1px solid var(--border-color)',
                      fontSize: '12px',
                    }}
                  >
                    <div style={{ fontSize: '10px', color: 'var(--text-secondary)', marginBottom: '4px' }}>
                      {c.section} · {new Date(c.created_at).toLocaleString()}
                    </div>
                    <div style={{ marginBottom: '4px' }}>
                      <strong>Pinned:</strong> {c.old_content}
                    </div>
                    <div style={{ marginBottom: '6px' }}>
                      <strong>Proposed:</strong>{' '}
                      {c.new_content ? c.new_content : <em>(delete this fact)</em>}
                    </div>
                    {c.reason && (
                      <div style={{ fontSize: '11px', color: 'var(--text-secondary)', marginBottom: '8px' }}>
                        Reason: {c.reason}
                      </div>
                    )}
                    <div style={{ display: 'flex', gap: '6px' }}>
                      <button
                        onClick={() => handleResolvePinnedConflict(c.id, false)}
                        style={miniBtnStyle}
                      >
                        Keep Pinned
                      </button>
                      <button
                        onClick={() => handleResolvePinnedConflict(c.id, true)}
                        style={{
                          ...miniBtnStyle,
                          borderColor: 'var(--accent)',
                          color: 'var(--accent)',
                        }}
                      >
                        {c.new_content ? 'Update Pinned Rule' : 'Delete Pinned Rule'}
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            </div>
          )}

          {/* 4. Orthogonal Recall & Storage Options */}
          <div className="settings-section" style={{ marginTop: '20px' }}>
            <h3 className="settings-section-title">
              <BrainIcon size={14} /> Recall &amp; Storage
            </h3>

            <div className="settings-field">
              <SearchIcon size={12} />
              <label className="settings-label">Proactive Recall</label>
              <div className="settings-value" style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
                <span
                  className={`badge badge-${proactiveRecallEnabled ? 'enabled' : 'disabled'}`}
                  style={{ cursor: saving ? 'wait' : 'pointer' }}
                  onClick={() =>
                    persistMemoryPatch({
                      mode: 'standard',
                      proactive_recall: !proactiveRecallEnabled,
                    })
                  }
                >
                  {proactiveRecallEnabled ? 'Auto-Inject' : 'On-Demand (Recommended)'}
                </span>
              </div>
            </div>

            <div className="settings-field">
              <MergeIcon size={12} />
              <label className="settings-label">Consolidation</label>
              <div className="settings-value">
                <span
                  className={`badge badge-${memory.consolidation_enabled ? 'enabled' : 'disabled'}`}
                  style={{ cursor: saving ? 'wait' : 'pointer' }}
                  onClick={() =>
                    persistMemoryPatch({
                      consolidation_enabled: !memory.consolidation_enabled,
                    })
                  }
                >
                  {memory.consolidation_enabled ? 'Enabled' : 'Disabled'}
                </span>
              </div>
            </div>

            <div className="settings-field">
              <BrainIcon size={12} />
              <label className="settings-label">Vector Embedding</label>
              <div className="settings-value">
                <span
                  className={`badge badge-${memory.embedding_enabled ? 'enabled' : 'disabled'}`}
                  style={{ cursor: saving ? 'wait' : 'pointer' }}
                  onClick={() =>
                    persistMemoryPatch({
                      embedding_enabled: !memory.embedding_enabled,
                    })
                  }
                >
                  {memory.embedding_enabled ? 'Enabled' : 'Disabled (keyword search)'}
                </span>
              </div>
            </div>

            <div className="settings-field">
              <DatabaseIcon size={12} />
              <label className="settings-label">Database Path</label>
              <div className="settings-value">{memory.db_path}</div>
            </div>

            <div className="settings-field">
              <BrainIcon size={12} />
              <label className="settings-label">Embedding Model</label>
              <div className="settings-value">{memory.embedding_model}</div>
            </div>

            <div className="settings-field">
              <LayersIcon size={12} />
              <label className="settings-label">Max Core Blocks</label>
              <div className="settings-value">{memory.max_core_blocks}</div>
            </div>

            <div className="settings-field">
              <TypeIcon size={12} />
              <label className="settings-label">Block Max Chars</label>
              <div className="settings-value">{(memory.default_block_max_chars ?? 0).toLocaleString()}</div>
            </div>
          </div>

          {/* 5. Recent Memory Changes (Undo) & Durable Facts (Pin) */}
          <div className="settings-section" style={{ marginTop: '20px' }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: '10px' }}>
              <h3 className="settings-section-title" style={{ marginBottom: 0 }}>
                <HistoryIcon size={14} /> Memory Changelog &amp; Pins
              </h3>
              <div style={{ display: 'flex', gap: '4px' }}>
                <button
                  onClick={() => setHistoryView('changes')}
                  style={{
                    ...miniBtnStyle,
                    borderColor: historyView === 'changes' ? 'var(--accent)' : 'var(--border-color)',
                    color: historyView === 'changes' ? 'var(--accent)' : 'var(--text-secondary)',
                  }}
                >
                  Recent Changes ({regularChanges.length})
                </button>
                <button
                  onClick={() => setHistoryView('facts')}
                  style={{
                    ...miniBtnStyle,
                    borderColor: historyView === 'facts' ? 'var(--accent)' : 'var(--border-color)',
                    color: historyView === 'facts' ? 'var(--accent)' : 'var(--text-secondary)',
                  }}
                >
                  Durable Facts ({durableFacts.length})
                </button>
              </div>
            </div>

            {historyView === 'changes' ? (
              regularChanges.length === 0 ? (
                <div style={{ fontSize: '12px', color: 'var(--text-secondary)', padding: '10px 0' }}>
                  No automatic memory changes recorded yet. When Background Reflection adds, updates, or removes a fact, it appears here with 1-click Undo and Pin controls.
                </div>
              ) : (
                <div style={{ display: 'flex', flexDirection: 'column', gap: '8px', maxHeight: '260px', overflowY: 'auto' }}>
                  {regularChanges.map((entry) => (
                    <div
                      key={entry.id}
                      style={{
                        padding: '9px 10px',
                        borderRadius: '6px',
                        background: 'var(--bg-tertiary)',
                        border: '1px solid var(--border-color)',
                        opacity: entry.undone ? 0.55 : 1,
                        fontSize: '12px',
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: '8px', marginBottom: '4px' }}>
                        <div style={{ display: 'flex', alignItems: 'center', gap: '6px', fontSize: '10px', color: 'var(--text-secondary)' }}>
                          <span
                            style={{
                              textTransform: 'uppercase',
                              fontWeight: 700,
                              color:
                                entry.action === 'add'
                                  ? '#10b981'
                                  : entry.action === 'update'
                                    ? 'var(--accent)'
                                    : 'var(--danger, #ef4444)',
                            }}
                          >
                            {entry.action}
                          </span>
                          <span>{entry.section}</span>
                          <span>· {new Date(entry.created_at).toLocaleString()}</span>
                        </div>
                        <div style={{ display: 'flex', gap: '4px' }}>
                          {!entry.undone && entry.action !== 'delete' && (
                            <button
                              onClick={() => handleTogglePin(entry.short_id, !entry.pinned)}
                              style={{
                                ...miniBtnStyle,
                                borderColor: entry.pinned ? 'var(--accent)' : 'var(--border-color)',
                                color: entry.pinned ? 'var(--accent)' : 'var(--text-secondary)',
                              }}
                              title={entry.pinned ? 'Unpin fact' : 'Pin fact so reflection will not overwrite it'}
                            >
                              <PinIcon size={10} />
                              {entry.pinned ? 'Pinned' : 'Pin'}
                            </button>
                          )}
                          {entry.undone ? (
                            <span style={{ fontSize: '10px', color: 'var(--text-secondary)' }}>Undone</span>
                          ) : (
                            <button
                              onClick={() => handleUndoChange(entry.id)}
                              style={miniBtnStyle}
                              title="Revert this change in SQLite and agverse.md"
                            >
                              <RotateCcwIcon size={10} />
                              Undo
                            </button>
                          )}
                        </div>
                      </div>
                      {entry.old_content && (
                        <div style={{ fontSize: '11px', color: 'var(--text-secondary)', textDecoration: 'line-through' }}>
                          {entry.old_content}
                        </div>
                      )}
                      {entry.new_content && <div style={{ color: 'var(--text-main)' }}>{entry.new_content}</div>}
                      {entry.reason && (
                        <div style={{ fontSize: '11px', color: 'var(--text-secondary)', marginTop: '3px' }}>
                          {entry.reason}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              )
            ) : durableFacts.length === 0 ? (
              <div style={{ fontSize: '12px', color: 'var(--text-secondary)', padding: '10px 0' }}>
                No tracked durable facts yet.
              </div>
            ) : (
              <div style={{ display: 'flex', flexDirection: 'column', gap: '6px', maxHeight: '260px', overflowY: 'auto' }}>
                {durableFacts.map((fact) => (
                  <div
                    key={fact.fact_key}
                    style={{
                      padding: '8px 10px',
                      borderRadius: '6px',
                      background: 'var(--bg-tertiary)',
                      border: `1px solid ${fact.pinned ? 'var(--accent)' : 'var(--border-color)'}`,
                      display: 'flex',
                      alignItems: 'flex-start',
                      justifyContent: 'space-between',
                      gap: '10px',
                      fontSize: '12px',
                    }}
                  >
                    <div style={{ flex: 1 }}>
                      <div style={{ fontSize: '10px', color: 'var(--text-secondary)', marginBottom: '2px' }}>
                        {fact.section} · {fact.scope}
                      </div>
                      <div style={{ color: 'var(--text-main)' }}>{fact.content}</div>
                    </div>
                    <button
                      onClick={() => handleTogglePin(fact.short_id, !fact.pinned)}
                      style={{
                        ...miniBtnStyle,
                        flexShrink: 0,
                        borderColor: fact.pinned ? 'var(--accent)' : 'var(--border-color)',
                        color: fact.pinned ? 'var(--accent)' : 'var(--text-secondary)',
                      }}
                      title={fact.pinned ? 'Unpin fact' : 'Pin fact against automatic reflection edits'}
                    >
                      <PinIcon size={10} />
                      {fact.pinned ? 'Pinned' : 'Pin'}
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          {/* 6. Core Memory (agverse.md) — live markdown view */}
          <div className="settings-section" style={{ marginTop: '20px' }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: '8px' }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
                <h3 className="settings-section-title" style={{ marginBottom: 0 }}>
                  <FileTextIcon size={14} /> Core Memory (agverse.md)
                </h3>
                {agverseContent && (
                  <span
                    style={{
                      fontSize: '10px',
                      padding: '2px 6px',
                      borderRadius: '999px',
                      border: '1px solid var(--border-color)',
                      color:
                        agverseContent.length > 4000
                          ? 'var(--danger, #ef4444)'
                          : agverseContent.length > 3400
                            ? '#d97706'
                            : 'var(--text-secondary)',
                    }}
                    title="Always-on per-turn injection budget is 4,000 characters"
                  >
                    {agverseContent.length.toLocaleString()} / 4,000 chars
                  </span>
                )}
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: '6px', flexWrap: 'wrap' }}>
                {hasLegacyPendingSection && (
                  <>
                    <button
                      onClick={async () => {
                        try {
                          await invoke<number>('promote_agverse_pending_notes');
                          await loadAgverseMd();
                        } catch (err) {
                          console.error('Failed to promote pending notes', err);
                        }
                      }}
                      style={miniBtnStyle}
                      title="Promote legacy Pending Notes into standard sections"
                    >
                      Promote Legacy Pending
                    </button>
                    <button
                      onClick={async () => {
                        if (!window.confirm('Clear legacy Pending Notes from agverse.md?')) return;
                        try {
                          await invoke<number>('clear_agverse_pending_notes');
                          await loadAgverseMd();
                        } catch (err) {
                          console.error('Failed to clear pending notes', err);
                        }
                      }}
                      style={{ ...miniBtnStyle, color: 'var(--danger, #ef4444)' }}
                      title="Remove legacy Pending Notes section"
                    >
                      Clear Legacy Pending
                    </button>
                  </>
                )}
                {agverseContent && (
                  <button
                    onClick={handleReorganizeAgverseMd}
                    disabled={reorganizing || loadingMd}
                    style={{
                      ...miniBtnStyle,
                      borderColor: 'var(--accent)',
                      color: 'var(--accent)',
                    }}
                    title="Use AI to deduplicate, unify language, prune empty sections & stale logs, and save a backup for 1-click restore"
                  >
                    <SparklesIcon size={11} />
                    {reorganizing ? 'Reorganizing…' : 'AI Reorganize'}
                  </button>
                )}
                {hasBackup && (
                  <button
                    onClick={handleRestorePreviousAgverseMd}
                    disabled={reorganizing || loadingMd}
                    style={miniBtnStyle}
                    title="Restore agverse.md to the backup saved before the last reorganize"
                  >
                    <RotateCcwIcon size={11} />
                    Restore Previous
                  </button>
                )}
                <button
                  onClick={async () => {
                    try {
                      await invoke('maintain_agverse_md');
                      await loadAgverseMd();
                    } catch (err) {
                      console.error('Failed to maintain agverse.md', err);
                    }
                  }}
                  style={miniBtnStyle}
                  title="Canonicalize bilingual headings, prune empty sections, and trim oversized bullets"
                >
                  Maintain
                </button>
                <button
                  onClick={loadAgverseMd}
                  disabled={loadingMd}
                  style={miniBtnStyle}
                >
                  <RefreshIcon size={11} className={loadingMd ? 'settings-spinner' : ''} />
                  Refresh
                </button>
              </div>
            </div>
            {agverseNotice && (
              <div
                style={{
                  marginTop: '8px',
                  fontSize: '11px',
                  color: agverseNotice.includes('failed') ? 'var(--danger, #ef4444)' : 'var(--accent)',
                }}
              >
                {agverseNotice}
              </div>
            )}
            {loadingMd ? (
              <div className="settings-empty" style={{ padding: '20px 0', fontSize: '13px' }}>
                Loading...
              </div>
            ) : agverseContent ? (
              <div
                className="agverse-md-view assistant-msg"
                style={{ fontSize: '12px', lineHeight: '1.5', padding: '8px 0' }}
                dangerouslySetInnerHTML={parseMarkdown(agverseContent)}
              />
            ) : (
              <div className="settings-empty" style={{ padding: '20px 0', fontSize: '13px' }}>
                agverse.md not found. It will be created on first conversation.
              </div>
            )}
          </div>
        </>
      )}
    </div>
  );
}

const miniBtnStyle: React.CSSProperties = {
  background: 'transparent',
  border: '1px solid var(--border-color)',
  borderRadius: '6px',
  padding: '3px 8px',
  cursor: 'pointer',
  display: 'inline-flex',
  alignItems: 'center',
  gap: '4px',
  fontSize: '11px',
  color: 'var(--text-secondary)',
};

function ReflectionMetric({ label, value }: { label: string; value: number }) {
  return (
    <div style={{ padding: '8px', borderRadius: '6px', background: 'var(--bg-tertiary)', border: '1px solid var(--border-color)' }}>
      <div style={{ fontSize: '16px', fontWeight: 600 }}>{value}</div>
      <div style={{ fontSize: '10px', color: 'var(--text-secondary)', marginTop: '2px' }}>{label}</div>
    </div>
  );
}

// ── Reflection Model Dropdown ────────────────────────────────────────

function ReflectionModelSelector({
  config,
  currentModel,
  isModelMissing,
  onChange,
}: {
  config: NonNullable<ReturnType<typeof useSelector<RootState, any>>>;
  currentModel: string;
  isModelMissing: boolean;
  onChange: (key: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [search, setSearch] = useState('');
  const dropdownRef = useRef<HTMLDivElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    const handler = (e: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(e.target as Node)) {
        setOpen(false);
        setSearch('');
      }
    };
    document.addEventListener('mousedown', handler);
    return () => document.removeEventListener('mousedown', handler);
  }, [open]);

  useEffect(() => {
    if (open && searchInputRef.current) {
      searchInputRef.current.focus();
    }
  }, [open]);

  const groupedModels = useMemo(() => {
    const map = new Map<string, { key: string; displayName: string }[]>();
    if (!config) return map;
    Object.entries(config.providers).forEach(([providerKey, provider]: [string, any]) => {
      const items: { key: string; displayName: string }[] = [];
      Object.entries(provider.models ?? {}).forEach(([modelKey]: [string, any]) => {
        items.push({
          key: `${providerKey}/${modelKey}`,
          displayName: modelKey,
        });
      });
      if (items.length > 0) {
        map.set(provider.name || providerKey, items);
      }
    });
    return map;
  }, [config]);

  const filteredGroups = useMemo(() => {
    if (!search.trim()) return groupedModels;
    const q = search.toLowerCase();
    const result = new Map<string, { key: string; displayName: string }[]>();
    groupedModels.forEach((models, provider) => {
      const matched = models.filter(
        (m) => m.displayName.toLowerCase().includes(q) || m.key.toLowerCase().includes(q)
      );
      if (matched.length > 0) result.set(provider, matched);
    });
    return result;
  }, [groupedModels, search]);

  const handleSelect = useCallback(
    (key: string) => {
      setOpen(false);
      setSearch('');
      onChange(key);
    },
    [onChange]
  );

  const defaultDisplay = config.default_model
    ? config.default_model.includes('/')
      ? config.default_model.slice(config.default_model.indexOf('/') + 1)
      : config.default_model
    : 'Default';

  return (
    <div>
      <div style={{ fontSize: '11px', fontWeight: 600, color: 'var(--text-secondary)', marginBottom: '6px' }}>
        Reflection Model
      </div>
      <div ref={dropdownRef} className="model-selector-wrapper" style={{ position: 'relative' }}>
        <button
          className="model-selector"
          onClick={() => setOpen(!open)}
          style={{
            width: '100%',
            justifyContent: 'space-between',
            padding: '6px 10px',
            borderColor: isModelMissing ? 'var(--danger, #ef4444)' : undefined,
          }}
        >
          <span className="model-selector-text">
            {!currentModel ? (
              <span className="model-selector-name">Follow Default Model ({defaultDisplay})</span>
            ) : isModelMissing ? (
              <span style={{ color: 'var(--danger, #ef4444)' }}>Missing: {currentModel}</span>
            ) : (
              <span className="model-selector-name">{currentModel}</span>
            )}
          </span>
          <ChevronDownIcon size={12} className={`model-selector-chevron ${open ? 'open' : ''}`} />
        </button>

        {open && (
          <div
            className="model-dropdown"
            style={{ position: 'absolute', bottom: 'auto', top: 'calc(100% + 6px)', width: '100%', zIndex: 101 }}
          >
            <div className="model-dropdown-search">
              <SearchIcon size={14} />
              <input
                ref={searchInputRef}
                className="model-dropdown-search-input"
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder="Search models..."
              />
            </div>

            <div className="model-dropdown-list">
              <button
                className={`model-dropdown-item ${!currentModel ? 'selected' : ''}`}
                onClick={() => handleSelect('')}
              >
                <span className="model-dropdown-item-key">
                  Follow Default Model ({defaultDisplay})
                </span>
                {!currentModel && <StarIcon size={12} className="model-dropdown-item-star" />}
              </button>

              {Array.from(filteredGroups.entries()).map(([provider, models]) => (
                <div key={provider} className="model-dropdown-group">
                  <div className="model-dropdown-group-header">
                    <ServerIcon size={12} />
                    <span>{provider}</span>
                  </div>
                  {models.map((model) => (
                    <button
                      key={model.key}
                      className={`model-dropdown-item ${model.key === currentModel ? 'selected' : ''}`}
                      onClick={() => handleSelect(model.key)}
                    >
                      <span className="model-dropdown-item-key">{model.displayName}</span>
                      {model.key === currentModel && (
                        <StarIcon size={12} className="model-dropdown-item-star" />
                      )}
                    </button>
                  ))}
                </div>
              ))}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
