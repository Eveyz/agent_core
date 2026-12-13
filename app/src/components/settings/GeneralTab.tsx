import { useEffect, useState } from 'react';
import { useSelector, useDispatch } from 'react-redux';
import { RootState } from '../../store';
import InfoIcon from 'lucide-react/dist/esm/icons/info.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import MonitorIcon from 'lucide-react/dist/esm/icons/monitor.mjs';
import SunIcon from 'lucide-react/dist/esm/icons/sun.mjs';
import MoonIcon from 'lucide-react/dist/esm/icons/moon.mjs';
import {
  openOnboarding,
  setAppearance,
  setThemePreset,
  setFontPreset,
  setFontSize,
  setAgentTrace,
} from '../../features/settings/settingsSlice';
import {
  FONT_PRESETS,
  FONT_SIZES,
  THEME_PRESETS,
  type AppearanceMode,
} from '../../features/settings/themePresets';
import { useTranslation } from 'react-i18next';

function useSystemPrefersDark(): boolean {
  const [prefersDark, setPrefersDark] = useState<boolean>(() =>
    typeof window !== 'undefined' && typeof window.matchMedia === 'function'
      ? window.matchMedia('(prefers-color-scheme: dark)').matches
      : false,
  );

  useEffect(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const mq = window.matchMedia('(prefers-color-scheme: dark)');
    setPrefersDark(mq.matches);
    const handler = (e: MediaQueryListEvent) => setPrefersDark(e.matches);
    mq.addEventListener('change', handler);
    return () => mq.removeEventListener('change', handler);
  }, []);

  return prefersDark;
}

export default function GeneralTab() {
  const { t, i18n } = useTranslation();
  const config = useSelector((state: RootState) => state.settings.config);
  const appearance = useSelector((state: RootState) => state.settings.appearance);
  const themePreset = useSelector((state: RootState) => state.settings.themePreset);
  const fontPreset = useSelector((state: RootState) => state.settings.fontPreset);
  const fontSize = useSelector((state: RootState) => state.settings.fontSize);
  const agentTrace = useSelector((state: RootState) => state.settings.agentTrace);
  const dispatch = useDispatch();
  const systemPrefersDark = useSystemPrefersDark();

  const resolvedMode: 'dark' | 'light' =
    appearance === 'system' ? (systemPrefersDark ? 'dark' : 'light') : appearance;

  const handleLanguageChange = (lang: string) => {
    i18n.changeLanguage(lang);
    try {
      localStorage.setItem('agent_core_language', lang);
    } catch {
      // ignore storage failure
    }
  };

  const totalModels = config
    ? Object.values(config.providers).reduce(
        (sum, p) => sum + Object.keys(p.models).length,
        0,
      )
    : 0;

  const appearanceOptions: Array<{
    value: AppearanceMode;
    label: string;
    icon: typeof MonitorIcon;
  }> = [
    {
      value: 'system',
      label: t('settings.general.themes.systemWithResolved', {
        mode: t(systemPrefersDark ? 'settings.general.themes.dark' : 'settings.general.themes.light'),
      }),
      icon: MonitorIcon,
    },
    { value: 'light', label: t('settings.general.themes.light'), icon: SunIcon },
    { value: 'dark', label: t('settings.general.themes.dark'), icon: MoonIcon },
  ];

  return (
    <div className="settings-tab-content">
      <div className="settings-section">
        <h3 className="settings-section-title">{t('settings.general.application')}</h3>

        <div className="settings-field settings-field-top">
          <label className="settings-label">{t('settings.general.appearance')}</label>
          <div
            className="settings-segmented"
            role="radiogroup"
            aria-label={t('settings.general.appearance')}
          >
            {appearanceOptions.map(({ value, label, icon: Icon }) => {
              const active = appearance === value;
              return (
                <button
                  key={value}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  className={`settings-segmented-btn${active ? ' active' : ''}`}
                  onClick={() => dispatch(setAppearance(value))}
                >
                  <Icon size={13} aria-hidden="true" />
                  <span>{label}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="settings-field settings-field-top">
          <label className="settings-label">{t('settings.general.themeStyle')}</label>
          <div
            className="theme-preset-grid"
            role="radiogroup"
            aria-label={t('settings.general.themeStyle')}
          >
            {THEME_PRESETS.map((preset) => {
              const active = themePreset === preset.id;
              const palette = preset.swatches[resolvedMode];
              const isHairline = preset.id === 'swiss-hairline';
              return (
                <button
                  key={preset.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  className={`theme-preset-card${active ? ' active' : ''}`}
                  onClick={() => dispatch(setThemePreset(preset.id))}
                >
                  <span
                    className={`theme-preset-preview${isHairline ? ' is-hairline' : ''}`}
                    style={{ background: palette.canvas }}
                    aria-hidden="true"
                  >
                    <span
                      className="theme-preset-preview-sidebar"
                      style={{ background: palette.sidebar }}
                    />
                    <span className="theme-preset-preview-main">
                      <span
                        className="theme-preset-preview-bar"
                        style={{ background: palette.accent }}
                      />
                      <span className="theme-preset-preview-cards">
                        <span
                          className="theme-preset-preview-card"
                          style={{ background: palette.surface }}
                        />
                        <span
                          className="theme-preset-preview-card"
                          style={{ background: palette.surface }}
                        />
                      </span>
                    </span>
                  </span>

                  <span className="theme-preset-info">
                    <span className="theme-preset-header">
                      <span className="theme-preset-name">{t(preset.nameKey)}</span>
                      {active ? (
                        <span className="theme-preset-check" aria-hidden="true">
                          <CheckIcon size={11} strokeWidth={2.8} />
                        </span>
                      ) : (
                        <span className="theme-preset-dots" aria-hidden="true">
                          <span style={{ background: palette.canvas }} />
                          <span style={{ background: palette.accent }} />
                        </span>
                      )}
                    </span>
                    <span className="theme-preset-desc">{t(preset.descriptionKey)}</span>
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="settings-field settings-field-top">
          <label className="settings-label">{t('settings.general.fontStyle')}</label>
          <div
            className="font-preset-grid"
            role="radiogroup"
            aria-label={t('settings.general.fontStyle')}
          >
            {FONT_PRESETS.map((preset) => {
              const active = fontPreset === preset.id;
              return (
                <button
                  key={preset.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  className={`font-preset-card${active ? ' active' : ''}`}
                  onClick={() => dispatch(setFontPreset(preset.id))}
                >
                  <span
                    className="font-preset-specimen"
                    style={{ fontFamily: preset.previewFont }}
                    aria-hidden="true"
                  >
                    <span className="font-preset-latin">{preset.sampleLatin}</span>
                    <span className="font-preset-cjk">{preset.sampleCjk}</span>
                  </span>
                  <span className="font-preset-info">
                    <span className="theme-preset-header">
                      <span className="theme-preset-name">{t(preset.nameKey)}</span>
                      {active && (
                        <span className="theme-preset-check" aria-hidden="true">
                          <CheckIcon size={11} strokeWidth={2.8} />
                        </span>
                      )}
                    </span>
                    <span className="theme-preset-desc">{t(preset.descriptionKey)}</span>
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="settings-field">
          <label className="settings-label">{t('settings.general.fontSize')}</label>
          <div
            className="settings-segmented"
            role="radiogroup"
            aria-label={t('settings.general.fontSize')}
          >
            {FONT_SIZES.map(({ id, labelKey }) => {
              const active = fontSize === id;
              return (
                <button
                  key={id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  className={`settings-segmented-btn${active ? ' active' : ''}`}
                  onClick={() => dispatch(setFontSize(id))}
                >
                  <span>{t(labelKey)}</span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="settings-field">
          <label className="settings-label">{t('settings.general.language')}</label>
          <div className="settings-value">
            <select
              className="settings-input"
              style={{ width: '150px' }}
              value={i18n.language}
              onChange={(e) => handleLanguageChange(e.target.value)}
            >
              <option value="en">English</option>
              <option value="zh">中文</option>
            </select>
          </div>
        </div>

        <div className="settings-field">
          <label className="settings-label">{t('settings.general.showThinking')}</label>
          <div className="settings-value" style={{ display: 'flex', flexDirection: 'column', gap: '6px' }}>
            <label style={{ display: 'flex', alignItems: 'center', gap: '8px', cursor: 'pointer' }}>
              <input
                type="checkbox"
                checked={agentTrace === 'verbose'}
                onChange={(e) => dispatch(setAgentTrace(e.target.checked ? 'verbose' : 'concise'))}
              />
              <span>{t('settings.general.showThinkingEnabled')}</span>
            </label>
            <span style={{ fontSize: '12px', color: 'var(--text-tertiary)', lineHeight: 1.4 }}>
              {t('settings.general.showThinkingHint')}
            </span>
          </div>
        </div>

        {config ? (
          <>
            <div className="settings-field">
              <label className="settings-label">{t('settings.general.defaultModel')}</label>
              <div className="settings-value">{config.default_model}</div>
            </div>

            <div className="settings-field">
              <label className="settings-label">{t('settings.general.availableModels')}</label>
              <div className="settings-value">
                {t('settings.general.modelsConfigured', { count: totalModels })}
              </div>
            </div>

            <div className="settings-field">
              <label className="settings-label">
                {t('settings.general.setupGuide', { defaultValue: 'Setup Guide' })}
              </label>
              <div className="settings-value">
                <button
                  type="button"
                  className="settings-btn-secondary"
                  onClick={() => dispatch(openOnboarding())}
                >
                  {t('settings.general.replaySetupGuide', {
                    defaultValue: 'Run setup guide',
                  })}
                </button>
              </div>
            </div>
          </>
        ) : (
          <div className="settings-empty">{t('settings.general.noConfig')}</div>
        )}
      </div>

      {config && (
        <div className="settings-info-box">
          <InfoIcon size={16} style={{ flexShrink: 0, marginTop: '2px' }} />
          <span>{t('settings.general.tip')}</span>
        </div>
      )}
    </div>
  );
}
