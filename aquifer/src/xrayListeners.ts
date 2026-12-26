import { sameListener, xrayAddress, type Address } from './nginxConfig';
import { inboundObjects, settingsOf } from './users/model';
import {
  xrayRelayNetworks,
  xrayTransport,
  type RelayNetwork,
  type XrayTransport,
} from './xrayIngress';

export type BoundInbound = {
  index: number;
  bind: Address;
  raw: Record<string, unknown>;
  incoming: XrayTransport;
};

const endpoint = (address: Address) => ('socket' in address ? address.socket : address.port);

export function indexListeners(config: Record<string, unknown>) {
  const buckets = {
    tcp: new Map<string | number, BoundInbound[]>(),
    udp: new Map<string | number, BoundInbound[]>(),
  };
  const gateways: BoundInbound[] = [];
  for (const [index, raw] of inboundObjects(config).entries()) {
    const bind = xrayAddress(raw);
    if (!bind) continue;
    const incoming = xrayTransport(raw);
    const listener = { index, bind, incoming, raw };
    const networks = new Set(xrayRelayNetworks(raw, incoming));
    for (const network of networks) {
      const bucket = buckets[network];
      const key = endpoint(bind);
      const listeners = bucket.get(key);
      if (listeners) listeners.push(listener);
      else bucket.set(key, [listener]);
    }
    if (
      networks.has('tcp') &&
      incoming.security === 'tls' &&
      Array.isArray(settingsOf(raw).fallbacks)
    )
      gateways.push(listener);
  }

  // A wildcard and an exact bind can both match a loopback target. Never let
  // input order or a later TLS/PROXY check break that tie.
  function unique(target: Address, network: RelayNetwork) {
    let found: BoundInbound | undefined;
    for (const listener of buckets[network].get(endpoint(target)) ?? []) {
      if (!sameListener(listener.bind, target)) continue;
      if (found) return;
      found = listener;
    }
    return found;
  }
  return { unique, gateways };
}

export type ListenerIndex = ReturnType<typeof indexListeners>;
