export type ThemePresetId =
  | 'warm-paper'
  | 'swiss-hairline'
  | 'precision-graphite'
  | 'nordic-mist';

export type AppearanceMode = 'system' | 'dark' | 'light';

export type FontPresetId =
  | 'editorial-serif'
  | 'claude-hybrid'
  | 'modern-sans'
  | 'terminal-mono';

export type FontSizeId = 'compact' | 'default' | 'comfortable' | 'large';

export interface FontSizeMeta {
  id: FontSizeId;
  labelKey: string;
}

export interface FontPresetMeta {
  id: FontPresetId;
  nameKey: string;
  descriptionKey: string;
  sampleLatin: string;
  sampleCjk: string;
  previewFont: string;
}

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
export const DEFAULT_FONT_PRESET: FontPresetId = 'editorial-serif';
export const FONT_PRESET_STORAGE_KEY = 'agent_core_font_preset';
export const DEFAULT_FONT_SIZE: FontSizeId = 'default';
export const FONT_SIZE_STORAGE_KEY = 'agent_core_font_size';

export const FONT_SIZES: readonly FontSizeMeta[] = [
  { id: 'compact', labelKey: 'settings.general.fontSizes.compact' },
  { id: 'default', labelKey: 'settings.general.fontSizes.default' },
  { id: 'comfortable', labelKey: 'settings.general.fontSizes.comfortable' },
  { id: 'large', labelKey: 'settings.general.fontSizes.large' },
] as const;

export const FONT_PRESETS: readonly FontPresetMeta[] = [
  {
    id: 'editorial-serif',
    nameKey: 'settings.general.fontPresets.editorialSerif.name',
    descriptionKey: 'settings.general.fontPresets.editorialSerif.description',
    sampleLatin: 'Aa',
    sampleCjk: '报刊',
    previewFont: "'Newsreader Variable', ui-serif, 'New York', Georgia, 'Source Han Serif SC', 'Noto Serif SC', 'Songti SC', serif",
  },
  {
    id: 'claude-hybrid',
    nameKey: 'settings.general.fontPresets.claudeHybrid.name',
    descriptionKey: 'settings.general.fontPresets.claudeHybrid.description',
    sampleLatin: 'Aa',
    sampleCjk: '混排',
    previewFont: "'Newsreader Variable', ui-serif, 'New York', Georgia, 'PingFang SC', 'Hiragino Sans GB', sans-serif",
  },
  {
    id: 'modern-sans',
    nameKey: 'settings.general.fontPresets.modernSans.name',
    descriptionKey: 'settings.general.fontPresets.modernSans.description',
    sampleLatin: 'Aa',
    sampleCjk: '现代',
    previewFont: "'Geist Sans', -apple-system, 'PingFang SC', sans-serif",
  },
  {
    id: 'terminal-mono',
    nameKey: 'settings.general.fontPresets.terminalMono.name',
    descriptionKey: 'settings.general.fontPresets.terminalMono.description',
    sampleLatin: 'Aa',
    sampleCjk: '终端',
    previewFont: "'Geist Mono', 'SF Mono', 'Menlo', 'PingFang SC', monospace",
  },
] as const;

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
const VALID_FONT_PRESETS = new Set<string>(FONT_PRESETS.map((p) => p.id));
const VALID_FONT_SIZES = new Set<string>(FONT_SIZES.map((s) => s.id));

export function normalizeThemePreset(raw: unknown): ThemePresetId {
  if (typeof raw === 'string' && VALID_THEME_PRESETS.has(raw)) {
    return raw as ThemePresetId;
  }
  return DEFAULT_THEME_PRESET;
}

export function normalizeFontPreset(raw: unknown): FontPresetId {
  if (typeof raw === 'string' && VALID_FONT_PRESETS.has(raw)) {
    return raw as FontPresetId;
  }
  return DEFAULT_FONT_PRESET;
}

export function normalizeFontSize(raw: unknown): FontSizeId {
  if (typeof raw === 'string' && VALID_FONT_SIZES.has(raw)) {
    return raw as FontSizeId;
  }
  return DEFAULT_FONT_SIZE;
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

export function loadFontPreset(): FontPresetId {
  try {
    return normalizeFontPreset(localStorage.getItem(FONT_PRESET_STORAGE_KEY));
  } catch {
    return DEFAULT_FONT_PRESET;
  }
}

export function loadFontSize(): FontSizeId {
  try {
    return normalizeFontSize(localStorage.getItem(FONT_SIZE_STORAGE_KEY));
  } catch {
    return DEFAULT_FONT_SIZE;
  }
}

export function loadAppearance(): AppearanceMode {
  try {
    return normalizeAppearance(localStorage.getItem(APPEARANCE_STORAGE_KEY));
  } catch {
    return 'system';
  }
}
