import { useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useSelector } from 'react-redux';
import TerminalIcon from 'lucide-react/dist/esm/icons/terminal.mjs';
import WorkflowIcon from 'lucide-react/dist/esm/icons/workflow.mjs';
import BotIcon from 'lucide-react/dist/esm/icons/bot.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import ShieldAlertIcon from 'lucide-react/dist/esm/icons/shield-alert.mjs';
import LockIcon from 'lucide-react/dist/esm/icons/lock.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import type { RootState } from '../../store';
import type { WorkflowLibraryEntry } from '../../features/workflow/types';
import {
  previewCronSchedule,
  type CadenceType,
  type CreateCronJobPayload,
  type CronJob,
  type CronJobView,
  type CronPermissionProfile,
  type CronTargetType,
  type MisfirePolicy,
  type SchedulePreview,
} from '../../features/schedules/schedulesSlice';
import {
  CRON_PRESETS,
  INTERVAL_PRESETS,
  WEEKDAYS,
  defaultCadenceValueFor,
  formatLocalDateTime,
  formatWeeklyValue,
  normalizeCadenceType,
  normalizePermissionProfile,
  normalizeTargetType,
  parseMonthlyValue,
  parseWeeklyValue,
} from './scheduleUtils';

interface SkillInfo {
  name: string;
  description?: string;
}

interface ScheduleEditorProps {
  mode: 'create' | 'edit';
  initialJob: CronJobView | null;
  prefill: Partial<CreateCronJobPayload> | null;
  saving: boolean;
  onCancel: () => void;
  onSubmitCreate: (payload: CreateCronJobPayload) => void;
  onSubmitUpdate: (job: CronJob) => void;
}

const CADENCE_MODES: Array<{ id: CadenceType; label: string }> = [
  { id: 'Interval', label: 'Interval' },
  { id: 'Hourly', label: 'Hourly' },
  { id: 'Daily', label: 'Daily' },
  { id: 'Weekly', label: 'Weekly' },
  { id: 'Monthly', label: 'Monthly' },
  { id: 'Once', label: 'One-Time' },
  { id: 'Custom', label: 'Custom Cron' },
];

export function ScheduleEditor({
  mode,
  initialJob,
  prefill,
  saving,
  onCancel,
  onSubmitCreate,
  onSubmitUpdate,
}: ScheduleEditorProps) {
  const projects = useSelector((state: RootState) => state.project.projects);
  const agents = useSelector((state: RootState) => state.agents.agents);
  const config = useSelector((state: RootState) => state.settings.config);

  const initCadenceType: CadenceType =
    mode === 'edit' && initialJob
      ? normalizeCadenceType(initialJob.cadence_type)
      : normalizeCadenceType(prefill?.cadence_type ?? 'Daily');

  const initCadenceValue =
    mode === 'edit' && initialJob
      ? initialJob.cadence_value
      : prefill?.cadence_value ?? defaultCadenceValueFor(initCadenceType);

  const [name, setName] = useState(
    mode === 'edit' && initialJob ? initialJob.name : prefill?.name ?? '',
  );
  const [targetType, setTargetType] = useState<CronTargetType>(
    mode === 'edit' && initialJob
      ? normalizeTargetType(initialJob.target_type)
      : normalizeTargetType(prefill?.target_type ?? 'prompt'),
  );
  const [targetId, setTargetId] = useState(
    mode === 'edit' && initialJob ? initialJob.target_id ?? '' : prefill?.target_id ?? '',
  );
  const [prompt, setPrompt] = useState(
    mode === 'edit' && initialJob ? initialJob.prompt : prefill?.prompt ?? '',
  );
  const [cadenceType, setCadenceType] = useState<CadenceType>(initCadenceType);
  const [cadenceValue, setCadenceValue] = useState(initCadenceValue);
  const [timezone, setTimezone] = useState(
    mode === 'edit' && initialJob ? initialJob.timezone || 'local' : prefill?.timezone ?? 'local',
  );
  const [project, setProject] = useState(
    mode === 'edit' && initialJob ? initialJob.project ?? '' : prefill?.project ?? '',
  );
  const [model, setModel] = useState(
    mode === 'edit' && initialJob ? initialJob.model ?? '' : prefill?.model ?? '',
  );
  const [selectedSkills, setSelectedSkills] = useState<string[]>(
    mode === 'edit' && initialJob ? initialJob.skills : prefill?.skills ?? [],
  );
  const [permissionLevel, setPermissionLevel] = useState<CronPermissionProfile>(
    mode === 'edit' && initialJob
      ? normalizePermissionProfile(initialJob.permission_level)
      : normalizePermissionProfile(prefill?.permission_level ?? 'read_only_safe'),
  );
  const [maxConcurrency, setMaxConcurrency] = useState<string>(
    mode === 'edit' && initialJob
      ? String(initialJob.max_concurrency ?? 1)
      : String(prefill?.max_concurrency ?? 1),
  );
  const [timeoutSecs, setTimeoutSecs] = useState<string>(
    mode === 'edit' && initialJob
      ? String(initialJob.timeout_secs ?? 600)
      : String(prefill?.timeout_secs ?? 600),
  );
  const [misfirePolicy, setMisfirePolicy] = useState<MisfirePolicy>(
    mode === 'edit' && initialJob
      ? (initialJob.misfire_policy === 'run_once' ? 'run_once' : 'skip')
      : prefill?.misfire_policy ?? 'skip',
  );
  const [maxRetries, setMaxRetries] = useState<string>(
    mode === 'edit' && initialJob
      ? String(initialJob.max_retries ?? 0)
      : String(prefill?.max_retries ?? 0),
  );

  const [skills, setSkills] = useState<SkillInfo[]>([]);
  const [workflows, setWorkflows] = useState<WorkflowLibraryEntry[]>([]);
  const [preview, setPreview] = useState<SchedulePreview | null>(null);
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});

  const nameRef = useRef<HTMLInputElement>(null);
  const promptRef = useRef<HTMLTextAreaElement>(null);
  const targetRef = useRef<HTMLSelectElement>(null);

  const availableModels = useMemo(() => {
    const list: Array<{ key: string; label: string }> = [];
    if (!config?.providers) return list;
    for (const [providerKey, provider] of Object.entries(config.providers)) {
      if (!provider?.models) continue;
      for (const modelKey of Object.keys(provider.models)) {
        list.push({
          key: `${providerKey}/${modelKey}`,
          label: `${provider.name || providerKey} / ${modelKey}`,
        });
      }
    }
    return list;
  }, [config]);

  useEffect(() => {
    let active = true;
    invoke<SkillInfo[]>('get_skills', { sessionId: null, workspace: null })
      .then((res) => {
        if (active && Array.isArray(res)) setSkills(res);
      })
      .catch(() => {});
    invoke<WorkflowLibraryEntry[]>('list_workflow_library', {
      projectId: null,
      workspace: null,
      includeWorkflow: false,
    })
      .then((res) => {
        if (active && Array.isArray(res)) setWorkflows(res);
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  // Debounced live backend schedule validation & next-5-runs preview
  useEffect(() => {
    let cancelled = false;
    const timer = setTimeout(() => {
      previewCronSchedule(cadenceType, cadenceValue, timezone, 5)
        .then((res) => {
          if (!cancelled) setPreview(res);
        })
        .catch((err) => {
          if (!cancelled) {
            setPreview({
              valid: false,
              error: String(err),
              human_summary: '',
              normalized_expression: '',
              timezone_label: timezone,
              next_runs: [],
            });
          }
        });
    }, 150);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [cadenceType, cadenceValue, timezone]);

  const handleCadenceModeChange = (nextMode: CadenceType) => {
    setCadenceType(nextMode);
    setCadenceValue(defaultCadenceValueFor(nextMode));
    setFieldErrors((prev) => {
      const copy = { ...prev };
      delete copy.cadence;
      return copy;
    });
  };

  const toggleSkill = (skillName: string) => {
    setSelectedSkills((prev) =>
      prev.includes(skillName) ? prev.filter((s) => s !== skillName) : [...prev, skillName],
    );
  };

  const weeklyParsed = useMemo(() => parseWeeklyValue(cadenceValue), [cadenceValue]);
  const monthlyParsed = useMemo(() => parseMonthlyValue(cadenceValue), [cadenceValue]);

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    const errors: Record<string, string> = {};
    if (!name.trim()) {
      errors.name = 'Task name is required.';
    }
    if (targetType === 'prompt' && !prompt.trim()) {
      errors.prompt = 'Prompt instructions are required for Prompt tasks.';
    }
    if ((targetType === 'workflow' || targetType === 'agent') && !targetId.trim()) {
      errors.targetId =
        targetType === 'workflow'
          ? 'Select a saved workflow to schedule.'
          : 'Select a saved agent to schedule.';
    }
    if (preview && !preview.valid) {
      errors.cadence = preview.error || 'Invalid schedule expression.';
    }
    if (Object.keys(errors).length > 0) {
      setFieldErrors(errors);
      if (errors.name) nameRef.current?.focus();
      else if (errors.targetId) targetRef.current?.focus();
      else if (errors.prompt) promptRef.current?.focus();
      return;
    }

    const parsedMaxConc = Math.max(1, Number.parseInt(maxConcurrency, 10) || 1);
    const parsedTimeout = Math.max(15, Number.parseInt(timeoutSecs, 10) || 600);
    const parsedRetries = Math.min(5, Math.max(0, Number.parseInt(maxRetries, 10) || 0));

    if (mode === 'edit' && initialJob) {
      const updatedJob: CronJob = {
        id: initialJob.id,
        name: name.trim(),
        target_type: targetType,
        target_id: targetType === 'prompt' ? null : targetId.trim() || null,
        cadence_type: cadenceType,
        cadence_value: cadenceValue.trim(),
        timezone: timezone.trim() || 'local',
        prompt: prompt.trim(),
        project: project || null,
        skills: targetType === 'prompt' ? selectedSkills : [],
        permission_level: permissionLevel,
        max_concurrency: parsedMaxConc,
        model: model || null,
        misfire_policy: misfirePolicy,
        timeout_secs: parsedTimeout,
        max_retries: parsedRetries,
        enabled: initialJob.enabled,
        created_at: initialJob.created_at,
        next_run_at: initialJob.next_run_at,
        last_run_at: initialJob.last_run_at,
        last_status: initialJob.last_status,
        updated_at: initialJob.updated_at,
      };
      onSubmitUpdate(updatedJob);
    } else {
      onSubmitCreate({
        name: name.trim(),
        target_type: targetType,
        target_id: targetType === 'prompt' ? null : targetId.trim() || null,
        cadence_type: cadenceType,
        cadence_value: cadenceValue.trim(),
        timezone: timezone.trim() || 'local',
        prompt: prompt.trim(),
        project: project || null,
        skills: targetType === 'prompt' ? selectedSkills : [],
        permission_level: permissionLevel,
        max_concurrency: parsedMaxConc,
        model: model || null,
        misfire_policy: misfirePolicy,
        timeout_secs: parsedTimeout,
        max_retries: parsedRetries,
        enabled: true,
      });
    }
  };

  return (
    <div className="sched-main-inner">
      <form
        className="sched-form"
        aria-labelledby="sched-editor-heading"
        onSubmit={handleSubmit}
        noValidate
      >
        <div className="sched-form-header">
          <h2 id="sched-editor-heading">
            {mode === 'edit' ? 'Edit Scheduled Task' : 'Create Scheduled Task'}
          </h2>
          <button type="button" className="sched-btn" onClick={onCancel}>
            Cancel
          </button>
        </div>

        {/* 1. Identity & Execution Target */}
        <fieldset className="sched-fieldset">
          <legend className="sched-legend">1. Task Identity & Execution Target</legend>

          <div className="sched-field">
            <label htmlFor="sched-name" className="sched-label">
              Task Name <span aria-hidden="true">*</span>
            </label>
            <input
              ref={nameRef}
              id="sched-name"
              name="name"
              type="text"
              required
              className="sched-input"
              placeholder="e.g. Daily Repo Health Digest"
              value={name}
              aria-invalid={Boolean(fieldErrors.name)}
              aria-describedby={fieldErrors.name ? 'sched-name-err' : undefined}
              onChange={(e) => {
                setName(e.target.value);
                if (fieldErrors.name) {
                  setFieldErrors((p) => {
                    const n = { ...p };
                    delete n.name;
                    return n;
                  });
                }
              }}
            />
            {fieldErrors.name && (
              <span id="sched-name-err" className="sched-field-error" role="alert">
                {fieldErrors.name}
              </span>
            )}
          </div>

          <div className="sched-field">
            <span className="sched-label">Execution Target</span>
            <div className="sched-radio-grid" role="radiogroup" aria-label="Execution target">
              <label className="sched-radio-card">
                <input
                  type="radio"
                  name="target_type"
                  value="prompt"
                  checked={targetType === 'prompt'}
                  onChange={() => {
                    setTargetType('prompt');
                    setTargetId('');
                  }}
                />
                <span className="sched-radio-title">
                  <TerminalIcon size={14} aria-hidden="true" />
                  Prompt Run
                </span>
                <span className="sched-radio-desc">
                  Runs an autonomous session with optional skills and saves the transcript to Chat.
                </span>
              </label>

              <label className="sched-radio-card">
                <input
                  type="radio"
                  name="target_type"
                  value="workflow"
                  checked={targetType === 'workflow'}
                  onChange={() => setTargetType('workflow')}
                />
                <span className="sched-radio-title">
                  <WorkflowIcon size={14} aria-hidden="true" />
                  Saved Workflow
                </span>
                <span className="sched-radio-desc">
                  Triggers a multi-step Workflow Studio pipeline on the durable runtime.
                </span>
              </label>

              <label className="sched-radio-card">
                <input
                  type="radio"
                  name="target_type"
                  value="agent"
                  checked={targetType === 'agent'}
                  onChange={() => setTargetType('agent')}
                />
                <span className="sched-radio-title">
                  <BotIcon size={14} aria-hidden="true" />
                  Custom Agent
                </span>
                <span className="sched-radio-desc">
                  Invokes a configured specialist agent bounded by this job's security profile.
                </span>
              </label>
            </div>
          </div>

          {targetType === 'workflow' && (
            <div className="sched-field">
              <label htmlFor="sched-target-workflow" className="sched-label">
                Target Workflow <span aria-hidden="true">*</span>
              </label>
              <select
                ref={targetRef}
                id="sched-target-workflow"
                name="target_workflow"
                className="sched-select"
                value={targetId}
                aria-invalid={Boolean(fieldErrors.targetId)}
                onChange={(e) => setTargetId(e.target.value)}
              >
                <option value="">Select a workflow...</option>
                {workflows.map((wf) => (
                  <option key={wf.workflow_id} value={wf.workflow_id}>
                    {wf.name} ({wf.lifecycle})
                  </option>
                ))}
              </select>
              {fieldErrors.targetId && (
                <span className="sched-field-error" role="alert">
                  {fieldErrors.targetId}
                </span>
              )}
            </div>
          )}

          {targetType === 'agent' && (
            <div className="sched-field">
              <label htmlFor="sched-target-agent" className="sched-label">
                Target Agent <span aria-hidden="true">*</span>
              </label>
              <select
                ref={targetRef}
                id="sched-target-agent"
                name="target_agent"
                className="sched-select"
                value={targetId}
                aria-invalid={Boolean(fieldErrors.targetId)}
                onChange={(e) => setTargetId(e.target.value)}
              >
                <option value="">Select an agent...</option>
                {agents.map((ag) => (
                  <option key={ag.id} value={ag.id}>
                    {ag.name}
                  </option>
                ))}
              </select>
              {fieldErrors.targetId && (
                <span className="sched-field-error" role="alert">
                  {fieldErrors.targetId}
                </span>
              )}
            </div>
          )}

          <div className="sched-field">
            <label htmlFor="sched-prompt" className="sched-label">
              {targetType === 'workflow'
                ? 'Workflow Input (JSON object or plain text)'
                : 'Prompt / Instructions'}
              {targetType === 'prompt' && <span aria-hidden="true"> *</span>}
            </label>
            <textarea
              ref={promptRef}
              id="sched-prompt"
              name="prompt"
              className="sched-textarea"
              placeholder={
                targetType === 'workflow'
                  ? '{"branch": "main"} or plain text input'
                  : 'Describe exactly what the agent should check, analyze, or produce on each run...'
              }
              value={prompt}
              aria-invalid={Boolean(fieldErrors.prompt)}
              onChange={(e) => {
                setPrompt(e.target.value);
                if (fieldErrors.prompt) {
                  setFieldErrors((p) => {
                    const n = { ...p };
                    delete n.prompt;
                    return n;
                  });
                }
              }}
            />
            {fieldErrors.prompt && (
              <span className="sched-field-error" role="alert">
                {fieldErrors.prompt}
              </span>
            )}
          </div>
        </fieldset>

        {/* 2. Visual Cadence Builder + Live Next-5 Preview */}
        <fieldset className="sched-fieldset">
          <legend className="sched-legend">2. Schedule & Cadence</legend>

          <div className="sched-chip-row" role="group" aria-label="Cadence type">
            {CADENCE_MODES.map((m) => (
              <button
                key={m.id}
                type="button"
                className="sched-chip"
                aria-pressed={cadenceType === m.id}
                onClick={() => handleCadenceModeChange(m.id)}
              >
                {m.label}
              </button>
            ))}
          </div>

          {cadenceType === 'Interval' && (
            <div className="sched-field">
              <div className="sched-chip-row">
                {INTERVAL_PRESETS.map((p) => (
                  <button
                    key={p.value}
                    type="button"
                    className="sched-chip"
                    aria-pressed={cadenceValue === p.value}
                    onClick={() => setCadenceValue(p.value)}
                  >
                    {p.label}
                  </button>
                ))}
              </div>
              <label htmlFor="sched-interval" className="sched-label">
                Custom Interval (e.g. 15m, 2h, 90s)
              </label>
              <input
                id="sched-interval"
                name="interval"
                type="text"
                className="sched-input"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                value={cadenceValue}
                onChange={(e) => setCadenceValue(e.target.value)}
              />
            </div>
          )}

          {cadenceType === 'Hourly' && (
            <div className="sched-field">
              <label htmlFor="sched-hourly-min" className="sched-label">
                Minute past the hour (0–59)
              </label>
              <input
                id="sched-hourly-min"
                name="hourly_minute"
                type="number"
                min={0}
                max={59}
                className="sched-input"
                value={cadenceValue}
                onChange={(e) => setCadenceValue(e.target.value)}
              />
            </div>
          )}

          {cadenceType === 'Daily' && (
            <div className="sched-field">
              <label htmlFor="sched-daily-time" className="sched-label">
                Run time (24h)
              </label>
              <input
                id="sched-daily-time"
                name="daily_time"
                type="time"
                className="sched-input"
                value={/^\d{2}:\d{2}$/.test(cadenceValue) ? cadenceValue : '09:00'}
                onChange={(e) => setCadenceValue(e.target.value)}
              />
            </div>
          )}

          {cadenceType === 'Weekly' && (
            <div className="sched-field">
              <span className="sched-label">Days of Week</span>
              <div className="sched-chip-row" role="group" aria-label="Select weekdays">
                {WEEKDAYS.map((wd) => {
                  const active = weeklyParsed.days.includes(wd.key);
                  return (
                    <button
                      key={wd.key}
                      type="button"
                      className="sched-chip"
                      aria-pressed={active}
                      onClick={() => {
                        const nextDays = active
                          ? weeklyParsed.days.filter((d) => d !== wd.key)
                          : [...weeklyParsed.days, wd.key];
                        if (nextDays.length === 0) return;
                        setCadenceValue(formatWeeklyValue(nextDays, weeklyParsed.time));
                      }}
                    >
                      {wd.label}
                    </button>
                  );
                })}
              </div>
              <label htmlFor="sched-weekly-time" className="sched-label" style={{ marginTop: 6 }}>
                Run time (24h)
              </label>
              <input
                id="sched-weekly-time"
                name="weekly_time"
                type="time"
                className="sched-input"
                value={weeklyParsed.time}
                onChange={(e) =>
                  setCadenceValue(formatWeeklyValue(weeklyParsed.days, e.target.value))
                }
              />
            </div>
          )}

          {cadenceType === 'Monthly' && (
            <div className="sched-field-row">
              <div className="sched-field">
                <label htmlFor="sched-monthly-day" className="sched-label">
                  Day of Month (1–31)
                </label>
                <input
                  id="sched-monthly-day"
                  name="monthly_day"
                  type="number"
                  min={1}
                  max={31}
                  className="sched-input"
                  value={monthlyParsed.day}
                  onChange={(e) => {
                    const d = Math.min(31, Math.max(1, Number.parseInt(e.target.value, 10) || 1));
                    setCadenceValue(`${d} ${monthlyParsed.time}`);
                  }}
                />
              </div>
              <div className="sched-field">
                <label htmlFor="sched-monthly-time" className="sched-label">
                  Run time (24h)
                </label>
                <input
                  id="sched-monthly-time"
                  name="monthly_time"
                  type="time"
                  className="sched-input"
                  value={monthlyParsed.time}
                  onChange={(e) => setCadenceValue(`${monthlyParsed.day} ${e.target.value}`)}
                />
              </div>
            </div>
          )}

          {cadenceType === 'Once' && (
            <div className="sched-field">
              <label htmlFor="sched-once-dt" className="sched-label">
                Date & Time (auto-disables after running)
              </label>
              <input
                id="sched-once-dt"
                name="once_datetime"
                type="datetime-local"
                className="sched-input"
                value={cadenceValue}
                onChange={(e) => setCadenceValue(e.target.value)}
              />
            </div>
          )}

          {cadenceType === 'Custom' && (
            <div className="sched-field">
              <div className="sched-chip-row">
                {CRON_PRESETS.map((preset) => (
                  <button
                    key={preset.expr}
                    type="button"
                    className="sched-chip"
                    aria-pressed={cadenceValue === preset.expr}
                    onClick={() => setCadenceValue(preset.expr)}
                  >
                    {preset.label}
                  </button>
                ))}
              </div>
              <label htmlFor="sched-cron-expr" className="sched-label">
                Cron Expression (5-field standard or @daily/@hourly/@weekdays)
              </label>
              <input
                id="sched-cron-expr"
                name="cron_expr"
                type="text"
                className="sched-input"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                placeholder="0 9 * * 1-5"
                value={cadenceValue}
                aria-invalid={Boolean(preview && !preview.valid)}
                onChange={(e) => setCadenceValue(e.target.value)}
              />
            </div>
          )}

          {/* Live Engine Preview */}
          <div
            className={`sched-preview-card ${preview && !preview.valid ? 'invalid' : ''}`}
            aria-live="polite"
          >
            {preview ? (
              preview.valid ? (
                <>
                  <div className="sched-preview-head">
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                      <CheckCircleIcon size={14} aria-hidden="true" />
                      {preview.human_summary}
                    </span>
                    <span className="sched-preview-expr">
                      {preview.normalized_expression} · {preview.timezone_label}
                    </span>
                  </div>
                  {preview.next_runs.length > 0 && (
                    <ol className="sched-upcoming-list">
                      {preview.next_runs.map((iso, idx) => (
                        <li key={iso} className="sched-upcoming-item">
                          <span className="sched-upcoming-index">#{idx + 1}</span>
                          <span>{formatLocalDateTime(iso)}</span>
                        </li>
                      ))}
                    </ol>
                  )}
                </>
              ) : (
                <div className="sched-preview-head">
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    <AlertCircleIcon size={14} aria-hidden="true" />
                    {preview.error || 'Invalid schedule expression'}
                  </span>
                </div>
              )
            ) : (
              <span className="sched-hint">Calculating upcoming run schedule...</span>
            )}
          </div>
        </fieldset>

        {/* 3. Workspace, Model & Unattended Security Profile */}
        <fieldset className="sched-fieldset">
          <legend className="sched-legend">3. Workspace & Unattended Security</legend>

          <div className="sched-field-row">
            <div className="sched-field">
              <label htmlFor="sched-project" className="sched-label">
                Project Workspace
              </label>
              <select
                id="sched-project"
                name="project"
                className="sched-select"
                value={project}
                onChange={(e) => setProject(e.target.value)}
              >
                <option value="">Ad-hoc Chat Workspace (Isolated Session Dir)</option>
                {projects
                  .filter((p) => p.id !== '__adhoc_chat__')
                  .map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.name}
                    </option>
                  ))}
              </select>
            </div>

            <div className="sched-field">
              <label htmlFor="sched-model" className="sched-label">
                Model Override
              </label>
              <select
                id="sched-model"
                name="model"
                className="sched-select"
                value={model}
                onChange={(e) => setModel(e.target.value)}
              >
                <option value="">Default Active Model ({config?.default_model || 'auto'})</option>
                {availableModels.map((m) => (
                  <option key={m.key} value={m.key}>
                    {m.label}
                  </option>
                ))}
              </select>
            </div>
          </div>

          {targetType === 'prompt' && skills.length > 0 && (
            <div className="sched-field">
              <span className="sched-label">Attach Skills (Optional)</span>
              <div className="sched-chip-row" role="group" aria-label="Attach skills">
                {skills.map((sk) => {
                  const active = selectedSkills.includes(sk.name);
                  return (
                    <button
                      key={sk.name}
                      type="button"
                      className="sched-chip"
                      aria-pressed={active}
                      onClick={() => toggleSkill(sk.name)}
                    >
                      {sk.name}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          <div className="sched-field">
            <span className="sched-label">Unattended Security Profile (Fail-Closed · Zero Popup Deadlocks)</span>
            <div className="sched-radio-grid" role="radiogroup" aria-label="Security profile">
              <label className="sched-radio-card">
                <input
                  type="radio"
                  name="permission_level"
                  value="read_only_safe"
                  checked={permissionLevel === 'read_only_safe'}
                  onChange={() => setPermissionLevel('read_only_safe')}
                />
                <span className="sched-radio-title">
                  <ShieldCheckIcon size={14} aria-hidden="true" style={{ color: 'var(--success)' }} />
                  Read-Only Safe
                </span>
                <span className="sched-radio-desc">
                  Recommended. Ask mode + Read-Only OS sandbox. Cannot modify files or run destructive shell commands.
                </span>
              </label>

              <label className="sched-radio-card">
                <input
                  type="radio"
                  name="permission_level"
                  value="workspace_auto"
                  checked={permissionLevel === 'workspace_auto'}
                  onChange={() => setPermissionLevel('workspace_auto')}
                />
                <span className="sched-radio-title">
                  <ShieldAlertIcon size={14} aria-hidden="true" style={{ color: 'var(--warning)' }} />
                  Workspace Auto (Sandboxed)
                </span>
                <span className="sched-radio-desc">
                  Allows edits & tests inside the workspace with OS write-sandbox & secret env scrubbing enabled.
                </span>
              </label>

              <label className="sched-radio-card">
                <input
                  type="radio"
                  name="permission_level"
                  value="strict"
                  checked={permissionLevel === 'strict'}
                  onChange={() => setPermissionLevel('strict')}
                />
                <span className="sched-radio-title">
                  <LockIcon size={14} aria-hidden="true" />
                  Strict Whitelist
                </span>
                <span className="sched-radio-desc">
                  Developer mode + OS sandbox; any non-whitelisted mutating tool is automatically denied & logged.
                </span>
              </label>
            </div>
          </div>
        </fieldset>

        {/* 4. Advanced Execution Controls (Progressive Disclosure) */}
        <details className="sched-details">
          <summary>
            <span>Advanced Controls (Timezone, Concurrency, Timeout, Misfire, Retries)</span>
            <ChevronDownIcon size={14} aria-hidden="true" />
          </summary>

          <div className="sched-field-row">
            <div className="sched-field">
              <label htmlFor="sched-tz" className="sched-label">
                Timezone
              </label>
              <input
                id="sched-tz"
                name="timezone"
                type="text"
                className="sched-input"
                placeholder="local, UTC, +08:00, -05:00"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                value={timezone}
                onChange={(e) => setTimezone(e.target.value)}
              />
              <span className="sched-hint">Accepts local, UTC, or ±HH:MM offset.</span>
            </div>

            <div className="sched-field">
              <label htmlFor="sched-misfire" className="sched-label">
                Misfire Policy
              </label>
              <select
                id="sched-misfire"
                name="misfire_policy"
                className="sched-select"
                value={misfirePolicy}
                onChange={(e) => setMisfirePolicy(e.target.value as MisfirePolicy)}
              >
                <option value="skip">Skip missed runs (wait for next tick)</option>
                <option value="run_once">Catch up once if missed within 15 minutes</option>
              </select>
            </div>

            <div className="sched-field">
              <label htmlFor="sched-concurrency" className="sched-label">
                Max Concurrency
              </label>
              <input
                id="sched-concurrency"
                name="max_concurrency"
                type="number"
                min={1}
                max={10}
                className="sched-input"
                value={maxConcurrency}
                onChange={(e) => setMaxConcurrency(e.target.value)}
              />
            </div>

            <div className="sched-field">
              <label htmlFor="sched-timeout" className="sched-label">
                Timeout (seconds)
              </label>
              <input
                id="sched-timeout"
                name="timeout_secs"
                type="number"
                min={15}
                max={7200}
                className="sched-input"
                value={timeoutSecs}
                onChange={(e) => setTimeoutSecs(e.target.value)}
              />
            </div>

            <div className="sched-field">
              <label htmlFor="sched-retries" className="sched-label">
                Max Retries on Failure
              </label>
              <input
                id="sched-retries"
                name="max_retries"
                type="number"
                min={0}
                max={5}
                className="sched-input"
                value={maxRetries}
                onChange={(e) => setMaxRetries(e.target.value)}
              />
            </div>
          </div>
        </details>

        <div className="sched-form-footer">
          <button type="button" className="sched-btn" onClick={onCancel}>
            Cancel
          </button>
          <button
            type="submit"
            className="sched-btn sched-btn-primary"
            disabled={saving}
          >
            {saving
              ? 'Saving...'
              : mode === 'edit'
              ? 'Save Schedule Changes'
              : 'Create & Enable Schedule'}
          </button>
        </div>
      </form>
    </div>
  );
}
