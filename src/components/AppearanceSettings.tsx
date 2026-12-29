import { Monitor, Moon, Sun } from 'lucide-react';
import { useTrafficDisplay, validGlowMode } from '../trafficDisplay';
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
  const display = useTrafficDisplay();
  return (
    <Dialog title="Appearance" onClose={onClose}>
      <fieldset className="choice-group">
        <legend>Theme</legend>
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
              <strong>{label}</strong>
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
        Traffic glow on graph
      </label>
      <label className="editor-field">
        <span>Glow mode</span>
        <select
          value={display.glowMode}
          onChange={(event) => {
            const glowMode = event.currentTarget.value;
            if (validGlowMode(glowMode)) display.set({ glowMode });
          }}
        >
          <option value="combined">Combined</option>
          <option value="connections">Connections</option>
          <option value="throughput">Throughput</option>
        </select>
      </label>
      {(trafficGlow.error || display.error) && (
        <p className="notice notice--error" role="status">
          {trafficGlow.error || display.error}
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
