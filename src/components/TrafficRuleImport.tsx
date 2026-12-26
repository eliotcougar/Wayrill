import RoutingOutputSelect from './RoutingOutputSelect';
import { useEffect, useMemo, useRef, useState } from 'react';
import RuleSourceLoader, { type SourceLocation } from './RuleSourceLoader';
import {
  attachTrafficSource,
  detachTrafficSource,
  refreshTrafficSource,
} from '../graph/trafficRuleSource';
import {
  parseTrafficRules,
  selectV2rayNMatch,
  importTrafficRules,
  trafficImportBase,
  rolesForTrafficImport,
  type ImportedTrafficRules,
} from '../graph/trafficRuleImport';
import { type PresetBindings, type PresetMode } from '../graph/routingPresets';
import { indexRoutingOutputs, resolveTrafficOutputs } from '../graph/routingOutputs';
import type { RuleTable } from '../graph/rules';
import type { GraphState, RuleNode } from '../graph/types';
import { ruleConditionSummary } from './editorSummaries';

export default function TrafficRuleImport({
  table,
  graph,
  node,
  fixedOutputs = false,
  onImport,
}: {
  table: RuleTable;
  graph: GraphState;
  node: RuleNode;
  fixedOutputs?: boolean;
  onImport: (table: RuleTable, strategy: string | null) => void;
}) {
  const reviewTitle = useRef<HTMLHeadingElement>(null),
    alert = useRef<HTMLParagraphElement>(null);
  const [location, setLocation] = useState<SourceLocation | null>(null),
    [refresh, setRefresh] = useState(false),
    [keepSource, setKeepSource] = useState(true);
  const [source, setSource] = useState<ImportedTrafficRules | null>(null),
    [sourceName, setSourceName] = useState('');
  const [problem, setProblem] = useState('');
  const [bindings, setBindings] = useState<PresetBindings>({}),
    [mode, setMode] = useState<PresetMode>('replace'),
    [setStrategy, setSetStrategy] = useState(true);
  useEffect(() => {
    if (problem) alert.current?.focus();
    else if (source) reviewTitle.current?.focus();
  }, [problem, source]);
  function reset() {
    setSource(null);
    setBindings({});
    setProblem('');
  }
  const { options, connected } = useMemo(
    () => indexRoutingOutputs(graph, node.id, table.outputs),
    [graph, node.id, table.outputs],
  );
  const roles = source ? rolesForTrafficImport(source, refresh ? 'append' : mode) : [];
  const needsMatch = source?.unversioned === 'combined' && !source.v2rayNMatch;
  const resolved = resolveTrafficOutputs(options, roles, bindings, {
    saved: refresh ? table.source?.bindings : undefined,
    fixed: fixedOutputs,
  });
  const roleNames = new Map(roles.map((role) => [role.id, role.name]));
  return (
    <div className="routing-presets traffic-rule-import">
      <RuleSourceLoader
        source={table.source}
        missing={table.rules.some((rule) => rule.source?.missing)}
        onReset={reset}
        onDetach={() => onImport(detachTrafficSource(table), null)}
        onLoad={(text, name, location, refresh) => {
          const parsed = parseTrafficRules(text);
          setSource(refresh ? selectV2rayNMatch(parsed, table.source?.v2rayNMatch) : parsed);
          setSourceName(name);
          setLocation(location);
          setRefresh(refresh);
          setBindings({});
          setProblem('');
        }}
      />
      {problem && (
        <p ref={alert} tabIndex={-1} role="alert" className="field-message error">
          {problem}
        </p>
      )}
      {source && (
        <>
          <h3 ref={reviewTitle} tabIndex={-1}>
            {sourceName} · {source.sourceRules} source rules
          </h3>
          {source.unversioned === 'combined' && (
            <label className="editor-field">
              <span>How should combined domain, IP and process conditions match?</span>
              <select
                value={source.v2rayNMatch ?? ''}
                onChange={(event) =>
                  setSource(selectV2rayNMatch(source, event.target.value === 'all' ? 'all' : 'any'))
                }
              >
                <option value="" disabled>
                  Choose the source version
                </option>
                <option value="all">v2rayN 8.0.5 and later · require all categories</option>
                <option value="any">Earlier v2rayN · match any category</option>
              </select>
            </label>
          )}
          {!refresh && (
            <label className="editor-field">
              <span>Import mode</span>
              <select
                aria-label="Routing import mode"
                value={mode}
                onChange={(e) => setMode(e.target.value === 'append' ? 'append' : 'replace')}
              >
                <option value="replace">Replace rules</option>
                <option value="append">Append rules · keep current default</option>
              </select>
            </label>
          )}
          {!refresh && (
            <label className="check-control">
              <input
                type="checkbox"
                checked={keepSource && !(source.source && mode === 'append')}
                disabled={!!source.source && mode === 'append'}
                onChange={(e) => setKeepSource(e.target.checked)}
              />{' '}
              {source.source ? 'Keep source and overrides' : 'Keep source for manual updates'}
            </label>
          )}
          <button
            className="primary-button preset-import-button"
            disabled={Object.values(resolved).includes('') || needsMatch}
            onClick={() => {
              try {
                const base = trafficImportBase(
                  table,
                  source,
                  resolved,
                  refresh ? 'append' : mode,
                  connected,
                );
                onImport(
                  refresh
                    ? refreshTrafficSource(table, source, resolved)
                    : source.source
                      ? importTrafficRules(base, source, resolved, mode, keepSource)
                      : keepSource && location
                        ? attachTrafficSource(base, source, resolved, mode, location)
                        : importTrafficRules(base, source, resolved, mode),
                  !refresh && mode === 'replace' && setStrategy
                    ? (source.domainStrategy ?? null)
                    : null,
                );
                setProblem('');
              } catch (error) {
                setProblem(error instanceof Error ? error.message : String(error));
              }
            }}
          >
            {refresh ? 'Update rules' : 'Import rules'}
          </button>
          <div className="preset-output-mapping">
            {roles.map((role) => (
              <label key={role.id} className="editor-field">
                <span>
                  {role.name}
                  {role.kind === 'balancer' ? ' (policy group)' : ''}
                </span>
                <RoutingOutputSelect
                  label={`${role.kind === 'balancer' ? 'Imported policy output' : 'Imported output'}: ${role.kind === 'port' ? role.name : role.tag}`}
                  role={role}
                  options={options}
                  value={resolved[role.id]}
                  fixed={fixedOutputs}
                  onChange={(id) => setBindings((old) => ({ ...old, [role.id]: id }))}
                />
              </label>
            ))}
          </div>
          {source.domainStrategy && !refresh && mode === 'replace' && (
            <label className="check-control">
              <input
                type="checkbox"
                checked={setStrategy}
                onChange={(e) => setSetStrategy(e.target.checked)}
              />{' '}
              Set graph routing domain strategy to {source.domainStrategy}
            </label>
          )}
          {!needsMatch && (
            <div className="preset-preview" aria-label="Imported rule preview">
              <ol>
                {source.rules.map((r, i) => (
                  <li key={i}>
                    <strong>
                      {r.name}
                      {r.enabled ? '' : ' (disabled)'}
                    </strong>
                    <span>
                      {roleNames.get(r.output)} ·{' '}
                      {ruleConditionSummary({ ...r, id: `preview-${i}` })}
                    </span>
                  </li>
                ))}
              </ol>
            </div>
          )}
          <p className="field-help">
            Unmatched traffic →{' '}
            {!refresh && mode === 'replace' && source.defaultOutput
              ? source.roles.find((r) => r.id === source.defaultOutput)?.name
              : table.outputs.find((o) => o.id === table.defaultOutput)?.name}
          </p>
          {source.notes
            .filter((n) => (!refresh && mode === 'replace') || !n.startsWith('Final catch-all'))
            .map((note) => (
              <p className="field-help" key={note}>
                {note}
              </p>
            ))}
          <p className="field-help">
            Connect new outputs before running. Apply changes commits this draft.
          </p>
        </>
      )}
    </div>
  );
}
