/// <reference types="node" />
import { describe, expect, it } from 'vitest';
import { makeNode, makeProxyInbound } from './catalog';
import { applyDefaults, factoryDefaults, resetNodeDefaults } from './defaults';
import { diagnoseRuntimeGraph } from './diagnostics';
import { diagnoseGraph, parseGraph, serializeGraph } from './model';
import { fieldsForStructure, structureProblems } from './protocolFields';
import { fixtureId, fixtureKey } from './protocolFixtures';
import { commonPath, hydrateProtocolCommon, loopbackProblems, protocolConfig } from './protocols';
import { compileXrayGraph } from './xrayCompiler';
import { importXrayConfig } from './xrayImport';
import { importXrayConfig as importAquifer } from '../../aquifer/src/graph/xrayImport';
import { compileXrayGraph as compileAquifer } from '../../aquifer/src/graph/xrayCompiler';
const compilers = [
  {
    name: 'Wayrill',
    open(source: string) {
      const graph = importXrayConfig(source);
      return { nodes: graph.nodes, compile: () => compileXrayGraph(graph).config };
    },
  },
  {
    name: 'Aquifer',
    open(source: string) {
      const graph = importAquifer(source);
      return { nodes: graph.nodes, compile: () => compileAquifer(graph).config };
    },
  },
];
const wrap = (outbound: Record<string, unknown>) => ({
  inbounds: [
    {
      tag: 'in',
      protocol: 'mixed',
      listen: '127.0.0.1',
      port: 20920,
      settings: { auth: 'noauth', udp: true },
    },
  ],
  outbounds: [outbound],
  routing: { rules: [] },
});
describe('Native protocol configuration', () => {
  it('only hydrates the protocol fields owned by the editor for that direction', () => {
    const raw = {
      streamSettings: { sockopt: { interface: 'Ethernet', tcpFastOpen: true } },
      sniffing: { destOverride: ['tls'] },
    };
    const settings = {
      constructor: 'kept',
      interface: '',
      tcpFastOpen: 'default',
      sniffTls: false,
    };
    expect(commonPath('constructor', raw, 'outbound')).toBeUndefined();
    expect(hydrateProtocolCommon(raw, settings, 'outbound')).toEqual({
      ...settings,
      interface: 'Ethernet',
      tcpFastOpen: 'enabled',
    });
    expect(hydrateProtocolCommon(raw, settings, 'inbound')).toEqual({
      ...settings,
      sniffTls: true,
    });
  });
  it.each(['vless', 'missing'])(
    'diagnoses nested XHTTP dial-through to %s before activation',
    (target) => {
      const graph = importXrayConfig(
        JSON.stringify(
          wrap({
            tag: 'vless',
            protocol: 'vless',
            settings: { address: 'example.test', port: 443, id: fixtureId, encryption: 'none' },
            streamSettings: {
              network: 'xhttp',
              security: 'tls',
              xhttpSettings: {
                extra: { downloadSettings: { network: 'raw', sockopt: { dialerProxy: target } } },
              },
            },
          }),
        ),
      );
      expect(diagnoseGraph(graph)).toEqual(
        expect.arrayContaining([
          expect.objectContaining({
            severity: 'error',
            message: expect.stringMatching(target === 'vless' ? /outbound loop/ : /not defined/),
          }),
        ]),
      );
    },
  );

  it.each(compilers)(
    '$name follows a mixed-case native tag and rejects collisions after edits',
    ({ open }) => {
      const config = wrap({ tag: 'first', protocol: 'freedom', proxySettings: { tag: 'link' } });
      config.outbounds.push({ Tag: 'link', protocol: 'freedom', settings: {} });
      const { nodes, compile } = open(JSON.stringify(config));
      const link = nodes.find((n) => n.data.settings.tag === 'link')!;
      link.data.settings.tag = 'renamed';
      expect(compile().outbounds).toMatchObject([
        { proxySettings: { tag: 'renamed' } },
        { Tag: 'renamed' },
      ]);
      link.data.settings.tag = 'first';
      expect(compile).toThrow(/duplicate native outbound tag/i);
    },
  );
  it.each(compilers)(
    '$name follows imported references through a tag swap while preserving explicit edits',
    ({ open }) => {
      const config = wrap({
        tag: 'vless',
        protocol: 'vless',
        settings: { address: 'example.test', port: 443, id: fixtureId, encryption: 'none' },
        streamSettings: {
          network: 'xhttp',
          security: 'tls',
          sockopt: { dialerProxy: 'other' },
          xhttpSettings: {
            extra: { downloadSettings: { network: 'raw', sockopt: { dialerProxy: 'uplink' } } },
          },
        },
      });
      config.outbounds.push(
        { tag: 'uplink', protocol: 'freedom', settings: {} },
        { tag: 'other', protocol: 'freedom', settings: {} },
        { tag: 'loop', protocol: 'loopback', settings: { inboundTag: 'in' } },
      );
      const { nodes, compile } = open(JSON.stringify(config));
      const byTag = new Map(nodes.map(({ data }) => [data.settings.tag, data.settings]));
      byTag.get('in')!.tag = 'incoming';
      byTag.get('uplink')!.tag = 'other';
      byTag.get('other')!.tag = 'uplink';
      byTag.get('vless')!.dialerProxy = 'uplink';
      expect(compile().outbounds).toMatchObject([
        {
          streamSettings: {
            sockopt: { dialerProxy: 'uplink' },
            xhttpSettings: { extra: { downloadSettings: { sockopt: { dialerProxy: 'other' } } } },
          },
        },
        { tag: 'other' },
        { tag: 'uplink' },
        { settings: { inboundTag: 'incoming' } },
      ]);
    },
  );

  it.each(compilers)(
    '$name retains custom sniffing protocols when toggling HTTP sniffing',
    ({ open }) => {
      const config = {
        inbounds: [
          {
            tag: 'in',
            protocol: 'vmess',
            port: 12345,
            settings: { clients: [{ id: fixtureId }] },
            sniffing: { enabled: true, destOverride: ['fakedns', 'http', 'tls'], routeOnly: true },
          },
        ],
        outbounds: [{ tag: 'direct', protocol: 'freedom' }],
      };
      const { nodes, compile } = open(JSON.stringify(config));
      nodes.find((node) => node.data.kind === 'vmess-inbound')!.data.settings.sniffHttp = false;
      const result = compile();
      expect(result.inbounds).toEqual([
        {
          ...config.inbounds[0],
          sniffing: { enabled: true, destOverride: ['fakedns', 'tls'], routeOnly: true },
        },
      ]);
    },
  );

  it('preserves a native tunnel and its WireGuard route when editing a peer configuration', () => {
    const wireguard = {
      tag: 'wg',
      protocol: 'wireguard',
      settings: {
        secretKey: fixtureKey,
        address: ['10.20.0.1/32'],
        peers: [
          {
            publicKey: 'AQ'.repeat(21) + 'E=',
            endpoint: '192.0.2.1:51820',
            allowedIPs: ['0.0.0.0/0'],
          },
        ],
      },
    };
    const config = {
      inbounds: [
        {
          tag: 'ingress',
          protocol: 'dokodemo-door',
          listen: '127.0.0.1',
          port: 10980,
          settings: { address: '192.0.2.2', port: 443, network: 'tcp,udp' },
        },
      ],
      outbounds: [wireguard],
      routing: { rules: [{ type: 'field', inboundTag: ['ingress'], outboundTag: 'wg' }] },
    };
    const graph = parseGraph(serializeGraph(importXrayConfig(JSON.stringify(config))));
    expect(graph.nodes.find((n) => n.data.settings.tag === 'ingress')?.data.kind).toBe(
      'tunnel-inbound',
    );
    const out = graph.nodes.find((n) => n.data.kind === 'wireguard-outbound')!;
    const raw = JSON.parse(String(out.data.settings.json));
    raw.settings.peers[0].endpoint = '192.0.2.9:51820';
    out.data.settings.json = JSON.stringify(raw);
    expect(compileXrayGraph(graph).config).toEqual({
      ...config,
      outbounds: [
        {
          ...wireguard,
          settings: {
            ...wireguard.settings,
            peers: [{ ...wireguard.settings.peers[0], endpoint: '192.0.2.9:51820' }],
          },
        },
      ],
    });
  });
  it('exports defaults and explicit false/zero overrides without changing imported omissions', () => {
    const raw = {
        tag: 'vmess',
        protocol: 'vmess',
        settings: { address: '127.0.0.1', port: 20922, id: fixtureId, security: 'auto' },
        streamSettings: { network: 'raw', security: 'tls' },
      },
      graph = importXrayConfig(JSON.stringify(wrap(raw))),
      node = graph.nodes.find((n) => n.data.kind === 'vmess-outbound')!;
    let next = applyDefaults(graph, {
      version: 1,
      settings: { ...graph.defaults!.settings, fingerprint: 'firefox', tcpKeepAliveIdle: -1 },
    });
    expect(compileXrayGraph(next).config).toEqual(wrap(raw));
    next = {
      ...next,
      nodes: next.nodes.map((n) =>
        n.id === node.id
          ? { ...n, data: resetNodeDefaults(n.data, next.defaults!, 'fingerprint') }
          : n,
      ),
    };
    expect((compileXrayGraph(next).config.outbounds as Record<string, unknown>[])[0]).toMatchObject(
      { streamSettings: { tlsSettings: { fingerprint: 'firefox' } } },
    );
    const output = next.nodes.find((n) => n.id === node.id)!;
    output.data.settings.tcpKeepAliveIdle = 0;
    output.data.settings.muxEnabled = false;
    expect(protocolConfig(output.data).settings).toEqual(raw.settings);
  });
  it('handles nested legacy endpoints, alias spelling, unknown fields and ordered accounts', () => {
    const raw = {
      tag: 'vmess',
      protocol: 'vmess',
      settings: {
        vnext: [
          {
            address: '127.0.0.1',
            port: 20922,
            users: [
              {
                id: fixtureId,
                security: 'auto',
                level: 0,
                email: 'qa@example.invalid',
                future: 'retained',
              },
            ],
          },
        ],
      },
      StreamSettings: { Network: 'tcp', Security: 'tls' },
      future: false,
    };
    const graph = importXrayConfig(JSON.stringify(wrap(raw)));
    expect(compileXrayGraph(parseGraph(serializeGraph(graph))).config).toEqual(wrap(raw));
    const node = graph.nodes.find((n) => n.data.kind === 'vmess-outbound')!,
      json = JSON.parse(String(node.data.settings.json));
    json.settings.vnext[0].users[0].email = 'new@example.invalid';
    node.data.settings.json = JSON.stringify(json);
    expect(protocolConfig(node.data)).toEqual({
      ...raw,
      settings: {
        vnext: [
          {
            ...raw.settings.vnext[0],
            users: [{ ...raw.settings.vnext[0].users[0], email: 'new@example.invalid' }],
          },
        ],
      },
    });
  });
  it('edits and validates value-struct mask arrays as ordered collections', () => {
    for (const key of ['tcp', 'udp'])
      expect(fieldsForStructure('FinalMask').find((f) => f.key === key)).toMatchObject({
        structure: 'Mask',
        collection: true,
        jsonShape: 'array',
      });
    expect(structureProblems('FinalMask', { udp: [{ type: 42 }] })).toContainEqual(
      expect.stringContaining('settings.udp[0].type'),
    );
    expect(
      structureProblems('FinalMask', {
        tcp: [{ type: 'fragment', settings: { packets: 'tlshello', future: true } }],
      }),
    ).toEqual([]);
  });
  it('diagnoses invalid native drafts without crashing graph inspection', () => {
    const input = makeNode('vmess-inbound', { x: 0, y: 0 });
    input.data.settings.json = '{invalid';
    const other = makeProxyInbound('http', { x: 300, y: 0 }),
      graph = { name: 'QA', nodes: [input, other], edges: [], defaults: factoryDefaults() };
    expect(diagnoseGraph(graph).some((i) => i.nodeId === input.id && i.severity === 'error')).toBe(
      true,
    );
    expect(() => diagnoseRuntimeGraph(graph)).not.toThrow();
  });
  it('updates loopback references when an imported real input is renamed', () => {
    const raw = {
        ...wrap({ tag: 'loop', protocol: 'loopback', settings: { inboundTag: 'in' } }),
        routing: { rules: [{ type: 'field', inboundTag: ['in'], outboundTag: 'loop' }] },
      },
      graph = importXrayConfig(JSON.stringify(raw));
    graph.nodes.find((n) => n.data.settings.tag === 'in')!.data.settings.tag = 'renamed';
    expect(
      (compileXrayGraph(graph).config.outbounds as Record<string, unknown>[])[0].settings,
    ).toEqual({ inboundTag: 'renamed' });
  });
  it('detects reinjection loops and accepts an explicit terminating route', () => {
    const config = {
      outbounds: [
        { tag: 'loop', protocol: 'loopback', settings: { inboundTag: 'virtual' } },
        { tag: 'direct', protocol: 'freedom' },
      ],
      routing: { rules: [] as Record<string, unknown>[] },
    };
    expect(loopbackProblems(config)[0].severity).toBe('error');
    config.routing.rules = [{ type: 'field', inboundTag: ['virtual'], outboundTag: 'direct' }];
    expect(loopbackProblems(config)).toEqual([]);
    config.routing.rules = [
      {
        type: 'field',
        inboundTag: ['virtual'],
        domain: ['full:qa.example.invalid'],
        outboundTag: 'direct',
      },
    ];
    expect(loopbackProblems(config)[0].severity).toBe('warning');
  });
});
