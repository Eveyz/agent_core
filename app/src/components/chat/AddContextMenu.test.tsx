// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import settingsReducer, { type AppConfig, type McpServerConfig } from '../../features/settings/settingsSlice';
import { AddContextMenu } from './AddContextMenu';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (_key: string, opts?: { defaultValue?: string }) => opts?.defaultValue ?? _key,
  }),
}));

function makeStore(servers: McpServerConfig[] = []) {
  const config: AppConfig = {
    default_model: 'openai/gpt-4o',
    providers: {},
    permissions: {
      mode: 'standard',
      auto_allow_up_to: 'readonly',
      rules: [],
      whitelist: [],
      blacklist: [],
    },
    mcp: { servers },
  };
  return configureStore({
    reducer: { settings: settingsReducer },
    preloadedState: {
      settings: {
        isOpen: false,
        activeTab: 'general' as const,
        config,
        providerPresets: [],
        modelCapabilities: {},
        loading: false,
        saving: false,
        error: null,
        appearance: 'system' as const,
        themePreset: 'warm-paper' as const,
        fontPreset: 'editorial-serif' as const,
        fontSize: 'default' as const,
        agentTrace: 'concise' as const,
      },
    },
  });
}

describe('AddContextMenu', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('opens Add Context popover and dispatches each real action cleanly', () => {
    const store = makeStore([]);
    const onPickFiles = vi.fn();
    const onPickImages = vi.fn();
    const onPickFolder = vi.fn();
    const onInsertMention = vi.fn();
    const onInsertAction = vi.fn();

    act(() => {
      root.render(
        <Provider store={store}>
          <AddContextMenu
            onPickFiles={onPickFiles}
            onPickImages={onPickImages}
            onPickFolder={onPickFolder}
            onInsertMention={onInsertMention}
            onInsertAction={onInsertAction}
          />
        </Provider>,
      );
    });

    const trigger = container.querySelector<HTMLButtonElement>('.composer-icon-btn');
    expect(trigger).not.toBeNull();

    const clickItem = (label: string) => {
      act(() => {
        trigger?.click();
      });
      const item = Array.from(
        container.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
      ).find((b) => b.textContent?.includes(label));
      expect(item).toBeDefined();
      act(() => {
        item?.click();
      });
    };

    clickItem('Files');
    expect(onPickFiles).toHaveBeenCalledTimes(1);

    clickItem('Images');
    expect(onPickImages).toHaveBeenCalledTimes(1);

    clickItem('Folder');
    expect(onPickFolder).toHaveBeenCalledTimes(1);

    clickItem('Mentions');
    expect(onInsertMention).toHaveBeenCalledTimes(1);

    clickItem('Actions');
    expect(onInsertAction).toHaveBeenCalledTimes(1);

    // MCP row shows "Set up" when no servers are configured and opens Settings > MCP
    act(() => {
      trigger?.click();
    });
    expect(container.querySelector('.add-context-item-cta')?.textContent).toBe('Set up');
    const mcpItem = Array.from(
      container.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'),
    ).find((b) => b.textContent?.includes('MCP'));
    act(() => {
      mcpItem?.click();
    });
    expect(store.getState().settings.isOpen).toBe(true);
    expect(store.getState().settings.activeTab).toBe('mcp');
  });

  it('shows active MCP count instead of Set up when servers are enabled', () => {
    const store = makeStore([
      { name: 'github', transport: 'stdio', command: 'npx', enabled: true },
      { name: 'linear', transport: 'http', url: 'https://mcp.linear.app', enabled: true },
      { name: 'disabled-one', transport: 'stdio', command: 'echo', enabled: false },
    ]);

    act(() => {
      root.render(
        <Provider store={store}>
          <AddContextMenu
            onPickFiles={vi.fn()}
            onPickImages={vi.fn()}
            onPickFolder={vi.fn()}
            onInsertMention={vi.fn()}
            onInsertAction={vi.fn()}
          />
        </Provider>,
      );
    });

    act(() => {
      container.querySelector<HTMLButtonElement>('.composer-icon-btn')?.click();
    });

    expect(container.querySelector('.add-context-item-cta')).toBeNull();
    expect(container.querySelector('.add-context-item-meta')?.textContent).toBe('2');
  });
});
