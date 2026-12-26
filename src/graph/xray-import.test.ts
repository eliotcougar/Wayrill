/// <reference types="node" />
import { describe, expect, it } from 'vitest';
import { LIMITS } from '../limits';
import { diagnoseGraph, parseGraph, serializeGraph } from './model';
import { readRuleTable, tableSettings } from './rules';
import { compileRuntimeGraph } from './runtime';
import { compileXrayGraph, syncXrayConnections } from './xrayCompiler';
import { importXrayConfig } from './xrayImport';
import { cloneJson, jsonDifferences, parseXrayJson } from './xrayJson';
import { nativeOutputs } from './xrayNodes';
import { importXrayConfig as importServer } from '../../aquifer/src/graph/xrayImport';
import { compileXrayGraph as compileServer } from '../../aquifer/src/graph/xrayCompiler';

it('routes by namespace without expanding the entire native outbound pool in either editor', () => {
  const source = {
    outbounds: [
      { protocol: 'freedom' },
      ...Array.from({ length: 300 }, (_, i) => ({ tag: `regional-${i}`, protocol: 'freedom' })),
    ],
    routing: {
      rules: [
        { type: 'field', domain: ['full:a.example'], outboundTag: 'regional-299' },
        { type: 'field', domain: ['full:b.example'], balancerTag: 'regional-299' },
      ],
      balancers: [{ tag: 'regional-299', selector: ['regional-'], fallbackTag: 'regional-42' }],
    },
  };
  const input = JSON.stringify(source);
  const local = importXrayConfig(input);
  const server = importServer(input);
  for (const graph of [local, server]) {
    expect(graph.xray?.outboundPool).toHaveLength(298);
    const filter = graph.nodes.find((node) => node.data.kind === 'routing-filter')!;
    const table = readRuleTable(filter.data.settings);
    const target = (output: string) =>
      graph.edges.find((edge) => edge.source === filter.id && edge.sourceHandle === output)?.target;
    expect(target(table.rules[0].output)).toBe(graph.xray?.outboundOrder[300]);
    expect(target(table.rules[1].output)).toBe(graph.xray?.balancerOrder[0]);
    expect(target(table.defaultOutput)).toBe(graph.xray?.outboundOrder[0]);
  }
  expect(compileXrayGraph(local).config).toEqual(source);
  expect(compileServer(server).config).toEqual(source);
});

it('keeps a case-insensitive native Tag visible when referenced from a large pool', () => {
  const tag = 'a'.repeat(63) + '🌎';
  const source = {
    outbounds: [
      ...Array.from({ length: 256 }, (_, i) => ({ tag: `edge-${i}`, protocol: 'freedom' })),
      { Tag: tag, protocol: 'freedom' },
    ],
    routing: { rules: [{ type: 'field', network: 'tcp', outboundTag: tag }] },
  };
  const input = JSON.stringify(source);
  const local = importXrayConfig(input);
  const server = importServer(input);
  for (const graph of [local, server]) {
    const filter = graph.nodes.find((node) => node.data.kind === 'routing-filter')!;
    expect(readRuleTable(filter.data.settings).outputs[0].name).toBe('a'.repeat(63));
  }
  expect(compileXrayGraph(local).config).toEqual(source);
  expect(compileServer(server).config).toEqual(source);
});

it('only the server editor can materialize an API destination', () => {
  const input = JSON.stringify({
    api: { tag: 'internal', services: ['StatsService'] },
    outbounds: [{ tag: 'out', protocol: 'freedom' }],
    routing: { rules: [{ type: 'field', network: 'tcp', outboundTag: 'internal' }] },
  });
  expect(() => importXrayConfig(input)).toThrow('API virtual outbound');
  const server = importServer(input);
  expect(server.nodes.some((node) => node.data.kind === 'xray-internal')).toBe(true);
  expect(compileServer(server).config).toEqual(JSON.parse(input));
});

// Deliberately fictional; public fixtures and UI QA must never contain host credentials.
export function nativeFixture(): Record<string, unknown> {
  return {
    log: { loglevel: 'warning', dnsLog: false },
    stats: {},
    policy: { system: { statsOutboundUplink: true } },
    metrics: { tag: 'metrics' },
    inbounds: [
      {
        tag: 'local',
        protocol: 'mixed',
        listen: '127.0.0.1',
        port: 20901,
        settings: { auth: 'noauth', udp: true },
        sniffing: { enabled: true, routeOnly: false, destOverride: ['http', 'tls'] },
      },
    ],
    outbounds: [
      {
        tag: 'edge-one',
        protocol: 'vless',
        settings: {
          address: '127.0.0.1',
          port: 21901,
          id: 'fictional-qa',
          encryption: 'none',
          flow: '',
          level: 0,
          email: '',
        },
        streamSettings: { network: 'raw', security: 'none' },
        mux: { enabled: false },
      },
      {
        tag: 'edge-two',
        protocol: 'socks',
        settings: {
          address: '127.0.0.1',
          port: 21902,
          user: 'qa-user',
          pass: 'qa-password',
          level: 2,
          email: 'qa',
        },
        streamSettings: { network: 'raw', security: 'none', sockopt: { tcpFastOpen: false } },
      },
      { tag: 'direct', protocol: 'freedom' },
      { tag: 'block', protocol: 'blackhole' },
    ],
    routing: {
      domainStrategy: 'IPIfNonMatch',
      domainMatcher: 'hybrid',
      rules: [
        {
          type: 'field',
          inboundTag: ['local'],
          domain: ['domain:example.org'],
          balancerTag: 'group',
          ruleTag: 'qa-domains',
        },
        { type: 'field', port: '53', network: 'udp', outboundTag: 'direct' },
        { type: 'field', protocol: ['bittorrent'], outboundTag: 'block' },
      ],
      balancers: [
        {
          tag: 'group',
          selector: ['edge-'],
          strategy: { type: 'leastPing' },
          fallbackTag: 'direct',
        },
      ],
    },
    observatory: {
      subjectSelector: ['edge-'],
      probeUrl: 'https://example.org/qa',
      probeInterval: '1m',
      enableConcurrency: true,
    },
    dns: {
      queryStrategy: 'UseIPv4',
      disableCache: false,
      servers: [
        {
          address: '1.1.1.1',
          port: 53,
          domains: ['domain:example.org'],
          skipFallback: true,
          expectedIPs: ['1.1.1.0/24'],
          tag: 'resolver',
        },
        'localhost',
        { address: 'https+local://1.0.0.1/dns-query', skipFallback: false },
      ],
    },
  };
}
const graphOf = (config: Record<string, unknown> = nativeFixture()) =>
  importXrayConfig(JSON.stringify(config), 'Native QA');
const output = (graph: ReturnType<typeof graphOf>, tag: string) =>
  graph.nodes.find((n) => n.data.settings.tag === tag)!;
const compiled = (graph: ReturnType<typeof graphOf>) => compileXrayGraph(graph).config;

describe('Complete native Xray graph conversion', () => {
  it('preserves native observation of all outbounds through import and graph saves', () => {
    const source = nativeFixture();
    source.observatory = {
      ...(source.observatory as Record<string, unknown>),
      subjectSelector: [''],
    };
    const graph = parseGraph(serializeGraph(graphOf(source)));
    expect(
      graph.nodes.find((node) => node.data.kind === 'observatory')!.data.settings.subjects,
    ).toBe('all');
    expect(jsonDifferences(source, compiled(graph))).toEqual([]);
  });
  it('preserves every JSON field, ordered array, omission, false and zero across save/open and repeated imports', () => {
    const original = nativeFixture();
    const routing = original.routing as { rules: unknown[] };
    routing.rules.push({ type: 'field', ip: ['192.0.2.0/24'], outboundTag: 'direct' });
    let graph = graphOf(original);
    expect(graph.nodes.filter((n) => n.data.kind === 'socks-outbound')).toHaveLength(1);
    for (let i = 0; i < 3; i++) {
      graph = parseGraph(serializeGraph(graph));
      const config = compileRuntimeGraph(graph).config;
      expect(jsonDifferences(original, config)).toEqual([]);
      graph = graphOf(config);
    }
    expect(diagnoseGraph(graph).filter((p) => p.severity === 'error')).toEqual([]);
  });
  it('exports rule ordering and rewiring, preserving extra per-rule properties', () => {
    const graph = graphOf(),
      filter = graph.nodes.find((n) => n.id === graph.xray!.routingNodeId)!,
      table = readRuleTable(filter.data.settings),
      original = cloneJson(nativeFixture());
    const port = table.rules[0].output;
    graph.edges = graph.edges.map((e) =>
      e.source === filter.id && e.sourceHandle === port
        ? { ...e, target: output(graph, 'block').id }
        : e,
    );
    table.rules = [table.rules[2], table.rules[0], table.rules[1]];
    filter.data.settings = tableSettings(table);
    const rows = (compiled(graph).routing as { rules: Record<string, unknown>[] }).rules;
    expect(rows[1]).toMatchObject({ ruleTag: 'qa-domains', outboundTag: 'block' });
    expect(rows[1]).not.toHaveProperty('balancerTag');
    expect(rows[0]).toEqual((original.routing as { rules: unknown[] }).rules[2]);
  });
  it('preserves DNS resolver order, preferences and bypass-versus-routed query dependencies', () => {
    const graph = graphOf(),
      servers = graph.nodes.filter((n) => n.data.kind === 'xray-dns-servers');
    expect(servers.map((n) => nativeOutputs(n.data).length)).toEqual([1, 0, 0]);
    expect(jsonDifferences(nativeFixture().dns, compiled(syncXrayConnections(graph)).dns)).toEqual(
      [],
    );
    const handler = graph.nodes.find((n) => n.data.kind === 'xray-dns')!;
    const ports = JSON.parse(String(handler.data.settings.outputs));
    handler.data.settings.outputs = JSON.stringify([...ports].reverse());
    expect((compiled(graph).dns as { servers: unknown[] }).servers).toEqual(
      [...(nativeFixture().dns as { servers: unknown[] }).servers].reverse(),
    );
  });
  it('follows renamed inbound and outbound references in separate tag namespaces', () => {
    const source = nativeFixture();
    (source.inbounds as { tag: string }[])[0].tag = 'direct';
    (source.routing as { rules: Record<string, unknown>[] }).rules[0].inboundTag = ['direct'];
    (source.outbounds as Record<string, unknown>[])[1].streamSettings = {
      sockopt: { dialerProxy: 'direct' },
    };
    const graph = graphOf(source);
    graph.nodes.find((n) => n.data.kind === 'proxy-inbound')!.data.settings.tag = 'renamed-input';
    output(graph, 'direct').data.settings.tag = 'renamed-direct';
    const config = compiled(graph);
    expect((config.routing as { rules: Record<string, unknown>[] }).rules[0].inboundTag).toEqual([
      'renamed-input',
    ]);
    expect((config.outbounds as Record<string, unknown>[])[1]).toMatchObject({
      streamSettings: { sockopt: { dialerProxy: 'renamed-direct' } },
    });
  });
  it('rejects ambiguous destinations and unrepresentable prefix strings', () => {
    const source = nativeFixture();
    (source.routing as { rules: Record<string, unknown>[] }).rules[0].outboundTag = 'direct';
    expect(() => graphOf(source)).toThrow('both destination');
    const prefix = nativeFixture();
    (prefix.routing as { balancers: Record<string, unknown>[] }).balancers[0].selector = [''];
    expect(() => graphOf(prefix)).toThrow('nonempty');
  });
  it('accepts JSONC but rejects ambiguous JSON and unsafe numeric or prototype values', () => {
    expect(parseXrayJson('\uFEFF{/* test */"outbounds":[]// comment\n}')).toEqual({
      outbounds: [],
    });
    for (const text of [
      '{"outbounds":[],"outbounds":[]}',
      '{"__proto__":{}}',
      '{"a":9007199254740993}',
      '{"a":1e999}',
      '{"outbounds":[],}',
      '[]',
    ])
      expect(() => importXrayConfig(text)).toThrow();
    expect(() =>
      importXrayConfig(
        JSON.stringify({
          outbounds: Array.from({ length: LIMITS.maxOutbounds + 1 }, () => ({
            protocol: 'freedom',
          })),
        }),
      ),
    ).toThrow('16384');
  });
});
