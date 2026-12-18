import type {
  CadenceType,
  CreateCronJobPayload,
  CronPermissionProfile,
  CronTargetType,
} from '../../features/schedules/schedulesSlice';

export const WEEKDAYS = [
  { key: 'Mon', label: 'Mon' },
  { key: 'Tue', label: 'Tue' },
  { key: 'Wed', label: 'Wed' },
  { key: 'Thu', label: 'Thu' },
  { key: 'Fri', label: 'Fri' },
  { key: 'Sat', label: 'Sat' },
  { key: 'Sun', label: 'Sun' },
] as const;

export const INTERVAL_PRESETS = [
  { value: '5m', label: '5 min' },
  { value: '15m', label: '15 min' },
  { value: '30m', label: '30 min' },
  { value: '1h', label: '1 hour' },
  { value: '6h', label: '6 hours' },
  { value: '12h', label: '12 hours' },
] as const;

export const CRON_PRESETS = [
  { expr: '0 9 * * 1-5', label: 'Weekdays 09:00' },
  { expr: '*/15 * * * *', label: 'Every 15 min' },
  { expr: '0 0 * * *', label: 'Daily midnight' },
  { expr: '0 9 1 * *', label: '1st of month 09:00' },
] as const;

export interface ScheduleTemplate {
  id: string;
  title: string;
  description: string;
  badge: string;
  cadenceLabel: string;
  prefill: Partial<CreateCronJobPayload>;
}

export const SCHEDULE_TEMPLATES: ScheduleTemplate[] = [
  {
    id: 'daily-repo-digest',
    title: 'Daily Repo Health Digest',
    description:
      'Summarize recent commits, open TODOs, and build status every weekday morning in read-only mode.',
    badge: 'Prompt · Read-Only',
    cadenceLabel: 'Weekdays 09:00',
    prefill: {
      name: 'Daily Repo Health Digest',
      target_type: 'prompt',
      cadence_type: 'Weekly',
      cadence_value: 'Mon,Tue,Wed,Thu,Fri 09:00',
      permission_level: 'read_only_safe',
      prompt:
        'Review recent git commits from the last 24 hours, summarize key code changes, highlight any new TODO/FIXME items or risky diffs, and produce a concise morning digest.',
    },
  },
  {
    id: 'hourly-test-watcher',
    title: 'Hourly Build & Test Check',
    description:
      'Run the workspace test suite inside the OS write sandbox and report any regressions immediately.',
    badge: 'Prompt · Sandboxed',
    cadenceLabel: 'Every 1 hour',
    prefill: {
      name: 'Hourly Build & Test Check',
      target_type: 'prompt',
      cadence_type: 'Interval',
      cadence_value: '1h',
      permission_level: 'workspace_auto',
      prompt:
        'Check git status and run the project test suite. If all checks pass, respond with a short 2-line confirmation; if anything fails, provide the failing test names and root-cause analysis.',
    },
  },
  {
    id: 'weekly-changelog',
    title: 'Weekly Changelog Brief',
    description:
      'Compile a clean Markdown release summary of the week every Friday afternoon.',
    badge: 'Prompt · Read-Only',
    cadenceLabel: 'Fri 17:00',
    prefill: {
      name: 'Weekly Changelog Brief',
      target_type: 'prompt',
      cadence_type: 'Weekly',
      cadence_value: 'Fri 17:00',
      permission_level: 'read_only_safe',
      prompt:
        'Inspect commits merged over the past 7 days and draft a structured weekly changelog grouped into Features, Fixes, Performance, and Internal Refactors.',
    },
  },
  {
    id: 'scheduled-workflow',
    title: 'Scheduled Workflow Runner',
    description:
      'Trigger any saved multi-step Workflow Studio pipeline automatically on a recurring cadence.',
    badge: 'Workflow · Durable',
    cadenceLabel: 'Daily 08:30',
    prefill: {
      name: 'Morning Workflow Run',
      target_type: 'workflow',
      cadence_type: 'Daily',
      cadence_value: '08:30',
      permission_level: 'read_only_safe',
      prompt: '{}',
    },
  },
];

export function normalizeCadenceType(raw: string): CadenceType {
  switch (raw.trim().toLowerCase()) {
    case 'interval':
      return 'Interval';
    case 'hourly':
      return 'Hourly';
    case 'daily':
      return 'Daily';
    case 'weekly':
      return 'Weekly';
    case 'monthly':
      return 'Monthly';
    case 'once':
      return 'Once';
    case 'custom':
    case 'cron':
      return 'Custom';
    default:
      return 'Daily';
  }
}

export function normalizePermissionProfile(raw: string): CronPermissionProfile {
  switch (raw.trim().toLowerCase()) {
    case 'workspace_auto':
    case 'read-write':
    case 'read_write':
    case 'auto':
      return 'workspace_auto';
    case 'strict':
    case 'strict_approval':
    case 'paranoid':
      return 'strict';
    default:
      return 'read_only_safe';
  }
}

export function normalizeTargetType(raw: string): CronTargetType {
  switch (raw.trim().toLowerCase()) {
    case 'workflow':
      return 'workflow';
    case 'agent':
      return 'agent';
    default:
      return 'prompt';
  }
}

export function permissionProfileLabel(raw: string): string {
  switch (normalizePermissionProfile(raw)) {
    case 'workspace_auto':
      return 'Workspace Auto (OS Sandboxed)';
    case 'strict':
      return 'Strict (Whitelisted Only)';
    default:
      return 'Read-Only Safe';
  }
}

export function targetTypeLabel(raw: string): string {
  switch (normalizeTargetType(raw)) {
    case 'workflow':
      return 'Workflow';
    case 'agent':
      return 'Agent';
    default:
      return 'Prompt';
  }
}

export function defaultOnceDatetimeLocal(): string {
  const dt = new Date(Date.now() + 60 * 60 * 1000);
  dt.setSeconds(0, 0);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${dt.getFullYear()}-${pad(dt.getMonth() + 1)}-${pad(dt.getDate())}T${pad(dt.getHours())}:${pad(dt.getMinutes())}`;
}

export function defaultCadenceValueFor(type: CadenceType): string {
  switch (type) {
    case 'Interval':
      return '30m';
    case 'Hourly':
      return '0';
    case 'Daily':
      return '09:00';
    case 'Weekly':
      return 'Mon,Tue,Wed,Thu,Fri 09:00';
    case 'Monthly':
      return '1 09:00';
    case 'Once':
      return defaultOnceDatetimeLocal();
    case 'Custom':
      return '0 9 * * 1-5';
  }
}

export function parseWeeklyValue(raw: string): { days: string[]; time: string } {
  const tokens = raw.trim().split(/\s+/);
  const daysRaw = tokens[0] ?? 'Mon';
  const time = /^\d{1,2}:\d{2}$/.test(tokens[1] ?? '') ? tokens[1] : '09:00';
  const map: Record<string, string> = {
    monday: 'Mon',
    mon: 'Mon',
    '1': 'Mon',
    tuesday: 'Tue',
    tue: 'Tue',
    '2': 'Tue',
    wednesday: 'Wed',
    wed: 'Wed',
    '3': 'Wed',
    thursday: 'Thu',
    thu: 'Thu',
    '4': 'Thu',
    friday: 'Fri',
    fri: 'Fri',
    '5': 'Fri',
    saturday: 'Sat',
    sat: 'Sat',
    '6': 'Sat',
    sunday: 'Sun',
    sun: 'Sun',
    '0': 'Sun',
    '7': 'Sun',
  };
  const days: string[] = [];
  for (const part of daysRaw.split(',')) {
    const mapped = map[part.trim().toLowerCase()];
    if (mapped && !days.includes(mapped)) days.push(mapped);
  }
  return { days: days.length ? days : ['Mon'], time };
}

export function formatWeeklyValue(days: string[], time: string): string {
  const ordered = WEEKDAYS.map((w) => w.key).filter((k) => days.includes(k));
  const safeDays = ordered.length ? ordered : ['Mon'];
  return `${safeDays.join(',')} ${time || '09:00'}`;
}

export function parseMonthlyValue(raw: string): { day: number; time: string } {
  const tokens = raw.trim().split(/\s+/);
  const parsedDay = Number.parseInt(tokens[0] ?? '1', 10);
  const day = Number.isFinite(parsedDay) ? Math.min(31, Math.max(1, parsedDay)) : 1;
  const time = /^\d{1,2}:\d{2}$/.test(tokens[1] ?? '') ? tokens[1] : '09:00';
  return { day, time };
}

export function formatRelativeFuture(iso: string | null | undefined, nowMs: number): string {
  if (!iso) return 'Not scheduled';
  const target = Date.parse(iso);
  if (!Number.isFinite(target)) return 'Not scheduled';
  const diffSec = Math.round((target - nowMs) / 1000);
  if (diffSec <= 0) return 'Due now';
  if (diffSec < 60) return `in ${diffSec}s`;
  const mins = Math.floor(diffSec / 60);
  const secs = diffSec % 60;
  if (mins < 60) return secs > 0 && mins < 10 ? `in ${mins}m ${secs}s` : `in ${mins}m`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  if (hours < 24) return remMins > 0 ? `in ${hours}h ${remMins}m` : `in ${hours}h`;
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  return remHours > 0 ? `in ${days}d ${remHours}h` : `in ${days}d`;
}

export function formatRelativePast(iso: string | null | undefined, nowMs: number): string {
  if (!iso) return 'Never';
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return 'Never';
  const diffSec = Math.max(0, Math.floor((nowMs - ts) / 1000));
  if (diffSec < 10) return 'just now';
  if (diffSec < 60) return `${diffSec}s ago`;
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms)) return '—';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const secs = ms / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const mins = Math.floor(secs / 60);
  const remSecs = Math.round(secs % 60);
  return `${mins}m ${remSecs}s`;
}

const LOCAL_DATE_TIME_FORMATTER = new Intl.DateTimeFormat(undefined, {
  month: 'short',
  day: 'numeric',
  weekday: 'short',
  hour: '2-digit',
  minute: '2-digit',
  hour12: false,
});

export function formatLocalDateTime(iso: string | null | undefined): string {
  if (!iso) return '—';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return LOCAL_DATE_TIME_FORMATTER.format(d);
}
