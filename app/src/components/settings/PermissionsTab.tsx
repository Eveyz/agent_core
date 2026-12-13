import { useCallback, useEffect, useId, useMemo, useState } from 'react';
import { useSelector } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  fetchConfig,
  setPermissionLevel,
  type PermissionAuditEntry,
  type PermissionGovernanceSnapshot,
  type ToolPermissionPattern,
  type WhitelistEntry,
} from '../../features/settings/settingsSlice';
import {
  PERMISSION_LEVELS,
  resolveActivePermissionLevel,
} from '../../features/settings/permissionLevels';
import InfoIcon from 'lucide-react/dist/esm/icons/info.mjs';
import LockIcon from 'lucide-react/dist/esm/icons/lock.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import Trash2Icon from 'lucide-react/dist/esm/icons/trash-2.mjs';

const SANDBOX_MODES: Array<{
  id: 'workspace_write' | 'read_only' | 'off';
  label: string;
  desc: string;
}> = [
  {
    id: 'workspace_write',
    label: 'Workspace Write (Recommended)',
    desc: 'Kernel-enforced writes limited to workspace & temp dirs; blocks credential reads.',
  },
  {
    id: 'read_only',
    label: 'Read Only',
    desc: 'Blocks all filesystem writes from shell/REPL processes and protects host credentials.',
  },
  {
    id: 'off',
    label: 'Off',
    desc: 'Rely on application-layer permission rules only (no OS sandbox wrapper).',
  },
];

function extractPattern(entry: WhitelistEntry): ToolPermissionPattern {
  if (entry.pattern) return entry.pattern;
  return {
    tool_pattern: entry.tool_pattern ?? '*',
    commands: entry.commands ?? null,
    paths: null,
    hosts: null,
  };
}

function formatPatternLabel(pattern: ToolPermissionPattern): string {
  const parts: string[] = [];
  if (pattern.commands && pattern.commands.length > 0) {
    parts.push(`cmd: ${pattern.commands.join(', ')}`);
  }
  if (pattern.paths && pattern.paths.length > 0) {
    parts.push(`path: ${pattern.paths.join(', ')}`);
  }
  if (pattern.hosts && pattern.hosts.length > 0) {
    parts.push(`host: ${pattern.hosts.join(', ')}`);
  }
  if (parts.length === 0) return pattern.tool_pattern;
  return `${pattern.tool_pattern}(${parts.join(' · ')})`;
}

function formatTimestamp(ts: string): string {
  try {
    const d = new Date(ts);
    if (Number.isNaN(d.getTime())) return ts;
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  } catch {
    return ts;
  }
}

export default function PermissionsTab() {
  const config = useSelector((state: RootState) => state.settings.config);
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const activeProjectPath = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    if (!id) return undefined;
    return state.project.projects.find((p) => p.id === id)?.path;
  });
  const dispatch = useAppDispatch();

  const [governance, setGovernance] = useState<PermissionGovernanceSnapshot | null>(null);
  const [loadingGov, setLoadingGov] = useState(false);
  const [govError, setGovError] = useState<string | null>(null);
  const [savingSettings, setSavingSettings] = useState(false);

  const [whitelistScopeTab, setWhitelistScopeTab] = useState<'session' | 'project' | 'global'>('session');
  const [auditFilter, setAuditFilter] = useState<'all' | 'allow' | 'ask' | 'deny'>('all');

  const [newSandboxPath, setNewSandboxPath] = useState('');
  const [newBlacklistTool, setNewBlacklistTool] = useState('shell');
  const [newBlacklistConstraint, setNewBlacklistConstraint] = useState('');

  const sandboxPathInputId = useId();
  const blacklistToolId = useId();
  const blacklistConstraintId = useId();

  const loadGovernance = useCallback(async () => {
    setLoadingGov(true);
    setGovError(null);
    try {
      const snap = await invoke<PermissionGovernanceSnapshot>('get_permission_governance', {
        sessionId: activeSessionId ?? null,
        workspace: activeProjectPath ?? null,
      });
      setGovernance(snap);
    } catch (err) {
      setGovError(String(err));
    } finally {
      setLoadingGov(false);
    }
  }, [activeSessionId, activeProjectPath]);

  useEffect(() => {
    void loadGovernance();
  }, [loadGovernance]);

  const handleSelectLevel = (mode: string, autoAllow?: string) => {
    if (!config) return;
    dispatch(
      setPermissionLevel({
        mode,
        autoAllowUpTo: autoAllow,
        currentConfig: config,
      }),
    ).then(() => {
      void loadGovernance();
    });
  };

  const handleUpdateSandboxSettings = async (patch: {
    sandboxMode?: string;
    scrubSensitiveEnv?: boolean;
    sandboxPaths?: string[];
    protectedPaths?: string[];
  }) => {
    setSavingSettings(true);
    setGovError(null);
    try {
      await invoke('update_permission_settings', {
        sandboxMode: patch.sandboxMode ?? null,
        scrubSensitiveEnv: patch.scrubSensitiveEnv ?? null,
        sandboxPaths: patch.sandboxPaths ?? null,
        protectedPaths: patch.protectedPaths ?? null,
      });
      await Promise.all([dispatch(fetchConfig()), loadGovernance()]);
    } catch (err) {
      setGovError(String(err));
    } finally {
      setSavingSettings(false);
    }
  };

  const handleAddSandboxPath = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = newSandboxPath.trim();
    if (!trimmed) return;
    const current = governance?.sandbox_paths ?? config?.permissions.sandbox_paths ?? [];
    if (current.includes(trimmed)) {
      setNewSandboxPath('');
      return;
    }
    setNewSandboxPath('');
    await handleUpdateSandboxSettings({ sandboxPaths: [...current, trimmed] });
  };

  const handleRemoveSandboxPath = async (pathToRemove: string) => {
    const current = governance?.sandbox_paths ?? config?.permissions.sandbox_paths ?? [];
    await handleUpdateSandboxSettings({
      sandboxPaths: current.filter((p) => p !== pathToRemove),
    });
  };

  const handleRevokeWhitelist = async (scope: 'session' | 'project' | 'global', entry: WhitelistEntry) => {
    setGovError(null);
    try {
      const snap = await invoke<PermissionGovernanceSnapshot>('remove_permission_whitelist', {
        scope,
        pattern: extractPattern(entry),
        sessionId: activeSessionId ?? null,
        workspace: activeProjectPath ?? null,
      });
      setGovernance(snap);
    } catch (err) {
      setGovError(String(err));
    }
  };

  const handleClearSessionApprovals = async () => {
    if (!activeSessionId) return;
    setGovError(null);
    try {
      const snap = await invoke<PermissionGovernanceSnapshot>('clear_session_permissions', {
        sessionId: activeSessionId,
        workspace: activeProjectPath ?? null,
      });
      setGovernance(snap);
    } catch (err) {
      setGovError(String(err));
    }
  };

  const handleAddBlacklist = async (e: React.FormEvent) => {
    e.preventDefault();
    const tool = newBlacklistTool.trim();
    if (!tool) return;
    const constraint = newBlacklistConstraint.trim();
    const pattern: ToolPermissionPattern = { tool_pattern: tool };
    if (constraint) {
      if (tool === 'shell' || tool === 'bash' || tool === 'repl') {
        pattern.commands = [constraint];
      } else if (tool === 'webfetch' || tool === 'tavily_search') {
        pattern.hosts = [constraint];
      } else {
        pattern.paths = [constraint];
      }
    }
    setGovError(null);
    try {
      const snap = await invoke<PermissionGovernanceSnapshot>('add_permission_blacklist', {
        pattern,
        sessionId: activeSessionId ?? null,
        workspace: activeProjectPath ?? null,
      });
      setGovernance(snap);
      setNewBlacklistConstraint('');
    } catch (err) {
      setGovError(String(err));
    }
  };

  const handleRemoveBlacklist = async (pattern: ToolPermissionPattern) => {
    setGovError(null);
    try {
      const snap = await invoke<PermissionGovernanceSnapshot>('remove_permission_blacklist', {
        pattern,
        sessionId: activeSessionId ?? null,
        workspace: activeProjectPath ?? null,
      });
      setGovernance(snap);
    } catch (err) {
      setGovError(String(err));
    }
  };

  const activeWhitelistEntries = useMemo(() => {
    if (!governance) return [];
    if (whitelistScopeTab === 'session') return governance.session_whitelist;
    if (whitelistScopeTab === 'project') return governance.project_whitelist;
    return governance.global_whitelist;
  }, [governance, whitelistScopeTab]);

  const filteredAuditEntries = useMemo<PermissionAuditEntry[]>(() => {
    const raw = governance?.recent_audit ?? [];
    if (auditFilter === 'all') return raw;
    return raw.filter((entry) => entry.decision.toLowerCase() === auditFilter);
  }, [governance, auditFilter]);

  if (!config) {
    return (
      <div className="settings-tab-content">
        <div className="settings-empty">No configuration loaded.</div>
      </div>
    );
  }

  const currentMode = config.permissions.mode;
  const currentAutoAllow = config.permissions.auto_allow_up_to;
  const activeLevelId = resolveActivePermissionLevel(currentMode, currentAutoAllow);
  const effectiveSandboxMode =
    governance?.sandbox_mode ?? config.permissions.sandbox_mode ?? 'workspace_write';
  const effectiveScrubEnv =
    governance?.scrub_sensitive_env ?? config.permissions.scrub_sensitive_env ?? true;
  const sandboxPaths = governance?.sandbox_paths ?? config.permissions.sandbox_paths ?? [];
  const protectedPaths = governance?.protected_paths ?? [];

  return (
    <div className="settings-tab-content perm-gov-root">
      {govError && (
        <div className="settings-info-box perm-gov-error" role="alert">
          <InfoIcon size={14} aria-hidden="true" />
          <span>{govError}</span>
        </div>
      )}

      {/* 1. Security & Autonomy Level */}
      <section className="settings-section" aria-labelledby="perm-autonomy-heading">
        <h3 id="perm-autonomy-heading" className="settings-section-title">
          Security &amp; Autonomy Level
        </h3>
        <p className="settings-section-description">
          Choose how much autonomy the agent has. Higher autonomy means fewer prompts, while hard
          sandbox boundaries and explicit blacklists always remain enforced.
        </p>
        <div
          className="permission-levels-grid"
          role="radiogroup"
          aria-labelledby="perm-autonomy-heading"
          style={{ display: 'flex', flexDirection: 'column', gap: '10px', marginTop: '14px' }}
        >
          {PERMISSION_LEVELS.map((level) => {
            const Icon = level.icon;
            const isActive = activeLevelId === level.id;
            return (
              <button
                key={level.id}
                type="button"
                role="radio"
                aria-checked={isActive}
                onClick={() => handleSelectLevel(level.mode, level.auto_allow_up_to)}
                className={`permission-card ${isActive ? 'active' : ''}`}
              >
                <div className="permission-card-icon">
                  <Icon size={22} aria-hidden="true" />
                </div>
                <div className="permission-card-content">
                  <div className="permission-card-header">
                    <span className="permission-card-title">{level.name}</span>
                    <div className="settings-radio" aria-hidden="true">
                      <div className="settings-radio-inner" />
                    </div>
                  </div>
                  <p className="permission-card-desc">{level.description}</p>
                </div>
              </button>
            );
          })}
        </div>

        {activeLevelId === 'custom' && (
          <div className="settings-info-box" style={{ marginTop: '12px' }}>
            <InfoIcon size={14} aria-hidden="true" />
            <span>
              You are using a custom permission configuration defined in <code>config.toml</code>.
              Selecting a preset will override the mode.
            </span>
          </div>
        )}
      </section>

      {/* 2. Native OS Sandbox & Secret Protection */}
      <section className="settings-section perm-gov-section" aria-labelledby="perm-sandbox-heading">
        <div className="perm-gov-section-header">
          <div>
            <h3 id="perm-sandbox-heading" className="settings-section-title">
              OS Sandbox &amp; Credential Protection
            </h3>
            <p className="settings-section-description">
              Kernel-level filesystem confinement for shell, REPL, and skill script child processes.
            </p>
          </div>
          {governance && (
            <span
              className={`perm-gov-backend-badge ${
                governance.os_sandbox_available ? 'available' : 'unavailable'
              }`}
            >
              <ShieldCheckIcon size={13} aria-hidden="true" />
              <span>{governance.os_sandbox_backend}</span>
            </span>
          )}
        </div>

        <div
          className="perm-sandbox-modes"
          role="radiogroup"
          aria-label="OS sandbox isolation mode"
        >
          {SANDBOX_MODES.map((mode) => {
            const isSelected = effectiveSandboxMode === mode.id;
            return (
              <button
                key={mode.id}
                type="button"
                role="radio"
                aria-checked={isSelected}
                disabled={savingSettings}
                className={`perm-sandbox-card ${isSelected ? 'active' : ''}`}
                onClick={() => void handleUpdateSandboxSettings({ sandboxMode: mode.id })}
              >
                <span className="perm-sandbox-title">{mode.label}</span>
                <span className="perm-sandbox-desc">{mode.desc}</span>
              </button>
            );
          })}
        </div>

        <div className="perm-gov-toggle-row">
          <div className="perm-gov-toggle-info">
            <span className="perm-gov-toggle-title">
              <LockIcon size={14} aria-hidden="true" />
              <span>Scrub sensitive API keys &amp; tokens from child processes</span>
            </span>
            <span className="perm-gov-toggle-desc">
              Strips <code>*_API_KEY</code>, <code>*_SECRET</code>, <code>*_TOKEN</code>, and cloud
              credentials from shell/REPL environments before spawning.
            </span>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={effectiveScrubEnv}
            aria-label="Scrub sensitive API keys and tokens from child processes"
            disabled={savingSettings}
            className={`perm-switch ${effectiveScrubEnv ? 'is-on' : ''}`}
            onClick={() =>
              void handleUpdateSandboxSettings({ scrubSensitiveEnv: !effectiveScrubEnv })
            }
          >
            <span className="perm-switch-thumb" aria-hidden="true" />
          </button>
        </div>

        <div className="perm-gov-subpanel">
          <div className="perm-gov-subpanel-title">Allowed Workspace / Sandbox Roots</div>
          <form className="perm-gov-inline-form" onSubmit={(e) => void handleAddSandboxPath(e)}>
            <label htmlFor={sandboxPathInputId} className="visually-hidden">
              Add allowed sandbox path
            </label>
            <input
              id={sandboxPathInputId}
              type="text"
              className="settings-input perm-gov-input"
              placeholder="/path/to/allowed/directory"
              value={newSandboxPath}
              onChange={(e) => setNewSandboxPath(e.target.value)}
            />
            <button type="submit" className="perm-gov-add-btn" disabled={savingSettings}>
              <PlusIcon size={13} aria-hidden="true" />
              <span>Add Path</span>
            </button>
          </form>
          {sandboxPaths.length === 0 ? (
            <p className="perm-gov-empty-hint">
              No explicit global sandbox paths set — active project working directory is used by
              default.
            </p>
          ) : (
            <ul className="perm-gov-chip-list">
              {sandboxPaths.map((path) => (
                <li key={path} className="perm-gov-rule-row">
                  <code className="perm-gov-rule-code">{path}</code>
                  <button
                    type="button"
                    className="perm-gov-revoke-btn"
                    aria-label={`Remove sandbox path ${path}`}
                    onClick={() => void handleRemoveSandboxPath(path)}
                  >
                    <Trash2Icon size={13} aria-hidden="true" />
                    <span>Remove</span>
                  </button>
                </li>
              ))}
            </ul>
          )}

          {protectedPaths.length > 0 && (
            <details className="perm-raw-details" style={{ marginTop: '10px' }}>
              <summary>Protected Credential Paths ({protectedPaths.length} always guarded)</summary>
              <ul className="perm-gov-protected-list">
                {protectedPaths.map((p) => (
                  <li key={p}>
                    <code>{p}</code>
                  </li>
                ))}
              </ul>
            </details>
          )}
        </div>
      </section>

      {/* 3. Active Whitelist Rules */}
      <section className="settings-section perm-gov-section" aria-labelledby="perm-whitelist-heading">
        <div className="perm-gov-section-header">
          <div>
            <h3 id="perm-whitelist-heading" className="settings-section-title">
              Active Approvals &amp; Whitelist
            </h3>
            <p className="settings-section-description">
              Inspect or revoke approvals granted during this session, for the current project, or
              globally.
            </p>
          </div>
          {whitelistScopeTab === 'session' &&
            activeSessionId &&
            (governance?.session_whitelist.length ?? 0) > 0 && (
              <button
                type="button"
                className="perm-gov-revoke-btn"
                onClick={() => void handleClearSessionApprovals()}
              >
                Clear Session Approvals
              </button>
            )}
        </div>

        <div className="perm-gov-tabs" role="tablist" aria-label="Whitelist scope">
          <button
            type="button"
            role="tab"
            aria-selected={whitelistScopeTab === 'session'}
            className={`perm-gov-tab ${whitelistScopeTab === 'session' ? 'active' : ''}`}
            onClick={() => setWhitelistScopeTab('session')}
          >
            Session ({governance?.session_whitelist.length ?? 0})
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={whitelistScopeTab === 'project'}
            className={`perm-gov-tab ${whitelistScopeTab === 'project' ? 'active' : ''}`}
            onClick={() => setWhitelistScopeTab('project')}
          >
            Project ({governance?.project_whitelist.length ?? 0})
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={whitelistScopeTab === 'global'}
            className={`perm-gov-tab ${whitelistScopeTab === 'global' ? 'active' : ''}`}
            onClick={() => setWhitelistScopeTab('global')}
          >
            Global ({governance?.global_whitelist.length ?? 0})
          </button>
        </div>

        {activeWhitelistEntries.length === 0 ? (
          <p className="perm-gov-empty-hint">
            No {whitelistScopeTab} approvals active right now.
          </p>
        ) : (
          <ul className="perm-gov-rule-list">
            {activeWhitelistEntries.map((entry, idx) => {
              const pat = extractPattern(entry);
              const label = formatPatternLabel(pat);
              return (
                <li key={`${label}-${idx}`} className="perm-gov-rule-row">
                  <div className="perm-gov-rule-main">
                    <code className="perm-gov-rule-code">{label}</code>
                    {typeof entry.hit_count === 'number' && entry.hit_count > 0 && (
                      <span className="perm-gov-meta-pill">{entry.hit_count} hits</span>
                    )}
                  </div>
                  <button
                    type="button"
                    className="perm-gov-revoke-btn"
                    aria-label={`Revoke rule ${label}`}
                    onClick={() => void handleRevokeWhitelist(whitelistScopeTab, entry)}
                  >
                    <Trash2Icon size={13} aria-hidden="true" />
                    <span>Revoke</span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </section>

      {/* 4. Permanent Blacklist */}
      <section className="settings-section perm-gov-section" aria-labelledby="perm-blacklist-heading">
        <h3 id="perm-blacklist-heading" className="settings-section-title">
          Blacklist (Always Deny)
        </h3>
        <p className="settings-section-description">
          Blacklisted patterns override every autonomy mode — including YOLO and Whitelist rules.
        </p>

        <form className="perm-gov-inline-form" onSubmit={(e) => void handleAddBlacklist(e)}>
          <label htmlFor={blacklistToolId} className="visually-hidden">
            Tool name or glob pattern
          </label>
          <input
            id={blacklistToolId}
            type="text"
            className="settings-input perm-gov-input-sm"
            placeholder="Tool (e.g. shell, webfetch, mcp__*)"
            value={newBlacklistTool}
            onChange={(e) => setNewBlacklistTool(e.target.value)}
          />
          <label htmlFor={blacklistConstraintId} className="visually-hidden">
            Optional command, path, or host filter
          </label>
          <input
            id={blacklistConstraintId}
            type="text"
            className="settings-input perm-gov-input"
            placeholder="Optional command / path / host filter (e.g. git push)"
            value={newBlacklistConstraint}
            onChange={(e) => setNewBlacklistConstraint(e.target.value)}
          />
          <button type="submit" className="perm-gov-add-btn">
            <PlusIcon size={13} aria-hidden="true" />
            <span>Block</span>
          </button>
        </form>

        {(governance?.blacklist.length ?? 0) === 0 ? (
          <p className="perm-gov-empty-hint">No custom blacklist rules configured.</p>
        ) : (
          <ul className="perm-gov-rule-list">
            {governance?.blacklist.map((pattern, idx) => {
              const label = formatPatternLabel(pattern);
              return (
                <li key={`${label}-${idx}`} className="perm-gov-rule-row">
                  <code className="perm-gov-rule-code perm-gov-rule-danger">{label}</code>
                  <button
                    type="button"
                    className="perm-gov-revoke-btn"
                    aria-label={`Remove blacklist rule ${label}`}
                    onClick={() => void handleRemoveBlacklist(pattern)}
                  >
                    <Trash2Icon size={13} aria-hidden="true" />
                    <span>Remove</span>
                  </button>
                </li>
              );
            })}
          </ul>
        )}
      </section>

      {/* 5. Recent Audit Log */}
      <section className="settings-section perm-gov-section" aria-labelledby="perm-audit-heading">
        <div className="perm-gov-section-header">
          <div>
            <h3 id="perm-audit-heading" className="settings-section-title">
              Permission Audit Log
            </h3>
            <p className="settings-section-description">
              Asynchronous audit trail of recent tool permission evaluations.
            </p>
          </div>
          <button
            type="button"
            className="perm-gov-refresh-btn"
            disabled={loadingGov}
            onClick={() => void loadGovernance()}
          >
            <RefreshCwIcon size={13} aria-hidden="true" />
            <span>{loadingGov ? 'Refreshing…' : 'Refresh'}</span>
          </button>
        </div>

        {governance?.audit_stats && (
          <div className="perm-audit-stats">
            <span className="perm-audit-stat">Total: {governance.audit_stats.total}</span>
            <span className="perm-audit-stat stat-allow">
              Allowed: {governance.audit_stats.allowed}
            </span>
            <span className="perm-audit-stat stat-ask">Asked: {governance.audit_stats.asked}</span>
            <span className="perm-audit-stat stat-deny">
              Denied: {governance.audit_stats.denied}
            </span>
          </div>
        )}

        <div className="perm-gov-tabs" role="group" aria-label="Filter audit entries">
          {(['all', 'allow', 'ask', 'deny'] as const).map((filter) => (
            <button
              key={filter}
              type="button"
              aria-pressed={auditFilter === filter}
              className={`perm-gov-tab ${auditFilter === filter ? 'active' : ''}`}
              onClick={() => setAuditFilter(filter)}
            >
              {filter.toUpperCase()}
            </button>
          ))}
        </div>

        {filteredAuditEntries.length === 0 ? (
          <p className="perm-gov-empty-hint">No matching audit entries recorded yet.</p>
        ) : (
          <div className="perm-audit-list">
            {filteredAuditEntries.slice(0, 30).map((entry, idx) => {
              const dec = entry.decision.toLowerCase();
              return (
                <div key={`${entry.timestamp}-${idx}`} className="perm-audit-row">
                  <span className={`perm-audit-badge decision-${dec}`}>{dec}</span>
                  <span className="perm-audit-tool">{entry.tool_name}</span>
                  <span className="perm-audit-rule" title={entry.matched_rule}>
                    {entry.matched_rule}
                  </span>
                  <span className="perm-audit-time">{formatTimestamp(entry.timestamp)}</span>
                </div>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}
