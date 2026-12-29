// @vitest-environment jsdom
import { TRAFFIC_SORTING_KEY } from '../trafficSorting';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import TrafficMonitor from './TrafficPanel';
import useTrafficHistory from '../useTrafficHistory';
import type { RuntimeController } from '../useRuntime';
import type { TrafficSnapshot } from '../traffic';
import { serviceCall } from '../serviceClient';
vi.mock('../serviceClient', () => ({ serviceCall: vi.fn(), errorText: (e: unknown) => String(e) }));
let root: Root, host: HTMLDivElement;
const traffic: TrafficSnapshot = {
  state: 'collecting',
  generation: 2,
  revision: 7,
  sampleIntervalMs: 2000,
  sampleId: 2,
  lastSample: {
    sampleId: 2,
    timestampMs: Date.now(),
    elapsedMs: 4000,
    uploadPerSecond: 1024,
    downloadPerSecond: 2048,
  },
  uploadBytes: '12345',
  downloadBytes: '40000',
  accumulatedUploadBytes: '100000',
  accumulatedDownloadBytes: '200000',
  accumulatedSinceMs: Date.UTC(2026, 7, 9, 12),
  uploadPerSecond: 1024,
  downloadPerSecond: 2048,
  endpoints: [
    {
      scope: 'inbound',
      tag: 'client',
      uploadBytes: '12345',
      downloadBytes: '40000',
      uploadPerSecond: 1024,
      downloadPerSecond: 2048,
    },
    {
      scope: 'outbound',
      tag: 'direct',
      uploadBytes: '12345',
      downloadBytes: '40000',
      uploadPerSecond: 1024,
      downloadPerSecond: 2048,
    },
  ],
  error: null,
};
const runtime = (t = traffic, connected = true) =>
  ({
    desktop: true,
    connected,
    capabilities: ['xray.statistics'],
    snapshot: { instanceId: 'one', traffic: t, core: { state: 'running' } },
  }) as RuntimeController;
beforeEach(() => {
  localStorage.removeItem(TRAFFIC_SORTING_KEY);
  (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
  vi.mocked(serviceCall).mockReset();
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});

const sample = (sampleId: number) => ({
  ...traffic.lastSample!,
  sampleId,
  elapsedMs: sampleId * 2000,
  intervalMs: 2000,
});
const historyThrough = (count: number) => ({
  generation: traffic.generation,
  revision: traffic.revision,
  points: Array.from({ length: count }, (_, i) => sample(i + 1)),
});
const renderMonitor = (sampleId: number, open = true) =>
  act(async () =>
    root.render(
      <TrafficMonitor
        runtime={runtime({ ...traffic, sampleId, lastSample: sample(sampleId) })}
        open={open}
        onClose={vi.fn()}
      />,
    ),
  );
const runs = (direction: 'up' | 'down') =>
  host.querySelector(`.traffic-${direction}`)?.getAttribute('d')?.match(/M/g)?.length;

it('recovers measured intervals on restore without reading history in the tray or filling missing rates', async () => {
  const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false);
  const show = (visible: boolean) =>
    act(async () => {
      hidden.mockReturnValue(!visible);
      document.dispatchEvent(new Event('visibilitychange'));
    });
  const recovered = historyThrough(15);
  let finish!: (value: unknown) => void;
  vi.mocked(serviceCall)
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValue({
      ...recovered,
      points: recovered.points.map((p) =>
        p.sampleId === 8 ? { ...p, downloadPerSecond: null } : p,
      ),
    });
  await renderMonitor(2);
  await show(false);
  await renderMonitor(7);
  await renderMonitor(12);
  expect(serviceCall).toHaveBeenCalledTimes(1);
  await show(true);
  // The outstanding read started before hiding. No new event need arrive
  // for the restored window to catch up.
  await act(async () => finish(historyThrough(2)));
  expect(serviceCall).toHaveBeenCalledTimes(2);
  await renderMonitor(15);
  await renderMonitor(16);
  expect(serviceCall).toHaveBeenCalledTimes(2);
  expect(runs('up')).toBe(1);
  expect(runs('down')).toBe(2);
});

it('recovers on opening Statistics even when the live snapshot has not advanced', async () => {
  vi.mocked(serviceCall)
    .mockResolvedValueOnce(historyThrough(2))
    .mockResolvedValue(historyThrough(9));
  await renderMonitor(2);
  const before = host.querySelector('.traffic-down')?.getAttribute('d');
  await renderMonitor(2, false);
  await renderMonitor(2);
  expect(host.querySelector('.traffic-down')?.getAttribute('d')).not.toBe(before);
  await renderMonitor(10);
  expect(runs('down')).toBe(1);
  expect(serviceCall).toHaveBeenCalledTimes(2);
});

it('coalesces skipped live samples during a slow history read and retains newer measurements', async () => {
  let finish!: (value: unknown) => void;
  vi.mocked(serviceCall)
    .mockResolvedValueOnce(historyThrough(2))
    .mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)))
    .mockResolvedValue(historyThrough(12));
  await renderMonitor(2);
  await renderMonitor(6);
  await renderMonitor(9);
  await renderMonitor(13);
  expect(serviceCall).toHaveBeenCalledTimes(2);
  await act(async () => finish(historyThrough(6)));
  expect(serviceCall).toHaveBeenCalledTimes(3);
  await renderMonitor(14);
  expect(runs('down')).toBe(1);
  expect(serviceCall).toHaveBeenCalledTimes(3);
});

it('rejects delayed history from a previous core generation and preserves newer event samples', async () => {
  let resolveOld: (value: unknown) => void = () => {};
  vi.mocked(serviceCall).mockImplementationOnce(
    () =>
      new Promise((resolve) => {
        resolveOld = resolve;
      }),
  );
  function Probe({ r }: { r: RuntimeController }) {
    const h = useTrafficHistory(r);
    return <span>{h.points.map((p) => p.sampleId).join(',')}</span>;
  }
  await act(async () =>
    root.render(
      <Probe
        r={runtime({
          ...traffic,
          generation: 1,
          sampleId: 5,
          lastSample: { ...traffic.lastSample!, sampleId: 5 },
        })}
      />,
    ),
  );
  vi.mocked(serviceCall).mockResolvedValueOnce({
    generation: 2,
    revision: 7,
    points: [{ ...traffic.lastSample!, sampleId: 1 }],
  });
  await act(async () => {
    root.render(<Probe r={runtime()} />);
    await Promise.resolve();
  });
  await act(async () => {
    resolveOld({ generation: 1, revision: 7, points: [{ ...traffic.lastSample!, sampleId: 99 }] });
    await Promise.resolve();
  });
  expect(host.textContent).toBe('1,2');
});

const click = async (label: string) =>
  act(async () => {
    const button = [...host.querySelectorAll('button')].find((b) => b.textContent === label);
    expect(button).toBeDefined();
    button!.click();
  });
it('keeps the chart history when the window is reopened after the service disconnects', async () => {
  const first = {
    ...traffic.lastSample!,
    sampleId: 1,
    elapsedMs: 2000,
    intervalMs: 2000,
  };
  vi.mocked(serviceCall).mockResolvedValue({ generation: 2, revision: 7, points: [first] });
  const render = (r: RuntimeController, open: boolean) =>
    act(async () => root.render(<TrafficMonitor runtime={r} open={open} onClose={vi.fn()} />));
  await render(runtime(), true);
  const path = () => host.querySelector('.traffic-down')?.getAttribute('d');
  const original = path();
  expect(original).toContain('H');
  await render(runtime(), false);
  expect(host.querySelector('dialog')).toBeNull();
  await render(runtime(traffic, false), true);
  expect(host.textContent).toContain('Service offline');
  expect(path()).toBe(original);
});

it('shows why a large endpoint table is empty before and after reconnecting', async () => {
  const waiting: TrafficSnapshot = {
    ...traffic,
    sampleId: 0,
    lastSample: null,
    endpoints: [],
    endpointsTruncated: true,
    endpointCounts: { inbound: 1, outbound: 500 },
  };
  vi.mocked(serviceCall).mockImplementation(async (method) =>
    method === 'traffic.history'
      ? { generation: 2, revision: 7, points: [] }
      : {
          generation: 2,
          revision: 7,
          sampleId: 0,
          scope: 'outbound',
          offset: 0,
          total: 0,
          endpoints: [],
        },
  );
  const render = (connected: boolean) =>
    act(async () =>
      root.render(
        <TrafficMonitor
          runtime={{
            ...runtime(waiting, connected),
            capabilities: ['xray.statistics', 'xray.statistics.pages'],
          }}
          open
          onClose={vi.fn()}
        />,
      ),
    );
  await render(false);
  await click('Outbounds');
  expect(host.textContent).toContain(
    'Endpoint counters are unavailable while the service is offline.',
  );
  expect(serviceCall).not.toHaveBeenCalled();
  await render(true);
  expect(serviceCall).toHaveBeenCalledWith('traffic.endpoints', {
    scope: 'outbound',
    offset: 0,
    limit: 100,
  });
  expect(host.textContent).toContain('No endpoint counters available for this session.');
  expect(host.textContent).not.toContain('Loading endpoint counters');
});

it('freezes exact counters and history, keeps runtime status current, and resumes a new service session', async () => {
  vi.mocked(serviceCall).mockImplementation(async () => ({
    generation: 2,
    revision: 7,
    points: [],
  }));
  const render = (r: RuntimeController) =>
    act(async () => root.render(<TrafficMonitor runtime={r} open onClose={vi.fn()} />));
  await render(runtime());
  await click('Pause display');
  const heldChart = host.querySelector('figure')!.innerHTML;
  const totalStart = () => host.querySelector('dt time')?.getAttribute('datetime');
  const next = {
    ...traffic,
    accumulatedSinceMs: Date.UTC(2026, 9, 2, 18),
    generation: 3,
    revision: 9,
    uploadBytes: '999999',
    uploadPerSecond: 4096,
    lastSample: { ...traffic.lastSample!, sampleId: 3, uploadPerSecond: 4096 },
  };
  await render({
    ...runtime(next, false),
    snapshot: { ...runtime(next).snapshot!, instanceId: 'two' },
  });
  expect(host.textContent).toContain('Display paused at');
  expect(host.textContent).toContain('Service offline');
  expect(host.textContent).toContain('session changed');
  expect(totalStart()).toBe(new Date(traffic.accumulatedSinceMs!).toISOString());
  expect(host.querySelector('[title="12345 bytes"]')).not.toBeNull();
  expect(host.querySelector('[title="999999 bytes"]')).toBeNull();
  expect(host.querySelector('figure')!.innerHTML).toBe(heldChart);
  expect(host.querySelector('[aria-pressed="true"]')?.textContent).toBe('Resume display');
  expect(host.querySelector('[role="tab"][aria-disabled="true"]')).not.toBeNull();
  await render(runtime(next));
  await click('Resume display');
  expect(totalStart()).toBe(new Date(next.accumulatedSinceMs).toISOString());
  expect(host.querySelector('[title="999999 bytes"]')).not.toBeNull();
  expect(host.textContent).toContain('4.0 KiB/s');
  expect(host.querySelector('[title="12345 bytes"]')).toBeNull();
});
it('rejects a delayed history response from before Reset counters in the same core generation', async () => {
  let old: ((v: unknown) => void) | undefined;
  vi.mocked(serviceCall)
    .mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          old = resolve;
        }),
    )
    .mockResolvedValue({ generation: 2, revision: 7, counterEpoch: 1, points: [] });
  function Probe({ epoch }: { epoch: number }) {
    const h = useTrafficHistory(
      runtime({ ...traffic, counterEpoch: epoch, lastSample: epoch ? null : traffic.lastSample }),
    );
    return <span>{h.points.map((p) => p.sampleId).join(',')}</span>;
  }
  await act(async () => root.render(<Probe epoch={0} />));
  await act(async () => root.render(<Probe epoch={1} />));
  await act(async () => {
    old!({
      generation: 2,
      revision: 7,
      counterEpoch: 0,
      points: [{ ...traffic.lastSample!, sampleId: 99 }],
    });
    await Promise.resolve();
  });
  expect(host.textContent).toBe('');
});

it('keeps both TUN priority rows stable while paused without fetching endpoint pages', async () => {
  const render = (started: number) =>
    act(async () =>
      root.render(
        <TrafficMonitor
          runtime={{
            ...runtime({
              ...traffic,
              endpointsTruncated: true,
              sampleId: started,
              lastSample: sample(started),
              connectionPressure: {
                host: {
                  priorityEnabled: 1,
                  highStarted: started,
                  uploadLimit: 1500000,
                  identifying: 13,
                  observerWaiting: 2,
                  highTcpDnsCount: started,
                  highTcpDnsP95Ms: 200,
                  highTcpDnsP99Over: 20000,
                  highTcpDnsErrors: 2,
                  highTcpFailedCount: 3,
                },
                sharing: { priorityEnabled: 1, normalStarted: 71 },
              },
            }),
            capabilities: ['xray.statistics', 'xray.statistics.pages'],
          }}
          open
          onClose={vi.fn()}
        />,
      ),
    );
  await render(58);
  await click('Priority');
  const text = (label: string) =>
    host.querySelector('section[aria-label="' + label + '"]')?.textContent;
  expect(text('ICS TUN')).toContain('71');
  expect(text('ICS TUN')).not.toContain('Routing DNS');
  expect(text('TUN adapter')).toContain('≤200 / >20000 ms');
  expect(text('TUN adapter')).toContain('58 samples · 2 failed');
  expect(text('TUN adapter')).toContain('Failed or cancelled');
  const inProgress = [...host.querySelectorAll('dt')].find(
    (entry) => entry.textContent === 'In progress',
  );
  expect(inProgress?.nextElementSibling?.textContent).toBe('13');
  expect(host.textContent).toContain('12 Mbit/s');
  await click('Pause display');
  await render(59);
  expect(text('TUN adapter')).toContain('58');
  expect(text('TUN adapter')).toContain('58 samples');
  await click('Resume display');
  expect(text('TUN adapter')).toContain('59');
  expect(text('TUN adapter')).toContain('59 samples');
  expect(serviceCall).not.toHaveBeenCalledWith('traffic.endpoints', expect.anything());
});

it('resets only priority counters and keeps real averages separate from percentile ceilings', async () => {
  const run = vi.fn().mockResolvedValue(undefined);
  const sinceMs = Date.now() - 120000;
  const pressure = {
    host: {
      priorityEnabled: 1,
      sinceMs,
      highTcpTimeoutCount: 3,
      highTcpTimeoutMicros: 48006000,
      highTcpTimeoutP95Ms: 20000,
      highTcpTimeoutP99Ms: 20000,
      highTcpCancelledCount: 1,
      highTcpCancelledMicros: 2000,
      highTcpCancelledP95Ms: 4,
      highTcpCancelledP99Ms: 4,
      highTcpFailedCount: 2,
      highTcpFailedMicros: 60000,
      highTcpFailedP95Ms: 50,
      highTcpFailedP99Ms: 50,
    },
  };
  await act(async () =>
    root.render(
      <TrafficMonitor
        runtime={{
          ...runtime({
            ...traffic,
            lastSample: { ...sample(2), timestampMs: Date.now() },
            connectionPressure: pressure,
          }),
          run,
          capabilities: [
            'xray.statistics',
            'xray.statistics.resetPriority',
            'xray.statistics.reset',
          ],
        }}
        open
        onClose={vi.fn()}
      />,
    ),
  );
  await click('Priority');
  expect(host.querySelector('time')?.dateTime).toBe(new Date(sinceMs).toISOString());
  const rows = [...host.querySelectorAll('table[aria-label="TUN adapter TCP setup"] tbody tr')].map(
    (tr) => tr.textContent,
  );
  expect(rows).toEqual([
    expect.stringContaining('Connect timeout16.00 s · ≤20 / ≤20 s'),
    expect.stringContaining('Connect cancelled2.00 ms'),
    expect.stringContaining('Connect error30.00 ms'),
  ]);
  await click('Reset priority counters');
  expect(run).toHaveBeenCalledExactlyOnceWith('traffic.resetPriority');
  await click('Overview');
  await click('Reset counters');
  expect(run).toHaveBeenLastCalledWith('traffic.reset');
});

it('separates completed waits from live gauges and only shows pacing for configured directions', async () => {
  const render = (uploadLimit = 0, downloadLimit = 0, connected = true) =>
    act(async () =>
      root.render(
        <TrafficMonitor
          runtime={{
            ...runtime(
              {
                ...traffic,
                lastSample: { ...sample(2), timestampMs: Date.now() },
                connectionPressure: {
                  host: {
                    priorityEnabled: 1,
                    uploadLimit,
                    downloadLimit,
                    highQueued: 0,
                    highWaitMicros: 0,
                    highWaiting: 0,
                    backgroundStarted: 50,
                    backgroundWaiting: 3,
                    backgroundQueued: 10,
                    backgroundWaitMicros: 615100,
                    backgroundWaitP95Ms: 100,
                    backgroundWaitP99Over: 2000,
                    backgroundPaced: downloadLimit ? 8 : 0,
                    backgroundPaceMicros: downloadLimit ? 10000 : 0,
                  },
                },
              },
              connected,
            ),
            capabilities: ['xray.statistics', 'xray.statistics.reset'],
          }}
          open
          onClose={vi.fn()}
        />,
      ),
    );
  await render();
  const reset = [...host.querySelectorAll('button')].find(
    (b) => b.textContent === 'Reset counters',
  )!;
  expect(reset.disabled).toBe(false);
  await click('Priority');
  expect(reset.disabled).toBe(true);
  const panel = host.querySelector('section[aria-label="TUN adapter"]')!;
  expect(panel.textContent).toContain('3 waiting');
  expect(panel.textContent).toContain('61.51 ms');
  expect(
    panel.querySelector('tbody tr:first-child td[title="No queued starts"]')?.textContent,
  ).toBe('—');
  expect(panel.querySelector('details table')?.textContent).toContain('≤100 / >2000 ms');
  expect(panel.textContent).not.toContain('Bandwidth waits');
  await render(0, 125000);
  expect(panel.querySelector('details table')?.textContent).toContain('1.25 ms');
  expect(panel.textContent).not.toContain('Late UDP drops');
  await render(250000, 125000);
  expect(panel.textContent).toContain('Late UDP drops');
  await render(250000, 125000, false);
  expect(panel.textContent).not.toContain('3 waiting');
  expect(panel.textContent).toContain('61.51 ms');
});
