import { jsonRecord, parseXrayJson, jsonText, jsonArray, parseJson } from './xrayJson';
import { parseShareUrl, serverAddress, validateLinkStream } from './shareLink';
import { decodeBase64 as decode } from './base64';
const record = (v: unknown): Record<string, unknown> => (jsonRecord(v) ? v : {});
const list = (value: string) =>
  value
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);

function legacyVmess(text: string, maxConfigBytes: number) {
  const value = parseXrayJson(
      decode(text.slice(text.indexOf('://') + 3).split('#')[0]),
      undefined,
      maxConfigBytes,
    ),
    v = record(value);
  const allowed = [
    'v',
    'ps',
    'add',
    'port',
    'id',
    'aid',
    'scy',
    'net',
    'type',
    'host',
    'path',
    'tls',
    'sni',
    'alpn',
    'fp',
    'insecure',
  ];
  if (Object.keys(v).some((k) => !allowed.includes(k)))
    throw new Error('VMess contains unmapped link fields. Original retained.');
  if (v.aid !== undefined && Number(v.aid) !== 0)
    throw new Error('Legacy VMess alterId is unsupported by the pinned core. Original retained.');
  if (!['0', 'false', ''].includes(jsonText(v.insecure ?? '0')))
    throw new Error('The pinned core removed insecure TLS. Original retained.');
  const network = jsonText(v.net ?? 'tcp'),
    stream: Record<string, unknown> = {
      network: network === 'tcp' ? 'raw' : network,
      security: jsonText(v.tls || 'none'),
    };
  if (!['raw', 'ws', 'httpupgrade', 'grpc', 'xhttp', 'kcp'].includes(String(stream.network)))
    throw new Error('VMess link transport is not mapped. Original retained.');
  if (['ws', 'httpupgrade', 'xhttp'].includes(String(stream.network)))
    stream[`${jsonText(stream.network)}Settings`] = {
      host: v.host ?? '',
      path: v.path ?? '',
      ...(stream.network === 'xhttp' && v.type ? { mode: v.type } : {}),
    };
  else if (stream.network === 'grpc')
    stream.grpcSettings = {
      authority: v.host ?? '',
      serviceName: v.path ?? '',
      multiMode: v.type === 'multi',
    };
  else if (stream.network === 'kcp')
    stream.kcpSettings = {
      seed: v.path ?? '',
      ...(v.type && v.type !== 'none' ? { header: { type: v.type } } : {}),
    };
  else if (v.type === 'http')
    stream.rawSettings = {
      header: {
        type: 'http',
        request: { path: [v.path || '/'], headers: { Host: list(jsonText(v.host ?? '')) } },
      },
    };
  if (stream.security === 'tls')
    stream.tlsSettings = {
      ...(v.sni ? { serverName: v.sni } : {}),
      ...(v.alpn ? { alpn: list(jsonText(v.alpn)) } : {}),
      ...(v.fp ? { fingerprint: v.fp } : {}),
    };
  const address = serverAddress(jsonText(v.add ?? ''));
  return {
    name: jsonText(v.ps ?? ''),
    address,
    config: {
      protocol: 'vmess',
      settings: {
        address,
        port: Number(v.port),
        id: jsonText(v.id ?? ''),
        security: jsonText(v.scy || 'auto'),
      },
      streamSettings: stream,
    },
  };
}

function readAuthority(text: string, scheme: string) {
  let source = text;
  if (['ss', 'socks', 'socks5'].includes(scheme)) {
    const body = text.slice(text.indexOf('://') + 3),
      main = body.split(/[?#]/)[0];
    // A plain SOCKS host (including IPv6) needs no credentials. Only opaque
    // authorities use the legacy whole-authority Base64 representation.
    if (!main.includes('@') && !main.includes(':') && !main.startsWith('[')) {
      const decoded = decode(main),
        separator = decoded.lastIndexOf('@');
      // Legacy Base64 contains literal credentials, not URL-escaped userinfo.
      // Protect reserved characters before passing the authority to URL.
      const authority =
        separator < 0
          ? decoded
          : `${encodeURIComponent(decoded.slice(0, separator))}${decoded.slice(separator)}`;
      source = `${scheme}://${authority}${body.slice(main.length)}`;
    }
  }
  const u = parseShareUrl(source);
  const server = serverAddress(u.hostname),
    port = Number(
      u.port ||
        (['hysteria2', 'hy2', 'trojan', 'https', 'masque'].includes(scheme)
          ? 443
          : scheme === 'http'
            ? 80
            : 0),
    );
  if (!Number.isInteger(port) || port < 1 || port > 65535)
    throw new Error('A server and valid port are required.');
  let user = decodeURIComponent(u.username),
    password = decodeURIComponent(u.password);
  const userInfo = () => {
    // URL getters cannot distinguish a trailing colon from omitted credentials.
    const authority = source.slice(source.indexOf('://') + 3).split(/[/?#]/, 1)[0];
    return decodeURIComponent(authority.slice(0, Math.max(0, authority.lastIndexOf('@'))));
  };
  if (['ss', 'socks', 'socks5'].includes(scheme) && (user || password)) {
    // Decode the complete userinfo before separating it, as in v2rayN.
    const info = userInfo(),
      auth = info.includes(':') ? info : decode(info),
      colon = auth.indexOf(':');
    if (colon < 0) throw new Error('Credentials need a username/method and password.');
    user = auth.slice(0, colon);
    password = auth.slice(colon + 1);
  }
  return { url: u, server, port, user, password, userInfo };
}

function protocolName(scheme: string) {
  switch (scheme) {
    case 'ss':
      return 'shadowsocks';
    case 'socks5':
      return 'socks';
    case 'hysteria2':
    case 'hy2':
      return 'hysteria';
    case 'https':
      return 'http';
    default:
      return scheme;
  }
}

type Authority = ReturnType<typeof readAuthority>;

function accountSettings(
  scheme: string,
  { url, server, port, user, password, userInfo }: Authority,
) {
  const q = url.searchParams;
  const endpoint = { address: server, port };
  switch (scheme) {
    case 'wireguard':
      return {
        secretKey: userInfo(),
        noKernelTun: true,
        peers: [
          {
            publicKey: q.get('publickey') ?? '',
            endpoint: `${server.includes(':') ? '[' + server + ']' : server}:${port}`,
            allowedIPs: ['0.0.0.0/0', '::/0'],
            ...(q.get('presharedkey') ? { preSharedKey: q.get('presharedkey') } : {}),
            ...(q.get('keepalive') ? { keepAlive: Number(q.get('keepalive')) } : {}),
          },
        ],
        ...(q.get('address') ? { address: list(q.get('address')!) } : {}),
        ...(q.get('mtu') ? { mtu: Number(q.get('mtu')) } : {}),
        ...(q.get('dns') ? { remoteDNS: list(q.get('dns')!) } : {}),
        ...(q.get('reserved') ? { reserved: parseJson(`[${q.get('reserved')}]`) } : {}),
      };
    case 'shadowsocks':
      return { ...endpoint, method: user, password };
    case 'trojan':
      return { ...endpoint, password: userInfo() };
    case 'http':
    case 'socks':
      return user ? { ...endpoint, user, pass: password } : endpoint;
    case 'hysteria':
      return { ...endpoint, version: 2 };
    case 'masque':
      return endpoint;
    case 'vmess': {
      if (!user || password || /[:@\s]/.test(userInfo()))
        throw new Error('VMess requires a user ID without a password. Original retained.');
      // Xray also accepts short custom IDs and derives a UUID from their UTF-8 bytes.
      if (
        new TextEncoder().encode(user).length > 30 &&
        !/^[\da-f]{8}-?[\da-f]{4}-?[\da-f]{4}-?[\da-f]{4}-?[\da-f]{12}$/i.test(user)
      )
        throw new Error('VMess requires a UUID or a custom ID of at most 30 bytes.');
      // VMess encryption belongs to the account. The URI's security controls TLS.
      const encryption = q.get('encryption') ?? 'auto';
      const security = ['aes-128-gcm', 'chacha20-poly1305', 'none', 'zero'].includes(encryption)
        ? encryption
        : 'auto';
      return { ...endpoint, id: user, security };
    }
    default:
      throw new Error(
        'This share-link protocol is not mapped by the pinned core. Original retained.',
      );
  }
}

function tlsSettings(q: URLSearchParams) {
  function alias(key: string, other: string, normalize = (value: string) => value) {
    const primary = q.get(key)?.trim();
    const alternate = q.get(other)?.trim();
    if (primary && alternate && normalize(primary) !== normalize(alternate))
      throw new Error(`Conflicting ${key} and ${other} parameters. Original retained.`);
    return primary || alternate;
  }
  const serverName = alias('sni', 'peer');
  // Compare sets while preserving the sender's order in the exported settings.
  const pinnedPeerCertSha256 = alias('pinSHA256', 'pcs', (value) =>
    [...new Set(value.toLowerCase().split(','))].sort().join(','),
  );
  return {
    ...(serverName ? { serverName } : {}),
    ...(q.get('alpn') ? { alpn: list(q.get('alpn')!) } : {}),
    ...(q.get('fp') ? { fingerprint: q.get('fp') } : {}),
    ...(pinnedPeerCertSha256 ? { pinnedPeerCertSha256 } : {}),
    ...(q.get('vcn') ? { verifyPeerCertByName: q.get('vcn') } : {}),
    ...(q.get('ech') ? { echConfigList: q.get('ech') } : {}),
  };
}

function linkStream(
  scheme: string,
  { url: u, user, password, userInfo }: Authority,
  maxConfigBytes: number,
) {
  const q = u.searchParams;
  const network = q.get('type') ?? (['hysteria', 'masque'].includes(scheme) ? scheme : 'raw'),
    security =
      q.get('security') ??
      (['trojan', 'hysteria', 'masque'].includes(scheme) || u.protocol === 'https:'
        ? 'tls'
        : 'none');
  if (
    !['raw', 'tcp', 'ws', 'httpupgrade', 'grpc', 'xhttp', 'kcp', 'hysteria', 'masque'].includes(
      network,
    )
  )
    throw new Error('Unsupported link transport. Original retained.');
  if (!['none', 'tls', 'reality'].includes(security))
    throw new Error('Unsupported link security. Original retained.');
  if (scheme === 'vmess' && (network === 'hysteria' || network === 'masque'))
    throw new Error('Unsupported VMess transport. Original retained.');
  const transport = network === 'tcp' ? 'raw' : network;
  validateLinkStream(u, transport, security);
  const stream: Record<string, unknown> = { network: transport, security };
  if (security === 'tls') stream.tlsSettings = tlsSettings(q);
  if (security === 'reality')
    stream.realitySettings = {
      serverName: q.get('sni') ?? '',
      fingerprint: q.get('fp') ?? 'chrome',
      password: q.get('pbk') ?? '',
      shortId: q.get('sid') ?? '',
      spiderX: q.get('spx') ?? '',
      ...(q.get('pqv') ? { mldsa65Verify: q.get('pqv') } : {}),
    };
  if (['ws', 'httpupgrade', 'xhttp'].includes(String(stream.network)))
    stream[`${jsonText(stream.network)}Settings`] = {
      host: q.get('host') ?? '',
      path: q.get('path') ?? '/',
      ...(stream.network === 'xhttp' ? { mode: q.get('mode') ?? 'auto' } : {}),
    };
  if (q.has('extra')) {
    const extra = parseXrayJson(q.get('extra')!, undefined, maxConfigBytes);
    if (network !== 'xhttp' || !jsonRecord(extra))
      throw new Error('The extra parameter requires XHTTP and a JSON object. Original retained.');
    stream.xhttpSettings = { ...record(stream.xhttpSettings), extra };
  }
  if (stream.network === 'grpc')
    stream.grpcSettings = {
      serviceName: q.get('serviceName') ?? '',
      authority: q.get('authority') ?? q.get('host') ?? '',
      multiMode: q.get('mode') === 'multi',
    };
  if (stream.network === 'raw' && q.get('headerType') === 'http')
    stream.rawSettings = {
      header: {
        type: 'http',
        request: { path: [q.get('path') ?? '/'], headers: { Host: list(q.get('host') ?? '') } },
      },
    };
  if (stream.network === 'kcp')
    stream.kcpSettings = {
      ...(q.get('seed') ? { seed: q.get('seed') } : {}),
      ...(q.get('headerType') && q.get('headerType') !== 'none'
        ? { header: { type: q.get('headerType') } }
        : {}),
    };
  if (stream.network === 'hysteria')
    stream.hysteriaSettings = {
      version: 2,
      auth: userInfo(),
    };
  if (stream.network === 'masque')
    stream.masqueSettings = {
      user,
      pass: password,
      ...(q.get('host') ? { host: q.get('host') } : {}),
      ...(q.get('path') ? { path: q.get('path') } : {}),
    };
  const mask = finalMask(q, maxConfigBytes);
  if (scheme === 'wireguard') return mask ? { finalmask: mask } : undefined;
  if (mask) stream.finalmask = mask;
  return stream;
}

function finalMask(q: URLSearchParams, maxConfigBytes: number) {
  const parsedMask = q.get('fm') ? parseXrayJson(q.get('fm')!, undefined, maxConfigBytes) : {};
  if (!jsonRecord(parsedMask))
    throw new Error('FinalMask must be a JSON object. Original retained.');
  let mask: Record<string, unknown> = parsedMask;
  if (q.has('obfs-password') && !q.has('obfs'))
    throw new Error('Obfuscation password requires an obfuscation mode. Original retained.');
  if (q.has('hop-interval') && !q.has('mport'))
    throw new Error('Hop interval requires remote ports. Original retained.');
  if (q.get('obfs')) {
    if (q.get('obfs') !== 'salamander')
      throw new Error('Unmapped UDP obfuscation. Original retained.');
    mask = {
      ...mask,
      udp: [
        ...(jsonArray(mask.udp) ? mask.udp : []),
        { type: 'salamander', settings: { password: q.get('obfs-password') ?? '' } },
      ],
    };
  }
  if (q.get('mport'))
    mask = {
      ...mask,
      udp: [
        ...(jsonArray(mask.udp) ? mask.udp : []),
        {
          type: 'udphop',
          settings: {
            mode: 'intervalRemote',
            interval: q.get('hop-interval') ?? 30,
            remotePorts: q.get('mport')!.replaceAll(':', '-'),
          },
        },
      ],
    };
  if (q.get('up') || q.get('down'))
    mask = {
      ...mask,
      quicParams: {
        ...record(mask.quicParams),
        congestion: 'brutal',
        ...(q.get('up') ? { brutalUp: q.get('up') } : {}),
        ...(q.get('down') ? { brutalDown: q.get('down') } : {}),
      },
    };
  return Object.keys(mask).length ? mask : undefined;
}

export function protocolLink(
  text: string,
  maxConfigBytes: number,
): { config: Record<string, unknown>; address: string; name: string } {
  const scheme = text.slice(0, text.indexOf(':')).toLowerCase();
  // The legacy payload is Base64 JSON. Only a URI authority can contain @.
  if (scheme === 'vmess' && !text.split(/[?#]/, 1)[0].includes('@'))
    return legacyVmess(text, maxConfigBytes);

  const authority = readAuthority(text, scheme);
  const protocol = protocolName(scheme);
  const settings = accountSettings(protocol, authority);
  const streamSettings = linkStream(protocol, authority, maxConfigBytes);
  return {
    name: decodeURIComponent(authority.url.hash.slice(1)),
    address: authority.server,
    config: { protocol, settings, ...(streamSettings && { streamSettings }) },
  };
}
