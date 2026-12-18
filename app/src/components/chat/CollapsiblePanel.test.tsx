// @vitest-environment jsdom
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { COLLAPSE_FALLBACK_MS, CollapsiblePanel } from './CollapsiblePanel';
import BashWidget from './BashWidget';

vi.mock('./codeHighlighting', () => ({
  getCachedHighlightedCode: vi.fn().mockReturnValue(undefined),
  highlightCodeCancellable: vi.fn(() => ({
    promise: Promise.resolve('<pre><code>echo hi</code></pre>'),
    cancel: vi.fn(),
  })),
  highlightCode: vi.fn().mockResolvedValue('<pre><code>echo hi</code></pre>'),
}));

function mockReducedMotion(matches: boolean) {
  vi.stubGlobal(
    'matchMedia',
    vi.fn().mockImplementation((query: string) => ({
      matches: query === '(prefers-reduced-motion: reduce)' ? matches : false,
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  );
}

describe('CollapsiblePanel lifecycle', () => {
  let container: HTMLDivElement;
  let root: Root;
  let rafQueue: FrameRequestCallback[];

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    vi.useFakeTimers();
    mockReducedMotion(false);
    rafQueue = [];
    vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
      rafQueue.push(cb);
      return rafQueue.length;
    });
    vi.stubGlobal('cancelAnimationFrame', vi.fn());
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  function flushRaf() {
    act(() => {
      const pending = rafQueue.splice(0, rafQueue.length);
      pending.forEach((cb) => cb(performance.now()));
    });
  }

  it('lazy-mounts nothing when initially collapsed', () => {
    const renderBody = vi.fn(() => <div className="heavy-body">Heavy</div>);
    act(() => {
      root.render(<CollapsiblePanel open={false}>{renderBody}</CollapsiblePanel>);
    });

    expect(renderBody).not.toHaveBeenCalled();
    expect(container.querySelector('.collapsible-panel')).toBeNull();
  });

  it('mounts immediately open without enter replay when initially open', () => {
    act(() => {
      root.render(
        <CollapsiblePanel open={true}>
          {() => <div className="body">Initial</div>}
        </CollapsiblePanel>,
      );
    });

    const panel = container.querySelector('.collapsible-panel') as HTMLElement;
    expect(panel).not.toBeNull();
    expect(panel.dataset.state).toBe('open');
    expect(panel.dataset.animateEnter).toBeUndefined();
    expect(panel.textContent).toContain('Initial');
  });

  it('enters smoothly on false -> true and preserves content while closing until transitionend', () => {
    const renderBody = vi.fn(() => <div className="body">Payload</div>);
    act(() => {
      root.render(<CollapsiblePanel open={false}>{renderBody}</CollapsiblePanel>);
    });
    expect(container.querySelector('.collapsible-panel')).toBeNull();

    // Expand
    act(() => {
      root.render(<CollapsiblePanel open={true}>{renderBody}</CollapsiblePanel>);
    });
    const panel = container.querySelector('.collapsible-panel') as HTMLElement;
    expect(panel).not.toBeNull();
    expect(panel.dataset.state).toBe('entering');
    expect(panel.dataset.animateEnter).toBe('true');

    // Promote to open on next rAF
    flushRaf();
    expect(panel.dataset.state).toBe('open');

    // Collapse: keeps payload rendered while animating shut
    act(() => {
      root.render(<CollapsiblePanel open={false}>{renderBody}</CollapsiblePanel>);
    });
    expect(panel.dataset.state).toBe('closing');
    expect(panel.getAttribute('aria-hidden')).toBe('true');
    expect(panel.textContent).toContain('Payload');

    // Unrelated child transitionend does NOT prematurely unmount
    const child = container.querySelector('.body') as HTMLElement;
    act(() => {
      const ev = new Event('transitionend', { bubbles: true });
      Object.defineProperty(ev, 'propertyName', { value: 'opacity' });
      child.dispatchEvent(ev);
    });
    expect(container.querySelector('.collapsible-panel')).not.toBeNull();

    // Own grid-template-rows transitionend unmounts cleanly
    act(() => {
      const ev = new Event('transitionend', { bubbles: false });
      Object.defineProperty(ev, 'propertyName', { value: 'grid-template-rows' });
      panel.dispatchEvent(ev);
    });
    expect(container.querySelector('.collapsible-panel')).toBeNull();
  });

  it('unmounts via fallback timer when transitionend never fires', () => {
    act(() => {
      root.render(
        <CollapsiblePanel open={true}>
          {() => <div className="body">Fallback</div>}
        </CollapsiblePanel>,
      );
    });

    act(() => {
      root.render(
        <CollapsiblePanel open={false}>
          {() => <div className="body">Fallback</div>}
        </CollapsiblePanel>,
      );
    });
    expect(container.querySelector('.collapsible-panel')?.getAttribute('data-state')).toBe('closing');

    act(() => {
      vi.advanceTimersByTime(COLLAPSE_FALLBACK_MS + 10);
    });
    expect(container.querySelector('.collapsible-panel')).toBeNull();
  });

  it('reverses smoothly without unmounting when reopened mid-collapse', () => {
    function StatefulChild() {
      const [count, setCount] = useState(1);
      return (
        <button type="button" className="inc" onClick={() => setCount((c) => c + 1)}>
          count:{count}
        </button>
      );
    }

    act(() => {
      root.render(
        <CollapsiblePanel open={true}>
          <StatefulChild />
        </CollapsiblePanel>,
      );
    });

    act(() => {
      (container.querySelector('.inc') as HTMLButtonElement).click();
    });
    expect(container.querySelector('.inc')?.textContent).toBe('count:2');

    // Start collapsing
    act(() => {
      root.render(
        <CollapsiblePanel open={false}>
          <StatefulChild />
        </CollapsiblePanel>,
      );
    });
    expect(container.querySelector('.collapsible-panel')?.getAttribute('data-state')).toBe('closing');

    // Reopen before collapse finishes
    act(() => {
      root.render(
        <CollapsiblePanel open={true}>
          <StatefulChild />
        </CollapsiblePanel>,
      );
    });
    const panel = container.querySelector('.collapsible-panel') as HTMLElement;
    expect(panel.dataset.state).toBe('open');
    expect(panel.getAttribute('aria-hidden')).toBeNull();
    // Child state survived uninterrupted!
    expect(container.querySelector('.inc')?.textContent).toBe('count:2');

    // Advancing past fallback timer must NOT unmount the reopened panel
    act(() => {
      vi.advanceTimersByTime(COLLAPSE_FALLBACK_MS * 2);
    });
    expect(container.querySelector('.collapsible-panel')).not.toBeNull();
  });

  it('toggles instantaneously when prefers-reduced-motion: reduce is set', () => {
    mockReducedMotion(true);

    act(() => {
      root.render(
        <CollapsiblePanel open={false}>
          {() => <div className="body">Instant</div>}
        </CollapsiblePanel>,
      );
    });
    expect(container.querySelector('.collapsible-panel')).toBeNull();

    // Opens directly to 'open' without 'entering'
    act(() => {
      root.render(
        <CollapsiblePanel open={true}>
          {() => <div className="body">Instant</div>}
        </CollapsiblePanel>,
      );
    });
    expect(container.querySelector('.collapsible-panel')?.getAttribute('data-state')).toBe('open');

    // Closes directly to unmounted without 'closing'
    act(() => {
      root.render(
        <CollapsiblePanel open={false}>
          {() => <div className="body">Instant</div>}
        </CollapsiblePanel>,
      );
    });
    expect(container.querySelector('.collapsible-panel')).toBeNull();
  });

  it('integrates with BashWidget: rotates chevron, keeps output visible while collapsing, then unmounts', () => {
    act(() => {
      root.render(
        <BashWidget
          name="shell"
          active={false}
          args={{ command: 'echo hello' }}
          result={'hello world\n[exit code: 0]'}
        />,
      );
    });

    const row = container.querySelector('.step-row') as HTMLElement;
    const chevron = container.querySelector('.step-chevron') as SVGElement;
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(chevron.classList.contains('is-open')).toBe(false);
    expect(container.querySelector('.bash-details-wrapper')).toBeNull();

    // Click to expand
    act(() => {
      row.click();
    });
    expect(row.getAttribute('aria-expanded')).toBe('true');
    expect(chevron.classList.contains('is-open')).toBe(true);
    const panel = container.querySelector('.collapsible-panel') as HTMLElement;
    expect(panel.dataset.state).toBe('entering');
    expect(container.querySelector('.bash-details-wrapper')?.textContent).toContain('hello world');

    flushRaf();
    expect(panel.dataset.state).toBe('open');

    // Click to collapse: output stays visible while animating shut
    act(() => {
      row.click();
    });
    expect(row.getAttribute('aria-expanded')).toBe('false');
    expect(chevron.classList.contains('is-open')).toBe(false);
    expect(panel.dataset.state).toBe('closing');
    expect(container.querySelector('.bash-details-wrapper')?.textContent).toContain('hello world');

    // After collapse finishes, DOM unmounts cleanly
    act(() => {
      vi.advanceTimersByTime(COLLAPSE_FALLBACK_MS + 10);
    });
    expect(container.querySelector('.bash-details-wrapper')).toBeNull();
  });
});
