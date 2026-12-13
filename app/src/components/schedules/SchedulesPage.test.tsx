// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import schedulesReducer, {
  applyCronEvent,
  dismissCronToast,
  markCronSessionRead,
  markCronSessionUnread,
  type CronDashboardSnapshot,
  type CronJobRun,
  type SchedulePreview,
} from '../../features/schedules/schedulesSlice';
import projectReducer from '../../features/project/projectSlice';
import agentReducer from '../../features/agents/agentSlice';
import settingsReducer from '../../features/settings/settingsSlice';
import { SchedulesPage } from './SchedulesPage';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

const mockedInvoke = vi.mocked(invoke);

function makeStore() {
  return configureStore({
    reducer: {
      schedules: schedulesReducer,
      project: projectReducer,
      agents: agentReducer,
      settings: settingsReducer,
    },
  });
}

function sampleDashboard(): CronDashboardSnapshot {
  const now = new Date().toISOString();
  const next = new Date(Date.now() + 15 * 60_000).toISOString();
  return {
    engine_running: true,
    timezone_label: 'Local',
    next_fire_at: next,
    stats: {
      total_jobs: 2,
      active_jobs: 1,
      paused_jobs: 1,
      running_now: 0,
      runs_24h: 4,
      succeeded_24h: 3,
    },
    jobs: [
      {
        id: 'job-1',
        chat_session_id: 'cron-job-1',
        name: 'Morning Digest',
        cadence_type: 'Daily',
        cadence_value: '09:00',
        prompt: 'Summarize commits from the last 24h.',
        project: 'proj-1',
        skills: ['research'],
        permission_level: 'read_only_safe',
        max_concurrency: 1,
        model: 'openai/gpt-4o',
        enabled: true,
        created_at: now,
        target_type: 'prompt',
        target_id: null,
        timezone: 'local',
        misfire_policy: 'skip',
        timeout_secs: 600,
        max_retries: 0,
        next_run_at: next,
        last_run_at: now,
        last_status: 'completed',
        updated_at: now,
        human_schedule: 'Every day at 09:00',
        active_run_count: 0,
        active_run_ids: [],
        next_runs_preview: [next],
        last_run: null,
      },
      {
        id: 'job-2',
        chat_session_id: 'cron-job-2',
        name: 'Paused Workflow',
        cadence_type: 'Weekly',
        cadence_value: 'Fri 17:00',
        prompt: '{}',
        project: null,
        skills: [],
        permission_level: 'workspace_auto',
        max_concurrency: 1,
        model: null,
        enabled: false,
        created_at: now,
        target_type: 'workflow',
        target_id: 'wf-weekly',
        timezone: 'UTC',
        misfire_policy: 'run_once',
        timeout_secs: 300,
        max_retries: 1,
        next_run_at: null,
        last_run_at: now,
        last_status: 'failed',
        updated_at: now,
        human_schedule: 'Fri at 17:00',
        active_run_count: 0,
        active_run_ids: [],
        next_runs_preview: [],
        last_run: null,
      },
    ],
  };
}

function sampleRuns(): CronJobRun[] {
  return [
    {
      id: 'run-1',
      cronjob_id: 'job-1',
      session_id: 'sess-cron-42',
      started_at: new Date(Date.now() - 120_000).toISOString(),
      finished_at: new Date(Date.now() - 115_000).toISOString(),
      status: 'completed',
      trigger_kind: 'scheduled',
      duration_ms: 4820,
      output_preview: 'All 12 commits summarized cleanly.',
      error_message: null,
      attempt: 1,
    },
  ];
}

function samplePreview(): SchedulePreview {
  return {
    valid: true,
    error: null,
    human_summary: 'Weekdays at 09:00',
    normalized_expression: '0 9 * * 1,2,3,4,5',
    timezone_label: 'Local',
    next_runs: [new Date(Date.now() + 3_600_000).toISOString()],
  };
}

async function flushPromises() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0));
  });
}

describe('SchedulesPage', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
    mockedInvoke.mockReset();
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
  });

  it('renders starter templates when empty and opens prefilled editor with live preview', async () => {
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'get_cron_dashboard') {
        return {
          engine_running: true,
          timezone_label: 'Local',
          next_fire_at: null,
          stats: {
            total_jobs: 0,
            active_jobs: 0,
            paused_jobs: 0,
            running_now: 0,
            runs_24h: 0,
            succeeded_24h: 0,
          },
          jobs: [],
        } satisfies CronDashboardSnapshot;
      }
      if (cmd === 'preview_cron_schedule') return samplePreview();
      if (cmd === 'get_skills' || cmd === 'list_workflow_library') return [];
      return [];
    });

    const store = makeStore();
    await act(async () => {
      root.render(
        <Provider store={store}>
          <SchedulesPage />
        </Provider>,
      );
    });
    await flushPromises();

    expect(container.textContent).toContain('Starter Templates');
    expect(container.textContent).toContain('Daily Repo Health Digest');

    const tplBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Daily Repo Health Digest'),
    );
    expect(tplBtn).toBeTruthy();

    await act(async () => {
      tplBtn!.click();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });

    const nameInput = container.querySelector<HTMLInputElement>('#sched-name');
    expect(nameInput?.value).toBe('Daily Repo Health Digest');
    expect(mockedInvoke).toHaveBeenCalledWith(
      'preview_cron_schedule',
      expect.objectContaining({ cadenceType: 'Weekly' }),
    );
    expect(container.textContent).toContain('Weekdays at 09:00');
  });

  it('renders master-detail dashboard, filters, Run Now, and Open in Chat', async () => {
    const dash = sampleDashboard();
    const runs = sampleRuns();
    const onOpenSession = vi.fn();

    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'get_cron_dashboard') return dash;
      if (cmd === 'list_cronjob_runs') return runs;
      if (cmd === 'run_cronjob_now') return 'run-live-99';
      if (cmd === 'toggle_cronjob') return { ...dash.jobs[0], enabled: false };
      if (cmd === 'open_cronjob_chat') {
        return { session_id: 'cron-job-1', project_id: 'proj-1' };
      }
      return [];
    });

    const store = makeStore();
    await act(async () => {
      root.render(
        <Provider store={store}>
          <SchedulesPage onOpenSession={onOpenSession} />
        </Provider>,
      );
    });
    await flushPromises();
    await flushPromises();

    // Header KPIs & engine pill
    expect(container.textContent).toContain('Engine Active');
    expect(container.textContent).toContain('75%');
    expect(container.textContent).toContain('Morning Digest');
    expect(container.textContent).toContain('All 12 commits summarized cleanly.');

    // Filter to Failed -> only Paused Workflow remains in list
    const failedFilter = Array.from(container.querySelectorAll('.sched-filter-btn')).find((b) =>
      b.textContent?.includes('Failed'),
    ) as HTMLButtonElement;
    await act(async () => {
      failedFilter.click();
    });
    const listCards = container.querySelectorAll('.sched-card');
    expect(listCards.length).toBe(1);
    expect(listCards[0].textContent).toContain('Paused Workflow');

    // Open in Chat button triggers callback with session_id and project
    const openChatBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Open in Chat'),
    );
    expect(openChatBtn).toBeTruthy();
    await act(async () => {
      openChatBtn!.click();
    });
    expect(onOpenSession).toHaveBeenCalledWith('sess-cron-42', 'proj-1');

    // Run Now invokes Tauri command
    const runNowBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.trim() === 'Run Now',
    );
    expect(runNowBtn).toBeTruthy();
    await act(async () => {
      runNowBtn!.click();
    });
    await flushPromises();
    expect(mockedInvoke).toHaveBeenCalledWith('run_cronjob_now', { id: 'job-1' });

    // Top-level Open Chat button opens the job's single dedicated chat under its Project
    const openTaskChatBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.trim() === 'Open Chat',
    );
    expect(openTaskChatBtn).toBeTruthy();
    await act(async () => {
      openTaskChatBtn!.click();
    });
    await flushPromises();
    expect(mockedInvoke).toHaveBeenCalledWith('open_cronjob_chat', { id: 'job-1' });
    expect(onOpenSession).toHaveBeenCalledWith('cron-job-1', 'proj-1');
  });

  it('tracks unread cron chat counts and toast lifecycle cleanly', () => {
    const store = makeStore();
    store.dispatch(
      markCronSessionUnread({
        job_id: 'job-1',
        job_name: 'Morning Digest',
        session_id: 'cron-job-1',
        project_id: 'proj-1',
        status: 'completed',
        preview: 'All checks passed.',
      }),
    );
    expect(store.getState().schedules.unreadSessions['cron-job-1']).toBe(1);
    expect(store.getState().schedules.latestToast?.job_name).toBe('Morning Digest');

    store.dispatch(dismissCronToast());
    expect(store.getState().schedules.latestToast).toBeNull();
    expect(store.getState().schedules.unreadSessions['cron-job-1']).toBe(1);

    store.dispatch(markCronSessionRead('cron-job-1'));
    expect(store.getState().schedules.unreadSessions['cron-job-1']).toBeUndefined();
  });

  it('applies real-time cronjob-event updates to running indicator immediately', async () => {
    const dash = sampleDashboard();
    mockedInvoke.mockImplementation(async (cmd) => {
      if (cmd === 'get_cron_dashboard') return dash;
      if (cmd === 'list_cronjob_runs') return [];
      return [];
    });

    const store = makeStore();
    await act(async () => {
      root.render(
        <Provider store={store}>
          <SchedulesPage />
        </Provider>,
      );
    });
    await flushPromises();

    expect(store.getState().schedules.dashboard?.stats.running_now).toBe(0);

    await act(async () => {
      store.dispatch(
        applyCronEvent({
          kind: 'run_started',
          job_id: 'job-1',
          run_id: 'run-rt-1',
          trigger_kind: 'scheduled',
          started_at: new Date().toISOString(),
        }),
      );
    });

    expect(store.getState().schedules.dashboard?.stats.running_now).toBe(1);
    expect(container.textContent).toContain('Cancel Run');

    await act(async () => {
      store.dispatch(
        applyCronEvent({
          kind: 'run_finished',
          job_id: 'job-1',
          run_id: 'run-rt-1',
          status: 'completed',
          session_id: 'sess-rt-1',
          duration_ms: 1200,
          output_preview: 'Finished live run.',
          error_message: null,
        }),
      );
    });

    expect(store.getState().schedules.dashboard?.stats.running_now).toBe(0);
    expect(container.textContent).toContain('Finished live run.');
  });
});
