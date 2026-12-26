// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import IcsEditor from './IcsEditor';
import { serviceCall } from '../serviceClient';
import { makeNode } from '../graph/catalog';
import { factoryDefaults } from '../graph/defaults';
import { type SharingInspection } from '../graph/internetSharing';
import type { GraphState } from '../graph/types';

vi.mock('../serviceClient', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../serviceClient')>()),
  desktopServiceAvailable: () => true,
  serviceCall: vi.fn(),
}));
const sharing: SharingInspection = {
  version: 'a'.repeat(64),
  managed: false,
  recoveryPending: false,
  lastError: null,
  supported: true,
  connections: [],
  pair: {
    public: { id: '11111111-1111-1111-1111-111111111111', name: 'Internet' },
    private: { id: '22222222-2222-2222-2222-222222222222', name: 'TV LAN' },
  },
};
let root: Root, host: HTMLDivElement;
beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true;
  };
  (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  vi.mocked(serviceCall).mockReset().mockResolvedValue(sharing);
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.useRealTimers();
});
const button = (text: string) =>
  [...host.querySelectorAll('button')].find((b) => b.textContent === text)!;
const initial = (): GraphState => ({
  name: 'QA',
  defaults: factoryDefaults(),
  nodes: [makeNode('ics-tun', { x: 0, y: 0 })],
  edges: [],
});
it.each([false, true])(
  'can configure saved sharing while native recovery is pending=%s without changing Windows',
  async (recoveryPending) => {
    vi.mocked(serviceCall).mockResolvedValueOnce({
      ...sharing,
      source: 'remembered',
      recoveryPending,
    });
    const graph = initial(),
      apply = vi.fn();
    await act(async () =>
      root.render(
        <IcsEditor node={graph.nodes[0]} graph={graph} onApply={apply} onClose={vi.fn()} />,
      ),
    );
    expect(host.textContent).toContain('Saved sharing: Internet → TV LAN');
    expect(button('Forget saved sharing').disabled).toBe(false);
    await act(async () => button('Use saved sharing').click());
    const next = apply.mock.calls[0][0] as GraphState;
    expect(next.nodes.find((n) => n.data.kind === 'ics-tun')?.data.settings.sharingVersion).toBe(
      sharing.version,
    );
    expect(serviceCall).toHaveBeenCalledExactlyOnceWith('tun.sharing.get');
  },
);
it('confirms the fresh pair and wires upstream in one draft update without activating networking', async () => {
  const graph = initial(),
    apply = vi.fn(),
    close = vi.fn();
  await act(async () =>
    root.render(<IcsEditor node={graph.nodes[0]} graph={graph} onApply={apply} onClose={close} />),
  );
  expect(host.textContent).toContain('Internet → TV LAN');
  await act(async () => button('Use detected sharing').click());
  expect(apply).toHaveBeenCalledTimes(1);
  const next = apply.mock.calls[0][0] as GraphState;
  expect(next.nodes).toHaveLength(2);
  expect(next.edges).toHaveLength(1);
  expect(next.nodes.find((n) => n.data.kind === 'direct-outbound')?.data.settings.icsUpstream).toBe(
    true,
  );
  expect(serviceCall).toHaveBeenCalledExactlyOnceWith('tun.sharing.get');
  expect(close).toHaveBeenCalledTimes(1);
});

it('offers forgetting saved intent when Windows has a different active pair', async () => {
  vi.mocked(serviceCall).mockResolvedValue({
    ...sharing,
    source: 'native',
    hasSavedPair: true,
    windowsSharingActive: true,
  });
  const graph = initial();
  await act(async () =>
    root.render(
      <IcsEditor node={graph.nodes[0]} graph={graph} onApply={vi.fn()} onClose={vi.fn()} />,
    ),
  );
  expect(button('Forget saved sharing').disabled).toBe(false);
  expect(button('Restore sharing')).toBeUndefined();
  await act(async () => button('Forget saved sharing').click());
  expect(serviceCall).toHaveBeenCalledWith('tun.sharing.keep', {
    expectedVersion: sharing.version,
  });
});

const showDiagnostics = async () => {
  vi.useFakeTimers();
  const lan = { name: 'TV LAN', connected: true, forwarding: true, received: 100, sent: 80 };
  const report = {
    session: 'prior',
    lan,
    tunnel: { ...lan, name: 'ICS TUN' },
    route: true,
    routeOnly: false,
    guard: true,
    gateway: true,
    dhcp: true,
    dns: true,
  };
  const graph = initial();
  const call = vi.mocked(serviceCall);
  call.mockResolvedValueOnce({ ...sharing, managed: true }).mockResolvedValue(report);
  await act(async () =>
    root.render(
      <IcsEditor node={graph.nodes[0]} graph={graph} onApply={vi.fn()} onClose={vi.fn()} />,
    ),
  );
  expect(call).toHaveBeenCalledExactlyOnceWith('tun.sharing.get');
  const details = [...host.querySelectorAll('details')].find((d) =>
    d.textContent.includes('Internet sharing diagnostics'),
  )!;
  await act(async () => {
    details.open = true;
    await vi.advanceTimersByTimeAsync(0);
  });
  return { call, details, lan, report };
};

it('checks stalled traffic on demand and repairs only the confirmed sharing session', async () => {
  const { call, report, lan } = await showDiagnostics();
  await act(async () => button('Check traffic').click());
  call.mockResolvedValueOnce({ ...report, lan: { ...lan, received: 275 } });
  await advance(10_000);
  expect(host.textContent).toContain('nothing entered ICS TUN');
  await act(async () => button('Repair Internet sharing…').click());
  await act(async () => button('Cancel repair').click());
  expect(host.textContent).toContain('175 received');
  expect(call.mock.calls.every(([method]) => method !== 'tun.sharing.repair')).toBe(true);
  await act(async () => button('Repair Internet sharing…').click());
  call.mockRejectedValueOnce(new Error('Sharing has changed'));
  await act(async () => button('Repair now').click());
  expect(call).toHaveBeenLastCalledWith('tun.sharing.repair', {
    expectedSession: 'prior',
    routeOnly: false,
  });
  expect(host.textContent).toContain('Sharing has changed');
  expect(button('Repair now')).toBeUndefined();
  call.mockResolvedValue({ ...report, session: 'new' });
  await act(async () => button('Recheck status').click());
  await act(async () => button('Repair Internet sharing…').click());
  call.mockResolvedValueOnce({ ...report, session: 'new', dhcp: false });
  await act(async () => button('Repair now').click());
  expect(call).toHaveBeenLastCalledWith('tun.sharing.repair', {
    expectedSession: 'new',
    routeOnly: false,
  });
  await advance(4000);
  expect(host.textContent).toContain('DHCP listening');
  expect(host.textContent).toContain('Sharing checks passed');
});

it('keeps the traffic sample through a busy read and cancels a pending baseline retry', async () => {
  const { call, report, lan } = await showDiagnostics();
  const busy = { code: 'BUSY', message: 'Service busy.' };
  await act(async () => button('Check traffic').click());
  call
    .mockRejectedValueOnce(busy)
    .mockResolvedValueOnce({ ...report, lan: { ...lan, received: 170 } });
  await advance(10_000);
  await advance(1000);
  expect(host.textContent).toContain('70 received');
  expect(host.querySelector('[role=alert]')).toBeNull();

  call.mockRejectedValueOnce(busy);
  await act(async () => button('Check traffic').click());
  await act(async () => button('Cancel check').click());
  const count = call.mock.calls.length;
  await advance(20_000);
  expect(call).toHaveBeenCalledTimes(count);
  expect(host.textContent).toContain('70 received');
});

it('cancels sampling and never compares counters across sharing sessions', async () => {
  const { call, report } = await showDiagnostics();
  await act(async () => button('Check traffic').click());
  await act(async () => button('Cancel check').click());
  const count = call.mock.calls.length;
  await advance(11_000);
  expect(call).toHaveBeenCalledTimes(count);
  await act(async () => button('Check traffic').click());
  call.mockResolvedValueOnce({ ...report, session: 'replacement' });
  await advance(10_000);
  expect(host.textContent).toContain('Sharing or its counters changed');
  expect(host.textContent).not.toContain('No incoming');
});

async function advance(milliseconds: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(milliseconds);
  });
}

it('keeps verifying a collapsed repair and reports a persistent DHCP failure without replaying it', async () => {
  const { call, report, details } = await showDiagnostics();
  await act(async () => button('Repair Internet sharing…').click());
  call.mockResolvedValue({ ...report, session: 'reconnected', dhcp: false });
  await act(async () => button('Repair now').click());
  for (const open of [false, true]) {
    await act(async () => {
      details.open = open;
      await vi.advanceTimersByTimeAsync(0);
    });
    await advance(2_000);
    expect(button('Repair Internet sharing…')).toBeUndefined();
  }
  await advance(4_000);
  await advance(6_000);
  expect(host.textContent).toContain('not listening for DHCP');
  expect(host.textContent).not.toContain('Sharing checks passed');
  expect(call.mock.calls.filter(([method]) => method === 'tun.sharing.repair')).toHaveLength(1);
  const count = call.mock.calls.length;
  await advance(60_000);
  expect(call).toHaveBeenCalledTimes(count);
});

it('retries a busy verification but never credits a replacement session for the repair', async () => {
  const { call, report } = await showDiagnostics();
  await act(async () => button('Repair Internet sharing…').click());
  call
    .mockResolvedValueOnce({ ...report, session: 'repair' })
    .mockRejectedValueOnce({ code: 'BUSY' })
    .mockResolvedValueOnce({ ...report, session: 'replacement' });
  await act(async () => button('Repair now').click());
  await advance(2000);
  await advance(4000);
  expect(host.textContent).toContain('Sharing changed during verification');
  expect(call.mock.calls.filter(([method]) => method === 'tun.sharing.repair')).toHaveLength(1);
  expect(button('Repair now')).toBeUndefined();
});

it('restores an isolated route without escalating a stale request to a full reconnect', async () => {
  const { call, report } = await showDiagnostics();
  const missing = { ...report, route: false, routeOnly: true };
  call.mockResolvedValueOnce(missing);
  await act(async () => button('Refresh checks').click());
  await act(async () => button('Restore IPv4 route…').click());
  expect(button('Repair now')).toBeUndefined();
  call.mockRejectedValueOnce(new Error('Sharing checks changed'));
  await act(async () => button('Restore route').click());
  expect(call).toHaveBeenLastCalledWith('tun.sharing.repair', {
    expectedSession: 'prior',
    routeOnly: true,
  });
  await advance(15_000);
  expect(call.mock.calls.filter(([method]) => method === 'tun.sharing.repair')).toHaveLength(1);
  call.mockResolvedValueOnce(missing);
  await act(async () => button('Recheck status').click());
  await act(async () => button('Restore IPv4 route…').click());
  call.mockResolvedValueOnce({ ...report, session: 'fixed' });
  await act(async () => button('Restore route').click());
  expect(host.textContent).toContain('IPv4 route restored');
  expect(button('Repair Internet sharing…')).toBeDefined();
});
