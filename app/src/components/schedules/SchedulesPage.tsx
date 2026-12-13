import { useEffect, useState } from 'react';
import { useSelector } from 'react-redux';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import SparklesIcon from 'lucide-react/dist/esm/icons/sparkles.mjs';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';
import type { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  cancelEditor,
  cancelScheduleRun,
  clearScheduleError,
  createSchedule,
  deleteSchedule,
  duplicateSchedule,
  fetchCronDashboard,
  fetchJobRuns,
  openCreateEditor,
  openCronjobChatApi,
  openEditEditor,
  runScheduleNow,
  selectJob,
  setScheduleFilter,
  setScheduleSearch,
  toggleSchedule,
  updateSchedule,
} from '../../features/schedules/schedulesSlice';
import { ScheduleList } from './ScheduleList';
import { ScheduleDetail } from './ScheduleDetail';
import { ScheduleEditor } from './ScheduleEditor';
import { SCHEDULE_TEMPLATES, formatRelativeFuture } from './scheduleUtils';
import './SchedulesPage.css';

interface SchedulesPageProps {
  onOpenSession?: (sessionId: string, projectId: string | null) => void;
}

export function SchedulesPage({ onOpenSession }: SchedulesPageProps) {
  const dispatch = useAppDispatch();
  const {
    dashboard,
    selectedJobId,
    mode,
    draftPrefill,
    runsByJobId,
    runsLoadingByJobId,
    filter,
    searchQuery,
    loading,
    saving,
    error,
  } = useSelector((state: RootState) => state.schedules);
  const projects = useSelector((state: RootState) => state.project.projects);

  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    dispatch(fetchCronDashboard());
  }, [dispatch]);

  // Lightweight UI-only 1s countdown ticker (zero backend polling)
  useEffect(() => {
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(id);
  }, []);

  // Load run history whenever the selected job changes
  useEffect(() => {
    if (selectedJobId && mode === 'detail') {
      dispatch(fetchJobRuns({ jobId: selectedJobId }));
    }
  }, [dispatch, selectedJobId, mode]);

  const jobs = dashboard?.jobs ?? [];
  const selectedJob = jobs.find((j) => j.id === selectedJobId) ?? null;
  const stats = dashboard?.stats ?? {
    total_jobs: 0,
    active_jobs: 0,
    paused_jobs: 0,
    running_now: 0,
    runs_24h: 0,
    succeeded_24h: 0,
  };
  const successRate =
    stats.runs_24h > 0 ? `${Math.round((stats.succeeded_24h / stats.runs_24h) * 100)}%` : '—';

  const handleOpenTaskChat = async (jobId: string) => {
    if (!onOpenSession) return;
    try {
      const { session_id, project_id } = await openCronjobChatApi(jobId);
      onOpenSession(session_id, project_id);
    } catch (e) {
      console.error('Failed to open scheduled task chat:', e);
    }
  };

  return (
    <div className="sched-root">
      {/* Top Workspace Header */}
      <header className="sched-header">
        <div className="sched-header-left">
          <div className="sched-title-row">
            <h1 className="sched-title">Scheduled Tasks</h1>
            <span
              className={`sched-engine-pill ${dashboard?.engine_running ? '' : 'stopped'}`}
            >
              <span className="sched-engine-dot" aria-hidden="true" />
              {dashboard?.engine_running ? 'Engine Active' : 'Engine Idle'}
              {dashboard?.timezone_label ? ` · ${dashboard.timezone_label}` : ''}
              {dashboard?.next_fire_at
                ? ` · Next ${formatRelativeFuture(dashboard.next_fire_at, nowMs)}`
                : ''}
            </span>
          </div>
          <p className="sched-subtitle">
            Event-driven background scheduler for Prompts, Workflows, and Custom Agents while the app is open.
          </p>
        </div>

        <div className="sched-header-right">
          <div className="sched-kpi-strip" aria-label="Scheduler statistics">
            <span className="sched-kpi-pill">
              Active <strong>{stats.active_jobs}</strong>
            </span>
            <span className={`sched-kpi-pill ${stats.running_now > 0 ? 'running' : ''}`}>
              Running <strong>{stats.running_now}</strong>
            </span>
            <span className="sched-kpi-pill">
              24h Runs <strong>{stats.runs_24h}</strong>
            </span>
            <span className="sched-kpi-pill">
              Success <strong>{successRate}</strong>
            </span>
          </div>

          <button
            type="button"
            className="sched-btn sched-btn-primary"
            onClick={() => dispatch(openCreateEditor(undefined))}
          >
            <PlusIcon size={14} aria-hidden="true" />
            New Schedule
          </button>
        </div>
      </header>

      {error && (
        <div className="sched-error-banner" role="alert">
          <span>{error}</span>
          <button
            type="button"
            className="sched-error-dismiss"
            onClick={() => dispatch(clearScheduleError())}
          >
            Dismiss
          </button>
        </div>
      )}

      {/* Master-Detail Workspace Body */}
      <div className="sched-body">
        <ScheduleList
          jobs={jobs}
          selectedJobId={mode === 'create' ? null : selectedJobId}
          filter={filter}
          searchQuery={searchQuery}
          nowMs={nowMs}
          onSelectJob={(id) => dispatch(selectJob(id))}
          onFilterChange={(f) => dispatch(setScheduleFilter(f))}
          onSearchChange={(q) => dispatch(setScheduleSearch(q))}
          onToggleJob={(id, enabled) => dispatch(toggleSchedule({ id, enabled }))}
          onRunNow={(id) => dispatch(runScheduleNow(id))}
        />

        <section className="sched-main-pane" aria-label="Schedule workspace">
          {mode === 'create' || (mode === 'edit' && selectedJob) ? (
            <ScheduleEditor
              key={mode === 'edit' && selectedJob ? `edit-${selectedJob.id}` : `create-${draftPrefill?.name ?? 'blank'}`}
              mode={mode}
              initialJob={mode === 'edit' ? selectedJob : null}
              prefill={mode === 'create' ? draftPrefill : null}
              saving={saving}
              onCancel={() => dispatch(cancelEditor())}
              onSubmitCreate={(payload) => dispatch(createSchedule(payload))}
              onSubmitUpdate={(job) => dispatch(updateSchedule(job))}
            />
          ) : selectedJob ? (
            <ScheduleDetail
              job={selectedJob}
              runs={runsByJobId[selectedJob.id] ?? []}
              runsLoading={Boolean(runsLoadingByJobId[selectedJob.id])}
              projects={projects}
              nowMs={nowMs}
              onRunNow={(id) => dispatch(runScheduleNow(id))}
              onCancelRun={(jobId, runId) => dispatch(cancelScheduleRun({ jobId, runId }))}
              onToggle={(id, enabled) => dispatch(toggleSchedule({ id, enabled }))}
              onEdit={(id) => dispatch(openEditEditor(id))}
              onDuplicate={(id) => dispatch(duplicateSchedule(id))}
              onDelete={(id) => dispatch(deleteSchedule(id))}
              onRefreshRuns={(id) => dispatch(fetchJobRuns({ jobId: id }))}
              onOpenTaskChat={onOpenSession ? handleOpenTaskChat : undefined}
              onOpenSession={onOpenSession}
            />
          ) : loading ? (
            <div className="sched-main-inner">
              <div className="sched-hint">Loading scheduled tasks...</div>
            </div>
          ) : (
            <div className="sched-main-inner sched-welcome">
              <div className="sched-welcome-hero">
                <div>
                  <h2 style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <ClockIcon size={18} aria-hidden="true" style={{ color: 'var(--accent)' }} />
                    Automate recurring Prompts, Workflows & Agents
                  </h2>
                  <p>
                    Schedules run on a zero-polling in-memory Min-Heap engine with OS-sandboxed
                    unattended security profiles. Every run saves a verifiable history and chat
                    session you can open in one click.
                  </p>
                </div>
                <button
                  type="button"
                  className="sched-btn sched-btn-primary"
                  onClick={() => dispatch(openCreateEditor(undefined))}
                >
                  <PlusIcon size={14} aria-hidden="true" />
                  Create Custom Schedule
                </button>
              </div>

              <div>
                <h3 className="sched-section-title" style={{ marginBottom: 12 }}>
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    <SparklesIcon size={12} aria-hidden="true" />
                    Starter Templates
                  </span>
                </h3>
                <div className="sched-template-grid">
                  {SCHEDULE_TEMPLATES.map((tpl) => (
                    <button
                      key={tpl.id}
                      type="button"
                      className="sched-template-card"
                      onClick={() => dispatch(openCreateEditor(tpl.prefill))}
                    >
                      <span className="sched-badge">{tpl.badge}</span>
                      <span className="sched-template-title">{tpl.title}</span>
                      <span className="sched-template-desc">{tpl.description}</span>
                      <span className="sched-template-foot">
                        <span>{tpl.cadenceLabel}</span>
                        <span>Use template →</span>
                      </span>
                    </button>
                  ))}
                </div>
              </div>
            </div>
          )}
        </section>
      </div>
    </div>
  );
}
