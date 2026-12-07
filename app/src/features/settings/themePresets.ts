export type ThemePresetId =
  | 'warm-paper'
  | 'swiss-hairline'
  | 'precision-graphite'
  | 'nordic-mist';

export type AppearanceMode = 'system' | 'dark' | 'light';

export interface ThemePresetMeta {
  id: ThemePresetId;
  nameKey: string;
  descriptionKey: string;
  swatches: {
    light: { sidebar: string; canvas: string; surface: string; accent: string };
    dark: { sidebar: string; canvas: string; surface: string; accent: string };
  };
}

export const DEFAULT_THEME_PRESET: ThemePresetId = 'warm-paper';
export const THEME_PRESET_STORAGE_KEY = 'agent_core_theme_preset';
export const APPEARANCE_STORAGE_KEY = 'agent_core_appearance';

export const THEME_PRESETS: readonly ThemePresetMeta[] = [
  {
    id: 'warm-paper',
    nameKey: 'settings.general.themePresets.warmPaper.name',
    descriptionKey: 'settings.general.themePresets.warmPaper.description',
    swatches: {
      light: { sidebar: '#F2EFE9', canvas: '#FAF8F4', surface: '#FFFFFF', accent: '#C45A3B' },
      dark: { sidebar: '#161513', canvas: '#1D1B18', surface: '#26231F', accent: '#DF7456' },
    },
  },
  {
    id: 'swiss-hairline',
    nameKey: 'settings.general.themePresets.swissHairline.name',
    descriptionKey: 'settings.general.themePresets.swissHairline.description',
    swatches: {
      light: { sidebar: '#F7F7F6', canvas: '#FFFFFF', surface: '#F7F7F5', accent: '#111110' },
      dark: { sidebar: '#0D0D0E', canvas: '#121214', surface: '#18181B', accent: '#F4F4F5' },
    },
  },
  {
    id: 'precision-graphite',
    nameKey: 'settings.general.themePresets.precisionGraphite.name',
    descriptionKey: 'settings.general.themePresets.precisionGraphite.description',
    swatches: {
      light: { sidebar: '#F2F4F7', canvas: '#F8F9FB', surface: '#FFFFFF', accent: '#4F46E5' },
      dark: { sidebar: '#0C0E12', canvas: '#111319', surface: '#181C24', accent: '#818CF8' },
    },
  },
  {
    id: 'nordic-mist',
    nameKey: 'settings.general.themePresets.nordicMist.name',
    descriptionKey: 'settings.general.themePresets.nordicMist.description',
    swatches: {
      light: { sidebar: '#EDF1EE', canvas: '#F6F8F6', surface: '#FFFFFF', accent: '#2A6F56' },
      dark: { sidebar: '#101613', canvas: '#151C19', surface: '#1C2521', accent: '#52B788' },
    },
  },
] as const;

const VALID_THEME_PRESETS = new Set<string>(THEME_PRESETS.map((p) => p.id));

export function normalizeThemePreset(raw: unknown): ThemePresetId {
  if (typeof raw === 'string' && VALID_THEME_PRESETS.has(raw)) {
    return raw as ThemePresetId;
  }
  return DEFAULT_THEME_PRESET;
}

export function normalizeAppearance(raw: unknown): AppearanceMode {
  if (raw === 'dark' || raw === 'light' || raw === 'system') {
    return raw;
  }
  return 'system';
}

export function loadThemePreset(): ThemePresetId {
  try {
    return normalizeThemePreset(localStorage.getItem(THEME_PRESET_STORAGE_KEY));
  } catch {
    return DEFAULT_THEME_PRESET;
  }
}

export function loadAppearance(): AppearanceMode {
  try {
    return normalizeAppearance(localStorage.getItem(APPEARANCE_STORAGE_KEY));
  } catch {
    return 'system';
  }
}
