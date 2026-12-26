/// <reference types="node" />
import { Buffer } from 'node:buffer';
import { describe, expect, it } from 'vitest';
import * as wayrill from './import';
import * as aquifer from '../../aquifer/src/profiles/import';
import { fixtureId, fixtureKey } from '../graph/protocolFixtures';
import { makeNode as wayrillNode } from '../graph/catalog';
import { outboundPreview as wayrillOutbound } from '../graph/outbounds';
import { makeNode as aquiferNode } from '../../aquifer/src/graph/catalog';
import { outboundPreview as aquiferOutbound } from '../../aquifer/src/graph/outbounds';
const wireguardLink = (host: string) =>
  `wireguard://${encodeURIComponent(fixtureKey)}@${host}:20922?publickey=${encodeURIComponent(fixtureKey)}&address=10.90.0.2&reserved=0,0,0&mtu=1420`;
const cases = [
  [
    'vmess',
    `vmess://${btoa(JSON.stringify({ v: '2', ps: 'VMess QA', add: '127.0.0.1', port: 20922, id: fixtureId, aid: 0, net: 'ws', path: '/qa', tls: 'tls', sni: 'qa.example.invalid', scy: 'auto' }))}`,
    'vmess-outbound',
  ],
  ['wireguard', wireguardLink('127.0.0.1'), 'wireguard-outbound'],
  [
    'masque',
    'masque://qa:fictional-qa-only@qa.example.invalid:20922?sni=qa.example.invalid',
    'masque-outbound',
  ],
] as const;
describe('protocol subscription links', () => {
  const { parseEntry, importProfiles } = wayrill;
  it('imports VLESS certificate sets without silently dropping pinning', () => {
    const base = `vless://${fixtureId}@qa.example:443?security=tls&pcs=`;
    const pins = ['ab'.repeat(32), 'cd'.repeat(32)];
    const entry = parseEntry(base + pins.join('%2C%20'));
    expect(entry.profile?.settings.pinnedPeerCertSha256).toBe(pins.join(','));
    const raw = base + '%2C';
    expect(parseEntry(raw)).toMatchObject({ raw, profile: null });
  });
  it('uses the same IDNA server in the Stash and Xray for URI and document imports', () => {
    const host = '例子.测试';
    const address = 'xn--fsqu00a.xn--0zwm56d';
    const vmess = JSON.stringify({ add: host, id: fixtureId, port: 443 });
    const sip008 = { server: host, server_port: 443, method: 'aes-128-gcm', password: 'secret' };
    for (const raw of [
      `vless://${fixtureId}@${host}:443?security=tls`,
      `vmess://${fixtureId}@${encodeURIComponent(host)}:443`,
      `vmess://${Buffer.from(vmess).toString('base64')}`,
      `trojan://secret@${host}:443`,
      JSON.stringify(sip008),
    ]) {
      const entry = parseEntry(raw);
      expect(entry.address, raw).toBe(address);
      const { kind, settings } = entry.profile!;
      const node = wayrillNode(kind, { x: 0, y: 0 });
      Object.assign(node.data.settings, settings);
      expect(wayrillOutbound(node.data)).toMatchObject({ settings: { address } });
    }
    const wireguard = parseEntry(wireguardLink(host));
    expect(wireguard.address).toBe(address);
    expect(JSON.parse(String(wireguard.profile?.settings.json))).toMatchObject({
      settings: { peers: [{ endpoint: address + ':20922' }], address: ['10.90.0.2'] },
    });
    for (const bad of [
      'other%40server.test',
      'server.test%2Fpath',
      'server.test%3A80',
      'bad%252Ename',
    ]) {
      const raw = `vless://${fixtureId}@${bad}:443`;
      expect(parseEntry(raw)).toMatchObject({ raw, profile: null });
    }
  });
  it.each([
    [
      'socks',
      'socks',
      `socks://${encodeURIComponent('qa:p@ss:🦊')}@127.0.0.1:20922`,
      'qa',
      'p@ss:🦊',
    ],
    ['socks5', 'socks', 'socks5://qa:@127.0.0.1:20922', 'qa', ''],
    ['legacy SOCKS', 'socks', `socks://${btoa('qa:p@ss:/?#@127.0.0.1:20922')}`, 'qa', 'p@ss:/?#'],
    [
      'ss',
      'shadowsocks',
      `ss://${encodeURIComponent('aes-128-gcm:p@ss:🦊')}@127.0.0.1:20922`,
      'aes-128-gcm',
      'p@ss:🦊',
    ],
  ])(
    'preserves the credentials in %s links through Stash import',
    (_scheme, protocol, link, user, pass) => {
      const entry = parseEntry(link);
      expect(entry.problem).toBe('');
      if (protocol === 'socks')
        expect(entry.profile?.settings).toMatchObject({
          auth: 'password',
          username: user,
          password: pass,
        });
      else
        expect(JSON.parse(String(entry.profile?.settings.json)).settings).toMatchObject({
          method: user,
          password: pass,
        });
    },
  );
  for (const [name, link, kind] of cases)
    it(`imports ${name} into a ready stash profile`, () => {
      const [entry] = importProfiles(btoa(link)).groups[0].entries;
      expect(entry.problem).toBe('');
      expect(entry.profile?.kind).toBe(kind);
    });
  it('keeps HTTP and HTTPS connections to the same proxy distinct', () => {
    const endpoint = 'qa:secret@proxy.example:20922';
    const [group] = importProfiles(`http://${endpoint}\nhttps://${endpoint}`).groups;
    const connections = group.entries.map(({ profile }) => {
      const { kind, settings } = profile!;
      const node = wayrillNode(kind, { x: 0, y: 0 });
      Object.assign(node.data.settings, settings);
      return wayrillOutbound(node.data);
    });
    expect(connections).toMatchObject([
      { protocol: 'http', settings: { address: 'proxy.example', user: 'qa', pass: 'secret' } },
      { protocol: 'http', streamSettings: { security: 'tls' } },
    ]);
    expect(
      (connections[0].streamSettings as { security?: string } | undefined)?.security ?? 'none',
    ).toBe('none');
  });
  it('preserves trailing colons in opaque Trojan and Hysteria 2 credentials', () => {
    const trojan = parseEntry('trojan://secret:@example.test:443');
    expect(trojan.problem).toBe('');
    expect(JSON.parse(String(trojan.profile?.settings.json)).settings.password).toBe('secret:');
    const hysteria = parseEntry(
      'hysteria2://secret:@example.test:443?obfs=salamander&obfs-password=mask',
    );
    expect(JSON.parse(String(hysteria.profile?.settings.json)).streamSettings).toMatchObject({
      hysteriaSettings: { auth: 'secret:' },
      finalmask: { udp: [{ type: 'salamander', settings: { password: 'mask' } }] },
    });
  });
  it.each([
    ['insecure TLS', 'trojan://qa@127.0.0.1:443?insecure=1'],
    ['Shadowsocks plugin', 'ss://YWVzLTEyOC1nY206cWE=@127.0.0.1:443?plugin=obfs-local'],
    ['invalid port', 'hysteria2://qa@host.example:0'],
    ['unmapped Trojan flow', 'trojan://qa@host.example:443?flow=xtls-rprx-vision'],
    ['unknown protocol', 'tuic://qa@host.example:443'],
  ])('retains the original link for %s', (_reason, link) => {
    const entry = parseEntry(link);
    expect(entry.raw).toBe(link);
    expect(entry.profile).toBeNull();
    expect(entry.problem).toBeTruthy();
  });
});

it('preserves Stash credentials on export to Aquifer and retains unsupported links', () => {
  const [group] = wayrill.importProfiles(
    'socks://qa:p%40ss@proxy.example:1080\ntuic://qa@proxy.example:443',
  ).groups;
  const profile = group.entries[0].profile!;
  const node = wayrillNode(profile.kind, { x: 0, y: 0 });
  Object.assign(node.data.settings, profile.settings);
  expect(aquifer.xrayOutbound(wayrillOutbound(node.data)).settings).toMatchObject({
    username: 'qa',
    password: 'p@ss',
  });
  expect(group.entries[1]).toMatchObject({ raw: 'tuic://qa@proxy.example:443', profile: null });
});

describe.each([
  [
    'Wayrill',
    wayrill.xrayOutbound,
    (raw: unknown) => {
      const profile = wayrill.xrayOutbound(raw);
      const node = wayrillNode(profile.kind, { x: 0, y: 0 });
      Object.assign(node.data.settings, profile.settings);
      return wayrillOutbound(node.data);
    },
  ],
  [
    'Aquifer',
    aquifer.xrayOutbound,
    (raw: unknown) => {
      const profile = aquifer.xrayOutbound(raw);
      const node = aquiferNode(profile.kind, { x: 0, y: 0 });
      Object.assign(node.data.settings, profile.settings);
      return aquiferOutbound(node.data);
    },
  ],
] as const)('%s outbound import/export', (_app, importOutbound, render) => {
  it('uses Xray REALITY password precedence when importing JSON with legacy publicKey', () => {
    const password = Buffer.alloc(32, 1).toString('base64url');
    const publicKey = Buffer.alloc(32, 2).toString('base64url');
    const outbound = (keys: Record<string, unknown>) => ({
      protocol: 'vless',
      settings: { address: 'edge.example', port: 443, id: fixtureId, encryption: 'none' },
      streamSettings: {
        network: 'raw',
        security: 'reality',
        realitySettings: { serverName: 'edge.example', fingerprint: 'chrome', ...keys },
      },
    });
    for (const keys of [
      { password, publicKey },
      { publicKey, password },
      { password, publicKey: '' },
      { password },
      { password: '', publicKey },
      { publicKey },
    ]) {
      const config = render(outbound(keys));
      expect(config).toMatchObject({
        streamSettings: {
          realitySettings: { password: keys.password || publicKey, serverName: 'edge.example' },
        },
      });
      expect(config).not.toHaveProperty('streamSettings.realitySettings.publicKey');
    }
    const mixed = render(outbound({ Password: password, publickey: publicKey }));
    expect(mixed).toHaveProperty('streamSettings.realitySettings.password', password);
    expect(mixed).not.toHaveProperty('streamSettings.realitySettings.Password');
    expect(mixed).not.toHaveProperty('streamSettings.realitySettings.publickey');
    expect(() => importOutbound(outbound({ password, Password: publicKey }))).toThrow();
    expect(() => importOutbound(outbound({ password: false, publicKey }))).toThrow();
    expect(() => importOutbound(outbound({ password, publicKey: [] }))).toThrow();
  });

  it('keeps TLS values across empty or equivalent aliases and retains conflicting links unresolved', () => {
    const base = 'trojan://qa@proxy.example:443?';
    const pin = 'ab'.repeat(32);
    const separated = Array(32).fill('AB').join('%3A');
    for (const query of [
      `sni=&peer=edge.example&pinSHA256=&pcs=${pin}`,
      `pcs=&pinSHA256=${pin}&peer=&sni=edge.example`,
      `peer=edge.example&sni=edge.example&pcs=${separated}&pinSHA256=${pin}`,
    ]) {
      const entry = wayrill.parseEntry(base + query);
      expect(render(JSON.parse(String(entry.profile?.settings.json)))).toMatchObject({
        streamSettings: { tlsSettings: { serverName: 'edge.example', pinnedPeerCertSha256: pin } },
      });
    }
    const other = 'cd'.repeat(32);
    const equivalent = wayrill.parseEntry(
      base + `pcs=${other}%2C%20${separated}&pinSHA256=${pin},${other}`,
    );
    expect(equivalent.profile).toEqual(wayrill.parseEntry(base + `pcs=${pin},${other}`).profile);
    const empty = wayrill.parseEntry(base + 'sni=&peer=&pcs=&pinSHA256=');
    expect(empty.profile).toEqual(wayrill.parseEntry('trojan://qa@proxy.example:443').profile);
    expect(wayrill.parseEntry(base + `pcs=${separated}`).profile).toEqual(
      wayrill.parseEntry(base + `pinSHA256=${pin.toUpperCase()}`).profile,
    );
    for (const query of [
      'peer=other.example&sni=edge.example',
      `pinSHA256=${pin}&pcs=${'cd'.repeat(32)}`,
      'pcs=%3A',
      'pcs=%2C',
      'pinSHA256=1234',
      `pcs=${pin}%2Cinvalid`,
      'security=none&sni=&peer=edge.example',
      'security=reality&peer=edge.example',
      'sni=edge.example&sni=edge.example',
    ]) {
      const raw = base + query;
      expect(wayrill.parseEntry(raw)).toMatchObject({
        raw,
        profile: null,
        problem: expect.stringMatching(/.+/),
      });
    }
  });

  it('separates account encryption from stream security in standard VMess URIs', () => {
    const base = `vmess://${fixtureId}@[2001:db8::1]:443`;
    const links = [
      base +
        '?encryption=aes-128-gcm&security=tls&sni=example.test&type=ws&path=%2Fa%252Fb#M%C3%BCnchen',
      base + '?encryption=none&security=tls',
      base + '?encryption=chacha20-poly1305',
      base,
      base + '?encryption=unrecognized',
    ];
    const result = wayrill.importProfiles(btoa(links.join('\n')));
    expect(result.duplicates).toBe(1);
    const entries = result.groups[0].entries;
    expect(entries[0]).toMatchObject({ name: 'München', address: '2001:db8::1' });
    const configs = entries.map((entry) =>
      render(JSON.parse(String(entry.profile!.settings.json))),
    );
    expect(configs).toMatchObject([
      {
        protocol: 'vmess',
        settings: { id: fixtureId, address: '2001:db8::1', port: 443, security: 'aes-128-gcm' },
        streamSettings: {
          network: 'ws',
          security: 'tls',
          tlsSettings: { serverName: 'example.test' },
          wsSettings: { path: '/a%2Fb' },
        },
      },
      { settings: { security: 'none' }, streamSettings: { security: 'tls' } },
      { settings: { security: 'chacha20-poly1305' } },
      { settings: { security: 'auto' } },
    ]);
    for (const link of [
      base + '?encryption=none&encryption=auto',
      base + '?aid=1',
      base.replace(fixtureId, fixtureId + ':password'),
      base + '?security=tls&insecure=1',
    ]) {
      expect(wayrill.parseEntry(link)).toMatchObject({ profile: null, raw: link });
    }
  });

  it('imports SIP008 server lists and envelopes without interpreting credentials or custom URLs', () => {
    const first = {
      id: fixtureId,
      remarks: '東京',
      server: 'ss.example.test',
      server_port: 8388,
      method: 'chacha20-ietf-poly1305',
      password: 'p%40ss:@+🦊',
      plugin: '',
      plugin_opts: '',
      url: 'https://example.invalid/metadata',
    };
    const servers = [
      first,
      { ...first, id: undefined, server: '2001:db8::1', server_port: '443', method: 'aes-256-gcm' },
    ];
    for (const doc of [servers, { version: 1, servers, bytes_used: 5, bytes_remaining: 100 }]) {
      const imported = wayrill.importProfiles(JSON.stringify(doc));
      expect(imported.groups).toHaveLength(1);
      const group = imported.groups[0];
      expect(group.url).toBe('');
      expect(group.entries[0].id).not.toBe(fixtureId);
      expect(group.entries[0].name).toBe('東京');
      expect(
        group.entries.map((entry) => render(JSON.parse(String(entry.profile!.settings.json)))),
      ).toMatchObject([
        {
          protocol: 'shadowsocks',
          settings: {
            address: first.server,
            port: 8388,
            method: first.method,
            password: first.password,
          },
        },
        {
          protocol: 'shadowsocks',
          settings: {
            address: '2001:db8::1',
            port: 443,
            method: 'aes-256-gcm',
            password: first.password,
          },
        },
      ]);
    }
    expect(() => wayrill.importProfiles(JSON.stringify({ version: 2, servers }))).toThrow(
      /version/,
    );
    expect(() =>
      wayrill.importProfiles(JSON.stringify([first, { ...first, password: 'different' }])),
    ).toThrow(/ID/);
    for (const change of [
      { server_port: 8388.5 },
      { server_port: '1e3' },
      { server_port: 65536 },
      { plugin: 'obfs-local' },
      { plugin_opts: 'obfs=http' },
      { method: 'aes-128-cfb' },
    ]) {
      const raw = JSON.stringify({ ...first, ...change });
      expect(wayrill.parseEntry(raw)).toMatchObject({
        raw,
        profile: null,
        problem: expect.stringMatching(/.+/),
      });
    }
  });

  it('preserves credentials and socket options when importing legacy SOCKS JSON', () => {
    const raw = {
      protocol: 'socks',
      settings: {
        servers: [
          {
            address: 'example.test',
            port: 1080,
            users: [{ user: 'qa', pass: 'p@ss:🦊', level: 1, email: 'qa@example.test' }],
          },
        ],
      },
      streamSettings: { sockopt: { tcpKeepAliveIdle: 45, tcpFastOpen: false, mark: 7 } },
    };
    expect(render(raw)).toMatchObject({
      protocol: 'socks',
      settings: {
        address: 'example.test',
        port: 1080,
        user: 'qa',
        pass: 'p@ss:🦊',
        level: 1,
        email: 'qa@example.test',
      },
      streamSettings: raw.streamSettings,
    });
  });

  it('keeps nested XHTTP options and normalizes User-Agent through the app adapter', () => {
    const raw = {
      protocol: 'vless',
      settings: { address: 'example.test', port: 443, id: fixtureId, encryption: 'none' },
      streamSettings: {
        network: 'xhttp',
        security: 'tls',
        tlsSettings: { serverName: 'example.test', alpn: ['h2'] },
        xhttpSettings: {
          path: '/route',
          mode: 'auto',
          extra: {
            headers: { 'User-Agent': 'QA client', 'X-QA': 'preserved' },
            xmux: { maxConnections: '2-4' },
          },
        },
      },
    };
    expect(importOutbound(raw).settings.userAgent).toBe('QA client');
    expect(render(raw)).toMatchObject(raw);
    const loaded = wayrill.importProfiles(JSON.stringify([raw]));
    const restored = wayrill.parseStash(
      wayrill.serializeStash({
        format: 'wayrill.stash',
        version: 3,
        groups: loaded.groups,
      }),
    );
    expect(restored.groups[0].entries[0].profile).toEqual(loaded.groups[0].entries[0].profile);
    const ws = {
      ...raw,
      streamSettings: {
        network: 'ws',
        security: 'tls',
        tlsSettings: raw.streamSettings.tlsSettings,
        wsSettings: { path: '/route', headers: { 'User-Agent': 'QA client' } },
      },
      mux: { enabled: true, concurrency: 8 },
    };
    expect(render(ws)).toMatchObject(ws);
  });

  it('preserves Direct and Block options without applying proxy defaults', () => {
    for (const raw of [
      {
        protocol: 'freedom',
        settings: { redirect: '127.0.0.1:8080', userLevel: 1 },
        streamSettings: { sockopt: { interface: 'Ethernet', tcpKeepAliveIdle: 45 } },
      },
      { protocol: 'blackhole', settings: { response: { type: 'http' } } },
    ])
      expect(render(raw)).toMatchObject(raw);
  });

  it('retains unsupported or invalid native entries instead of dropping their options', () => {
    for (const value of [
      {
        protocol: 'socks',
        settings: {
          servers: [
            { address: 'one.example.test', port: 1080 },
            { address: 'two.example.test', port: 1080 },
          ],
        },
      },
      {
        protocol: 'vless',
        settings: { address: 'example.test', port: 443, id: fixtureId },
        streamSettings: { network: 'raw', wsSettings: { path: '/unused' } },
      },
      { protocol: 'socks', settings: { address: 'example.test', port: 1080.5 } },
    ]) {
      const raw = JSON.stringify(value);
      expect(wayrill.parseEntry(raw)).toMatchObject({
        raw,
        profile: null,
        problem: expect.any(String),
      });
      expect(() => importOutbound(value)).toThrow();
    }
  });
});
