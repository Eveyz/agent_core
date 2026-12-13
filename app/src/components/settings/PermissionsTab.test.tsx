// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import PermissionsTab from './PermissionsTab';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const invokeMock = vi.fn();
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

const sampleGovernance = {
  mode: 'developer',
  auto_allow_up_to: null,
  sandbox_mode: 'workspace_write',
  os_sandbox_available: true,
  os_sandbox_backend: 'macOS Seatbelt (sandbox-exec)',
  scrub_sensitive_env: true,
  sandbox_paths: ['/repo'],
  protected_paths: ['~/.ssh', '~/.agverse/config.toml'],
  session_whitelist: [
    {
      pattern: { tool_pattern: 'shell', commands: ['cargo test *'], paths: null, hosts: null },
      hit_count: 3,
    },
  ],
  project_whitelist: [],
  global_whitelist: [],
  blacklist: [{ tool_pattern: 'shell', commands: ['git push --force'], paths: null, hosts: null }],
  config_rules: [],
  audit_stats: { total: 10, allowed: 7, asked: 2, denied: 1 },
  recent_audit: [
    {
      timestamp: '2026-12-09T00:00:00Z',
      tool_name: 'read_file',
      tool_input_summary: 'Cargo.toml',
      decision: 'allow',
      rule_source: 'builtin',
      matched_rule: 'builtin:read_file',
      danger_level: 'readonly',
    },
    {
      timestamp: '2026-12-09T00:01:00Z',
      tool_name: 'shell',
      tool_input_summary: 'rm -rf /',
      decision: 'deny',
      rule_source: 'destructive',
      matched_rule: 'destructive_guard',
      danger_level: 'destructive',
    },
  ],
};

function makeStore() {
  return configureStore({
    reducer: {
      settings: () => ({
        config: {
          default_model: 'openai/gpt-5',
          providers: {},
          mcp: { servers: [] },
          permissions: {
            mode: 'developer',
            sandbox_mode: 'workspace_write',
            scrub_sensitive_env: true,
            sandbox_paths: ['/repo'],
            rules: [],
            whitelist: [],
            blacklist: [],
          },
        },
      }),
      project: () => ({
        activeSessionId: 'sess-1',
        activeProjectId: 'proj-1',
        projects: [{ id: 'proj-1', name: 'Repo', path: '/repo' }],
      }),
    },
  });
}

describe('PermissionsTab Governance Center', () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === 'get_permission_governance') return Promise.resolve(sampleGovernance);
      if (cmd === 'remove_permission_whitelist') {
        return Promise.resolve({ ...sampleGovernance, session_whitelist: [] });
      }
      if (cmd === 'update_permission_settings') {
        return Promise.resolve({ permissions: { mode: 'developer', sandbox_mode: 'read_only' } });
      }
      if (cmd === 'get_config') {
        return Promise.resolve({
          default_model: 'openai/gpt-5',
          providers: {},
          mcp: { servers: [] },
          permissions: { mode: 'developer', rules: [], whitelist: [], blacklist: [] },
        });
      }
      return Promise.resolve(sampleGovernance);
    });
  });

  it('loads live governance snapshot, revokes session whitelist rules, and filters audit log', async () => {
    const store = makeStore();
    const container = document.createElement('div');
    document.body.appendChild(container);
    const root = createRoot(container);

    await act(async () => {
      root.render(
        <Provider store={store}>
          <PermissionsTab />
        </Provider>,
      );
    });

    expect(invokeMock).toHaveBeenCalledWith('get_permission_governance', {
      sessionId: 'sess-1',
      workspace: '/repo',
    });
    expect(container.textContent).toContain('macOS Seatbelt (sandbox-exec)');
    expect(container.textContent).toContain('shell(cmd: cargo test *)');
    expect(container.textContent).toContain('shell(cmd: git push --force)');

    // Revoke session whitelist entry
    const revokeBtn = container.querySelector(
      'button[aria-label*="Revoke rule shell"]',
    ) as HTMLButtonElement;
    expect(revokeBtn).not.toBeNull();
    await act(async () => {
      revokeBtn.click();
    });
    expect(invokeMock).toHaveBeenCalledWith(
      'remove_permission_whitelist',
      expect.objectContaining({ scope: 'session', sessionId: 'sess-1', workspace: '/repo' }),
    );

    // Filter audit log to DENY only
    const denyFilterBtn = Array.from(container.querySelectorAll('button.perm-gov-tab')).find(
      (b) => b.textContent?.trim() === 'DENY',
    ) as HTMLButtonElement;
    await act(async () => {
      denyFilterBtn.click();
    });
    const auditRows = container.querySelectorAll('.perm-audit-row');
    expect(auditRows).toHaveLength(1);
    expect(auditRows[0].textContent).toContain('destructive_guard');

    act(() => root.unmount());
    container.remove();
  });
});
