import { useEffect, useRef, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import { desktopServiceAvailable, errorText, serviceCall } from '../serviceClient';
import LoopbackPackageList from './LoopbackPackageList';
interface LoopbackSnapshot {
  version: string;
  packages: {
    family: string;
    name: string;
    publisher: string;
    enabled: boolean;
  }[];
  unmatched: string[];
}
export default function WindowsCaptureSettings({
  onMutationChange,
}: {
  onMutationChange?: (changing: boolean) => void;
}) {
  const [permissions, setPermissions] = useState<LoopbackSnapshot | null>(null),
    [checked, setChecked] = useState<Record<string, boolean>>({}),
    [search, setSearch] = useState(''),
    [operation, setOperation] = useState<'load' | 'apply' | null>(null),
    [error, setError] = useState(''),
    [notice, setNotice] = useState('');
  const mounted = useRef(true);
  const busy = operation !== null;
  const changing = operation === 'apply';
  useEffect(() => {
    onMutationChange?.(changing);
    return () => onMutationChange?.(false);
  }, [changing, onMutationChange]);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const load = async () => {
    setOperation('load');
    setError('');
    setNotice('');
    try {
      const value = await serviceCall<LoopbackSnapshot>('windows.loopback.get');
      if (mounted.current) {
        setPermissions(value);
        setChecked(Object.fromEntries(value.packages.map((p) => [p.family, p.enabled])));
      }
    } catch (e) {
      if (mounted.current) setError(errorText(e));
    } finally {
      if (mounted.current) setOperation(null);
    }
  };
  useEffect(() => {
    if (desktopServiceAvailable()) void load();
  }, []);
  const rows =
    permissions?.packages.filter((p) =>
      (p.name + ' ' + p.family + ' ' + p.publisher).toLowerCase().includes(search.toLowerCase()),
    ) ?? [];
  const changes =
    permissions?.packages
      .filter((p) => checked[p.family] !== p.enabled)
      .map((p) => ({ family: p.family, enabled: checked[p.family] })) ?? [];
  const apply = async () => {
    if (!permissions || !changes.length) return;
    setOperation('apply');
    setError('');
    try {
      const value = await serviceCall<LoopbackSnapshot>('windows.loopback.set', {
        expectedVersion: permissions.version,
        changes,
      });
      if (mounted.current) {
        setPermissions(value);
        setChecked(Object.fromEntries(value.packages.map((p) => [p.family, p.enabled])));
        setNotice(`Updated ${changes.length} package permissions.`);
      }
    } catch (e) {
      if (mounted.current) setError(errorText(e));
    } finally {
      if (mounted.current) setOperation(null);
    }
  };
  return (
    <div
      className="windows-settings-embedded windows-loopback-settings"
      role="group"
      aria-label="Loopback exemptions"
    >
      <div className="windows-settings-body">
        <p className="field-help">
          Loopback permissions are system-wide and remain after Wayrill stops. Apply permissions
          changes the selected packages; unmatched exemptions are preserved.
        </p>
        <input
          className="text-control"
          aria-label="Search loopback packages"
          placeholder="Search Windows apps"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        <div className="form-row capture-picker-header">
          <button
            className="secondary-button"
            disabled={busy || !desktopServiceAvailable()}
            onClick={() => void load()}
          >
            <RefreshCw size={13} /> Refresh
          </button>
          <button
            className="secondary-button"
            disabled={busy}
            onClick={() =>
              setChecked((c) => ({
                ...c,
                ...Object.fromEntries(rows.map((p) => [p.family, true])),
              }))
            }
          >
            Enable visible
          </button>
          <button
            className="secondary-button"
            disabled={busy}
            onClick={() =>
              setChecked((c) => ({
                ...c,
                ...Object.fromEntries(rows.map((p) => [p.family, false])),
              }))
            }
          >
            Disable visible
          </button>
          <button
            className="primary-button"
            disabled={busy || !changes.length}
            onClick={() => void apply()}
          >
            {busy
              ? operation === 'apply'
                ? 'Applying…'
                : 'Loading…'
              : `Apply permissions${changes.length ? ` (${changes.length})` : ''}`}
          </button>
        </div>
        <LoopbackPackageList
          rows={rows.map((p) => ({ ...p, enabled: checked[p.family] ?? p.enabled }))}
          disabled={busy}
          onChange={(family, enabled) => setChecked((c) => ({ ...c, [family]: enabled }))}
        />
        <p className="field-help">
          {permissions
            ? `${permissions.packages.length} installed packages · ${permissions.unmatched.length} unmatched exemptions · ${changes.length} pending changes`
            : busy
              ? 'Loading permissions…'
              : 'Available in the Windows desktop app.'}
        </p>
        {notice && <p role="status">{notice}</p>}
      </div>
      {error && (
        <p className="notice notice--error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
