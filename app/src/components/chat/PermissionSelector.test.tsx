// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import settingsReducer, { type AppConfig } from '../../features/settings/settingsSlice';
import { PermissionSelector } from './PermissionSelector';

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (_key: string, opts?: { defaultValue?: string; level?: string }) =>
      opts?.defaultValue ?? _key,
  }),
}));

function makeConfig(mode = 'standard', autoAllow?: string): AppConfig {
  return {
    default_model: 'openai/gpt-4o',
    providers: {},
    permissions: {
      mode,
      auto_allow_up_to: autoAllow,
      rules: [],
      whitelist: [],
      blacklist: [],
    },
    mcp: { servers: [] },
  };
}

function makeStore(config: AppConfig) {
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

describe('PermissionSelector', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    invokeMock.mockReset();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it('displays the active Developer preset and switches to YOLO via set_permission_level', async () => {
    const store = makeStore(makeConfig('standard', 'readonly'));
    invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'set_permission_level') {
        return makeConfig(String(args?.mode ?? 'yolo'), (args?.autoAllowUpTo as string) ?? undefined);
      }
      return undefined;
    });

    act(() => {
      root.render(
        <Provider store={store}>
          <PermissionSelector />
        </Provider>,
      );
    });

    const trigger = container.querySelector<HTMLButtonElement>('.permission-selector-trigger');
    expect(trigger).not.toBeNull();
    expect(trigger?.textContent).toContain('Developer');

    act(() => {
      trigger?.click();
    });

    const items = Array.from(
      container.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]'),
    );
    expect(items.length).toBe(5);
    const devItem = items.find((b) => b.textContent?.includes('Developer'));
    expect(devItem?.getAttribute('aria-checked')).toBe('true');

    const yoloItem = items.find((b) => b.textContent?.includes('YOLO'));
    expect(yoloItem).toBeDefined();

    await act(async () => {
      yoloItem?.click();
    });

    expect(invokeMock).toHaveBeenCalledWith('set_permission_level', {
      mode: 'yolo',
      autoAllowUpTo: null,
    });
    expect(store.getState().settings.config?.permissions.mode).toBe('yolo');
    expect(store.getState().settings.config?.permissions.auto_allow_up_to).toBeUndefined();
    expect(
      container.querySelector('.permission-selector-trigger')?.classList.contains('tone-danger'),
    ).toBe(true);
  });

  it('shows Custom label and note when config has a custom mode/auto_allow combination', () => {
    const store = makeStore(makeConfig('permissive', 'network'));

    act(() => {
      root.render(
        <Provider store={store}>
          <PermissionSelector />
        </Provider>,
      );
    });

    const trigger = container.querySelector<HTMLButtonElement>('.permission-selector-trigger');
    expect(trigger?.textContent).toContain('Custom');

    act(() => {
      trigger?.click();
    });

    expect(container.querySelector('.permission-menu-custom-note')?.textContent).toContain(
      'Custom config.toml policy active',
    );
  });
});
