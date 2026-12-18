import { memo, useMemo } from 'react';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle-2.mjs';
import type {
  CadenceType,
  SchedulePreview,
} from '../../features/schedules/schedulesSlice';
import {
  CRON_PRESETS,
  INTERVAL_PRESETS,
  WEEKDAYS,
  formatLocalDateTime,
  formatWeeklyValue,
  parseMonthlyValue,
  parseWeeklyValue,
} from './scheduleUtils';

const CADENCE_MODES: ReadonlyArray<{ id: CadenceType; label: string }> = [
  { id: 'Interval', label: 'Interval' },
  { id: 'Hourly', label: 'Hourly' },
  { id: 'Daily', label: 'Daily' },
  { id: 'Weekly', label: 'Weekly' },
  { id: 'Monthly', label: 'Monthly' },
  { id: 'Once', label: 'One-Time' },
  { id: 'Custom', label: 'Custom Cron' },
];

export const CadenceBuilder = memo(function CadenceBuilder({
  cadenceType,
  cadenceValue,
  preview,
  error,
  onCadenceModeChange,
  onCadenceValueChange,
}: {
  cadenceType: CadenceType;
  cadenceValue: string;
  preview: SchedulePreview | null;
  error?: string;
  onCadenceModeChange: (nextMode: CadenceType) => void;
  onCadenceValueChange: (nextValue: string) => void;
}) {
  const weeklyParsed = useMemo(() => parseWeeklyValue(cadenceValue), [cadenceValue]);
  const monthlyParsed = useMemo(() => parseMonthlyValue(cadenceValue), [cadenceValue]);

  return (
    <fieldset className="sched-fieldset">
      <legend className="sched-legend">2. Schedule &amp; Cadence</legend>

      <div className="sched-chip-row" role="group" aria-label="Cadence type">
        {CADENCE_MODES.map((m) => (
          <button
            key={m.id}
            type="button"
            className="sched-chip"
            aria-pressed={cadenceType === m.id}
            onClick={() => onCadenceModeChange(m.id)}
          >
            {m.label}
          </button>
        ))}
      </div>

      {cadenceType === 'Interval' && (
        <div className="sched-field">
          <div className="sched-chip-row">
            {INTERVAL_PRESETS.map((p) => (
              <button
                key={p.value}
                type="button"
                className="sched-chip"
                aria-pressed={cadenceValue === p.value}
                onClick={() => onCadenceValueChange(p.value)}
              >
                {p.label}
              </button>
            ))}
          </div>
          <label htmlFor="sched-interval" className="sched-label">
            Custom Interval (e.g. 15m, 2h, 90s)
          </label>
          <input
            id="sched-interval"
            name="interval"
            type="text"
            className="sched-input"
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
            value={cadenceValue}
            onChange={(e) => onCadenceValueChange(e.target.value)}
          />
        </div>
      )}

      {cadenceType === 'Hourly' && (
        <div className="sched-field">
          <label htmlFor="sched-hourly-min" className="sched-label">
            Minute past the hour (0–59)
          </label>
          <input
            id="sched-hourly-min"
            name="hourly_minute"
            type="number"
            min={0}
            max={59}
            className="sched-input"
            value={cadenceValue}
            onChange={(e) => onCadenceValueChange(e.target.value)}
          />
        </div>
      )}

      {cadenceType === 'Daily' && (
        <div className="sched-field">
          <label htmlFor="sched-daily-time" className="sched-label">
            Run time (24h)
          </label>
          <input
            id="sched-daily-time"
            name="daily_time"
            type="time"
            className="sched-input"
            value={/^\d{2}:\d{2}$/.test(cadenceValue) ? cadenceValue : '09:00'}
            onChange={(e) => onCadenceValueChange(e.target.value)}
          />
        </div>
      )}

      {cadenceType === 'Weekly' && (
        <div className="sched-field">
          <span className="sched-label">Days of Week</span>
          <div className="sched-chip-row" role="group" aria-label="Select weekdays">
            {WEEKDAYS.map((wd) => {
              const active = weeklyParsed.days.includes(wd.key);
              return (
                <button
                  key={wd.key}
                  type="button"
                  className="sched-chip"
                  aria-pressed={active}
                  onClick={() => {
                    const nextDays = active
                      ? weeklyParsed.days.filter((d) => d !== wd.key)
                      : [...weeklyParsed.days, wd.key];
                    if (nextDays.length === 0) return;
                    onCadenceValueChange(formatWeeklyValue(nextDays, weeklyParsed.time));
                  }}
                >
                  {wd.label}
                </button>
              );
            })}
          </div>
          <label htmlFor="sched-weekly-time" className="sched-label" style={{ marginTop: 6 }}>
            Run time (24h)
          </label>
          <input
            id="sched-weekly-time"
            name="weekly_time"
            type="time"
            className="sched-input"
            value={weeklyParsed.time}
            onChange={(e) =>
              onCadenceValueChange(formatWeeklyValue(weeklyParsed.days, e.target.value))
            }
          />
        </div>
      )}

      {cadenceType === 'Monthly' && (
        <div className="sched-field-row">
          <div className="sched-field">
            <label htmlFor="sched-monthly-day" className="sched-label">
              Day of Month (1–31)
            </label>
            <input
              id="sched-monthly-day"
              name="monthly_day"
              type="number"
              min={1}
              max={31}
              className="sched-input"
              value={monthlyParsed.day}
              onChange={(e) => {
                const d = Math.min(31, Math.max(1, Number.parseInt(e.target.value, 10) || 1));
                onCadenceValueChange(`${d} ${monthlyParsed.time}`);
              }}
            />
          </div>
          <div className="sched-field">
            <label htmlFor="sched-monthly-time" className="sched-label">
              Run time (24h)
            </label>
            <input
              id="sched-monthly-time"
              name="monthly_time"
              type="time"
              className="sched-input"
              value={monthlyParsed.time}
              onChange={(e) => onCadenceValueChange(`${monthlyParsed.day} ${e.target.value}`)}
            />
          </div>
        </div>
      )}

      {cadenceType === 'Once' && (
        <div className="sched-field">
          <label htmlFor="sched-once-dt" className="sched-label">
            Date &amp; Time (auto-disables after running)
          </label>
          <input
            id="sched-once-dt"
            name="once_datetime"
            type="datetime-local"
            className="sched-input"
            value={cadenceValue}
            onChange={(e) => onCadenceValueChange(e.target.value)}
          />
        </div>
      )}

      {cadenceType === 'Custom' && (
        <div className="sched-field">
          <div className="sched-chip-row">
            {CRON_PRESETS.map((preset) => (
              <button
                key={preset.expr}
                type="button"
                className="sched-chip"
                aria-pressed={cadenceValue === preset.expr}
                onClick={() => onCadenceValueChange(preset.expr)}
              >
                {preset.label}
              </button>
            ))}
          </div>
          <label htmlFor="sched-cron-expr" className="sched-label">
            Cron Expression (5-field standard or @daily/@hourly/@weekdays)
          </label>
          <input
            id="sched-cron-expr"
            name="cron_expr"
            type="text"
            className="sched-input"
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
            placeholder="0 9 * * 1-5"
            value={cadenceValue}
            aria-invalid={Boolean(preview && !preview.valid)}
            onChange={(e) => onCadenceValueChange(e.target.value)}
          />
        </div>
      )}

      {error && (
        <span className="sched-field-error" role="alert">
          {error}
        </span>
      )}

      {/* Live Engine Preview */}
      <div
        className={`sched-preview-card ${preview && !preview.valid ? 'invalid' : ''}`}
        aria-live="polite"
      >
        {preview ? (
          preview.valid ? (
            <>
              <div className="sched-preview-head">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <CheckCircleIcon size={14} aria-hidden="true" />
                  {preview.human_summary}
                </span>
                <span className="sched-preview-expr">
                  {preview.normalized_expression} · {preview.timezone_label}
                </span>
              </div>
              {preview.next_runs.length > 0 && (
                <ol className="sched-upcoming-list">
                  {preview.next_runs.map((iso, idx) => (
                    <li key={iso} className="sched-upcoming-item">
                      <span className="sched-upcoming-index">#{idx + 1}</span>
                      <span>{formatLocalDateTime(iso)}</span>
                    </li>
                  ))}
                </ol>
              )}
            </>
          ) : (
            <div className="sched-preview-head">
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <AlertCircleIcon size={14} aria-hidden="true" />
                {preview.error || 'Invalid schedule expression'}
              </span>
            </div>
          )
        ) : (
          <span className="sched-hint">Calculating upcoming run schedule...</span>
        )}
      </div>
    </fieldset>
  );
});
