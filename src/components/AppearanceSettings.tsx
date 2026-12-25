import { useLanguage, languages, setLanguage, isLanguage } from '../language';
import { Monitor, Moon, Sun } from 'lucide-react';
import Dialog from './Dialog';
import type useTheme from '../useTheme';
import type { useGraphActivityPreference } from '../useGraphActivity';
const choices = [
  { value: 'light', label: 'Light', icon: Sun },
  { value: 'dark', label: 'Dark', icon: Moon },
  {
    value: 'system',
    label: 'System',
    icon: Monitor,
  },
] as const;
export default function AppearanceSettings({
  theme,
  trafficGlow,
  onClose,
}: {
  theme: ReturnType<typeof useTheme>;
  trafficGlow: ReturnType<typeof useGraphActivityPreference>;
  onClose: () => void;
}) {
  const { language, t, temporary } = useLanguage();
  return (
    <Dialog title={t('Appearance')} onClose={onClose}>
      <label className="editor-field">
        <span>{t('Language')}</span>
        <select
          value={language}
          onChange={(event) => {
            const value = event.currentTarget.value;
            if (isLanguage(value)) setLanguage(value);
          }}
        >
          {Object.entries(languages).map(([code, name]) => (
            <option key={code} value={code} lang={code}>
              {name}
            </option>
          ))}
        </select>
      </label>
      {temporary && (
        <p className="notice notice--error" role="status">
          {t('This language will only be used for this session.')}
        </p>
      )}
      <fieldset className="choice-group">
        <legend>{t('Theme')}</legend>
        {choices.map(({ value, label, icon: Icon }) => (
          <label className="check-control choice-card" key={value}>
            <input
              type="radio"
              name="app-theme"
              value={value}
              checked={theme.preference === value}
              onChange={() => theme.setPreference(value)}
            />
            <Icon size={21} aria-hidden="true" />
            <span className="item-content">
              <strong>{t(label)}</strong>
            </span>
          </label>
        ))}
      </fieldset>
      <label className="check-control">
        <input
          type="checkbox"
          checked={trafficGlow.enabled}
          onChange={(event) => trafficGlow.setEnabled(event.currentTarget.checked)}
        />
        {t('Traffic glow on graph')}
      </label>
      {trafficGlow.error && (
        <p className="notice notice--error" role="status">
          {trafficGlow.error}
        </p>
      )}
      {(theme.persistenceError || theme.windowError) && (
        <p className="notice notice--error" role="status">
          {theme.persistenceError || theme.windowError}
        </p>
      )}
    </Dialog>
  );
}
