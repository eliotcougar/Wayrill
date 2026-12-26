import { useEffect, useState } from 'react';
import { errorText, isServiceBusy, serviceCall } from './serviceClient';

type Link = {
  name: string;
  connected: boolean;
  forwarding: boolean;
  received: number;
  sent: number;
};
export type Health = {
  session: string;
  lan: Link;
  tunnel: Link;
  route: boolean;
  routeOnly: boolean;
  gateway: boolean | null;
  guard: boolean;
  dhcp: boolean | null;
  dns: boolean | null;
};

export const sampleSeconds = 10;
const verificationDelays = [2000, 4000, 6000];
const busyDelays = [250, 500, 1000];

type Report = {
  health: Health;
  repaired?: 'route' | 'sharing';
  sample?: ReturnType<typeof traffic>;
};

type PendingRead =
  | { phase: 'reading'; health?: Health }
  | ({ phase: 'starting' } & Report)
  | { phase: 'sampling'; health: Health; started: number }
  | { phase: 'verifying'; health: Health; attempt: number };

type State =
  | PendingRead
  | { phase: 'closed' }
  | { phase: 'repairing'; routeOnly: boolean }
  | { phase: 'failed'; error: string }
  | ({ phase: 'ready' | 'confirm' } & Report);

function traffic(start: Health, end: Health, elapsed: number) {
  const incoming = end.lan.received - start.lan.received;
  const sent = end.tunnel.sent - start.tunnel.sent;
  const replies = end.tunnel.received - start.tunnel.received;
  const outgoing = end.lan.sent - start.lan.sent;
  if (start.session !== end.session || Math.min(incoming, sent, replies, outgoing) < 0)
    return { message: 'Sharing or its counters changed. Run the check again.' };
  if (elapsed > 15_000 || elapsed < 0)
    return { message: 'The traffic check was interrupted. Run it again.' };

  const message = !incoming
    ? 'No incoming LAN unicast packets. Check the device’s IP address. DHCP broadcasts aren’t counted.'
    : !sent
      ? 'LAN activity, but nothing entered ICS TUN. This tunnel carries shared IPv4 traffic only.'
      : !replies
        ? 'Packets entered ICS TUN without return traffic. Check the shared routing rules and outbound.'
        : !outgoing
          ? 'ICS TUN received packets, but none left over the LAN.'
          : 'Both adapters carried traffic in both directions. If the device is still offline, check its DNS settings and routing rules.';
  return { message, lan: { incoming, outgoing }, tunnel: { incoming: replies, outgoing: sent } };
}

function checked(state: PendingRead, health: Health): State {
  switch (state.phase) {
    case 'reading':
      return { phase: 'ready', health };
    case 'starting':
      return { phase: 'sampling', health, started: performance.now() };
    case 'sampling':
      return {
        phase: 'ready',
        health,
        sample: traffic(state.health, health, performance.now() - state.started),
      };
    case 'verifying': {
      if (health.session !== state.health.session)
        return {
          phase: 'failed',
          error: 'Sharing changed during verification. Check the current session again.',
        };
      // The Windows roles can settle before the gateway and listeners do.
      const attempt = state.attempt + 1;
      if (attempt < verificationDelays.length && !(health.gateway && health.dhcp && health.dns))
        return { phase: 'verifying', health, attempt };
      return { phase: 'ready', health, repaired: 'sharing' };
    }
  }
}

export default function useSharingHealth() {
  const [state, setState] = useState<State>({ phase: 'closed' });

  useEffect(() => {
    if (
      state.phase !== 'reading' &&
      state.phase !== 'starting' &&
      state.phase !== 'sampling' &&
      state.phase !== 'verifying'
    )
      return;
    let cancelled = false;
    let timer: number | undefined;
    let retries = 0;
    function finish(next: State) {
      setState((current) => (current === state ? next : current));
    }
    const read = async () => {
      try {
        const result = await serviceCall<Health>('tun.sharing.health');
        if (!cancelled) finish(checked(state, result));
      } catch (reason) {
        if (cancelled) return;
        // Retry just this read. Restarting a traffic check would lose its baseline.
        if (isServiceBusy(reason)) {
          if (state.phase === 'verifying') {
            // Keep the original verification deadline even under load.
            const attempt = state.attempt + 1;
            if (attempt < verificationDelays.length) return finish({ ...state, attempt });
          } else {
            const delay = busyDelays.at(retries++);
            if (delay !== undefined) {
              timer = window.setTimeout(() => void read(), delay);
              return;
            }
          }
        }
        finish({ phase: 'failed', error: errorText(reason) });
      }
    };
    const delay =
      state.phase === 'sampling'
        ? sampleSeconds * 1000
        : state.phase === 'verifying'
          ? verificationDelays[state.attempt]
          : 0;
    if (delay) timer = window.setTimeout(() => void read(), delay);
    else void read();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [state]);

  async function repair() {
    if (state.phase !== 'confirm') return;
    const { session, routeOnly } = state.health;
    setState({ phase: 'repairing', routeOnly });
    try {
      const result = await serviceCall<Health>('tun.sharing.repair', {
        expectedSession: session,
        routeOnly,
      });
      // Route restoration has no Windows role or listener startup delay.
      setState(
        routeOnly
          ? { phase: 'ready', health: result, repaired: 'route' }
          : { phase: 'verifying', health: result, attempt: 0 },
      );
    } catch (reason) {
      setState({ phase: 'failed', error: errorText(reason) });
    }
  }

  function toggle(open: boolean) {
    // A repair continues in the keeper even when this disclosure is collapsed.
    setState((current) => {
      if (current.phase === 'repairing' || current.phase === 'verifying') return current;
      if (!open) return { phase: 'closed' };
      // A hidden repair may have finished long before the panel was reopened.
      return current.phase === 'closed' || current.phase === 'ready' || current.phase === 'failed'
        ? { phase: 'reading' }
        : current;
    });
  }

  function refresh() {
    if (state.phase === 'failed') setState({ phase: 'reading' });
    if (state.phase === 'ready') setState({ phase: 'reading', health: state.health });
  }

  function start(action: 'traffic' | 'repair') {
    if (state.phase === 'ready')
      setState({ ...state, phase: action === 'traffic' ? 'starting' : 'confirm' });
  }

  function cancel() {
    if (state.phase === 'sampling') setState({ phase: 'ready', health: state.health });
    else if (state.phase === 'starting' || state.phase === 'confirm')
      setState({ ...state, phase: 'ready' });
  }

  return { state, toggle, refresh, start, cancel, repair };
}
