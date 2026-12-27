import { oneOf } from '@wayrill/core/xrayJson';
import { invoke } from '@tauri-apps/api/core';
import { useState, useRef, useEffect, useMemo } from 'react';
import { Plus, RefreshCw, Trash2, FolderOpen, Download } from 'lucide-react';
import {
  parseApplicationSelectors,
  writeApplicationIdentity,
  type ApplicationSelector,
} from '../graph/applications';
import { exportFile } from '../exportFile';
import { useWindowsCatalog, type WindowsCatalog } from './useWindowsCatalog';
import { desktopServiceAvailable, errorText, serviceCall } from '../serviceClient';
import { applicationChoices } from './applicationChoices';
type Selection = {
  rows: ApplicationSelector[];
  onChange: (rows: ApplicationSelector[]) => void;
};
type PickerProps = Selection & { portableNamesOnly?: boolean };

export default function ApplicationSelectors(props: PickerProps) {
  const windows = useWindowsCatalog();
  return <ApplicationPicker {...props} windows={windows} />;
}

export function ApplicationPicker({
  rows,
  onChange,
  portableNamesOnly = false,
  windows,
  expanded = false,
}: PickerProps & {
  windows: ReturnType<typeof useWindowsCatalog>;
  expanded?: boolean;
}) {
  const latest = useRef({ rows, onChange });
  latest.current = { rows, onChange };
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const [loopbackBusy, setLoopbackBusy] = useState(false),
    [bulkError, setBulkError] = useState('');
  const [packageNames, setPackageNames] = useState<Record<string, string>>({});
  const { available, catalog, error, loading, refresh } = windows;
  const [kind, setKind] = useState<ApplicationSelector['kind']>('process');
  const [mode, setMode] = useState<ApplicationSelector['mode']>('name');
  const [children, setChildren] = useState(false),
    [value, setValue] = useState(''),
    [search, setSearch] = useState('');
  const [page, setPage] = useState(0);
  const [picking, setPicking] = useState(false),
    [pickerError, setPickerError] = useState('');
  async function browse() {
    setPicking(true);
    setPickerError('');
    try {
      const choice = await invoke<string | null>('process_picker', { mode });
      if (choice !== null) setValue(choice);
    } catch (e) {
      setPickerError(errorText(e));
    } finally {
      setPicking(false);
    }
  }
  const choices = useMemo(
    () => applicationChoices(catalog, rows, kind, mode),
    [catalog, rows, kind, mode],
  );
  const needle = search.trim().toLowerCase();
  const filtered = needle
    ? choices.filter((p) => `${p.name} ${p.detail} ${p.value}`.toLowerCase().includes(needle))
    : choices;
  const currentPage = Math.min(page, Math.max(0, Math.ceil(filtered.length / 50) - 1));
  const add = (values: string[], manual = false) => {
    const matchMode = kind === 'process' ? mode : 'name';
    const includeChildren = kind !== 'service' && children;
    const pending = new Map(values.map((v) => [v.trim().toLowerCase(), v.trim()]));
    const selected = rows.map((r) => {
      if (
        r.kind !== kind ||
        r.mode !== matchMode ||
        r.children !== includeChildren ||
        !pending.delete(r.value.toLowerCase())
      )
        return r;
      return { ...r, enabled: true };
    });
    const additions = Array.from(pending.values(), (value) => ({
      kind,
      value,
      mode: matchMode,
      children: includeChildren,
      enabled: true,
    }));
    try {
      parseApplicationSelectors(additions);
      if (selected.length + additions.length > 4096)
        throw new Error('Choose at most 4,096 application selectors.');
    } catch (e) {
      setBulkError(errorText(e));
      return;
    }
    setBulkError('');
    onChange([...selected, ...additions]);
    if (manual) setValue('');
  };
  async function addExemptPackages() {
    setLoopbackBusy(true);
    setBulkError('');
    try {
      const snapshot = await serviceCall<{
        packages: { family: string; name: string; enabled: boolean }[];
      }>('windows.loopback.get');
      if (!mounted.current) return;
      setPackageNames(
        Object.fromEntries(snapshot.packages.map((p) => [p.family.toLowerCase(), p.name])),
      );
      const current = latest.current.rows;
      const selected = new Set(
        current.filter((r) => r.kind === 'package').map((r) => r.value.toLowerCase()),
      );
      const additions = snapshot.packages
        .filter((p) => p.enabled && !selected.has(p.family.toLowerCase()))
        .map((p) => ({
          kind: 'package' as const,
          value: p.family,
          mode: 'name' as const,
          children: false,
          enabled: true,
        }));
      if (current.length + additions.length > 4096) {
        setBulkError('Choose at most 4,096 application selectors.');
        return;
      }
      const enabled = new Set(
        snapshot.packages.filter((p) => p.enabled).map((p) => p.family.toLowerCase()),
      );
      latest.current.onChange([
        ...current.map((r) =>
          r.kind === 'package' && enabled.has(r.value.toLowerCase()) ? { ...r, enabled: true } : r,
        ),
        ...additions,
      ]);
    } catch (e) {
      if (mounted.current) setBulkError(errorText(e));
    } finally {
      if (mounted.current) setLoopbackBusy(false);
    }
  }
  return (
    <fieldset className="editor-panel application-selectors" data-diagnostic-field="applications">
      {!expanded && <legend>Processes, Windows apps & services</legend>}
      {!expanded && (
        <p className="field-help">
          Local inputs match process names and paths. TUN also matches child processes, Windows apps
          and services.
        </p>
      )}
      <div className="form-row capture-picker-header">
        <select
          className="text-control"
          aria-label="Application type"
          disabled={picking}
          value={kind}
          onChange={(e) => {
            if (!oneOf(['process', 'package', 'service'], e.target.value)) return;
            setKind(e.target.value);
            setPickerError('');
            setBulkError('');
            setValue('');
            setSearch('');
            setPage(0);
          }}
        >
          <option value="process">Process</option>
          <option value="package">Windows app</option>
          <option value="service">Windows service</option>
        </select>
        {kind === 'process' && !portableNamesOnly && (
          <select
            className="text-control"
            aria-label="Process match"
            disabled={picking}
            value={mode}
            onChange={(e) => {
              if (!oneOf(['name', 'path', 'folder'], e.target.value)) return;
              setMode(e.target.value);
              setPickerError('');
              setBulkError('');
              setValue('');
              setPage(0);
            }}
          >
            <option value="name">Executable name</option>
            <option value="path">Full executable path</option>
            <option value="folder">Folder</option>
          </select>
        )}
        {kind !== 'service' && (
          <label className="check-control">
            <input
              autoComplete="off"
              type="checkbox"
              checked={children}
              onChange={(e) => setChildren(e.target.checked)}
            />{' '}
            Include child processes
          </label>
        )}
        <button className="secondary-button" disabled={loading || !available} onClick={refresh}>
          <RefreshCw size={13} /> Refresh
        </button>
      </div>
      {(error || pickerError || bulkError) && (
        <p role="alert">{bulkError || pickerError || error}</p>
      )}
      {kind === 'package' && desktopServiceAvailable() && (
        <div className="form-row capture-picker-header">
          <button
            className="secondary-button"
            disabled={loopbackBusy}
            onClick={() => void addExemptPackages()}
          >
            Add loopback-exempt apps
          </button>
        </div>
      )}
      <div className="form-row capture-picker-header">
        <input
          className="text-control"
          autoComplete="off"
          aria-label="Application selector"
          disabled={picking}
          placeholder={
            kind === 'process'
              ? mode === 'name'
                ? 'example.exe'
                : 'Absolute path'
              : kind === 'package'
                ? 'Microsoft.WindowsCalculator_8wekyb3d8bbwe'
                : 'Service name, e.g. Dnscache'
          }
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            setBulkError('');
            setPickerError('');
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.nativeEvent.isComposing && value.trim()) {
              e.preventDefault();
              add([value], true);
            }
          }}
        />
        {kind === 'process' && (
          <button
            className="secondary-button"
            disabled={picking || !available}
            onClick={() => void browse()}
            title={
              available ? 'Select an executable or folder' : 'Available in the Windows desktop app'
            }
          >
            <FolderOpen size={13} /> Browse…
          </button>
        )}
        <button
          className="secondary-button"
          disabled={!value.trim() || rows.length >= 4096}
          onClick={() => add([value], true)}
        >
          <Plus size={13} /> Add
        </button>
      </div>
      <details className="disclosure" open={expanded && available}>
        <summary>Choose from this PC</summary>
        <div className="form-row capture-picker-header">
          <input
            className="text-control"
            autoComplete="off"
            aria-label="Search applications"
            value={search}
            onChange={(e) => {
              setSearch(e.target.value);
              setPage(0);
            }}
            placeholder="Search"
          />
          <button
            className="secondary-button"
            disabled={!filtered.length}
            onClick={() => add(filtered.map((p) => p.value))}
          >
            Add all results
          </button>
          {!needle && (
            <button
              className="secondary-button"
              disabled={!rows.some((r) => r.kind === kind && r.enabled)}
              onClick={() =>
                onChange(rows.map((r) => (r.kind === kind ? { ...r, enabled: false } : r)))
              }
            >
              Disable all{' '}
              {kind === 'process' ? 'processes' : kind === 'package' ? 'Windows apps' : 'services'}
            </button>
          )}
        </div>
        <div className="choice-list capture-picker-list">
          {!filtered.length && (
            <p className="field-help" role="status">
              {!available
                ? 'Open the Windows desktop app to browse this PC.'
                : loading
                  ? 'Reading apps on this PC…'
                  : error
                    ? 'Refresh to try again, or enter an identity above.'
                    : kind === 'process' && !search
                      ? 'No available processes. Open the app and refresh, or use Browse.'
                      : 'No matching apps available.'}
            </p>
          )}
          {filtered.slice(currentPage * 50, currentPage * 50 + 50).map((p) => (
            <label
              key={`${p.name}|${p.detail}`}
              className="check-control choice-row choice-row--compact application-choice"
              title={`${p.name} · ${p.detail}`}
            >
              <input
                autoComplete="off"
                type="checkbox"
                checked={false}
                onChange={() => add([p.value])}
              />
              <span className="item-content item-content--inline">
                <strong>{p.name}</strong>
                {p.detail.toLowerCase() !== p.name.toLowerCase() && <small>{p.detail}</small>}
              </span>
            </label>
          ))}
        </div>
        {filtered.length > 50 && (
          <div className="action-row compact-controls pagination">
            <button
              className="secondary-button"
              disabled={!currentPage}
              onClick={() => setPage(currentPage - 1)}
            >
              Previous
            </button>
            <span>{filtered.length} available</span>
            <button
              className="secondary-button"
              disabled={(currentPage + 1) * 50 >= filtered.length}
              onClick={() => setPage(currentPage + 1)}
            >
              Next
            </button>
          </div>
        )}
      </details>
      <ApplicationSelectionList
        rows={rows}
        onChange={onChange}
        catalog={catalog}
        packageNames={packageNames}
      />
    </fieldset>
  );
}

export function ApplicationSelectionList({
  rows,
  onChange,
  catalog,
  packageNames,
}: Selection & { catalog: WindowsCatalog | null; packageNames?: Record<string, string> }) {
  const [exportError, setExportError] = useState('');
  const names = useMemo(
    () => ({
      package: new Map(catalog?.packages.map((p) => [p.family.toLowerCase(), p.name])),
      service: new Map(catalog?.services.map((p) => [p.name.toLowerCase(), p.displayName])),
    }),
    [catalog],
  );
  const nameFor = (r: ApplicationSelector) =>
    r.kind === 'process'
      ? undefined
      : (names[r.kind].get(r.value.toLowerCase()) ??
        (r.kind === 'package' ? packageNames?.[r.value.toLowerCase()] : undefined));
  return (
    <div className="capture-selector-list">
      {exportError && <p role="alert">{exportError}</p>}
      {rows.map((r, i) => (
        <div key={i} className="application-selector-row">
          <input
            autoComplete="off"
            type="checkbox"
            aria-label={`Enable ${r.value}`}
            checked={r.enabled}
            onChange={(e) =>
              onChange(rows.map((v, j) => (j === i ? { ...v, enabled: e.target.checked } : v)))
            }
          />
          <span className="item-content" title={r.value}>
            {r.kind === 'process' ? (
              <strong>{r.value}</strong>
            ) : nameFor(r) ? (
              <>
                <strong>{nameFor(r)}</strong>
                <small>{r.value}</small>
              </>
            ) : (
              <>
                {r.kind} · {r.value}
              </>
            )}
          </span>
          {r.kind !== 'service' && (
            <label className="check-control check-control--compact">
              <input
                autoComplete="off"
                type="checkbox"
                aria-label={`Children of ${r.value}`}
                checked={r.children}
                onChange={(e) =>
                  onChange(rows.map((v, j) => (j === i ? { ...v, children: e.target.checked } : v)))
                }
              />{' '}
              Children
            </label>
          )}
          <span className="application-selector-actions">
            <button
              type="button"
              className="icon-button"
              title="Export app identity"
              aria-label={`Export identity for ${r.value}`}
              onClick={() => {
                try {
                  setExportError('');
                  const identity = {
                    id: crypto.randomUUID(),
                    name: (
                      nameFor(r) ||
                      r.value
                        .replace(/[\\/]+$/, '')
                        .split(/[\\/]/)
                        .at(-1) ||
                      r.value
                    ).slice(0, 128),
                    identities: r.kind === 'process' ? [] : [{ kind: r.kind, value: r.value }],
                  };
                  void exportFile(
                    'wayrill-app-identity.json',
                    writeApplicationIdentity(identity),
                  ).catch((error) => setExportError(errorText(error)));
                } catch (error) {
                  setExportError(errorText(error));
                }
              }}
            >
              <Download size={13} />
            </button>
            <button
              className="icon-button"
              aria-label={`Remove ${r.value}`}
              onClick={() => onChange(rows.filter((_, j) => i !== j))}
            >
              <Trash2 size={13} />
            </button>
          </span>
        </div>
      ))}
    </div>
  );
}
