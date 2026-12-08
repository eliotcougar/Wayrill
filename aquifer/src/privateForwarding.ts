import {
  maxPrivateServices,
  privateForwardingFormat,
  privateForwardingPrefix,
  privateId,
  privateServiceDomain,
  privateServicePort,
  type PrivateForwardingProfile,
  type PrivateRelay,
} from '@wayrill/core/privateForwarding';
import { outboundReferences } from '@wayrill/core/outboundReferences';
import { inboundObjects, inboundUsers, record, scalarText, settingsOf } from './users/model';
import { generatePoolConnections } from './users/poolConnections';
import type { NginxRoute } from './nginxRoutes';
import { jsonArray } from './graph/xrayJson';
import { xrayTransport } from './xrayIngress';
import { localOnlyInbound } from './nginxRoutes';

type Identity = { id: string; name: string; credential: string };
export type Publisher = Identity & { localPort: number };
export type Viewer = Identity & { services: string[] };
export type PrivateForwarding = {
  inboundTag: string;
  publishers: Publisher[];
  viewers: Viewer[];
  endpoint?: { address?: string; port?: number; serverName?: string };
};

const services = (value: unknown): unknown[] => (jsonArray(value) ? value : []);
const validPort = (value: unknown): value is number =>
  typeof value === 'number' && Number.isInteger(value) && value >= 1 && value <= 65535;
const reverseTag = (id: string) => privateForwardingPrefix + id;
const accountName = (id: string) => reverseTag(id) + '@wayrill.invalid';

export function parsePrivateForwarding(value: unknown): PrivateForwarding {
  const { inboundTag, publishers, viewers, endpoint } = record(value);
  function invalid(): never {
    throw new Error('Invalid private forwarding configuration.');
  }
  if (
    typeof inboundTag !== 'string' ||
    !inboundTag ||
    inboundTag.length > 256 ||
    !jsonArray(publishers) ||
    publishers.length > maxPrivateServices ||
    !jsonArray(viewers) ||
    viewers.length > maxPrivateServices
  )
    invalid();
  const ids = new Set<string>();
  const credentials = new Set<string>();
  function identity(item: unknown): Identity {
    const { id, name, credential } = record(item);
    if (
      typeof id !== 'string' ||
      !privateId.test(id) ||
      ids.has(id) ||
      typeof credential !== 'string' ||
      !privateId.test(credential) ||
      credentials.has(credential) ||
      typeof name !== 'string' ||
      !name.trim() ||
      name.length > 100 ||
      Array.from(name).some((char) => {
        const code = char.charCodeAt(0);
        return code < 32 || (code >= 127 && code <= 159);
      })
    )
      invalid();
    ids.add(id);
    credentials.add(credential);
    return { id, name, credential };
  }
  const hosts = publishers.map((item): Publisher => {
    const host = identity(item);
    const { localPort } = record(item);
    if (!validPort(localPort)) invalid();
    return { ...host, localPort };
  });
  const hostIds = new Set(hosts.map((host) => host.id));
  const override: NonNullable<PrivateForwarding['endpoint']> = {};
  const { address, port, serverName } = record(endpoint);
  if (port !== undefined) {
    if (!validPort(port)) invalid();
    override.port = port;
  }
  for (const [key, name] of [
    ['address', address],
    ['serverName', serverName],
  ] as const) {
    if (name === undefined || name === '') continue;
    if (typeof name !== 'string' || name.length > 253 || !name.trim()) invalid();
    override[key] = name.trim();
  }
  return {
    inboundTag,
    ...(Object.keys(override).length ? { endpoint: override } : {}),
    publishers: hosts,
    viewers: viewers.map((item): Viewer => {
      const viewer = identity(item);
      const grants = record(item).services;
      if (
        !jsonArray(grants) ||
        grants.length > hosts.length ||
        grants.some((grant) => typeof grant !== 'string' || !hostIds.has(grant)) ||
        new Set(grants).size !== grants.length
      )
        invalid();
      return { ...viewer, services: grants as string[] };
    }),
  };
}

export function privateForwardingInbounds(config: Record<string, unknown>) {
  return inboundObjects(config).filter(
    (inbound): inbound is Record<string, unknown> & { tag: string } =>
      inbound.protocol === 'vless' &&
      typeof inbound.tag === 'string' &&
      !!inbound.tag &&
      record(inbound.sniffing).enabled !== true &&
      ['raw', 'ws', 'xhttp'].includes(xrayTransport(inbound).network),
  );
}

export function addPrivateForwards(config: Record<string, unknown>, value: PrivateForwarding) {
  const plan = parsePrivateForwarding(value);
  const inbounds = inboundObjects(config);
  const inbound = privateForwardingInbounds(config).find((item) => item.tag === plan.inboundTag);
  if (!inbound || inbounds.filter((item) => item.tag === plan.inboundTag).length !== 1)
    throw new Error('Choose a uniquely tagged VLESS inbound with sniffing disabled.');
  const settings = settingsOf(inbound);
  if (settings.decryption && settings.decryption !== 'none')
    throw new Error('Private forwarding currently requires VLESS decryption set to none.');
  const { security } = xrayTransport(inbound);
  if (!['tls', 'reality'].includes(security) && (security !== 'none' || !localOnlyInbound(inbound)))
    throw new Error('Use TLS, REALITY, or a loopback VLESS inbound behind TLS.');
  const routing = record(config.routing);
  if (routing.script) throw new Error('Private forwarding requires Xray routing rules.');

  const accounts = inboundUsers(inbound);
  const identities = new Set(accounts.map((account) => scalarText(account.id).toLowerCase()));
  const names = new Set(accounts.map((account) => scalarText(account.email).toLowerCase()));
  const configuredTags = new Set([
    ...services(config.outbounds).map((item) => record(item).tag),
    ...[record(config.api).tag, record(config.metrics).tag],
    ...services(record(config.reverse).portals).map((item) => record(item).tag),
  ]);
  const block = privateForwardingPrefix + 'block';
  const privateTags = new Set(plan.publishers.map((host) => reverseTag(host.id)));
  if (configuredTags.has(block) || [...privateTags].some((tag) => configuredTags.has(tag)))
    throw new Error('A private forwarding tag is already used in this Xray configuration.');
  const outbounds = services(config.outbounds);
  const existingRules = services(routing.rules);
  const usesPrivateTag = (tag: unknown) => typeof tag === 'string' && privateTags.has(tag);
  if (
    existingRules.some((rule) => usesPrivateTag(record(rule).outboundTag)) ||
    outbounds.some((out) =>
      outboundReferences(record(out)).some(
        (ref) => ref.namespace === 'outbound' && usesPrivateTag(ref.tag),
      ),
    )
  ) {
    throw new Error('Private forwarding destinations can only be used by their viewer grants.');
  }
  for (const balancer of services(routing.balancers)) {
    const { selector, fallbackTag } = record(balancer);
    if (
      usesPrivateTag(fallbackTag) ||
      services(selector).some(
        (prefix) =>
          typeof prefix === 'string' &&
          [block, ...privateTags].some((tag) => tag.startsWith(prefix)),
      )
    )
      throw new Error('An existing balancer selects the generated private forwarding tags.');
  }
  for (const item of [...plan.publishers, ...plan.viewers]) {
    if (identities.has(item.credential) || names.has(accountName(item.id)))
      throw new Error('A private forwarding credential is already used in this inbound.');
  }

  const scopedUsers = [...plan.viewers, ...plan.publishers].map((item) => accountName(item.id));
  const rules = plan.publishers.flatMap((host) => {
    const user = plan.viewers
      .filter((viewer) => viewer.services.includes(host.id))
      .map((viewer) => accountName(viewer.id));
    return user.length
      ? [
          {
            type: 'field',
            inboundTag: [plan.inboundTag],
            user,
            domain: ['full:' + privateServiceDomain(host.id)],
            port: privateServicePort,
            network: 'tcp',
            outboundTag: reverseTag(host.id),
          },
        ]
      : [];
  });
  if (outbounds.length === 0 || scopedUsers.length) {
    config.outbounds = [...outbounds, { tag: block, protocol: 'blackhole' }];
  }
  config.routing = {
    ...routing,
    rules: [
      ...rules,
      ...(scopedUsers.length
        ? [
            {
              type: 'field',
              inboundTag: [plan.inboundTag],
              user: scopedUsers,
              outboundTag: block,
            },
          ]
        : []),
      ...existingRules,
    ],
  };
  const generated = [
    ...plan.publishers.map((host) => ({
      id: host.credential,
      email: accountName(host.id),
      reverse: { tag: reverseTag(host.id) },
    })),
    ...plan.viewers.map((viewer) => ({ id: viewer.credential, email: accountName(viewer.id) })),
  ];
  const userKey =
    settings.clients === undefined && settings.users !== undefined ? 'users' : 'clients';
  inbound.settings = { ...settings, [userKey]: [...accounts, ...generated] };
}

export async function privateProfile(
  plan: PrivateForwarding,
  item: Publisher | Viewer,
  inbound: Record<string, unknown>,
  endpoint: { address: string; port: number; serverName: string },
  route?: NginxRoute,
): Promise<PrivateForwardingProfile> {
  if (
    xrayTransport(inbound).security === 'none' &&
    (!route?.terminatesTls || !localOnlyInbound(inbound))
  )
    throw new Error('A plaintext VLESS inbound must be bound to loopback behind the TLS relay.');
  const override = plan.endpoint;
  const address = override?.address || route?.address || endpoint.address;
  const port = override?.port ?? route?.port ?? endpoint.port;
  const serverName = override?.serverName || route?.serverName || endpoint.serverName;
  const generated = await generatePoolConnections(
    {
      id: item.id,
      name: item.name,
      protocol: 'vless',
      users: [
        {
          id: item.id,
          name: item.name,
          enabled: true,
          account: { id: item.credential },
        },
      ],
    },
    inbound,
    address,
    port,
    serverName,
    route ? { ...route, address, port, serverName } : undefined,
  );
  const { settings, streamSettings } = generated.users[0].outbound;
  const network = streamSettings.network as PrivateRelay['network'];
  const security = streamSettings.security as PrivateRelay['security'];
  if (!['raw', 'ws', 'xhttp'].includes(network) || !['tls', 'reality'].includes(security))
    throw new Error('Choose a VLESS raw TCP, WebSocket, or XHTTP relay secured by TLS or REALITY.');
  const secure = record(streamSettings[security + 'Settings']);
  const transport = record(streamSettings[network + 'Settings']);
  if (transport.header || transport.headers || (network === 'ws' && security !== 'tls'))
    throw new Error('This relay uses transport options that require a different VLESS inbound.');
  const relay: PrivateRelay = {
    address: String(settings.address),
    port: Number(settings.port),
    security,
    network,
    serverName: String(secure.serverName),
  };
  if (security === 'reality') {
    relay.publicKey = String(secure.password);
    relay.shortId = String(secure.shortId);
  } else if (jsonArray(secure.alpn) && secure.alpn.length) {
    const protocols = secure.alpn.filter(
      (item): item is NonNullable<PrivateRelay['alpn']>[number] =>
        item === 'h2' || item === 'http/1.1' || item === 'h3',
    );
    if (protocols.length !== secure.alpn.length)
      throw new Error('This relay uses an unsupported TLS ALPN option.');
    relay.alpn = protocols;
  }
  if (network !== 'raw') {
    if (typeof transport.path === 'string' && transport.path) relay.path = transport.path;
    if (typeof transport.host === 'string' && transport.host) relay.host = transport.host;
  }
  if (network === 'xhttp' && transport.mode) relay.mode = transport.mode as PrivateRelay['mode'];
  const viewer = 'services' in item;
  const selected = viewer
    ? plan.publishers.filter((host) => item.services.includes(host.id))
    : [item];
  if (!selected.length) throw new Error('Select at least one published service for this viewer.');
  return {
    format: privateForwardingFormat,
    version: 1,
    id: item.id,
    name: item.name,
    role: viewer ? 'viewer' : 'host',
    credential: item.credential,
    relay,
    services: selected.map((host, index) => ({
      id: host.id,
      name: host.name,
      localPort: viewer ? 15900 + index : host.localPort,
    })),
  };
}
