import { jsonArray } from './graph/xrayJson';
import { record, scalarText } from './users/model';
import {
  children,
  exactName,
  formatAddress,
  inherited,
  listeners,
  loopback,
  publicPort,
  sameListener,
  xrayAddress,
  type Listener,
  type NginxDirective,
  type NginxObservation,
} from './nginxConfig';
import { httpPaths, httpProxy, httpVersions } from './nginxHttp';
import { streamRelays, type StreamRelay } from './nginxStream';
import { indexListeners, type BoundInbound, type ListenerIndex } from './xrayListeners';
import { fallbackFronts, type HttpFront } from './xrayFallbackRoutes';
import {
  relaySecurity,
  xrayTlsAlpn,
  type HttpVersion,
  type RelayNetwork,
  type RelaySecurity,
  type XrayTransport,
} from './xrayIngress';

export type { NginxDirective, NginxObservation } from './nginxConfig';

export type NginxRoute = {
  inbound: number;
  address: string;
  port: number;
  serverName: string;
  backend: string;
  network: RelayNetwork;
  security: RelaySecurity;
  alpn?: string[];
  via?: string;
  terminatesTls?: boolean;
  http?: {
    location: string;
    path?: string;
    grpc?: { service: string; multiMode: boolean };
  };
};

export function localOnlyInbound(inbound: Record<string, unknown>) {
  const bind = xrayAddress(inbound);
  return !!bind && ('socket' in bind || loopback(bind.host));
}

function stringList(value: unknown): string[] {
  return jsonArray(value)
    ? value.filter((item) => typeof item === 'string')
    : typeof value === 'string' && value
      ? [value]
      : [];
}

function streamNames(
  relay: StreamRelay,
  incoming: XrayTransport,
  security: RelaySecurity,
  sshHost: string,
) {
  if (security === 'none') return [''];
  if (security === 'reality')
    return stringList(record(incoming.stream.realitySettings).serverNames);
  if (!relay.tls) {
    const preferred = scalarText(record(incoming.stream.tlsSettings).serverName);
    if (preferred) return [preferred];
  }
  if (relay.names.length) return relay.names;
  return !relay.tls || exactName(sshHost) ? [sshHost] : [];
}

function streamProtocols(
  relay: StreamRelay,
  network: string,
  security: RelaySecurity,
  allowed: string[],
) {
  if (network === 'masque') return [relay.network === 'tcp' ? 'h2' : 'h3'];
  if (relay.network === 'udp' || security !== 'tls') return [''];
  let choices: string[];
  switch (network) {
    case 'grpc':
      choices = ['h2'];
      break;
    case 'ws':
    case 'httpupgrade':
      choices = ['http/1.1'];
      break;
    case 'xhttp':
      choices = ['h2', 'http/1.1'];
      break;
    default:
      return allowed.length ? allowed : relay.alpnDispatch ? ['h2', 'http/1.1'] : [''];
  }
  return choices.filter((item) => !allowed.length || allowed.includes(item));
}

function streamRoutes(inbounds: ListenerIndex, relays: StreamRelay[], sshHost: string) {
  const routes: NginxRoute[] = [];
  const resolve = (relay: StreamRelay, inbound: BoundInbound) => {
    const { incoming } = inbound;
    if (
      !relaySecurity(incoming.security) ||
      relay.proxyProtocol !== incoming.proxyProtocol ||
      relay.localHandoff
    )
      return;
    // TLS on the upstream socket is a separate handshake. Its negotiated ALPN
    // cannot be derived for HTTP transports from the public ClientHello alone.
    if (relay.upstreamTls && (incoming.network !== 'raw' || incoming.security !== 'tls')) return;
    if (relay.tls && !relay.upstreamTls && incoming.security !== 'none') return;
    if (relay.alpnDispatch && incoming.security === 'reality') return;

    const security = relay.tls ? 'tls' : relay.upstreamTls ? 'none' : incoming.security;
    const names = streamNames(relay, incoming, security, sshHost);
    const allowed = relay.tls ? relay.alpn : xrayTlsAlpn(incoming);
    const offered = streamProtocols(relay, incoming.network, security, allowed);
    for (const serverName of names) {
      // An IP address is usable as a certificate name, but Go suppresses IP SNI.
      for (const protocol of offered) {
        if (
          relay.tls &&
          protocol === 'h2' &&
          incoming.network !== 'raw' &&
          !relay.alpn.includes('h2')
        )
          continue;
        const bind = relay.target(
          exactName(serverName) ? serverName : '',
          protocol ? [protocol] : [],
        );
        if (!bind || inbounds.unique(bind, relay.network) !== inbound) continue;
        const alpn = protocol ? [protocol] : security === 'tls' && !relay.tls ? allowed : [];
        routes.push({
          inbound: inbound.index,
          address: sshHost,
          port: relay.port,
          serverName,
          backend: formatAddress(bind),
          network: relay.network,
          security,
          ...(alpn.length ? { alpn } : {}),
          ...(relay.tls || relay.upstreamTls ? { terminatesTls: true } : {}),
        });
        break;
      }
    }
  };
  for (const relay of relays) {
    const candidates = new Set<BoundInbound>();
    for (const bind of relay.targets) {
      const inbound = inbounds.unique(bind, relay.network);
      if (inbound) candidates.add(inbound);
    }
    // Preserve inbound order even when a map lists its targets in another order.
    for (const inbound of [...candidates].sort((a, b) => a.index - b.index))
      resolve(relay, inbound);
  }
  return routes;
}

function publicHttpFronts(
  entry: Listener,
  relays: StreamRelay[],
  host: string,
  version: HttpVersion,
): HttpFront[] {
  if (version === 'h3' && entry.family !== 'quic') return [];
  if (version !== 'h3' && entry.family !== 'tcp') return [];
  if (version === 'h2' && !entry.http2) return [];
  const port = publicPort(entry.address);
  const fronts: HttpFront[] =
    port && !entry.proxyProtocol ? [{ port, tls: entry.tls, alpn: version }] : [];
  for (const relay of relays) {
    if (
      relay.network !== (version === 'h3' ? 'udp' : 'tcp') ||
      relay.proxyProtocol !== entry.proxyProtocol ||
      relay.upstreamTls ||
      (relay.tls && entry.tls) ||
      (relay.tls && version === 'h2' && !relay.alpn.includes('h2'))
    )
      continue;
    const target = relay.target(
      entry.tls || relay.tls ? host : '',
      entry.tls || relay.tls ? [version] : [],
    );
    if (target && sameListener(entry.address, target)) {
      fronts.push({
        port: relay.port,
        tls: entry.tls || relay.tls,
        alpn: version,
        via: formatAddress(target),
      });
    }
  }
  return fronts;
}

function* httpServers(config: NginxDirective[], sshHost: string) {
  for (const context of config) {
    if (context.name !== 'http') continue;
    const servers = children(context, 'server');
    for (const server of servers) {
      if (['on', 'optional'].includes(inherited('ssl_verify_client', server, context)?.[0] ?? ''))
        continue;
      const names = children(server, 'server_name')
        .flatMap(({ args }) => args)
        .filter(exactName);
      if (!names.length && servers.length === 1 && exactName(sshHost)) names.push(sshHost);
      if (names.length) yield { context, server, names, entries: listeners(context, server) };
    }
  }
}

// First bind a location to a compatible Xray request. External listeners and
// TLS handoffs are resolved separately because several may serve that request.
function* httpBackends(config: NginxDirective[], inbounds: ListenerIndex, sshHost: string) {
  for (const { context, server, names, entries } of httpServers(config, sshHost)) {
    for (const location of children(server, 'location')) {
      const proxy = httpProxy(context, location);
      if (!proxy) continue;
      const target = inbounds.unique(proxy.bind, 'tcp');
      if (!target) continue;
      const backend = formatAddress(proxy.bind);
      for (const host of names) {
        for (const path of httpPaths(target.incoming, context, server, location, host, proxy))
          yield { host, entries, backend, target, path };
      }
    }
  }
}

function* httpRoutes(
  config: NginxDirective[],
  inbounds: ListenerIndex,
  relays: StreamRelay[],
  sshHost: string,
): Generator<NginxRoute> {
  for (const {
    host,
    entries,
    backend,
    target,
    path: { request, ...path },
  } of httpBackends(config, inbounds, sshHost)) {
    const { incoming, index } = target;
    const xhttp = incoming.network === 'xhttp';
    const versions = httpVersions(incoming.network);
    for (const entry of entries) {
      for (const version of versions) {
        const fronts = publicHttpFronts(entry, relays, host, version);
        if (
          entry.family === 'tcp' &&
          (version !== 'h2' || entry.http2) &&
          (version !== 'http/1.1' || !xhttp || incoming.options.mode === 'stream-one')
        ) {
          fronts.push(...fallbackFronts(inbounds, relays, entry, host, version, request));
        }
        for (const front of fronts) {
          if (!front.tls && xhttp && version !== 'http/1.1') continue;
          yield {
            inbound: index,
            address: host,
            port: front.port,
            serverName: host,
            backend,
            network: version === 'h3' ? 'udp' : 'tcp',
            security: front.tls ? 'tls' : 'none',
            ...(front.tls ? { alpn: [front.alpn], terminatesTls: true } : {}),
            ...(front.via ? { via: front.via } : {}),
            http: path,
          };
        }
      }
    }
  }
}

export function nginxRoutes(
  observation: NginxObservation | undefined,
  config: Record<string, unknown>,
  sshHost: string,
) {
  if (observation?.state !== 'ready') return [];
  const inbounds = indexListeners(config);
  const relays = streamRelays(observation.config);
  const routes = [
    ...streamRoutes(inbounds, relays, sshHost),
    ...httpRoutes(observation.config, inbounds, relays, sshHost),
  ];
  const unique = new Map<string, NginxRoute>();
  for (const route of routes) {
    const key = JSON.stringify(
      route.http
        ? { ...route, alpn: undefined, http: { ...route.http, grpc: route.http.grpc?.service } }
        : route,
    );
    const previous = unique.get(key);
    if (!previous || (route.alpn?.[0] === 'h2' && previous.alpn?.[0] !== 'h2'))
      unique.set(key, route);
  }
  return [...unique.values()];
}

function compareCredentials(a: NginxRoute, b: NginxRoute) {
  return (
    Number(b.security !== 'none') - Number(a.security !== 'none') ||
    Number(b.port === 443) - Number(a.port === 443) ||
    Number(a.http?.grpc?.multiMode === true) - Number(b.http?.grpc?.multiMode === true) ||
    Number(b.network === 'tcp') - Number(a.network === 'tcp') ||
    Number(b.alpn?.[0] === 'h2') - Number(a.alpn?.[0] === 'h2')
  );
}

// Graphs show all observed routes. Credentials choose one per inbound, with
// the first observed route winning ties.
export function nginxCredentialRoutes(routes: readonly NginxRoute[]) {
  const chosen = new Map<number, NginxRoute>();
  for (const route of routes) {
    const current = chosen.get(route.inbound);
    if (!current || compareCredentials(route, current) < 0) chosen.set(route.inbound, route);
  }
  return chosen;
}

export function nginxRouteLabel(route: NginxRoute) {
  const target = formatAddress({ host: route.address, port: route.port });
  const protocol = route.alpn?.[0];
  if (route.http) {
    const service = route.http.grpc?.service;
    return (
      (route.security === 'tls' ? 'https://' : 'http://') +
      target +
      (service?.startsWith('/') ? service : (route.http.path ?? route.http.location)) +
      (protocol ? ' · ' + protocol : '')
    );
  }
  return (
    target +
    ' · ' +
    route.network.toUpperCase() +
    (route.serverName ? ' · SNI ' + route.serverName : '')
  );
}
