// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { PermissionApprovalCard } from './PermissionApprovalCard';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function mountCard(props: React.ComponentProps<typeof PermissionApprovalCard>) {
  const container = document.createElement('div');
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => {
    root.render(<PermissionApprovalCard {...props} />);
  });
  return {
    container,
    unmount: () => {
      act(() => root.unmount());
      container.remove();
    },
  };
}

describe('PermissionApprovalCard', () => {
  it('renders edit diff preview with lowercase danger badge and approves once', () => {
    const onRespond = vi.fn();
    const { container, unmount } = mountCard({
      promptId: 'p-edit-1',
      toolName: 'edit',
      toolInput: {
        file_path: 'src/auth.rs',
        old_string: 'let allow = true;',
        new_string: 'let allow = false;\nverify_token();',
      },
      dangerLevel: 'ReadWrite',
      explanation: 'Edit src/auth.rs',
      suggestedExactRule: 'edit("src/auth.rs")',
      suggestedPrefixRule: 'edit("src/*")',
      onRespond,
    });

    expect(container.querySelector('.danger-badge.danger-readwrite')).not.toBeNull();
    expect(container.querySelector('.perm-diff-del')?.textContent).toContain('let allow = true;');
    expect(container.querySelectorAll('.perm-diff-add')).toHaveLength(2);
    expect(container.querySelector('.perm-rule-code')?.textContent).toBe('edit("src/auth.rs")');

    // Toggle to Prefix rule and click Allow Session
    const prefixBtn = Array.from(container.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'Prefix',
    );
    expect(prefixBtn).toBeDefined();
    act(() => prefixBtn!.click());
    expect(container.querySelector('.perm-rule-code')?.textContent).toBe('edit("src/*")');

    const allowSessionBtn = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Allow Session'),
    );
    act(() => allowSessionBtn!.click());
    expect(onRespond).toHaveBeenCalledWith('allow_session', { usePrefix: true });

    unmount();
  });

  it('guards destructive shell actions: hides persistent scopes and blocks bare Enter shortcut', () => {
    const onRespond = vi.fn();
    const { container, unmount } = mountCard({
      promptId: 'p-shell-1',
      toolName: 'shell',
      toolInput: { command: 'rm -rf ./dist', working_dir: '/repo' },
      dangerLevel: 'destructive',
      explanation: 'Destructive shell command',
      riskFlags: ['destructive'],
      isOverlay: true,
      onRespond,
    });

    expect(container.querySelector('.perm-tone-destructive')).not.toBeNull();
    expect(container.querySelector('.perm-terminal-code')?.textContent).toContain('rm -rf ./dist');
    expect(container.textContent).not.toContain('Allow Session');

    // Bare Enter must NOT approve destructive commands
    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    });
    expect(onRespond).not.toHaveBeenCalled();

    // Explicit click on Allow Once (Confirm) works
    const allowOnceBtn = container.querySelector('button.btn-allow') as HTMLButtonElement;
    expect(allowOnceBtn.textContent).toContain('Allow Once (Confirm)');
    act(() => allowOnceBtn.click());
    expect(onRespond).toHaveBeenCalledWith('allow_once', undefined);

    unmount();
  });

  it('supports inline Deny with Feedback guidance and queue navigation', () => {
    const onRespond = vi.fn();
    const onQueueNavigate = vi.fn();
    const { container, unmount } = mountCard({
      promptId: 'p-mcp-1',
      toolName: 'mcp__github__create_issue',
      toolInput: { repo: 'acme/app', title: 'Bug' },
      dangerLevel: 'system',
      explanation: 'Call external MCP tool',
      riskFlags: ['external-mcp'],
      subagentLabel: 'coder',
      queueIndex: 0,
      queueTotal: 3,
      onQueueNavigate,
      onRespond,
    });

    expect(container.textContent).toContain('Subagent: coder');
    expect(container.querySelector('.perm-mcp-server')?.textContent).toBe('github');
    expect(container.querySelector('.perm-queue-count')?.textContent).toBe('1 / 3');

    const nextBtn = container.querySelector('button[aria-label="Next pending approval"]') as HTMLButtonElement;
    act(() => nextBtn.click());
    expect(onQueueNavigate).toHaveBeenCalledWith(1);

    const feedbackToggle = Array.from(container.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Tell agent instead'),
    );
    act(() => feedbackToggle!.click());

    const input = container.querySelector('.perm-feedback-input') as HTMLInputElement;
    expect(input).not.toBeNull();
    act(() => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set;
      setter?.call(input, 'Use draft mode instead');
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });

    const form = container.querySelector('.perm-feedback-form') as HTMLFormElement;
    act(() => {
      form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    });
    expect(onRespond).toHaveBeenCalledWith('deny_with_feedback', {
      feedback: 'Use draft mode instead',
    });

    unmount();
  });
});
