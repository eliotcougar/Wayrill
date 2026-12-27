import { settingText } from '@wayrill/core/settings';
import { useState } from 'react';
import type { RuleNodeData } from '../graph/types';
import { bandwidthFields, bandwidthLimits } from '../graph/trafficPriority';

type Settings = RuleNodeData['settings'];

export default function BandwidthLimits({
  settings,
  onChange,
}: {
  settings: Settings;
  onChange: (next: Settings) => void;
}) {
  const summary = bandwidthFields.flatMap(({ key, label }) => {
    const value = settingText(settings, key).trim();
    return value ? [`${label} ${value} Mbit/s`] : [];
  });
  const [open, setOpen] = useState(() => {
    try {
      bandwidthLimits(settings);
      return false;
    } catch {
      return true;
    }
  });
  return (
    <details
      className="editor-advanced priority-limits"
      open={open}
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary title="Shared by TUN and ICS. The lower limit applies in each direction.">
        Bandwidth limits
        {!!summary.length && !open && <small>{summary.join(' · ')}</small>}
      </summary>
      <div className="editor-field-grid">
        {bandwidthFields.map(({ key, label }) => (
          <label key={key} className="editor-field">
            <span>{label} · Mbit/s</span>
            <input
              inputMode="decimal"
              placeholder="Unlimited"
              maxLength={12}
              value={settingText(settings, key)}
              onChange={(event) => {
                const next = { ...settings };
                if (event.target.value) next[key] = event.target.value;
                else delete next[key];
                onChange(next);
              }}
            />
          </label>
        ))}
      </div>
    </details>
  );
}
