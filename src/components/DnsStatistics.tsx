import { RotateCcw } from 'lucide-react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { readDnsServers, type DnsServer } from '../graph/dns';
import { isUdpResolver } from '../graph/dnsTransport';
import type { RuntimeCompilation } from '../graph/runtime';
import type { RuleNode } from '../graph/types';
import { serviceCall, errorText } from '../serviceClient';
import type { Contracts } from '../serviceMethods';
import { useLiveSnapshot, type RuntimeController } from '../useRuntime';

export type DnsStatisticsSource = {
  runtime: Pick<RuntimeController, 'connected' | 'snapshot' | 'capabilities'>;
  applied: RuntimeCompilation['resolverActivity'];
};

type Request = Contracts['traffic.dns'][0];
type Result = Contracts['traffic.dns'][1];
type Rows = Extract<Result, { pending: false }>['rows'];
const count = new Intl.NumberFormat();
const percent = new Intl.NumberFormat(undefined, { style: 'percent', maximumFractionDigits: 2 });
const duration = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const date = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });

function endpoint({ address, port }: DnsServer) {
  if (!isUdpResolver(address)) return address;
  return (address.includes(':') ? '[' + address + ']' : address) + ':' + (port || 53);
}

// The same entry can appear in several preferences and again as fallback.
// Combine durations and counts first, so a quiet branch cannot skew the mean.
function combined(rows: Rows, slots: string[]) {
  let replies = 0,
    failed = 0,
    cached = 0,
    micros = 0;
  for (const id of slots) {
    if (!Object.hasOwn(rows, id)) return null;
    const row = rows[id];
    replies += row.replies;
    failed += row.failed;
    cached += row.cached;
    micros += row.micros;
  }
  return {
    lookups: replies + failed,
    failed,
    cached,
    ms: replies ? micros / replies / 1000 : null,
  };
}

export default function DnsStatistics({
  source: { runtime, applied },
  node,
  draft,
}: {
  source: DnsStatisticsSource;
  node: RuleNode;
  draft: DnsServer[];
}) {
  const snapshot = useLiveSnapshot(runtime.snapshot, runtime.connected);
  const generation = snapshot?.core.generation,
    revision = snapshot?.config.revision,
    instanceId = snapshot?.instanceId;
  const servers = useMemo(() => readDnsServers(node.data.settings), [node.data.settings]);
  const slots = useMemo(() => {
    const byEntry = new Map<string, string[]>();
    for (const [id, { server }] of Object.entries(applied ?? {})) {
      if (server?.nodeId !== node.id) continue;
      const existing = byEntry.get(server.entryId);
      if (existing) existing.push(id);
      else byEntry.set(server.entryId, [id]);
    }
    return byEntry;
  }, [applied, node.id]);
  const request = useMemo(
    () =>
      instanceId && generation != null && revision != null && slots.size
        ? { instanceId, generation, revision, ids: [...slots.values()].flat() }
        : null,
    [instanceId, generation, revision, slots],
  );
  let message = '';
  if (!runtime.connected) message = 'Service offline.';
  else if (!runtime.capabilities.includes('xray.statistics.dns'))
    message = 'Update the networking service to see DNS statistics.';
  else if (snapshot?.core.state !== 'running') message = 'Start routing to collect DNS statistics.';
  else if (
    !applied ||
    revision !== runtime.snapshot?.config.revision ||
    instanceId !== runtime.snapshot?.instanceId
  )
    message = 'Statistics are available when this graph matches the applied configuration.';
  else if (!slots.size) message = 'This group has no active servers in the running configuration.';
  if (message || !request)
    return (
      <p className="field-message dns-statistics">{message || 'Waiting for DNS statistics…'}</p>
    );
  return (
    <LiveStatistics
      key={JSON.stringify(request)}
      request={request}
      slots={slots}
      servers={servers}
      edited={JSON.stringify(draft) !== JSON.stringify(servers)}
      sample={snapshot?.traffic?.sampleId}
    />
  );
}

function LiveStatistics({
  request,
  slots,
  servers,
  edited,
  sample,
}: {
  request: Request;
  slots: Map<string, string[]>;
  servers: DnsServer[];
  edited: boolean;
  sample?: number;
}) {
  const [result, setResult] = useState<Result>();
  const [error, setError] = useState('');
  const [resetting, setResetting] = useState(false);
  const [resetError, setResetError] = useState('');
  const active = useRef<symbol | null>(null);
  // Follow the service's existing sample cadence only while this tab is visible.
  // The component is keyed by the applied request. Coalesce slow reads and
  // discard an outstanding read if a reset starts before its reply arrives.
  const read = useCallback(() => {
    if (document.hidden || active.current) return;
    const token = Symbol();
    active.current = token;
    void serviceCall('traffic.dns', request).then(
      (value) => {
        if (active.current !== token) return;
        active.current = null;
        setResult(value);
        setError('');
      },
      (e) => {
        if (active.current !== token) return;
        active.current = null;
        setResult(undefined);
        setError(errorText(e));
      },
    );
  }, [request]);
  useEffect(() => {
    read();
    document.addEventListener('visibilitychange', read);
    return () => document.removeEventListener('visibilitychange', read);
  }, [read, sample]);
  const reset = async () => {
    active.current = Symbol();
    setResetting(true);
    setResetError('');
    try {
      setResult(await serviceCall('traffic.resetDns', request));
      setError('');
    } catch (e) {
      setResetError(errorText(e));
    } finally {
      active.current = null;
      setResetting(false);
    }
  };
  const rows = result && !result.pending ? result.rows : null;
  const start = rows ? Object.values(rows).at(0)?.sinceMs : undefined;
  return (
    <div className="dns-statistics">
      <div className="dns-statistics-header">
        <span role="status">
          {start ? (
            <>
              Since <time dateTime={new Date(start).toISOString()}>{date.format(start)}</time>
            </>
          ) : result?.pending ? (
            'Waiting for the next sample…'
          ) : error ? (
            ''
          ) : (
            'Loading DNS statistics…'
          )}
        </span>
        <button
          type="button"
          className="secondary-button"
          title="Reset DNS measurements for this group only"
          disabled={!rows || resetting}
          onClick={() => void reset()}
        >
          <RotateCcw size={14} />
          Reset DNS counters
        </button>
      </div>
      {(error || resetError) && (
        <p className="notice notice--error" role="alert">
          {error || resetError}
        </p>
      )}
      {edited && (
        <p className="field-message">
          Showing the applied server list. Unsaved changes are excluded.
        </p>
      )}
      {rows && (
        <div className="traffic-table-scroll">
          <table
            aria-label="DNS server statistics"
            className="data-table traffic-table dns-statistics-table"
          >
            <thead>
              <tr>
                <th scope="col">DNS server</th>
                <th scope="col" title="Completed uncached lookups, including failures">
                  Lookups
                </th>
                <th scope="col" title="Answers served by Xray’s cache">
                  Cache hits
                </th>
                <th
                  scope="col"
                  title="Average time for a valid, uncached reply, including negative answers"
                >
                  Avg. response
                </th>
                <th
                  scope="col"
                  title="Timeouts and resolver errors divided by completed uncached lookups"
                >
                  Failure rate
                </th>
              </tr>
            </thead>
            <tbody>
              {servers.map((server) => {
                const ids = slots.get(server.id);
                const values = ids ? combined(rows, ids) : null;
                const address = endpoint(server);
                return (
                  <tr key={server.id}>
                    <th scope="row">
                      {server.name || address}
                      {server.name && server.name !== address && <small>{address}</small>}
                    </th>
                    {values ? (
                      <>
                        <td>{count.format(values.lookups)}</td>
                        <td>{count.format(values.cached)}</td>
                        <td>
                          {values.ms == null
                            ? '—'
                            : values.ms < 0.01
                              ? '<0.01 ms'
                              : duration.format(values.ms) + ' ms'}
                        </td>
                        <td className={values.failed ? 'priority-loss' : undefined}>
                          {values.lookups ? percent.format(values.failed / values.lookups) : '—'}
                          {!!values.failed && <small>{count.format(values.failed)} failed</small>}
                        </td>
                      </>
                    ) : (
                      <td colSpan={4}>
                        {!server.enabled ? 'Disabled' : ids ? 'Unavailable' : 'Not in use'}
                      </td>
                    )}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
