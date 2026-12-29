import { EditorTabs, EditorTabPanels, useEditorTabs } from './EditorTabs';
import TrafficDisplaySettings from './TrafficDisplaySettings';
import { useTrafficDisplay } from '../trafficDisplay';
import { focusMovedOutside } from './focusBoundary';
import useModalDialog from './useModalDialog';
import {
  RotateCcw,
  Activity,
  ArrowDown,
  ArrowUp,
  ChevronsUpDown,
  Pause,
  Play,
  SlidersHorizontal,
  X,
} from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { useLiveSnapshot, type RuntimeController } from '../useRuntime';
import useTrafficHistory from '../useTrafficHistory';
import useTrafficEndpoints from '../useTrafficEndpoints';
import { LIMITS } from '../limits';
import {
  formatBytes,
  formatRate,
  type TrafficSnapshot,
  type TrafficPoint,
  type TrafficSortColumn,
} from '../traffic';
import { sampleTime, trafficStatus } from '../trafficPresentation';
import TrafficPriorityPanel from './TrafficPriorityPanel';
import TrafficChart from './TrafficChart';
import {
  loadTrafficSortPreferences,
  saveTrafficSortPreferences,
  sortTrafficEndpoints,
} from '../trafficSorting';
import { endpointDisplayName, type DisplayNames } from '../graph/displayNames';

type EndpointView = Pick<
  ReturnType<typeof useTrafficEndpoints>,
  'rows' | 'total' | 'offset' | 'paged' | 'fresh' | 'error'
>;
type PausedView = {
  timestamp: number;
  context: string;
  traffic: TrafficSnapshot | undefined;
  points: TrafficPoint[];
  endpoints: EndpointView;
  ratesAvailable: boolean;
  displayNames?: DisplayNames;
};
const contextKey = (runtime: RuntimeController) =>
  `${runtime.snapshot?.instanceId}:${runtime.snapshot?.traffic?.generation}:${runtime.snapshot?.traffic?.revision}:${runtime.snapshot?.traffic?.counterEpoch ?? 0}`;
const byteTitle = (value: string | undefined) =>
  value == null ? 'No measurement' : `${value} bytes`;
const priorityDate = new Intl.DateTimeFormat(undefined, {
  dateStyle: 'medium',
  timeStyle: 'medium',
});
const totalDate = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });

// Keep the history when the dialog closes, with rendering and endpoint paging
// confined to the open dialog.
export default function TrafficMonitor({
  runtime,
  open,
  onClose,
}: {
  runtime: RuntimeController;
  open: boolean;
  onClose: () => void;
}) {
  const snapshot = useLiveSnapshot(runtime.snapshot);
  const live = { ...runtime, snapshot };
  const history = useTrafficHistory(live, open);
  return open ? <TrafficPanel runtime={live} history={history} onClose={onClose} /> : null;
}

function TrafficPanel({
  runtime,
  history,
  onClose,
}: {
  runtime: RuntimeController;
  history: ReturnType<typeof useTrafficHistory>;
  onClose: () => void;
}) {
  const display = useTrafficDisplay();
  const bytes = (value: string | undefined) => formatBytes(value, display.amount);
  const rate = (value: number | null | undefined) => formatRate(value, display.rate);
  const dialog = useRef<HTMLDialogElement>(null);
  const [tab, setTab] = useState<'overview' | 'inbound' | 'outbound' | 'priority'>('overview');
  const [minutes, setMinutes] = useState(5),
    [now, setNow] = useState(Date.now());
  const [paused, setPaused] = useState<PausedView | null>(null);
  const [preferences, setPreferences] = useState(() => loadTrafficSortPreferences());
  const sorts = preferences.sorts;
  const sort = sorts[tab === 'inbound' ? 'inbound' : 'outbound'];
  const [resetError, setResetError] = useState('');
  useModalDialog(dialog);
  const tabs = useEditorTabs(
    [
      { key: 'overview', label: 'Overview' },
      { key: 'inbound', label: 'Traffic sources' },
      { key: 'outbound', label: 'Outbounds' },
      { key: 'priority', label: 'Priority' },
    ],
    tab,
    setTab,
  );
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 2000);
    return () => clearInterval(timer);
  }, []);
  const currentTraffic = runtime.snapshot?.traffic,
    supported = runtime.capabilities.includes('xray.statistics');
  const currentEndpoints = useTrafficEndpoints(
    runtime,
    tab === 'priority' ? 'overview' : tab,
    !!paused,
    sort,
  );
  const monitor = trafficStatus(currentTraffic, now);
  const live = runtime.desktop && runtime.connected && supported && monitor.live;
  const status = !runtime.desktop
    ? 'Desktop app required'
    : !runtime.connected
      ? 'Service offline'
      : !supported
        ? 'Update the networking service'
        : monitor.label;
  const traffic = paused ? paused.traffic : currentTraffic;
  const since = traffic?.accumulatedSinceMs ? new Date(traffic.accumulatedSinceMs) : null;
  const totalLabel =
    since && Number.isFinite(since.getTime()) ? (
      <>
        Total since <time dateTime={since.toISOString()}>{totalDate.format(since)}</time>
      </>
    ) : (
      'Total'
    );
  const priority = tab === 'priority';
  const pressure = traffic?.connectionPressure;
  const priorityStart = pressure?.host?.sinceMs ?? pressure?.sharing?.sinceMs;
  const prioritySince = priorityStart ? new Date(priorityStart) : null;
  const priorityReset = runtime.capabilities.includes('xray.statistics.resetPriority');
  const points = paused ? paused.points : history.points;
  const endpoints = paused ? paused.endpoints : currentEndpoints;
  const emptyEndpointsMessage =
    paused && endpoints.paged && endpoints.total
      ? 'No endpoint page was available when paused.'
      : currentEndpoints.loading
        ? 'Loading endpoint counters…'
        : runtime.desktop && !runtime.connected
          ? 'Endpoint counters are unavailable while the service is offline.'
          : runtime.snapshot?.core.state === 'stopped'
            ? 'No endpoint counters. Start the applied graph to collect statistics.'
            : 'No endpoint counters available for this session.';
  const ratesAvailable = paused ? paused.ratesAvailable : live;
  const liveNames =
    currentTraffic?.revision === runtime.savedRevision ? runtime.savedDisplayNames : undefined;
  const names = paused ? paused.displayNames : liveNames;
  const rows = useMemo(
    () =>
      endpoints.paged
        ? endpoints.rows
        : sortTrafficEndpoints(endpoints.rows, sort, names, ratesAvailable),
    [endpoints.paged, endpoints.rows, sort, names, ratesAvailable],
  );
  const sortBlocked = paused
    ? 'Resume display to sort'
    : endpoints.paged && !runtime.connected
      ? 'Connect to the service to sort'
      : endpoints.paged && !runtime.capabilities.includes('xray.statistics.sorting')
        ? 'Update the networking service to sort'
        : '';
  const sortColumn = (column: TrafficSortColumn) => {
    const scope = tab === 'inbound' ? 'inbound' : 'outbound';
    const next = {
      ...sorts,
      [scope]: {
        column,
        direction:
          sorts[scope].column === column
            ? sorts[scope].direction === 'asc'
              ? 'desc'
              : 'asc'
            : column === 'name'
              ? 'asc'
              : 'desc',
      },
    };
    setPreferences({ sorts: next, error: saveTrafficSortPreferences(next) });
  };
  const contextChanged = paused && paused.context !== contextKey(runtime);
  const togglePause = () => {
    if (paused) {
      setPaused(null);
      return;
    }
    setPaused({
      timestamp: Date.now(),
      displayNames: liveNames ? structuredClone(liveNames) : undefined,
      context: contextKey(runtime),
      traffic: currentTraffic ? structuredClone(currentTraffic) : undefined,
      points: history.points.map((p) => ({ ...p })),
      ratesAvailable: live,
      endpoints: {
        rows: currentEndpoints.rows.map((row) => ({ ...row })),
        total: currentEndpoints.total,
        offset: currentEndpoints.offset,
        paged: currentEndpoints.paged,
        fresh: currentEndpoints.fresh,
        error: currentEndpoints.error,
      },
    });
  };
  return (
    <dialog
      ref={dialog}
      className="rule-editor-window traffic-window dialog--compact"
      aria-labelledby="traffic-title"
      onClose={onClose}
      onCancel={onClose}
      onPointerDown={(event) => {
        const menu = event.currentTarget.querySelector<HTMLDetailsElement>(
          '.traffic-display-disclosure',
        );
        if (menu?.open && event.target instanceof Node && !menu.contains(event.target))
          menu.open = false;
      }}
    >
      <div className="rule-editor-titlebar">
        <div>
          <h2 id="traffic-title" title="Observed payload traffic through Xray">
            <Activity size={19} /> Traffic statistics
          </h2>
        </div>
        <button className="icon-button" aria-label="Close traffic statistics" onClick={onClose}>
          <X size={18} />
        </button>
      </div>
      {resetError && (
        <p className="notice notice--error" role="alert">
          {resetError}
        </p>
      )}
      {preferences.error && (
        <p className="notice notice--error" role="alert">
          {preferences.error}
        </p>
      )}
      <div className="action-row traffic-display-controls">
        <button
          className="secondary-button"
          disabled={
            !runtime.connected ||
            runtime.busy ||
            (priority
              ? !priorityReset || !priorityStart || !live || !!contextChanged
              : !runtime.capabilities.includes('xray.statistics.reset'))
          }
          title={
            priority
              ? priorityReset
                ? 'Reset both adapters’ priority and timing counters at the next sample. Traffic totals and history stay intact.'
                : 'Update the networking service to reset priority counters.'
              : 'Reset session, accumulated and endpoint counters, and clear chart history.'
          }
          onClick={() => {
            setResetError('');
            void runtime
              .run(priority ? 'traffic.resetPriority' : 'traffic.reset')
              .then(() => {
                setPaused(null);
                if (!priority) history.refresh();
              })
              .catch((e) => setResetError(e instanceof Error ? e.message : String(e)));
          }}
        >
          <RotateCcw size={14} />
          {priority ? 'Reset priority counters' : 'Reset counters'}
        </button>
        <button
          className="secondary-button"
          aria-pressed={!!paused}
          title="Pause the display; traffic and collection continue."
          disabled={!paused && !traffic && !points.length}
          onClick={togglePause}
        >
          {paused ? <Play size={14} /> : <Pause size={14} />}
          {paused ? 'Resume display' : 'Pause display'}
        </button>
        {paused && (
          <span role="status">
            Display paused at{' '}
            <time
              dateTime={new Date(paused.timestamp).toISOString()}
              title={new Date(paused.timestamp).toLocaleString()}
            >
              {sampleTime(paused.timestamp)}
            </time>
          </span>
        )}
        {priority && prioritySince && Number.isFinite(prioritySince.getTime()) && (
          <span>
            Since{' '}
            <time dateTime={prioritySince.toISOString()}>{priorityDate.format(prioritySince)}</time>
          </span>
        )}
        {priority && priorityReset && pressure && !priorityStart && (
          <span role="status">Waiting for the next sample…</span>
        )}
        {status && <span role="status">{status}</span>}
        <details
          className="traffic-display-disclosure"
          onBlur={(event) => {
            if (focusMovedOutside(event.currentTarget, event.relatedTarget))
              event.currentTarget.open = false;
          }}
          onKeyDown={(event) => {
            if (event.key !== 'Escape' || !event.currentTarget.open) return;
            event.preventDefault();
            event.stopPropagation();
            event.currentTarget.open = false;
            event.currentTarget.querySelector('summary')?.focus();
          }}
        >
          <summary className="secondary-button">
            <SlidersHorizontal size={14} aria-hidden="true" /> Units &amp; graph
          </summary>
          <TrafficDisplaySettings />
        </details>
      </div>
      <EditorTabs tabs={tabs} label="Traffic views" disabled={!!paused} />
      <EditorTabPanels
        tabs={tabs}
        className={(key) =>
          `runtime-body traffic-body ${key === 'overview' || key === 'priority' ? 'traffic-overview-body' : 'traffic-endpoints-body'}`
        }
      >
        {contextChanged && (
          <p className="notice">
            The service/core session changed; resume to see its current counters.
          </p>
        )}
        {!runtime.desktop && (
          <p className="notice">
            Open the Windows app to collect live traffic. The browser preview does not run Xray.
          </p>
        )}
        {currentTraffic?.error && (
          <p className="notice">
            {currentTraffic.error} Monitoring failure does not establish whether routing stopped.
          </p>
        )}
        {currentTraffic?.persistenceError && (
          <p className="notice notice--error" role="alert">
            {currentTraffic.persistenceError}
          </p>
        )}
        {tab === 'overview' && history.error && (
          <p className="notice">
            Chart history could not be loaded. Current samples still appear.{' '}
            <button className="secondary-button" onClick={history.refresh}>
              Retry history
            </button>
          </p>
        )}
        {tab === 'priority' ? (
          <TrafficPriorityPanel
            pressure={pressure}
            bytes={bytes}
            rate={rate}
            live={ratesAvailable}
          />
        ) : tab === 'overview' ? (
          <>
            <div className="traffic-cards">
              {(['upload', 'download'] as const).map((direction) => (
                <section
                  key={direction}
                  className={`editor-panel editor-panel--outlined traffic-card ${direction}`}
                  aria-label={`${direction} traffic`}
                >
                  <span className="traffic-card-heading">
                    {direction === 'upload' ? <ArrowUp size={17} /> : <ArrowDown size={17} />}
                    {direction === 'upload' ? 'Upload' : 'Download'}
                  </span>
                  <strong
                    className="traffic-rate"
                    title={`${rate(0)} means measured idle traffic; — means no rate measurement.`}
                  >
                    {rate(ratesAvailable ? traffic?.[`${direction}PerSecond`] : null)}
                  </strong>
                  <dl>
                    <div>
                      <dt>Core session total</dt>
                      <dd title={byteTitle(traffic?.[`${direction}Bytes`])}>
                        {bytes(traffic?.[`${direction}Bytes`])}
                      </dd>
                    </div>
                    <div>
                      <dt>{totalLabel}</dt>
                      <dd
                        title={byteTitle(
                          traffic?.[
                            direction === 'upload'
                              ? 'accumulatedUploadBytes'
                              : 'accumulatedDownloadBytes'
                          ],
                        )}
                      >
                        {bytes(
                          traffic?.[
                            direction === 'upload'
                              ? 'accumulatedUploadBytes'
                              : 'accumulatedDownloadBytes'
                          ],
                        )}
                      </dd>
                    </div>
                  </dl>
                </section>
              ))}
            </div>
            <div className="action-row action-row--spread compact-controls traffic-chart-toolbar">
              <h3>Rate history</h3>
              <label className="inline-field">
                <select
                  className="text-control"
                  aria-label="Traffic chart time window"
                  value={minutes}
                  onChange={(e) => setMinutes(Number(e.target.value))}
                >
                  <option value={1}>1 minute</option>
                  <option value={5}>5 minutes</option>
                  <option value={10}>10 minutes</option>
                </select>
              </label>
            </div>
            <TrafficChart
              points={points}
              minutes={minutes}
              unit={display.rate}
              graphStyle={display.graphStyle}
            />
          </>
        ) : (
          <>
            <div className="traffic-table-scroll">
              <table className="data-table data-table--sticky traffic-table">
                <thead>
                  <tr>
                    {(
                      [
                        ['name', tab === 'inbound' ? 'Source' : 'Outbound'],
                        ['uploadPerSecond', 'Upload rate'],
                        ['downloadPerSecond', 'Download rate'],
                        ['uploadBytes', 'Uploaded'],
                        ['downloadBytes', 'Downloaded'],
                      ] as const
                    ).map(([column, label]) => (
                      <th
                        key={column}
                        scope="col"
                        aria-sort={
                          sort.column === column
                            ? sort.direction === 'asc'
                              ? 'ascending'
                              : 'descending'
                            : 'none'
                        }
                      >
                        <button
                          className="traffic-sort-header"
                          type="button"
                          disabled={!!sortBlocked}
                          title={sortBlocked || `Sort by ${label.toLowerCase()}`}
                          onClick={() => sortColumn(column)}
                        >
                          {label}
                          {sort.column !== column ? (
                            <ChevronsUpDown size={13} aria-hidden="true" />
                          ) : sort.direction === 'asc' ? (
                            <ArrowUp size={13} aria-hidden="true" />
                          ) : (
                            <ArrowDown size={13} aria-hidden="true" />
                          )}
                        </button>
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {rows.map((row) => (
                    <tr key={row.tag}>
                      <th scope="row" title={row.tag}>
                        <bdi>
                          {endpointDisplayName(
                            names,
                            tab === 'inbound' ? 'inbound' : 'outbound',
                            row.tag,
                          )}
                        </bdi>
                      </th>
                      <td>
                        {rate(ratesAvailable && endpoints.fresh ? row.uploadPerSecond : null)}
                      </td>
                      <td>
                        {rate(ratesAvailable && endpoints.fresh ? row.downloadPerSecond : null)}
                      </td>
                      <td title={byteTitle(row.uploadBytes)}>{bytes(row.uploadBytes)}</td>
                      <td title={byteTitle(row.downloadBytes)}>{bytes(row.downloadBytes)}</td>
                    </tr>
                  ))}
                  {!rows.length && (
                    <tr>
                      <td colSpan={5}>{emptyEndpointsMessage}</td>
                    </tr>
                  )}
                </tbody>
              </table>
            </div>
            {endpoints.error && (
              <p className="notice notice--error" role="alert">
                {endpoints.error}{' '}
                <button
                  className="secondary-button"
                  disabled={!!paused}
                  onClick={currentEndpoints.refresh}
                >
                  Retry
                </button>
              </p>
            )}
            {endpoints.paged && (
              <div className="action-row action-row--spread compact-controls pagination traffic-pagination">
                <button
                  className="secondary-button"
                  disabled={!!paused || !runtime.connected || !endpoints.offset}
                  onClick={() =>
                    currentEndpoints.setOffset(endpoints.offset - LIMITS.endpointPageSize)
                  }
                >
                  Previous
                </button>
                <span>
                  {endpoints.total
                    ? `${endpoints.offset + 1}–${Math.min(endpoints.offset + LIMITS.endpointPageSize, endpoints.total)} of ${endpoints.total.toLocaleString()}`
                    : 'No endpoint counters'}
                  {endpoints.total > 0 &&
                    (paused && !endpoints.fresh
                      ? ' · page was incomplete when paused'
                      : currentEndpoints.loading
                        ? ' · updating'
                        : '')}
                </span>
                <button
                  className="secondary-button"
                  disabled={
                    !!paused ||
                    !runtime.connected ||
                    endpoints.offset + LIMITS.endpointPageSize >= endpoints.total
                  }
                  onClick={() =>
                    currentEndpoints.setOffset(endpoints.offset + LIMITS.endpointPageSize)
                  }
                >
                  Next
                </button>
              </div>
            )}
          </>
        )}
      </EditorTabPanels>
      <div className="rule-editor-footer">
        <button className="secondary-button" onClick={onClose}>
          Close
        </button>
      </div>
    </dialog>
  );
}
