import { useLanguage } from '../language';
import useEditorSave from './useEditorSave';
import AdvancedSettings from './AdvancedSettings';
import { basicGlobalSettings } from '../graph/settingsLayout';
import TrafficDisplaySettings from './TrafficDisplaySettings';
import OutboundTestSettings from './OutboundTestSettings';
import UpdateDownloadOption from './UpdateDownloadOption';
import type { OutboundTests } from '../useOutboundTests';
import type { UpdateDownloadPreference } from '../useUpdateDownloadPreference';
import ResourceFields from './ResourceFields';
import { factoryResources, poolResourceKinds } from '../graph/resources';
import DiagnosticList, {
  useRequestedDiagnostic,
  useLocalDiagnosticFocus,
  draftNumberIssues,
} from './DiagnosticNavigation';
import useModalDialog from './useModalDialog';
import useFieldValidity from './useFieldValidity';
import { Search, Settings2, Undo2, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import {
  applyDefaults,
  defaultSections,
  defaultsProblems,
  effectiveDefaults,
  factoryDefaults,
  globalFields,
  resetCoreDefault,
} from '../graph/defaults';
import { diagnoseGraph } from '../graph/model';
import { largeGraph } from '../graph/analysis';
import useGraphAnalysis from '../useGraphAnalysis';
import type { Diagnostic, GlobalDefaults, GraphState, SettingValue } from '../graph/types';
import { SettingField } from './SettingField';
import { coreDefaultField, coreDefaultHint, configuredDefaultHint } from '../graph/coreDefaults';
import PolicyFields from './PolicyFields';
import { jsonEqual, jsonRecord, parseJson } from '../graph/xrayJson';
import {
  formatPoolSetting,
  isPoolResourceKey,
  isPoolSettingKey,
  poolResourceLabel,
  poolSettingKeys,
  type PoolSettingKey,
} from '../graph/poolSettings';
import { graphMetricsTag, updateImportedCoreDefaults } from '../graph/nativeCore';
import { DEFAULT_METRICS_TAG, occupiedTags, tagOverrideProblem } from '../graph/nodeTags';

const preferenceSections = [
  {
    id: 'outbound-tests',
    title: 'Outbound tests',
    keywords:
      'latency test url delay test udp test destination stun dns country exit ip speed test url bandwidth',
  },
  {
    id: 'updates',
    title: 'Updates',
    keywords: 'download updates directly installer wayrill connection',
  },
  {
    id: 'display',
    title: 'Traffic display',
    keywords: 'rate amount units statistics graph chart style bars sawtooth smooth',
  },
] as const;
const settingsSections = [...preferenceSections, ...defaultSections];

export default function GeneralSettings({
  graph,
  testSettings,
  updateDownload,
  onApply,
  onClose,
  initialSection,
}: {
  initialSection?: string;
  graph: GraphState;
  testSettings: OutboundTests['settings'];
  updateDownload: UpdateDownloadPreference;
  onApply: (defaults: GlobalDefaults) => void;
  onClose: () => void;
}) {
  const [testDraft, setTestDraft] = useState(testSettings.value);
  const testSettingsChanged = !jsonEqual(testDraft, testSettings.value);
  const { save, saveError } = useEditorSave(() => {
    if (!testSettingsChanged) onClose();
  });
  const requested = useRequestedDiagnostic();
  const { t } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const saved = graph.defaults ?? factoryDefaults();
  const [draft, setDraft] = useState(() => structuredClone(saved));
  const [defaultResources] = useState(factoryResources);
  const [section, setSection] = useState<string>(
    globalFields.find((f) => f.key === requested?.fieldKey)?.section ??
      (requested?.fieldKey === 'resources' ? 'resources' : (initialSection ?? 'inputs')),
  );
  const [search, setSearch] = useState('');
  const query = search.trim().toLowerCase();
  const visible = useMemo(() => {
    if (!query) return globalFields.filter((f) => f.section === section);
    const matches = globalFields.filter((f) =>
      [f.label, f.scope, f.help, f.key].join(' ').toLowerCase().includes(query),
    );
    // The tag field is available only when metrics are enabled.
    if (matches.some((f) => f.key === 'metricsTag'))
      return globalFields.filter((f) => f.key === 'metricsEnabled' || matches.includes(f));
    return matches;
  }, [query, section]);
  const showResources = query
    ? 'resource files sources geoip geosite auto-update'.includes(query)
    : section === 'resources';
  const visiblePreferences = preferenceSections.filter((item) =>
    query
      ? `${item.title.toLowerCase()} ${t(item.title).toLowerCase()} ${item.keywords}`.includes(
          query,
        )
      : item.id === section,
  );
  const showGraphControls = !!visible.length || showResources;
  const { invalid: invalidPolicy, report: policyValidity } = useFieldValidity();
  const [policyRevision, setPolicyRevision] = useState(0);
  const resetPolicyDraft = (key: string) => {
    if (key === 'policy') setPolicyRevision((revision) => revision + 1);
  };
  let policy: Record<string, unknown> | null = null;
  try {
    const value: unknown = parseJson(String(draft.settings.policy || '{}'));
    if (jsonRecord(value)) policy = value;
  } catch {
    /* The JSON field explains syntax errors. */
  }
  const numericIssues = draftNumberIssues(invalidPolicy, globalFields).map((issue) => ({
    ...issue,
    fieldKey: globalFields.find((f) => issue.controlId?.endsWith(`-${f.key}`))?.key ?? 'policy',
  }));
  const metrics = effectiveDefaults(draft);
  const tag = String(metrics.metricsTag);
  const metricsTagProblem =
    metrics.metricsEnabled && tag && tag !== graphMetricsTag(graph)
      ? tagOverrideProblem(
          tag,
          DEFAULT_METRICS_TAG,
          occupiedTags(graph, 'outbound', graph.xray?.optionsNodeId, false),
          4096,
        )
      : undefined;
  const issues: Diagnostic[] = [
    ...defaultsProblems(draft),
    ...numericIssues,
    ...(metricsTagProblem
      ? [
          {
            severity: 'error' as const,
            fieldKey: 'metricsTag',
            message: metricsTagProblem,
          },
        ]
      : []),
  ];
  const errors = issues.filter((i) => i.severity === 'error');
  const changed =
    !jsonEqual(draft.settings, saved.settings) ||
    !jsonEqual(draft.localPoolSettings ?? [], saved.localPoolSettings ?? []) ||
    !jsonEqual(draft.resources ?? defaultResources, saved.resources ?? defaultResources);
  const showDefaultsActions = showGraphControls || changed || numericIssues.length > 0;
  const large = showGraphControls && largeGraph(graph);
  const previewGraph = useMemo(() => {
    if (!showGraphControls || errors.length) return graph;
    try {
      return updateImportedCoreDefaults(graph, draft);
    } catch {
      return applyDefaults(graph, draft);
    }
  }, [graph, draft, errors.length, showGraphControls]);
  const analysis = useGraphAnalysis(previewGraph, large && !errors.length, 'nodes');
  const inheritedErrors = useMemo(() => {
    if (!showGraphControls || errors.length) return [];
    const issues = large ? analysis.issues : diagnoseGraph(previewGraph);
    return issues.filter((i) => i.severity === 'error' && i.nodeId);
  }, [previewGraph, errors.length, large, analysis.issues, showGraphControls]);
  const checkFailure = large && analysis.issues.find((i) => i.severity === 'error' && !i.nodeId);
  const [visited, setVisited] = useState<string[]>([]);
  const visibleKeys = useMemo(() => visible.map((f) => f.key), [visible]);
  useEffect(() => {
    setVisited((current) =>
      visibleKeys.every((key) => current.includes(key))
        ? current
        : [...new Set([...current, ...visibleKeys])],
    );
  }, [visibleKeys]);
  const focusIssue = useLocalDiagnosticFocus(dialog);
  const reviewLocal = (issue: Diagnostic) => {
    setSearch('');
    setSection(
      globalFields.find((f) => f.key === issue.fieldKey)?.section ??
        (issue.fieldKey === 'resources' ? 'resources' : 'core'),
    );
    focusIssue(issue);
  };
  function withPreference(defaults: GlobalDefaults, key: PoolSettingKey, own: boolean) {
    return {
      ...defaults,
      localPoolSettings: poolSettingKeys.filter((k) =>
        k === key ? own : defaults.localPoolSettings?.includes(k),
      ),
    };
  }
  const set = (key: string, value?: SettingValue) =>
    setDraft((current) => {
      const next =
        value === undefined
          ? resetCoreDefault(current, key)
          : { ...current, settings: { ...current.settings, [key]: value } };
      return graph.poolId && isPoolSettingKey(key) ? withPreference(next, key, true) : next;
    });
  const poolHints = new Map<string, string>(
    poolSettingKeys.flatMap((key) => {
      const value = graph.poolSettings?.[key];
      return value === undefined ? [] : [[key, formatPoolSetting(key, value)]];
    }),
  );
  function poolPreference(key: PoolSettingKey) {
    const own = !!draft.localPoolSettings?.includes(key);
    const published = poolHints.get(key);
    if (!graph.poolId) return null;
    return (
      <label className="check-control">
        <input
          type="checkbox"
          checked={own}
          onChange={(event) => {
            const checked = event.currentTarget.checked;
            setDraft((current) => withPreference(current, key, checked));
          }}
        />
        <span>
          Use my {isPoolResourceKey(key) ? poolResourceLabel(key).toLowerCase() : 'value'} on this
          computer{published && <small className="field-help">Pool value · {published}</small>}
        </span>
      </label>
    );
  }
  const fieldAvailable = (key: string) => key !== 'metricsTag' || metrics.metricsEnabled;
  const renderFields = (fields: typeof globalFields) => (
    <div className="field-grid defaults-field-grid">
      {fields
        .filter((f) => fieldAvailable(f.key))
        .map((f) => (
          <div
            className={
              'default-option' +
              (f.type === 'json' || f.type === 'textarea' || f.key === 'userAgent'
                ? ' wide-option'
                : '')
            }
            key={f.key}
            hidden={!visibleKeys.includes(f.key)}
          >
            <div className="default-scope">
              <span
                className={
                  Object.hasOwn(draft.settings, f.key) ? 'override-badge' : 'inherited-badge'
                }
              >
                {Object.hasOwn(draft.settings, f.key)
                  ? draft.settings[f.key] === ''
                    ? 'App setting · blank'
                    : 'App setting'
                  : 'Xray default'}
              </span>
              <button
                type="button"
                className="secondary-button button--small"
                disabled={!Object.hasOwn(draft.settings, f.key)}
                aria-label={'Use Xray default for ' + f.label}
                onClick={() => {
                  set(f.key);
                  resetPolicyDraft(f.key);
                }}
              >
                Use Xray default
              </button>
              <button
                type="button"
                className="secondary-button button--small"
                title={'Restore factory value for ' + f.label}
                aria-label={'Restore factory ' + f.label}
                disabled={draft.settings[f.key] === f.defaultValue}
                onClick={() => {
                  set(f.key, f.defaultValue);
                  resetPolicyDraft(f.key);
                }}
              >
                <Undo2 size={11} /> Factory
              </button>
            </div>
            <SettingField
              hint={coreDefaultHint(coreDefaultField(f.key))}
              effectiveText={
                draft.settings[f.key] === 0 && configuredDefaultHint(f.key, 0) !== '0'
                  ? configuredDefaultHint(f.key, 0)
                  : undefined
              }
              inherited={!Object.hasOwn(draft.settings, f.key)}
              onValidity={policyValidity}
              onInherit={() => {
                set(f.key);
                resetPolicyDraft(f.key);
              }}
              field={{ ...f, key: 'global-' + f.key }}
              value={draft.settings[f.key]}
              issues={issues.filter((i) => i.fieldKey === f.key && !i.controlId)}
              messagePrefix="Global defaults: "
              onChange={(value) => {
                set(f.key, value === '' ? undefined : value);
                resetPolicyDraft(f.key);
              }}
            />
            {isPoolSettingKey(f.key) && poolPreference(f.key)}
            {f.key === 'policy' && policy && (
              <PolicyFields
                key={policyRevision}
                policy={policy}
                idPrefix="global-policy"
                onValidity={policyValidity}
                onChange={(value) => set('policy', JSON.stringify(value, null, 2))}
              />
            )}
          </div>
        ))}
    </div>
  );
  useModalDialog(dialog);
  return (
    <dialog
      ref={dialog}
      className="rule-editor-window defaults-window"
      aria-labelledby="defaults-title"
      onCancel={onClose}
      onClose={onClose}
    >
      <div className="rule-editor-titlebar">
        <h2 id="defaults-title">
          <Settings2 size={18} /> {t('General settings')}
        </h2>
        <button className="icon-button" aria-label="Close general settings" onClick={onClose}>
          <X size={18} />
        </button>
      </div>
      <div className="action-row defaults-search">
        <label className="search-control">
          <Search size={15} aria-hidden="true" />
          <input
            autoComplete="off"
            aria-label={t('Search general settings')}
            placeholder="Search settings, transport or scope…"
            value={search}
            onChange={(e) => {
              setSearch(e.target.value);
              if (content.current) content.current.scrollTop = 0;
            }}
          />
        </label>
      </div>
      <div className="defaults-columns">
        <nav className="defaults-navigation" aria-label="Settings categories">
          {settingsSections.map((s) => (
            <button
              key={s.id}
              aria-pressed={!query && section === s.id}
              onClick={() => {
                setSection(s.id);
                setSearch('');
                if (content.current) content.current.scrollTop = 0;
              }}
            >
              <span>{t(s.title)}</span>
              {s.id === 'outbound-tests' && testSettingsChanged && <small>Unsaved</small>}
            </button>
          ))}
        </nav>
        <div className="defaults-content" ref={content}>
          {!query && showGraphControls && section !== 'resources' && (
            <div className="defaults-category-heading">
              <h3>{defaultSections.find((s) => s.id === section)?.title}</h3>
              <p>{defaultSections.find((s) => s.id === section)?.description}</p>
            </div>
          )}
          {showResources && (
            <>
              {poolSettingKeys.filter(isPoolResourceKey).map((key) => (
                <div key={key}>{poolPreference(key)}</div>
              ))}
              <ResourceFields
                value={draft.resources ?? defaultResources}
                onChange={(resources) =>
                  setDraft((current) => {
                    let next: GlobalDefaults = { ...current, resources };
                    if (graph.poolId) {
                      const original = current.resources ?? defaultResources;
                      for (const key of poolSettingKeys.filter(isPoolResourceKey)) {
                        const primary = (file: (typeof resources.files)[number]) =>
                          file.kind === poolResourceKinds[key] && file.enabled;
                        if (
                          original.files.find(primary)?.name !== resources.files.find(primary)?.name
                        )
                          next = withPreference(next, key, true);
                      }
                    }
                    return next;
                  })
                }
              />
            </>
          )}
          {preferenceSections.map((item) => (
            <section key={item.id} hidden={!visiblePreferences.includes(item)}>
              <div className="defaults-category-heading">
                <h3>{t(item.title)}</h3>
                {item.id !== 'outbound-tests' && <p>Changes apply immediately.</p>}
              </div>
              {item.id === 'outbound-tests' ? (
                <OutboundTestSettings
                  draft={testDraft}
                  changed={testSettingsChanged}
                  onChange={setTestDraft}
                  onSave={testSettings.save}
                />
              ) : item.id === 'updates' ? (
                <UpdateDownloadOption preference={updateDownload} />
              ) : (
                <TrafficDisplaySettings />
              )}
            </section>
          ))}
          {defaultSections.map((category) => {
            const retained = globalFields.filter(
                (f) =>
                  f.section === category.id &&
                  (visibleKeys.includes(f.key) || visited.includes(f.key)),
              ),
              basic = retained.filter(
                (f) => category.id === 'advanced' || basicGlobalSettings.has(f.key),
              ),
              advanced = retained.filter(
                (f) => category.id !== 'advanced' && !basicGlobalSettings.has(f.key),
              );
            if (!retained.length) return null;
            const active = retained.some((f) => visibleKeys.includes(f.key));
            const advancedMatches = advanced.filter(
              (f) => visibleKeys.includes(f.key) && fieldAvailable(f.key),
            );
            return (
              <section key={category.id} hidden={!active} className="defaults-settings-group">
                {!!query && <h3>{category.title}</h3>}
                {!!basic.length && renderFields(basic)}
                {!!advanced.length && (
                  <AdvancedSettings
                    configured={advancedMatches
                      .filter((f) => Object.hasOwn(draft.settings, f.key))
                      .map((f) => f.label)}
                    hidden={!advancedMatches.length}
                    reveal={!!query && advancedMatches.length > 0}
                  >
                    {renderFields(advanced)}
                  </AdvancedSettings>
                )}
              </section>
            );
          })}
          {!showGraphControls && !visiblePreferences.length && (
            <p className="empty-state">No matching settings.</p>
          )}
          {showGraphControls && large && analysis.pending && (
            <p role="status">Checking affected nodes…</p>
          )}
          {showGraphControls && checkFailure && <p role="alert">{checkFailure.message}</p>}
          {showGraphControls && !!inheritedErrors.length && (
            <div className="notice notice--warning defaults-impact-warning" role="status">
              <strong>
                {inheritedErrors.length} node configuration issue(s) after these defaults
              </strong>
              <p>
                Review the affected nodes before compiling. Saving defaults keeps unfinished node
                drafts.
              </p>
              {inheritedErrors.slice(0, 3).map((i, index) => (
                <p key={index}>{i.message}</p>
              ))}
            </div>
          )}
        </div>
      </div>
      {showDefaultsActions && !!errors.length && (
        <div className="rule-editor-diagnostics" role="alert">
          <DiagnosticList issues={errors} onIssue={reviewLocal} local />
        </div>
      )}
      {showDefaultsActions && saveError && (
        <p className="notice notice--error" role="alert">
          {saveError}
        </p>
      )}
      {showDefaultsActions ? (
        <div className="rule-editor-footer">
          <button className="secondary-button" onClick={onClose}>
            {t('Cancel')}
          </button>
          <button
            className="primary-button"
            disabled={!!errors.length || Object.values(invalidPolicy).some(Boolean) || !changed}
            onClick={() => save(() => onApply(draft))}
          >
            {t('Save defaults')}
          </button>
        </div>
      ) : (
        <div className="rule-editor-footer">
          <button className="secondary-button" onClick={onClose}>
            Close
          </button>
        </div>
      )}
    </dialog>
  );
}
