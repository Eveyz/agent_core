// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SessionList } from './SessionList';
import type { SessionMeta } from '../../features/project/projectSlice';

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string, opts?: Record<string, unknown>) =>
      opts?.count !== undefined ? `${key}:${opts.count}` : key,
  }),
}));

function makeSessions(count: number): SessionMeta[] {
  const base = Date.parse('2026-12-13T12:00:00Z');
  return Array.from({ length: count }, (_, i) => ({
    id: `sess-${i}`,
    title: `Session #${i}`,
    summary: '',
    start_time: new Date(base - i * 60_000).toISOString(),
    end_time: null,
    message_count: 2,
    cwd: '/tmp',
    model_used: 'gpt',
    tags: [],
    archived: false,
    parent_session_id: null,
    session_type: 'main',
    process_time_ms: 0,
    thought_time_ms: 0,
    created_at: new Date(base - i * 60_000).toISOString(),
    updated_at: new Date(base - i * 60_000).toISOString(),
  }));
}

let container: HTMLDivElement | null = null;
let root: Root | null = null;

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement('div');
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  if (root) {
    act(() => {
      root?.unmount();
    });
    root = null;
  }
  container?.remove();
  container = null;
});

describe('SessionList performance & interaction', () => {
  it('renders 0 action buttons when idle and mounts actions lazily on hover', () => {
    const sessions = makeSessions(20);
    const onSelect = vi.fn();
    const onDelete = vi.fn();
    const onTogglePin = vi.fn();

    act(() => {
      root!.render(
        <SessionList
          projectId="__adhoc_chat__"
          sessions={sessions}
          activeSessionId="sess-0"
          onSelectSession={onSelect}
          emptyMessage="Empty"
          processingBySession={{}}
          onDeleteSession={onDelete}
          onTogglePinSession={onTogglePin}
        />,
      );
    });

    const rows = container!.querySelectorAll('.session-row');
    expect(rows.length).toBe(6);
    // Idle rows must NOT mount hidden action buttons/SVGs.
    expect(container!.querySelectorAll('.session-row-actions').length).toBe(0);
    expect(container!.querySelectorAll('button').length).toBe(0);

    // Hovering a single row mounts only that row's 3 action buttons.
    act(() => {
      rows[2].dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    expect(container!.querySelectorAll('.session-row-actions').length).toBe(1);
    expect(container!.querySelectorAll('button').length).toBe(3);

    // Clicking the row selects immediately with (sessionId, projectId).
    act(() => {
      rows[2].dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(onSelect).toHaveBeenCalledWith('sess-2', '__adhoc_chat__');

    // Leaving unmounts the action buttons again.
    act(() => {
      rows[2].dispatchEvent(new MouseEvent('mouseout', { bubbles: true, relatedTarget: document.body }));
    });
    expect(container!.querySelectorAll('.session-row-actions').length).toBe(0);
  });

  it('expands progressively in batches of 30 instead of dumping all 100 rows at once', () => {
    const sessions = makeSessions(100);
    act(() => {
      root!.render(
        <SessionList
          projectId="__adhoc_chat__"
          sessions={sessions}
          activeSessionId="sess-0"
          onSelectSession={vi.fn()}
          emptyMessage="Empty"
          processingBySession={{}}
          onDeleteSession={vi.fn()}
        />,
      );
    });

    expect(container!.querySelectorAll('.session-row').length).toBe(6);

    const expandToggle = container!.querySelector('.session-expand-toggle')!;
    expect(expandToggle.textContent).toContain('94');
    act(() => {
      expandToggle.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(container!.querySelectorAll('.session-row').length).toBe(36);

    // Second click loads another 30 (66 total)
    const expandToggle2 = container!.querySelector('.session-expand-toggle')!;
    act(() => {
      expandToggle2.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    expect(container!.querySelectorAll('.session-row').length).toBe(66);
  });

  it('auto-reveals an active session located past the initial 6 rows', () => {
    const sessions = makeSessions(50);
    act(() => {
      root!.render(
        <SessionList
          projectId="__adhoc_chat__"
          sessions={sessions}
          activeSessionId="sess-22"
          onSelectSession={vi.fn()}
          emptyMessage="Empty"
          processingBySession={{}}
          onDeleteSession={vi.fn()}
        />,
      );
    });

    expect(container!.querySelectorAll('.session-row').length).toBe(36);
    const activeRow = container!.querySelector('.session-row-active');
    expect(activeRow?.textContent).toContain('Session #22');
  });
});
