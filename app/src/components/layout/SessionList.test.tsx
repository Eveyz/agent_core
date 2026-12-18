// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SessionList } from './SessionList';
import { computeMenuPosition } from './SidebarContextMenu';
import type { SessionMeta } from '../../features/project/projectSlice';

function makeStore() {
  return configureStore({
    reducer: {
      chat: () => ({ processing: {} }),
      schedules: () => ({ unreadSessions: {} }),
    },
  });
}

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

    const store = makeStore();
    act(() => {
      root!.render(
        <Provider store={store}>
          <SessionList
            projectId="__adhoc_chat__"
            sessions={sessions}
            activeSessionId="sess-0"
            onSelectSession={onSelect}
            emptyMessage="Empty"
            onDeleteSession={onDelete}
            onTogglePinSession={onTogglePin}
          />
        </Provider>,
      );
    });

    const rows = container!.querySelectorAll('.session-row');
    expect(rows.length).toBe(6);
    // Idle rows must NOT mount hidden action buttons/SVGs.
    expect(container!.querySelectorAll('.session-row-actions').length).toBe(0);
    expect(container!.querySelectorAll('button').length).toBe(0);

    // Hovering a single row mounts only that row's 2 action buttons (Pin + More; no duplicate inline Delete).
    act(() => {
      rows[2].dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });
    expect(container!.querySelectorAll('.session-row-actions').length).toBe(1);
    expect(container!.querySelectorAll('button').length).toBe(2);
    expect(container!.querySelector('.session-delete-btn')).toBeNull();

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
    const store = makeStore();
    act(() => {
      root!.render(
        <Provider store={store}>
          <SessionList
            projectId="__adhoc_chat__"
            sessions={sessions}
            activeSessionId="sess-0"
            onSelectSession={vi.fn()}
            emptyMessage="Empty"
            onDeleteSession={vi.fn()}
          />
        </Provider>,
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
    const store = makeStore();
    act(() => {
      root!.render(
        <Provider store={store}>
          <SessionList
            projectId="__adhoc_chat__"
            sessions={sessions}
            activeSessionId="sess-22"
            onSelectSession={vi.fn()}
            emptyMessage="Empty"
            onDeleteSession={vi.fn()}
          />
        </Provider>,
      );
    });

    expect(container!.querySelectorAll('.session-row').length).toBe(36);
    const activeRow = container!.querySelector('.session-row-active');
    expect(activeRow?.textContent).toContain('Session #22');
  });

  it('renders session dropdown in document.body outside clipped containers and unifies Delete inside it', () => {
    const sessions = makeSessions(5);
    const onDelete = vi.fn();
    const store = makeStore();

    act(() => {
      root!.render(
        <Provider store={store}>
          <div className="sidebar-scrollable" style={{ overflow: 'hidden' }}>
            <SessionList
              projectId="__adhoc_chat__"
              sessions={sessions}
              activeSessionId="sess-0"
              onSelectSession={vi.fn()}
              emptyMessage="Empty"
              onDeleteSession={onDelete}
              onTogglePinSession={vi.fn()}
            />
          </div>
        </Provider>,
      );
    });

    const rows = container!.querySelectorAll('.session-row');
    act(() => {
      rows[1].dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });

    const moreBtn = rows[1].querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]');
    expect(moreBtn).not.toBeNull();
    expect(moreBtn!.getAttribute('aria-expanded')).toBe('false');

    // Open dropdown
    act(() => {
      moreBtn!.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: 220, clientY: 180 }));
    });

    expect(moreBtn!.getAttribute('aria-expanded')).toBe('true');

    // Menu MUST be portaled into document.body (outside .sidebar-scrollable / container)
    expect(container!.querySelector('[role="menu"]')).toBeNull();
    const menu = document.body.querySelector<HTMLElement>('[role="menu"]');
    expect(menu).not.toBeNull();
    expect(menu!.parentElement).toBe(document.body);

    // Delete item is inside the dropdown and triggers onDeleteSession(sessionId, projectId)
    const menuItems = menu!.querySelectorAll<HTMLButtonElement>('[role="menuitem"]');
    expect(menuItems.length).toBe(1);
    expect(menuItems[0].textContent).toContain('sidebar.actions.delete');

    act(() => {
      menuItems[0].dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });

    expect(onDelete).toHaveBeenCalledTimes(1);
    expect(onDelete).toHaveBeenCalledWith('sess-1', '__adhoc_chat__');
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
  });

  it('closes dropdown on Escape (restoring trigger focus) and on outside mousedown', () => {
    const sessions = makeSessions(3);
    const store = makeStore();

    act(() => {
      root!.render(
        <Provider store={store}>
          <SessionList
            projectId="__adhoc_chat__"
            sessions={sessions}
            activeSessionId="sess-0"
            onSelectSession={vi.fn()}
            emptyMessage="Empty"
            onDeleteSession={vi.fn()}
            onTogglePinSession={vi.fn()}
          />
        </Provider>,
      );
    });

    const row = container!.querySelectorAll('.session-row')[0];
    act(() => {
      row.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
    });

    const moreBtn = row.querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]')!;
    act(() => {
      moreBtn.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: 200, clientY: 100 }));
    });
    expect(document.body.querySelector('[role="menu"]')).not.toBeNull();

    // Escape closes menu and restores focus to trigger button
    act(() => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
    expect(document.activeElement).toBe(moreBtn);

    // Re-open and dismiss via outside mousedown
    act(() => {
      moreBtn.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: 200, clientY: 100 }));
    });
    expect(document.body.querySelector('[role="menu"]')).not.toBeNull();

    act(() => {
      document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    });
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
  });

  it('uses native Popover API top layer when supported by the runtime', () => {
    const originalPopoverDesc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'popover');
    const originalShowPopover = HTMLElement.prototype.showPopover;
    const originalHidePopover = HTMLElement.prototype.hidePopover;
    const originalMatches = HTMLElement.prototype.matches;

    let openEl: HTMLElement | null = null;
    const showSpy = vi.fn(function (this: HTMLElement) {
      openEl = this;
    });
    const hideSpy = vi.fn(function (this: HTMLElement) {
      if (openEl === this) openEl = null;
    });

    Object.defineProperty(HTMLElement.prototype, 'popover', {
      configurable: true,
      get() {
        return this.getAttribute('popover');
      },
      set(val: string | null) {
        if (val === null) this.removeAttribute('popover');
        else this.setAttribute('popover', val);
      },
    });
    HTMLElement.prototype.showPopover = showSpy as unknown as typeof HTMLElement.prototype.showPopover;
    HTMLElement.prototype.hidePopover = hideSpy as unknown as typeof HTMLElement.prototype.hidePopover;
    HTMLElement.prototype.matches = function (selector: string) {
      if (selector === ':popover-open') return openEl === this;
      return originalMatches.call(this, selector);
    };

    try {
      const sessions = makeSessions(2);
      const store = makeStore();
      act(() => {
        root!.render(
          <Provider store={store}>
            <SessionList
              projectId="__adhoc_chat__"
              sessions={sessions}
              activeSessionId="sess-0"
              onSelectSession={vi.fn()}
              emptyMessage="Empty"
              onDeleteSession={vi.fn()}
            />
          </Provider>,
        );
      });

      const row = container!.querySelectorAll('.session-row')[0];
      act(() => {
        row.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      });
      const moreBtn = row.querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]')!;
      act(() => {
        moreBtn.dispatchEvent(new MouseEvent('click', { bubbles: true, clientX: 200, clientY: 120 }));
      });

      const menu = document.body.querySelector<HTMLElement>('[role="menu"]');
      expect(menu).not.toBeNull();
      expect(menu!.getAttribute('popover')).toBe('auto');
      expect(showSpy).toHaveBeenCalledTimes(1);

      // Native light-dismiss closes `:popover-open` first, then fires `toggle` (`closed`).
      act(() => {
        openEl = null;
        const ev = new Event('toggle');
        Object.defineProperty(ev, 'newState', { value: 'closed' });
        menu!.dispatchEvent(ev);
      });
      expect(document.body.querySelector('[role="menu"]')).toBeNull();
    } finally {
      if (originalPopoverDesc) {
        Object.defineProperty(HTMLElement.prototype, 'popover', originalPopoverDesc);
      } else {
        delete (HTMLElement.prototype as unknown as Record<string, unknown>).popover;
      }
      HTMLElement.prototype.showPopover = originalShowPopover;
      HTMLElement.prototype.hidePopover = originalHidePopover;
      HTMLElement.prototype.matches = originalMatches;
    }
  });
});

describe('computeMenuPosition', () => {
  it('places menu below trigger and allows overflowing past sidebar into wider viewport', () => {
    const pos = computeMenuPosition(
      {
        rect: { left: 220, right: 240, top: 200, bottom: 220, width: 20, height: 20 },
        x: 230,
        y: 210,
      },
      160,
      44,
      1280,
      800,
    );
    expect(pos).toEqual({ left: 220, top: 224 });
  });

  it('flips horizontally and vertically when near viewport bottom-right edge', () => {
    const pos = computeMenuPosition(
      {
        rect: { left: 260, right: 280, top: 760, bottom: 780, width: 20, height: 20 },
        x: 270,
        y: 770,
      },
      160,
      100,
      300,
      800,
    );
    // Flips inline to right - width = 120, and block to top - height - 4 = 656
    expect(pos).toEqual({ left: 120, top: 656 });
  });
});
