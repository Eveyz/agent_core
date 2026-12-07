// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest';
import {
  APPEARANCE_STORAGE_KEY,
  DEFAULT_THEME_PRESET,
  THEME_PRESETS,
  THEME_PRESET_STORAGE_KEY,
  loadAppearance,
  loadThemePreset,
  normalizeAppearance,
  normalizeThemePreset,
} from './themePresets';
import settingsReducer, { setAppearance, setThemePreset } from './settingsSlice';

describe('themePresets', () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it('exposes all 4 curated theme presets with light and dark swatches', () => {
    expect(THEME_PRESETS.map((p) => p.id)).toEqual([
      'warm-paper',
      'swiss-hairline',
      'precision-graphite',
      'nordic-mist',
    ]);
    for (const preset of THEME_PRESETS) {
      expect(preset.swatches.light.canvas).toMatch(/^#/);
      expect(preset.swatches.dark.canvas).toMatch(/^#/);
      expect(preset.swatches.light.accent).toMatch(/^#/);
      expect(preset.swatches.dark.accent).toMatch(/^#/);
    }
  });

  it('normalizes valid values and falls back safely on unknown input', () => {
    expect(normalizeThemePreset('swiss-hairline')).toBe('swiss-hairline');
    expect(normalizeThemePreset('precision-graphite')).toBe('precision-graphite');
    expect(normalizeThemePreset('nordic-mist')).toBe('nordic-mist');
    expect(normalizeThemePreset('unknown-theme')).toBe(DEFAULT_THEME_PRESET);
    expect(normalizeThemePreset(null)).toBe(DEFAULT_THEME_PRESET);

    expect(normalizeAppearance('light')).toBe('light');
    expect(normalizeAppearance('dark')).toBe('dark');
    expect(normalizeAppearance('system')).toBe('system');
    expect(normalizeAppearance('bogus')).toBe('system');
  });

  it('persists themePreset and appearance in settingsSlice', () => {
    const initial = settingsReducer(undefined, { type: '@@INIT' });
    expect(initial.themePreset).toBe(DEFAULT_THEME_PRESET);

    const withNordic = settingsReducer(initial, setThemePreset('nordic-mist'));
    expect(withNordic.themePreset).toBe('nordic-mist');
    expect(localStorage.getItem(THEME_PRESET_STORAGE_KEY)).toBe('nordic-mist');
    expect(loadThemePreset()).toBe('nordic-mist');

    const pinnedLight = settingsReducer(withNordic, setAppearance('light'));
    expect(pinnedLight.appearance).toBe('light');
    expect(localStorage.getItem(APPEARANCE_STORAGE_KEY)).toBe('light');
    expect(loadAppearance()).toBe('light');

    const backToSystem = settingsReducer(pinnedLight, setAppearance('system'));
    expect(backToSystem.appearance).toBe('system');
    expect(localStorage.getItem(APPEARANCE_STORAGE_KEY)).toBeNull();
    expect(loadAppearance()).toBe('system');
  });
});
