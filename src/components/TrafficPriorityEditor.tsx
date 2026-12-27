import { ArrowDown, ArrowUp, Plus } from 'lucide-react';
import { useState } from 'react';
import { settingText } from '@wayrill/core/settings';
import type { ApplicationSelector } from '../graph/applications';
import type { RuleNodeData } from '../graph/types';
import { priorityApps, priorityClasses } from '../graph/trafficPriority';
import BandwidthLimits from './BandwidthLimits';
import { ApplicationPicker, ApplicationSelectionList } from './ApplicationSelectors';
import Dialog from './Dialog';
import { useWindowsCatalog } from './useWindowsCatalog';

type Settings = RuleNodeData['settings'];
type Level = (typeof priorityClasses)[number];

const levels = {
  high: { name: 'High', icon: ArrowUp },
  background: { name: 'Background', icon: ArrowDown },
};

function readApps(settings: Settings, level: Level) {
  try {
    return priorityApps(settings, level);
  } catch {
    return undefined;
  }
}

export default function TrafficPriorityEditor({
  active,
  settings,
  onChange,
}: {
  active: boolean;
  settings: Settings;
  onChange: (settings: Settings) => void;
}) {
  const [editing, setEditing] = useState<{ level: Level; rows: ApplicationSelector[] }>();
  const windows = useWindowsCatalog(
    active && (!!editing || !!settings.highPriorityApps || !!settings.backgroundPriorityApps),
  );
  if (!active) return null;

  const update = (key: string, value: string) => {
    const next = { ...settings };
    if (value) next[key] = value;
    else delete next[key];
    onChange(next);
  };
  const saveApps = (level: Level, rows: ApplicationSelector[]) =>
    update(level + 'PriorityApps', rows.length ? JSON.stringify(rows) : '');
  return (
    <div className="priority-editor" data-diagnostic-field="trafficPriority">
      <div className="priority-classes">
        {priorityClasses.map((level) => {
          const { name, icon: Icon } = levels[level];
          const rows = readApps(settings, level);
          const portKey = level + 'PriorityPorts';
          return (
            <section
              key={level}
              className="editor-panel priority-class"
              aria-label={name + ' priority'}
            >
              <div className="section-heading">
                <h3>
                  <Icon size={16} aria-hidden="true" />
                  {name}
                </h3>
                {rows && (
                  <button
                    type="button"
                    className="secondary-button"
                    aria-label={'Add ' + name.toLowerCase() + ' priority applications'}
                    onClick={() => setEditing({ level, rows })}
                  >
                    <Plus size={14} /> Add apps…
                  </button>
                )}
              </div>
              <label className="editor-field">
                <span>Destination ports · TCP and UDP</span>
                <input
                  aria-label={name + ' priority ports'}
                  value={settingText(settings, portKey)}
                  placeholder={level === 'high' ? '443, 5000-5010' : '6881-6889'}
                  maxLength={1024}
                  onChange={(event) => update(portKey, event.target.value)}
                />
              </label>
              {rows ? (
                <ApplicationSelectionList
                  rows={rows}
                  catalog={windows.catalog}
                  onChange={(next) => saveApps(level, next)}
                />
              ) : (
                <button
                  type="button"
                  className="secondary-button"
                  onClick={() => saveApps(level, [])}
                >
                  Clear invalid application list
                </button>
              )}
            </section>
          );
        })}
      </div>
      <BandwidthLimits settings={settings} onChange={onChange} />
      {editing && (
        <Dialog
          className="priority-app-picker"
          title={levels[editing.level].name + ' priority applications'}
          onClose={() => setEditing(undefined)}
          footer={
            <>
              <button className="secondary-button" onClick={() => setEditing(undefined)}>
                Cancel
              </button>
              <button
                className="primary-button"
                onClick={() => {
                  saveApps(editing.level, editing.rows);
                  setEditing(undefined);
                }}
              >
                Done
              </button>
            </>
          }
        >
          <ApplicationPicker
            windows={windows}
            expanded
            rows={editing.rows}
            onChange={(rows) => setEditing({ level: editing.level, rows })}
          />
        </Dialog>
      )}
    </div>
  );
}
