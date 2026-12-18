import { memo, useMemo } from 'react';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import PlayIcon from 'lucide-react/dist/esm/icons/play.mjs';
import WorkflowIcon from 'lucide-react/dist/esm/icons/workflow.mjs';
import BotIcon from 'lucide-react/dist/esm/icons/bot.mjs';
import TerminalIcon from 'lucide-react/dist/esm/icons/terminal.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';
import type {
  CronJobView,
  ScheduleFilter,
} from '../../features/schedules/schedulesSlice';
import {
  normalizeTargetType,
  targetTypeLabel,
} from './scheduleUtils';
import { RelativeTime } from './RelativeTime';

interface ScheduleListProps {
  jobs: CronJobView[];
  selectedJobId: string | null;
  filter: ScheduleFilter;
  searchQuery: string;
  onSelectJob: (jobId: string) => void;
  onFilterChange: (filter: ScheduleFilter) => void;
  onSearchChange: (query: string) => void;
  onToggleJob: (jobId: string, enabled: boolean) => void;
  onRunNow: (jobId: string) => void;
}

const FILTERS: Array<{ id: ScheduleFilter; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'active', label: 'Active' },
  { id: 'paused', label: 'Paused' },
  { id: 'failed', label: 'Failed' },
];

function TargetIcon({ type }: { type: string }) {
  const normalized = normalizeTargetType(type);
  if (normalized === 'workflow') return <WorkflowIcon size={11} aria-hidden="true" />;
  if (normalized === 'agent') return <BotIcon size={11} aria-hidden="true" />;
  return <TerminalIcon size={11} aria-hidden="true" />;
}

export const ScheduleList = memo(function ScheduleList({
  jobs,
  selectedJobId,
  filter,
  searchQuery,
  onSelectJob,
  onFilterChange,
  onSearchChange,
  onToggleJob,
  onRunNow,
}: ScheduleListProps) {
  const counts = useMemo<Record<ScheduleFilter, number>>(() => {
    let active = 0;
    let paused = 0;
    let failed = 0;
    for (let i = 0; i < jobs.length; i++) {
      const j = jobs[i];
      if (j.enabled) active++;
      else paused++;
      if (j.last_status === 'failed' || j.last_status === 'interrupted') failed++;
    }
    return { all: jobs.length, active, paused, failed };
  }, [jobs]);

  const filtered = useMemo(() => {
    const normalizedQuery = searchQuery.trim().toLowerCase();
    return jobs.filter((job) => {
      if (filter === 'active' && !job.enabled) return false;
      if (filter === 'paused' && job.enabled) return false;
      if (
        filter === 'failed' &&
        job.last_status !== 'failed' &&
        job.last_status !== 'interrupted'
      ) {
        return false;
      }
      if (!normalizedQuery) return true;
      return (
        job.name.toLowerCase().includes(normalizedQuery) ||
        job.prompt.toLowerCase().includes(normalizedQuery) ||
        job.human_schedule.toLowerCase().includes(normalizedQuery) ||
        job.target_type.toLowerCase().includes(normalizedQuery)
      );
    });
  }, [jobs, filter, searchQuery]);

  return (
    <aside className="sched-list-pane" aria-label="Scheduled tasks list">
      <search className="sched-list-controls">
        <div className="sched-search-box">
          <SearchIcon size={14} className="sched-search-icon" aria-hidden="true" />
          <input
            type="search"
            className="sched-search-input"
            aria-label="Filter scheduled tasks"
            placeholder="Search schedules..."
            value={searchQuery}
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
            onChange={(e) => onSearchChange(e.target.value)}
          />
        </div>

        <div className="sched-filter-row" role="group" aria-label="Schedule status filters">
          {FILTERS.map((f) => (
            <button
              key={f.id}
              type="button"
              className="sched-filter-btn"
              aria-pressed={filter === f.id}
              onClick={() => onFilterChange(f.id)}
            >
              <span>{f.label}</span>
              <span className="sched-filter-count">{counts[f.id]}</span>
            </button>
          ))}
        </div>
      </search>

      <div className="sched-list-scroll" role="list">
        {filtered.length === 0 ? (
          <div className="sched-list-empty">
            {jobs.length === 0
              ? 'No scheduled tasks yet. Pick a template or click "New Schedule".'
              : 'No schedules match your current filter.'}
          </div>
        ) : (
          filtered.map((job) => {
            const isSelected = job.id === selectedJobId;
            const isRunning = job.active_run_count > 0;
            const targetNorm = normalizeTargetType(job.target_type);
            return (
              <div
                key={job.id}
                role="listitem"
                tabIndex={0}
                className={`sched-card ${isSelected ? 'selected' : ''} ${!job.enabled ? 'paused' : ''}`}
                aria-current={isSelected ? 'true' : undefined}
                onClick={() => onSelectJob(job.id)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    onSelectJob(job.id);
                  }
                }}
              >
                <div className="sched-card-top">
                  <div className="sched-card-title-wrap">
                    <span className="sched-card-name" title={job.name}>
                      {job.name}
                    </span>
                    <span className="sched-card-cadence" title={job.human_schedule}>
                      {job.human_schedule}
                    </span>
                  </div>

                  <div
                    className="sched-card-actions"
                    onClick={(e) => e.stopPropagation()}
                  >
                    <button
                      type="button"
                      className="sched-btn sched-btn-icon"
                      title="Run now"
                      aria-label={`Run ${job.name} now`}
                      disabled={isRunning}
                      onClick={() => onRunNow(job.id)}
                    >
                      <PlayIcon size={12} aria-hidden="true" />
                    </button>

                    <label
                      className="sched-switch"
                      title={job.enabled ? 'Pause schedule' : 'Enable schedule'}
                    >
                      <input
                        type="checkbox"
                        role="switch"
                        aria-label={`Enable ${job.name}`}
                        checked={job.enabled}
                        onChange={(e) => onToggleJob(job.id, e.target.checked)}
                      />
                      <span className="sched-switch-track" aria-hidden="true" />
                    </label>
                  </div>
                </div>

                <div className="sched-card-meta">
                  <div className="sched-card-badges">
                    <span className={`sched-badge target-${targetNorm}`}>
                      <TargetIcon type={job.target_type} />
                      {targetTypeLabel(job.target_type)}
                    </span>

                    {isRunning ? (
                      <span className="sched-badge status-running">
                        <ClockIcon size={10} aria-hidden="true" />
                        Running
                      </span>
                    ) : job.last_status === 'completed' ? (
                      <span className="sched-badge status-completed">
                        <CheckCircleIcon size={10} aria-hidden="true" />
                        OK
                      </span>
                    ) : job.last_status === 'failed' || job.last_status === 'interrupted' ? (
                      <span className="sched-badge status-failed">
                        <AlertCircleIcon size={10} aria-hidden="true" />
                        Failed
                      </span>
                    ) : !job.enabled ? (
                      <span className="sched-badge">Paused</span>
                    ) : null}
                  </div>

                  <span className="sched-countdown">
                    {isRunning ? (
                      'Executing...'
                    ) : job.enabled ? (
                      <RelativeTime iso={job.next_run_at} direction="future" />
                    ) : (
                      'Paused'
                    )}
                  </span>
                </div>
              </div>
            );
          })
        )}
      </div>
    </aside>
  );
});
