import { useEffect } from 'react';
import {
  APPEARANCE_STORAGE_KEY,
  FONT_PRESET_STORAGE_KEY,
  FONT_SIZE_STORAGE_KEY,
  THEME_PRESET_STORAGE_KEY,
  normalizeAppearance,
  normalizeFontPreset,
  normalizeFontSize,
  normalizeThemePreset,
  type AppearanceMode,
  type FontPresetId,
  type FontSizeId,
  type ThemePresetId,
} from '../features/settings/themePresets';

function syncColorSchemeMeta(appearance: AppearanceMode) {
  const meta = document.querySelector('meta[name="color-scheme"]');
  if (meta) {
    meta.setAttribute('content', appearance === 'system' ? 'light dark' : appearance);
  }
}

export function useThemeEffect(
  appearance: AppearanceMode,
  themePreset: ThemePresetId,
  fontPreset: FontPresetId,
  fontSize: FontSizeId,
  onExternalSync?: (next: {
    appearance?: AppearanceMode;
    themePreset?: ThemePresetId;
    fontPreset?: FontPresetId;
    fontSize?: FontSizeId;
  }) => void,
) {
  useEffect(() => {
    const root = document.documentElement;
    root.setAttribute('data-theme-preset', normalizeThemePreset(themePreset));
  }, [themePreset]);

  useEffect(() => {
    const root = document.documentElement;
    root.setAttribute('data-font-preset', normalizeFontPreset(fontPreset));
  }, [fontPreset]);

  useEffect(() => {
    const root = document.documentElement;
    root.setAttribute('data-font-size', normalizeFontSize(fontSize));
  }, [fontSize]);

  useEffect(() => {
    const root = document.documentElement;
    syncColorSchemeMeta(appearance);

    const applyResolved = (resolved: 'dark' | 'light') => {
      root.setAttribute('data-theme', resolved);
    };

    if (appearance === 'system') {
      const mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
      applyResolved(mediaQuery.matches ? 'dark' : 'light');
      const handler = (e: MediaQueryListEvent) => {
        applyResolved(e.matches ? 'dark' : 'light');
      };
      mediaQuery.addEventListener('change', handler);
      return () => mediaQuery.removeEventListener('change', handler);
    }

    applyResolved(appearance);
  }, [appearance]);

  useEffect(() => {
    if (!onExternalSync) return;
    const handleStorage = (e: StorageEvent) => {
      if (e.key === APPEARANCE_STORAGE_KEY) {
        onExternalSync({ appearance: normalizeAppearance(e.newValue) });
      } else if (e.key === THEME_PRESET_STORAGE_KEY) {
        onExternalSync({ themePreset: normalizeThemePreset(e.newValue) });
      } else if (e.key === FONT_PRESET_STORAGE_KEY) {
        onExternalSync({ fontPreset: normalizeFontPreset(e.newValue) });
      } else if (e.key === FONT_SIZE_STORAGE_KEY) {
        onExternalSync({ fontSize: normalizeFontSize(e.newValue) });
      }
    };
    window.addEventListener('storage', handleStorage);
    return () => window.removeEventListener('storage', handleStorage);
  }, [onExternalSync]);
}
