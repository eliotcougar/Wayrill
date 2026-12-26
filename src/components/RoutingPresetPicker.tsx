import RoutingOutputSelect from './RoutingOutputSelect';
import { ownValue } from '../graph/xrayJson';
import { indexRoutingOutputs, resolveTrafficOutputs } from '../graph/routingOutputs';
import { useMemo, useState } from 'react';
import {
  dnsPresets,
  trafficPresets,
  rolesForTraffic,
  newPresetOutput,
  type PresetBindings,
  type PresetMode,
  type DnsPreset,
  type TrafficPreset,
} from '../graph/routingPresets';
import type { GraphState, RuleNode } from '../graph/types';
import type { NamedOutput } from '../graph/rules';

type ImportPreset<P> = (
  preset: P,
  bindings: PresetBindings,
  mode: PresetMode,
  strategy: string | null,
) => void;
type PickerProps = { outputs: NamedOutput[]; graph: GraphState; node: RuleNode } & (
  | { kind: 'traffic'; onImport: ImportPreset<TrafficPreset> }
  | { kind: 'dns'; onImport: ImportPreset<DnsPreset> }
);
export default function RoutingPresetPicker({ kind, outputs, graph, node, onImport }: PickerProps) {
  const presets = kind === 'traffic' ? trafficPresets : dnsPresets;
  const [chosen, setChosen] = useState(presets[0].id);
  const [mode, setMode] = useState<PresetMode>('replace');
  const [bindings, setBindings] = useState<PresetBindings>({});
  const [setStrategy, setSetStrategy] = useState(true);
  const [problem, setProblem] = useState('');
  const preset = presets.find((p) => p.id === chosen)!;
  const roles: (NamedOutput & { servers?: string[] })[] =
    'roles' in preset ? preset.roles : rolesForTraffic(preset);
  const fallback = outputs.find((o) => 'fallback' in o && o.fallback);
  const { options } = useMemo(
    () => indexRoutingOutputs(graph, node.id, outputs),
    [graph, node.id, outputs],
  );
  const resolved =
    kind === 'traffic'
      ? resolveTrafficOutputs(
          options,
          roles.map((role) => ({ ...role, kind: 'outbound', tag: role.id })),
          bindings,
        )
      : Object.fromEntries(
          roles.map(({ id, name }) => {
            if (id === 'fallback') return [id, fallback?.id ?? ''];
            const named = outputs.find(
              (o) => o !== fallback && o.name.toLowerCase() === name.toLowerCase(),
            );
            return [id, ownValue(bindings, id) ?? named?.id ?? newPresetOutput];
          }),
        );
  const strategy = 'domainStrategy' in preset ? preset.domainStrategy : null;
  const rows = preset.rules;
  return (
    <div className="routing-presets">
      <div className="editor-two-fields">
        <label className="editor-field">
          <span>Routing preset</span>
          <select
            aria-label="Routing preset"
            value={chosen}
            onChange={(e) => {
              setChosen(e.target.value);
              setBindings({});
              setProblem('');
            }}
          >
            {['Russia', 'Iran', 'China'].map((country) => (
              <optgroup key={country} label={country}>
                {presets
                  .filter((p) => p.country === country)
                  .map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.label}
                    </option>
                  ))}
              </optgroup>
            ))}
          </select>
        </label>
        <label className="editor-field">
          <span>Import mode</span>
          <select
            aria-label="Preset import mode"
            value={mode}
            onChange={(e) => setMode(e.target.value === 'append' ? 'append' : 'replace')}
          >
            <option value="replace">Replace rules</option>
            <option value="append">Append rules · keep current default</option>
          </select>
        </label>
      </div>
      <div className="preset-output-mapping">
        {roles.map((role) => (
          <label className="editor-field" key={role.id}>
            <span>{role.name}</span>
            <RoutingOutputSelect
              label={`Preset output: ${role.name}`}
              role={role}
              options={options}
              value={resolved[role.id]}
              disabled={kind === 'dns' && role.id === 'fallback'}
              onChange={(id) => setBindings((old) => ({ ...old, [role.id]: id }))}
            />
            {role.servers && <small>Servers: {role.servers.join(', ')}</small>}
          </label>
        ))}
      </div>
      {strategy && mode === 'replace' && (
        <label className="check-control">
          <input
            type="checkbox"
            checked={setStrategy}
            onChange={(e) => setSetStrategy(e.target.checked)}
          />
          Set graph routing domain strategy to {strategy}
        </label>
      )}
      {problem && (
        <p role="alert" className="field-message error">
          {problem}
        </p>
      )}
      <button
        className="primary-button preset-import-button"
        disabled={Object.values(resolved).includes('')}
        onClick={() => {
          try {
            if (kind === 'dns' && 'roles' in preset) onImport(preset, resolved, mode, null);
            else if (kind === 'traffic' && 'defaultOutput' in preset)
              onImport(preset, resolved, mode, mode === 'replace' && setStrategy ? strategy : null);
            setProblem('');
          } catch (error) {
            setProblem(error instanceof Error ? error.message : String(error));
          }
        }}
      >
        Import preset
      </button>
      <div className="preset-preview" aria-label="Preset rule preview">
        <ol>
          {rows.map((r, index) => (
            <li key={index}>
              <strong>{r.name}</strong>
              <span>{roles.find((role) => role.id === r.output)?.name}</span>
            </li>
          ))}
        </ol>
        {'defaultOutput' in preset && (
          <p>Unmatched traffic → {roles.find((r) => r.id === preset.defaultOutput)?.name}</p>
        )}
        {kind === 'dns' && !rows.length && <p>All DNS requests use Fallback.</p>}
      </div>
      <p className="field-help">
        {kind === 'dns'
          ? 'Configure the listed servers in connected DNS server groups; handler hosts stay unchanged.'
          : 'Existing output connections stay intact. Connect any new outputs before running.'}
      </p>
      {'hosts' in preset &&
        Object.keys(preset.hosts).filter((h) => h !== 'proxy.example.com').length > 0 && (
          <details className="disclosure preset-hosts">
            <summary>Suggested DNS handler hosts</summary>
            <pre className="code-block" tabIndex={0}>
              {JSON.stringify(
                Object.fromEntries(
                  Object.entries(preset.hosts).filter(([key]) => key !== 'proxy.example.com'),
                ),
                null,
                2,
              )}
            </pre>
          </details>
        )}
    </div>
  );
}
