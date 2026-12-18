import { createSlice, createAsyncThunk, PayloadAction } from '@reduxjs/toolkit';
import { invoke } from '@tauri-apps/api/core';

export type CronTargetType = 'prompt' | 'workflow' | 'agent';
export type CronPermissionProfile = 'read_only_safe' | 'workspace_auto' | 'strict';
export type MisfirePolicy = 'skip' | 'run_once';
export type CadenceType = 'Interval' | 'Hourly' | 'Daily' | 'Weekly' | 'Monthly' | 'Once' | 'Custom';
export type ScheduleFilter = 'all' | 'active' | 'paused' | 'failed';
export type ScheduleWorkspaceMode = 'detail' | 'create' | 'edit';

export interface CronJob {
  id: string;
  name: string;
  cadence_type: string;
  cadence_value: string;
  prompt: string;
  project: string | null;
  skills: string[];
  permission_level: string;
  max_concurrency: number | null;
  model: string | null;
  enabled: boolean;
  created_at: string;
  target_type: CronTargetType | string;
  target_id: string | null;
  timezone: string;
  misfire_policy: MisfirePolicy | string;
  timeout_secs: number;
  max_retries: number;
  next_run_at: string | null;
  last_run_at: string | null;
  last_status: string | null;
  updated_at: string | null;
}

export interface CronJobRun {
  id: string;
  cronjob_id: string;
  session_id: string | null;
  started_at: string;
  finished_at: string | null;
  status: 'running' | 'completed' | 'failed' | 'cancelled' | 'skipped' | 'interrupted' | string;
  trigger_kind: 'scheduled' | 'manual' | 'catchup' | string;
  duration_ms: number | null;
  output_preview: string | null;
  error_message: string | null;
  attempt: number;
}

export interface CronJobView extends CronJob {
  chat_session_id: string;
  human_schedule: string;
  active_run_count: number;
  active_run_ids: string[];
  next_runs_preview: string[];
  last_run: CronJobRun | null;
}

export interface CronChatUpdatedEvent {
  job_id: string;
  job_name: string;
  session_id: string;
  project_id: string;
  status: string;
  preview: string;
}

export interface CronToastNotice extends CronChatUpdatedEvent {
  id: string;
}

export interface CronDashboardStats {
  total_jobs: number;
  active_jobs: number;
  paused_jobs: number;
  running_now: number;
  runs_24h: number;
  succeeded_24h: number;
}

export interface CronDashboardSnapshot {
  engine_running: boolean;
  timezone_label: string;
  next_fire_at: string | null;
  stats: CronDashboardStats;
  jobs: CronJobView[];
}

export interface SchedulePreview {
  valid: boolean;
  error: string | null;
  human_summary: string;
  normalized_expression: string;
  timezone_label: string;
  next_runs: string[];
}

export interface CreateCronJobPayload {
  name: string;
  target_type: CronTargetType;
  target_id: string | null;
  cadence_type: string;
  cadence_value: string;
  timezone: string;
  prompt: string;
  project: string | null;
  skills: string[];
  permission_level: CronPermissionProfile | string;
  max_concurrency: number | null;
  model: string | null;
  misfire_policy: MisfirePolicy;
  timeout_secs: number;
  max_retries: number;
  enabled: boolean;
}

export type CronEvent =
  | { kind: 'job_created'; job_id: string }
  | { kind: 'job_updated'; job_id: string }
  | { kind: 'job_deleted'; job_id: string }
  | { kind: 'job_toggled'; job_id: string; enabled: boolean }
  | {
      kind: 'run_started';
      job_id: string;
      run_id: string;
      trigger_kind: string;
      started_at: string;
    }
  | {
      kind: 'run_finished';
      job_id: string;
      run_id: string;
      status: string;
      session_id: string | null;
      duration_ms: number;
      output_preview: string | null;
      error_message: string | null;
    };

export interface SchedulesState {
  dashboard: CronDashboardSnapshot | null;
  selectedJobId: string | null;
  mode: ScheduleWorkspaceMode;
  draftPrefill: Partial<CreateCronJobPayload> | null;
  runsByJobId: Record<string, CronJobRun[]>;
  runsLoadingByJobId: Record<string, boolean>;
  filter: ScheduleFilter;
  searchQuery: string;
  loading: boolean;
  saving: boolean;
  error: string | null;
  unreadSessions: Record<string, number>;
  latestToast: CronToastNotice | null;
}

const initialState: SchedulesState = {
  dashboard: null,
  selectedJobId: null,
  mode: 'detail',
  draftPrefill: null,
  runsByJobId: {},
  runsLoadingByJobId: {},
  filter: 'all',
  searchQuery: '',
  loading: false,
  saving: false,
  error: null,
  unreadSessions: {},
  latestToast: null,
};

export async function previewCronSchedule(
  cadenceType: string,
  cadenceValue: string,
  timezone = 'local',
  count = 5,
): Promise<SchedulePreview> {
  return invoke<SchedulePreview>('preview_cron_schedule', {
    cadenceType,
    cadenceValue,
    timezone,
    count,
  });
}

let dashboardFetchInFlight = false;
let lastDashboardFetchedAt = 0;

export const fetchCronDashboard = createAsyncThunk<CronDashboardSnapshot, { force?: boolean } | void>(
  'schedules/fetchDashboard',
  async () => {
    dashboardFetchInFlight = true;
    try {
      const snap = await invoke<CronDashboardSnapshot>('get_cron_dashboard');
      lastDashboardFetchedAt = Date.now();
      return snap;
    } finally {
      dashboardFetchInFlight = false;
    }
  },
  {
    condition: (arg, { getState }) => {
      if (arg && arg.force) return true;
      const state = getState() as { schedules?: SchedulesState } | undefined;
      // Always allow the initial dashboard load on a fresh store.
      if (!state?.schedules?.dashboard) return true;
      if (dashboardFetchInFlight) return false;
      // Coalesce back-to-back thunk + cronjob-event refreshes within 250ms.
      if (Date.now() - lastDashboardFetchedAt < 250) return false;
      return true;
    },
  },
);

export const fetchJobRuns = createAsyncThunk<
  { jobId: string; runs: CronJobRun[] },
  { jobId: string; limit?: number }
>('schedules/fetchJobRuns', async ({ jobId, limit = 30 }) => {
  const runs = await invoke<CronJobRun[]>('list_cronjob_runs', { id: jobId, limit });
  return { jobId, runs };
});

export const createSchedule = createAsyncThunk<CronJob, CreateCronJobPayload>(
  'schedules/create',
  async (payload, { dispatch }) => {
    const job = await invoke<CronJob>('create_cronjob', {
      name: payload.name,
      cadenceType: payload.cadence_type,
      cadenceValue: payload.cadence_value,
      prompt: payload.prompt,
      targetType: payload.target_type,
      targetId: payload.target_id,
      project: payload.project,
      skills: payload.skills,
      permissionLevel: payload.permission_level,
      maxConcurrency: payload.max_concurrency,
      model: payload.model,
      timezone: payload.timezone,
      misfirePolicy: payload.misfire_policy,
      timeoutSecs: payload.timeout_secs,
      maxRetries: payload.max_retries,
      enabled: payload.enabled,
    });
    await dispatch(fetchCronDashboard());
    return job;
  },
);

export const updateSchedule = createAsyncThunk<CronJob, CronJob>(
  'schedules/update',
  async (job, { dispatch }) => {
    const updated = await invoke<CronJob>('update_cronjob', { job });
    await dispatch(fetchCronDashboard());
    return updated;
  },
);

export const toggleSchedule = createAsyncThunk<CronJob, { id: string; enabled: boolean }>(
  'schedules/toggle',
  async ({ id, enabled }, { dispatch }) => {
    const updated = await invoke<CronJob>('toggle_cronjob', { id, enabled });
    await dispatch(fetchCronDashboard());
    return updated;
  },
);

export const deleteSchedule = createAsyncThunk<string, string>(
  'schedules/delete',
  async (id, { dispatch }) => {
    await invoke('delete_cronjob', { id });
    await dispatch(fetchCronDashboard());
    return id;
  },
);

export const duplicateSchedule = createAsyncThunk<CronJob, string>(
  'schedules/duplicate',
  async (id, { dispatch }) => {
    const copy = await invoke<CronJob>('duplicate_cronjob', { id });
    await dispatch(fetchCronDashboard());
    return copy;
  },
);

export const runScheduleNow = createAsyncThunk<
  { jobId: string; runId: string },
  string
>('schedules/runNow', async (jobId, { dispatch }) => {
  const runId = await invoke<string>('run_cronjob_now', { id: jobId });
  await Promise.all([
    dispatch(fetchCronDashboard()),
    dispatch(fetchJobRuns({ jobId })),
  ]);
  return { jobId, runId };
});

export const cancelScheduleRun = createAsyncThunk<
  { jobId: string; runId: string; cancelled: boolean },
  { jobId: string; runId: string }
>('schedules/cancelRun', async ({ jobId, runId }, { dispatch }) => {
  const cancelled = await invoke<boolean>('cancel_cronjob_run', { runId });
  await Promise.all([
    dispatch(fetchCronDashboard()),
    dispatch(fetchJobRuns({ jobId })),
  ]);
  return { jobId, runId, cancelled };
});

export async function openCronjobChatApi(
  jobId: string,
): Promise<{ session_id: string; project_id: string }> {
  return invoke<{ session_id: string; project_id: string }>('open_cronjob_chat', { id: jobId });
}

const schedulesSlice = createSlice({
  name: 'schedules',
  initialState,
  reducers: {
    selectJob(state, action: PayloadAction<string | null>) {
      state.selectedJobId = action.payload;
      state.mode = 'detail';
      state.draftPrefill = null;
      state.error = null;
    },
    openCreateEditor(state, action: PayloadAction<Partial<CreateCronJobPayload> | undefined>) {
      state.mode = 'create';
      state.draftPrefill = action.payload ?? null;
      state.error = null;
    },
    openEditEditor(state, action: PayloadAction<string>) {
      state.selectedJobId = action.payload;
      state.mode = 'edit';
      state.draftPrefill = null;
      state.error = null;
    },
    cancelEditor(state) {
      state.mode = 'detail';
      state.draftPrefill = null;
      state.error = null;
    },
    setScheduleFilter(state, action: PayloadAction<ScheduleFilter>) {
      state.filter = action.payload;
    },
    setScheduleSearch(state, action: PayloadAction<string>) {
      state.searchQuery = action.payload;
    },
    clearScheduleError(state) {
      state.error = null;
    },
    markCronSessionUnread(state, action: PayloadAction<CronChatUpdatedEvent>) {
      const ev = action.payload;
      state.unreadSessions[ev.session_id] = (state.unreadSessions[ev.session_id] ?? 0) + 1;
      state.latestToast = {
        ...ev,
        id: `${ev.session_id}-${Date.now()}`,
      };
    },
    markCronSessionRead(state, action: PayloadAction<string>) {
      const sid = action.payload;
      delete state.unreadSessions[sid];
      if (state.latestToast?.session_id === sid) {
        state.latestToast = null;
      }
    },
    dismissCronToast(state) {
      state.latestToast = null;
    },
    applyCronEvent(state, action: PayloadAction<CronEvent>) {
      const ev = action.payload;
      if (!state.dashboard) return;
      if (ev.kind === 'run_started') {
        const job = state.dashboard.jobs.find((j) => j.id === ev.job_id);
        if (job) {
          if (!job.active_run_ids.includes(ev.run_id)) {
            job.active_run_ids.push(ev.run_id);
            job.active_run_count = job.active_run_ids.length;
            state.dashboard.stats.running_now += 1;
          }
          job.last_status = 'running';
          job.last_run_at = ev.started_at;
        }
        const existingRuns = state.runsByJobId[ev.job_id] ?? [];
        if (!existingRuns.some((r) => r.id === ev.run_id)) {
          state.runsByJobId[ev.job_id] = [
            {
              id: ev.run_id,
              cronjob_id: ev.job_id,
              session_id: null,
              started_at: ev.started_at,
              finished_at: null,
              status: 'running',
              trigger_kind: ev.trigger_kind,
              duration_ms: null,
              output_preview: null,
              error_message: null,
              attempt: 1,
            },
            ...existingRuns,
          ];
        }
      } else if (ev.kind === 'run_finished') {
        const job = state.dashboard.jobs.find((j) => j.id === ev.job_id);
        if (job) {
          const prevLen = job.active_run_ids.length;
          job.active_run_ids = job.active_run_ids.filter((id) => id !== ev.run_id);
          job.active_run_count = job.active_run_ids.length;
          if (job.active_run_ids.length < prevLen && state.dashboard.stats.running_now > 0) {
            state.dashboard.stats.running_now -= 1;
          }
          job.last_status = ev.status;
        }
        const existingRuns = state.runsByJobId[ev.job_id];
        if (existingRuns) {
          const idx = existingRuns.findIndex((r) => r.id === ev.run_id);
          if (idx !== -1) {
            existingRuns[idx] = {
              ...existingRuns[idx],
              status: ev.status,
              session_id: ev.session_id,
              duration_ms: ev.duration_ms,
              output_preview: ev.output_preview,
              error_message: ev.error_message,
              finished_at: new Date().toISOString(),
            };
          }
        }
      } else if (ev.kind === 'job_toggled') {
        const job = state.dashboard.jobs.find((j) => j.id === ev.job_id);
        if (job) {
          job.enabled = ev.enabled;
        }
      }
    },
  },
  extraReducers: (builder) => {
    builder
      .addCase(fetchCronDashboard.pending, (state) => {
        if (!state.dashboard) state.loading = true;
      })
      .addCase(fetchCronDashboard.fulfilled, (state, action) => {
        state.loading = false;
        state.dashboard = action.payload;
        const jobs = action.payload.jobs;
        if (
          state.selectedJobId &&
          !jobs.some((j) => j.id === state.selectedJobId)
        ) {
          state.selectedJobId = jobs[0]?.id ?? null;
          if (state.mode === 'edit') state.mode = 'detail';
        } else if (!state.selectedJobId && jobs.length > 0 && state.mode === 'detail') {
          state.selectedJobId = jobs[0].id;
        }
      })
      .addCase(fetchCronDashboard.rejected, (state, action) => {
        state.loading = false;
        state.error = action.error.message ?? 'Failed to load scheduled tasks';
      })
      .addCase(fetchJobRuns.pending, (state, action) => {
        state.runsLoadingByJobId[action.meta.arg.jobId] = true;
      })
      .addCase(fetchJobRuns.fulfilled, (state, action) => {
        state.runsLoadingByJobId[action.payload.jobId] = false;
        state.runsByJobId[action.payload.jobId] = action.payload.runs;
      })
      .addCase(fetchJobRuns.rejected, (state, action) => {
        state.runsLoadingByJobId[action.meta.arg.jobId] = false;
      })
      .addCase(createSchedule.pending, (state) => {
        state.saving = true;
        state.error = null;
      })
      .addCase(createSchedule.fulfilled, (state, action) => {
        state.saving = false;
        state.selectedJobId = action.payload.id;
        state.mode = 'detail';
        state.draftPrefill = null;
      })
      .addCase(createSchedule.rejected, (state, action) => {
        state.saving = false;
        state.error = action.error.message ?? 'Failed to create scheduled task';
      })
      .addCase(updateSchedule.pending, (state) => {
        state.saving = true;
        state.error = null;
      })
      .addCase(updateSchedule.fulfilled, (state, action) => {
        state.saving = false;
        state.selectedJobId = action.payload.id;
        state.mode = 'detail';
      })
      .addCase(updateSchedule.rejected, (state, action) => {
        state.saving = false;
        state.error = action.error.message ?? 'Failed to update scheduled task';
      })
      .addCase(duplicateSchedule.fulfilled, (state, action) => {
        state.selectedJobId = action.payload.id;
        state.mode = 'detail';
      })
      .addCase(deleteSchedule.fulfilled, (state, action) => {
        delete state.runsByJobId[action.payload];
        if (state.selectedJobId === action.payload) {
          state.selectedJobId = state.dashboard?.jobs[0]?.id ?? null;
          state.mode = 'detail';
        }
      })
      .addCase(runScheduleNow.rejected, (state, action) => {
        state.error = action.error.message ?? 'Failed to start scheduled task';
      });
  },
});

export const {
  selectJob,
  openCreateEditor,
  openEditEditor,
  cancelEditor,
  setScheduleFilter,
  setScheduleSearch,
  clearScheduleError,
  markCronSessionUnread,
  markCronSessionRead,
  dismissCronToast,
  applyCronEvent,
} = schedulesSlice.actions;

export default schedulesSlice.reducer;
