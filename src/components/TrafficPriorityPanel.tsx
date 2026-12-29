import { ArrowDown, ArrowUp, Minus } from 'lucide-react';
import type { TrafficSnapshot, PressureCounters } from '../traffic';

type Format = {
  bytes: (value: string | undefined) => string;
  rate: (value: number | undefined) => string;
};

const levels = [
  { key: 'high', label: 'High', icon: ArrowUp },
  { key: 'normal', label: 'Normal', icon: Minus },
  { key: 'background', label: 'Background', icon: ArrowDown },
] as const;
const numbers = new Intl.NumberFormat();
const count = (value: number | undefined) => (value == null ? '—' : numbers.format(value));
function average(micros: number | undefined, total: number | undefined) {
  if (!total || micros == null || !Number.isFinite(micros)) return '—';
  const ms = micros / total / 1000;
  if (ms > 0 && ms < 0.01) return '<0.01 ms';
  return ms >= 1000 ? (ms / 1000).toFixed(2) + ' s' : ms.toFixed(2) + ' ms';
}

type Sample = { row: PressureCounters; name: string; live: boolean };

function PriorityTable({ row, name, live, bytes, rate }: Sample & Format) {
  const current = live ? row : undefined;
  return (
    <div className="traffic-table-scroll">
      <table
        aria-label={name + ' traffic priority'}
        className="data-table traffic-table priority-traffic"
      >
        <thead>
          <tr>
            <th scope="col">Priority</th>
            <th scope="col" title="Current upload rate and total for this period">
              Upload
            </th>
            <th scope="col" title="Current download rate and total for this period">
              Download
            </th>
            <th scope="col" title="TCP connections and UDP flows admitted in this period">
              Starts
            </th>
            <th
              scope="col"
              title="Starts that left the queue in this period, including cancellations"
            >
              Queued starts
            </th>
            <th scope="col" title="Mean time spent waiting, excluding immediate starts">
              Avg. wait
            </th>
            <th
              scope="col"
              title="Full queues, cancelled Background TCP attempts and starts refused to conserve Windows ports"
            >
              Rejected
            </th>
          </tr>
        </thead>
        <tbody>
          {levels.map(({ key, label, icon: Icon }) => {
            const queued = row[key + 'Queued'];
            const rejected = row[key + 'Rejected'];
            const active = current?.[key + 'Active'];
            const waiting = current?.[key + 'Waiting'];
            return (
              <tr key={key}>
                <th scope="row">
                  <span className={'priority-label ' + key}>
                    <Icon size={14} aria-hidden="true" />
                    {label}
                  </span>
                </th>
                {(['Upload', 'Download'] as const).map((direction) => (
                  <td key={direction}>
                    {rate(current?.[key + direction + 'Rate'])}
                    <small>{bytes(row[key + direction]?.toString())}</small>
                  </td>
                ))}
                <td>
                  {count(row[key + 'Started'])}
                  {!!active && (
                    <small title="Setup slots in use, including the brief hold for Background starts">
                      {count(active)} in setup
                    </small>
                  )}
                </td>
                <td>
                  {count(queued)}
                  {!!waiting && (
                    <small className="priority-waiting">{count(waiting)} waiting</small>
                  )}
                </td>
                <td title={queued === 0 ? 'No queued starts' : undefined}>
                  {average(row[key + 'WaitMicros'], queued)}
                </td>
                <td className={rejected ? 'priority-loss' : 'priority-muted'}>{count(rejected)}</td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

function percentiles(row: PressureCounters, key: string) {
  const seconds = (row[key + 'P95Over'] ?? row[key + 'P95Ms'] ?? 0) >= 1000;
  const divisor = seconds ? 1000 : 1;
  const bounds = [95, 99].map((rank) => {
    const name = key + 'P' + rank;
    const over = row[name + 'Over'];
    const upper = row[name + 'Ms'];
    if (over != null) return '>' + over / divisor;
    return upper != null ? '≤' + upper / divisor : undefined;
  });
  return bounds[0] && bounds[1] ? bounds.join(' / ') + (seconds ? ' s' : ' ms') : '—';
}

function DelayTable({ row, name, live }: Sample) {
  const paced = !!row.uploadLimit || !!row.downloadLimit;
  if (!paced && !levels.some(({ key }) => row[key + 'Queued'])) return null;
  return (
    <div className="traffic-table-scroll">
      <table
        aria-label={name + ' queue delays'}
        className={'data-table traffic-table' + (paced ? ' priority-paced' : '')}
      >
        <thead>
          <tr>
            <th scope="col">Priority</th>
            <th scope="col" title="95th and 99th percentiles of completed connection queue waits">
              Setup p95 / p99
            </th>
            {paced && (
              <>
                <th scope="col" title="Times a transfer waited for bandwidth in this period">
                  Bandwidth waits
                </th>
                <th scope="col" title="Mean delay for transfers that waited for bandwidth">
                  Avg. delay
                </th>
                <th scope="col" title="95th and 99th percentiles of bandwidth waits">
                  Pacing p95 / p99
                </th>
              </>
            )}
            {!!row.uploadLimit && (
              <th scope="col" title="UDP packets discarded from a sustained upload backlog">
                Late UDP drops
              </th>
            )}
          </tr>
        </thead>
        <tbody>
          {levels.map(({ key, label }) => {
            const backlog = live ? row[key + 'Backlog'] : undefined;
            return (
              <tr key={key}>
                <th scope="row">{label}</th>
                <td>{percentiles(row, key + 'Wait')}</td>
                {paced && (
                  <>
                    <td>
                      {count(row[key + 'Paced'])}
                      {!!backlog && (
                        <small className="priority-waiting">{count(backlog)} waiting</small>
                      )}
                    </td>
                    <td>{average(row[key + 'PaceMicros'], row[key + 'Paced'])}</td>
                    <td>{percentiles(row, key + 'Pace')}</td>
                  </>
                )}
                {!!row.uploadLimit && (
                  <td className={row[key + 'LateDrops'] ? 'priority-loss' : undefined}>
                    {count(row[key + 'LateDrops'])}
                  </td>
                )}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

const tcpStages = [
  ['Identify', 'Application lookup', 'Time to identify the owner of an admitted TCP connection'],
  ['Setup', 'Local setup', 'Admission wait and preparation for dispatch'],
  ['Sniff', 'Protocol detection', 'Includes waiting for the first bytes from the client'],
  [
    'Route',
    'Route selection',
    'Per routing decision, including routing DNS. Chained filters can make several decisions per connection.',
  ],
  ['Dns', 'Routing DNS', 'Part of route selection, only when a rule requests a lookup'],
  [
    'Dial',
    'Connected',
    'Successful Windows TCP socket attempts. Reused tunnels may need no new socket.',
  ],
  [
    'Timeout',
    'Connect timeout',
    'Elapsed time until the socket attempt timed out or reached its deadline.',
  ],
  [
    'Cancelled',
    'Connect cancelled',
    'Time before a pending socket attempt was cancelled, for example when the client disconnected.',
  ],
  [
    'Failed',
    'Connect error',
    'Other socket failures, such as a refused connection. Attempts include retries.',
  ],
  [
    'Reply',
    'Time to first reply',
    'From TUN dispatch start to the first response bytes, including client and server waits',
  ],
] as const;

function TcpTimings({ row, name }: Pick<Sample, 'row' | 'name'>) {
  const columns = levels.filter(({ key }) =>
    tcpStages.some(([stage]) => row[key + 'Tcp' + stage + 'Count']),
  );
  const combined = !row.sinceMs && columns.length > 0;
  return (
    <details className="disclosure">
      <summary>TCP setup · {combined ? '' : 'average · '}p95 / p99</summary>
      {columns.length === 0 ? (
        <p className="priority-status">Waiting for TCP activity…</p>
      ) : (
        <div className="traffic-table-scroll">
          <table aria-label={name + ' TCP setup'} className="data-table traffic-table priority-tcp">
            <thead>
              <tr>
                <th scope="col">Stage</th>
                {columns.map(({ key, label }) => (
                  <th key={key} scope="col">
                    {row.priorityEnabled ? label : 'All TCP'}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {tcpStages.map(([stage, label, hint]) => {
                if (!columns.some(({ key }) => row[key + 'Tcp' + stage + 'Count'])) return null;
                const legacyFailure = combined && stage === 'Failed';
                return (
                  <tr key={stage}>
                    <th scope="row" title={legacyFailure ? undefined : hint}>
                      {legacyFailure ? 'Failed or cancelled' : label}
                    </th>
                    {columns.map(({ key }) => {
                      const prefix = key + 'Tcp' + stage;
                      const samples = row[prefix + 'Count'];
                      const errors = row[prefix + 'Errors'];
                      const micros = row[prefix + 'Micros'];
                      return (
                        <td key={key}>
                          {!!samples && micros != null && (
                            <strong>
                              {average(micros, samples)}
                              <span> · </span>
                            </strong>
                          )}
                          {percentiles(row, prefix)}
                          {!!samples && (
                            <small>
                              {count(samples)} {samples === 1 ? 'sample' : 'samples'}
                              {!!errors && (
                                <span className="priority-loss"> · {count(errors)} failed</span>
                              )}
                            </small>
                          )}
                        </td>
                      );
                    })}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </details>
  );
}

function QueueDetails({ row, name, live, bytes }: Sample & Pick<Format, 'bytes'>) {
  const current = live ? row : undefined;
  return (
    <details className="disclosure" open={!row.priorityEnabled}>
      <summary>Queue diagnostics</summary>
      <DelayTable row={row} name={name} live={live} />
      <div className="priority-diagnostics">
        {(!!row.lookups || !!row.identifying) && (
          <div>
            <h4>Application lookups</h4>
            <dl>
              <dt>In progress</dt>
              <dd>{count(current?.identifying)}</dd>
              <dt>Completed</dt>
              <dd>{count(row.lookups)}</dd>
              <dt>Avg. duration</dt>
              <dd>{average(row.lookupMicros, row.lookups)}</dd>
              <dt>p95 / p99</dt>
              <dd>{percentiles(row, 'lookup')}</dd>
              <dt>50 ms or longer</dt>
              <dd>{count(row.lookupsOver50ms)}</dd>
              <dt>Failed</dt>
              <dd>
                {count(row.lookupErrors)}
                {!!row.observerRejected && (
                  <span className="priority-loss">
                    {' '}
                    ({count(row.observerRejected)} TCP queue full)
                  </span>
                )}
              </dd>
            </dl>
          </div>
        )}
        <div>
          <h4>UDP</h4>
          <dl>
            <dt>Pending flows</dt>
            <dd>{count(current?.udpPending)}</dd>
            <dt>Buffered</dt>
            <dd>{bytes(current?.udpQueuedBytes?.toString())}</dd>
            <dt>Queue drops</dt>
            <dd>{count(row.udpQueueDrops)}</dd>
            <dt>Capacity drops</dt>
            <dd>{count(row.udpCapacityDrops)}</dd>
            <dt>Stale owner drops</dt>
            <dd>{count(row.udpStaleDrops)}</dd>
          </dl>
        </div>
      </div>
    </details>
  );
}

export default function TrafficPriorityPanel({
  pressure,
  ...format
}: Format & {
  pressure: TrafficSnapshot['connectionPressure'];
  live: boolean;
}) {
  const limits = pressure?.host ?? pressure?.sharing;
  if (!limits)
    return (
      <p className="field-message">Priority statistics require a running TUN or ICS TUN adapter.</p>
    );
  const activeLimits = [
    limits.uploadLimit && 'Upload ' + (limits.uploadLimit / 125000).toLocaleString() + ' Mbit/s',
    limits.downloadLimit &&
      'Download ' + (limits.downloadLimit / 125000).toLocaleString() + ' Mbit/s',
  ].filter(Boolean);
  return (
    <>
      {!limits.priorityEnabled && <p className="priority-status">Traffic priority is off.</p>}
      {activeLimits.length > 0 && (
        <p className="priority-status">Shared limits · {activeLimits.join(' · ')}</p>
      )}
      {(['host', 'sharing'] as const).map((scope) => {
        const row = pressure?.[scope];
        if (!row) return null;
        const name = scope === 'host' ? 'TUN adapter' : 'ICS TUN';
        return (
          <section key={scope} className="priority-stats" aria-label={name}>
            <h3>{name}</h3>
            {!!row.priorityEnabled && <PriorityTable row={row} name={name} {...format} />}
            <TcpTimings row={row} name={name} />
            <QueueDetails row={row} name={name} live={format.live} bytes={format.bytes} />
          </section>
        );
      })}
    </>
  );
}
