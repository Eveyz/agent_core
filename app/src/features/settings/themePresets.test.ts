// @vitest-environment jsdom
import { beforeEach, describe, expect, it } from 'vitest';
import {
  APPEARANCE_STORAGE_KEY,
  DEFAULT_FONT_PRESET,
  DEFAULT_FONT_SIZE,
  DEFAULT_THEME_PRESET,
  FONT_PRESETS,
  FONT_PRESET_STORAGE_KEY,
  FONT_SIZES,
  FONT_SIZE_STORAGE_KEY,
  THEME_PRESETS,
  THEME_PRESET_STORAGE_KEY,
  loadAppearance,
  loadFontPreset,
  loadFontSize,
  loadThemePreset,
  normalizeAppearance,
  normalizeFontPreset,
  normalizeFontSize,
  normalizeThemePreset,
} from './themePresets';
import settingsReducer, { setAppearance, setFontPreset, setFontSize, setThemePreset } from './settingsSlice';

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

  it('defaults to editorial-serif and persists all 4 font presets cleanly', () => {
    expect(FONT_PRESETS.map((p) => p.id)).toEqual([
      'editorial-serif',
      'claude-hybrid',
      'modern-sans',
      'terminal-mono',
    ]);
    expect(normalizeFontPreset('claude-hybrid')).toBe('claude-hybrid');
    expect(normalizeFontPreset('bogus-font')).toBe(DEFAULT_FONT_PRESET);

    const initial = settingsReducer(undefined, { type: '@@INIT' });
    expect(initial.fontPreset).toBe('editorial-serif');

    const withHybrid = settingsReducer(initial, setFontPreset('claude-hybrid'));
    expect(withHybrid.fontPreset).toBe('claude-hybrid');
    expect(localStorage.getItem(FONT_PRESET_STORAGE_KEY)).toBe('claude-hybrid');
    expect(loadFontPreset()).toBe('claude-hybrid');

    expect(FONT_SIZES.map((s) => s.id)).toEqual(['compact', 'default', 'comfortable', 'large']);
    expect(normalizeFontSize('compact')).toBe('compact');
    expect(normalizeFontSize('bogus-size')).toBe(DEFAULT_FONT_SIZE);
    expect(initial.fontSize).toBe('default');

    const withCompact = settingsReducer(withHybrid, setFontSize('compact'));
    expect(withCompact.fontSize).toBe('compact');
    expect(localStorage.getItem(FONT_SIZE_STORAGE_KEY)).toBe('compact');
    expect(loadFontSize()).toBe('compact');
  });
});
