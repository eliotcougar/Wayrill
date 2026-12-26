import { describe, expect, it } from 'vitest';
import { makeNode, makeProxyInbound } from './catalog';
import { createChainedExample } from './chainedExample';
import { RoutingPathError, intersectPredicates, routingPaths } from './routingPaths';
import { readRuleTable, tableSettings, type TableRule } from './rules';
import { compileRuntimeGraph } from './runtime';
import { compileXrayGraph } from './xrayCompiler';
import { importXrayConfig } from './xrayImport';
import { diagnoseRuntimeGraph } from './diagnostics';
import { parseGraph, serializeGraph } from './model';
import type { GraphState, RuleNode } from './types';
import {
  compiledRoute as actual,
  expectedRoute as expected,
  routingPackets,
  routingScenario,
} from '../test/routingScenarios';

type Fields = Record<string, unknown>;
const change = (node: RuleNode, rules: TableRule[], defaultOutput = 'blocked') => {
  const table = readRuleTable(node.data.settings);
  Object.assign(node.data.settings, tableSettings({ ...table, rules, defaultOutput }));
};
const rule = (
  id: string,
  conditions: Record<string, string>,
  output = 'shared',
  matchAll = false,
): TableRule => ({ id, name: id, conditions, output, enabled: true, matchAll });
function addSecondInput(graph: GraphState, target: string) {
  const http = makeProxyInbound('http', { x: 0, y: 0 }, 'second-input');
  Object.assign(http.data.settings, { tag: 'second', port: 2081 });
  graph.nodes.push(http);
  for (const port of ['dns', 'data'])
    graph.edges.push({
      id: `second-${port}`,
      source: http.id,
      sourceHandle: port,
      target: port === 'dns' ? 'test-block' : target,
      targetHandle: 'in',
    });
  return http;
}
function assertEquivalent(graph: GraphState) {
  const config = compileRuntimeGraph(parseGraph(serializeGraph(graph))).config;
  const inputs = graph.nodes.filter(
    (n) => n.data.kind === 'proxy-inbound' && n.data.enabled !== false,
  );
  expect(inputs.length).toBeGreaterThan(0);
  for (const inbound of inputs)
    for (const port of [22, 53, 80, 81, 100, 443, 444, 1000, 1500, 2000, 2001])
      for (const network of ['tcp', 'udp'])
        for (const domain of ['', 'example.net', 'a.example.net', 'other.net'])
          for (const protocol of ['', 'http', 'tls']) {
            const packet = {
              inboundTag: String(inbound.data.settings.tag),
              port,
              network,
              domain,
              protocol,
            };
            expect(actual(config, packet), JSON.stringify(packet)).toBe(expected(graph, packet));
          }
  return config;
}

describe('Flattened routing paths', () => {
  it('identifies an unsupported application rule on an imported graph', () => {
    const graph = importXrayConfig(
      JSON.stringify({
        inbounds: [{ tag: 'in', protocol: 'socks', listen: '127.0.0.1', port: 1080 }],
        outbounds: [{ tag: 'direct', protocol: 'freedom' }],
        routing: { rules: [{ type: 'field', port: '443', outboundTag: 'direct' }] },
      }),
    );
    const filter = graph.nodes.find((n) => n.id === graph.xray!.routingNodeId)!;
    const table = readRuleTable(filter.data.settings);
    const row = table.rules[0];
    row.applications = [
      { kind: 'service', value: 'Svc', mode: 'name', children: false, enabled: true },
    ];
    Object.assign(filter.data.settings, tableSettings(table));
    expect(
      diagnoseRuntimeGraph(graph).find((issue) => issue.message.includes('requires TUN')),
    ).toMatchObject({
      nodeId: filter.id,
      rowId: row.id,
      fieldKey: 'applications',
    });
  });

  const packets = routingPackets();
  it.each([
    { native: false, seed: 42 },
    { native: true, seed: 256 },
  ])(
    'preserves routing decisions through save and Xray round-trip (native: $native, seed: $seed)',
    ({ native, seed }) => {
      const graph = routingScenario(seed, native);
      const saved = parseGraph(serializeGraph(graph));
      const config = compileRuntimeGraph(saved).config;
      const imported = importXrayConfig(JSON.stringify(config));
      const roundtrip = compileXrayGraph(parseGraph(serializeGraph(imported))).config;
      for (const packet of packets) {
        const route = expected(graph, packet);
        const label = `${graph.name}: ${JSON.stringify(packet)}`;
        expect(actual(config, packet), label).toBe(route);
        expect(actual(roundtrip, packet), `roundtrip ${label}`).toBe(route);
      }
    },
  );
  it('preserves parent precedence, child defaults and shared branches across two input scopes', () => {
    const graph = createChainedExample(),
      root = graph.nodes.find((n) => n.id === 'entry-filter')!;
    // A later parent TLS rule must not rescue a packet rejected by the child.
    change(root, [
      rule('web', { port: '80,443' }),
      rule('later', { protocol: 'tls' }, 'blocked'),
      rule('udp', { network: 'udp' }),
    ]);
    addSecondInput(graph, root.id);
    const config = assertEquivalent(graph);
    const rules = (config.routing as { rules: Fields[] }).rules;
    expect(rules.slice(2, 4)).toMatchObject([
      { port: '80,443', domain: ['domain:example.net'], balancerTag: 'policy-group' },
      { port: '80,443', outboundTag: 'block' },
    ]);
  });
  it('distinguishes a disjoint input from an unreachable row even with identical filter labels', () => {
    const graph = createChainedExample();
    const first = graph.nodes.find((n) => n.id === 'policy-input')!;
    const root = graph.nodes.find((n) => n.id === 'entry-filter')!;
    const child = graph.nodes.find((n) => n.id === 'shared-filter')!;
    root.data.label = child.data.label;
    const second = addSecondInput(graph, child.id);
    const inboundTag = String(first.data.settings.tag);
    change(child, [rule('limited', { inboundTag, domain: 'domain:example.net' }, 'group')]);
    const issues = diagnoseRuntimeGraph(graph);
    expect(issues).toEqual([
      expect.objectContaining({
        nodeId: child.id,
        rowId: 'limited',
        code: 'disjoint-path',
        severity: 'warning',
        message: expect.stringContaining('second'),
      }),
    ]);
    const config = compileRuntimeGraph(graph).config;
    const packet = {
      inboundTag,
      port: 443,
      domain: 'example.net',
      network: 'tcp',
      protocol: 'tls',
    };
    expect(actual(config, packet)).toBe('policy-group');
    expect(actual(config, { ...packet, inboundTag: 'second' })).toBe('block');

    second.data.enabled = false;
    expect(diagnoseRuntimeGraph(graph).filter((issue) => issue.rowId === 'limited')).toEqual([]);
    second.data.enabled = true;
    change(child, [rule('limited', { inboundTag: 'absent' }, 'group')]);
    expect(diagnoseRuntimeGraph(graph)).toEqual([
      expect.objectContaining({
        nodeId: child.id,
        rowId: 'limited',
        code: 'excluded-inbounds',
        fieldKey: 'inboundTag',
      }),
    ]);
  });
  it('keeps a path reachable if any alternative of the same rule can match', () => {
    const graph = createChainedExample();
    const root = graph.nodes.find((n) => n.id === 'entry-filter')!;
    const child = graph.nodes.find((n) => n.id === 'shared-filter')!;
    change(root, [rule('parent', { domain: 'full:example.net' })]);
    change(child, [rule('child', { domain: 'full:other.test', ip: '192.0.2.1' }, 'group')]);
    expect(diagnoseRuntimeGraph(graph)).toEqual([]);
  });
  it('keeps native network arrays effective when an imported rule becomes a child filter', () => {
    const graph = importXrayConfig(
      JSON.stringify({
        inbounds: [
          {
            tag: 'input',
            protocol: 'socks',
            listen: '127.0.0.1',
            port: 1080,
            settings: { udp: true },
          },
        ],
        outbounds: [
          { tag: 'direct', protocol: 'freedom' },
          { tag: 'block', protocol: 'blackhole' },
        ],
        routing: {
          rules: [
            { type: 'field', network: 'tcp', outboundTag: 'block' },
            { type: 'field', network: ['tcp', 'udp'], port: '443', outboundTag: 'block' },
          ],
        },
      }),
    );
    const root = graph.nodes.find((node) => node.id === graph.xray!.routingNodeId)!;
    const table = readRuleTable(root.data.settings);
    const child = makeNode('routing-filter', { x: 500, y: 300 }, 'child');
    Object.assign(child.data.settings, tableSettings({ ...table, rules: [table.rules[1]] }));
    Object.assign(root.data.settings, tableSettings({ ...table, rules: [table.rules[0]] }));
    const childEdges = graph.edges
      .filter((edge) => edge.source === root.id)
      .map((edge) => ({ ...edge, id: `child-${edge.id}`, source: child.id }));
    graph.edges.find(
      (edge) => edge.source === root.id && edge.sourceHandle === table.rules[0].output,
    )!.target = child.id;
    graph.nodes.push(child);
    graph.edges.push(...childEdges);
    const config = compileRuntimeGraph(parseGraph(serializeGraph(graph))).config;
    const packet = {
      inboundTag: 'input',
      network: 'tcp',
      port: 443,
      domain: 'example.test',
      protocol: 'tls',
    };
    expect(actual(config, packet)).toBe('block');
    expect(actual(config, { ...packet, port: 80 })).toBe('direct');
    expect(actual(config, { ...packet, network: 'udp' })).toBe('direct');
  });
  it('attaches non-expressible intersections and cycles to the responsible node', () => {
    const graph = createChainedExample(),
      root = graph.nodes.find((n) => n.id === 'entry-filter')!,
      child = graph.nodes.find((n) => n.id === 'shared-filter')!;
    change(root, [rule('parent', { domain: 'geosite:category-ads-all' })]);
    change(child, [rule('child', { domain: 'regexp:.*' }, 'group')]);
    const issues = diagnoseRuntimeGraph(graph);
    expect(issues).toContainEqual(
      expect.objectContaining({
        nodeId: child.id,
        rowId: 'child',
        severity: 'error',
        message: expect.stringContaining('cannot combine'),
      }),
    );
    change(root, [rule('parent', {})]);
    change(child, [rule('child', {}, 'group')]);
    graph.edges.find((e) => e.source === child.id && e.sourceHandle === 'group')!.target = root.id;
    expect(() =>
      routingPaths(graph).expand(root, {}, { terminal: () => ({ outboundTag: 'block' }) }),
    ).toThrow(RoutingPathError);
  });
  it('bounds exponential shared-branch expansion without a large canvas', () => {
    const nodes = Array.from({ length: 15 }, (_, i) =>
        makeNode('routing-filter', { x: 0, y: 0 }, `f-${i}`),
      ),
      out = makeNode('block-outbound', { x: 0, y: 0 }, 'end');
    const graph: GraphState = { name: 'Bounded DAG', nodes: [...nodes, out], edges: [] };
    for (const [i, node] of nodes.entries()) {
      Object.assign(
        node.data.settings,
        tableSettings({
          outputs: [
            { id: 'a', name: 'A' },
            { id: 'b', name: 'B' },
          ],
          rules: [rule('repeat', {}, 'a')],
          defaultOutput: 'b',
        }),
      );
      for (const sourceHandle of ['a', 'b'])
        graph.edges.push({
          id: `${i}-${sourceHandle}`,
          source: node.id,
          sourceHandle,
          target: nodes[i + 1]?.id ?? out.id,
          targetHandle: 'in',
        });
    }
    expect(() =>
      routingPaths(graph).expand(nodes[0], {}, { terminal: () => ({ outboundTag: 'block' }) }),
    ).toThrow(/expanded routing exceeds|expansion exceeds/);
  });
});

describe('Representable predicate intersections', () => {
  it('intersects each OR list rather than widening it', () => {
    expect(
      intersectPredicates(
        {
          network: 'tcp,udp',
          port: '80,100-300',
          sourcePort: '1000-2000',
          protocol: ['tls', 'http'],
        },
        { network: 'udp', port: '200-400', sourcePort: '1500-2500', protocol: ['http'] },
      ),
    ).toEqual({ network: 'udp', port: '200-300', sourcePort: '1500-2000', protocol: ['http'] });
    expect(intersectPredicates({ inboundTag: ['a'] }, { inboundTag: ['b'] })).toBeNull();
    expect(intersectPredicates({ vlessRoute: '0-10' }, { vlessRoute: '10-20' })).toEqual({
      vlessRoute: '10',
    });
  });
  it('intersects mixed IPv6 literals and CIDRs using the address family Xray matches', () => {
    for (const key of ['ip', 'sourceIP', 'localIP']) {
      const outer = { [key]: ['64:ff9b::/96'] };
      const inner = { [key]: ['64:ff9b::192.0.2.0/120'] };
      const hosts = { [key]: ['64:ff9b::c000:2ff', '64:ff9b::192.0.3.0'] };
      expect(intersectPredicates(outer, inner)).toEqual(inner);
      expect(intersectPredicates(hosts, inner)).toEqual({ [key]: ['64:ff9b::c000:2ff'] });
      const mapped = { [key]: ['::ffff:192.0.2.1'] };
      expect(intersectPredicates({ [key]: ['192.0.2.0/24'] }, mapped)).toEqual(mapped);
      expect(intersectPredicates({ [key]: ['::/0'] }, mapped)).toBeNull();
    }
  });
  it('compares HTTP names case-insensitively without folding their expressions', () => {
    const parent = { attrs: { 'User-Agent': '^Alpha' } };
    const child = { attrs: { 'user-agent': '^Alpha', ':method': 'GET' } };
    expect(intersectPredicates(parent, child)).toEqual(child);
    expect(() => intersectPredicates(parent, { attrs: { 'user-agent': '^alpha' } })).toThrow(
      /user-agent/,
    );
    expect(() => intersectPredicates({}, { attrs: { Host: 'a', host: 'b' } })).toThrow(/host/);
  });
  it('preserves identical opaque predicates and rejects unrepresentable conjunctions', () => {
    expect(
      intersectPredicates(
        { domain: ['geosite:cn'], sourceIP: ['geoip:private'] },
        { domain: ['geosite:cn'] },
      ),
    ).toEqual({ domain: ['geosite:cn'], sourceIP: ['geoip:private'] });
    expect(() =>
      intersectPredicates({ domain: ['geosite:cn'] }, { domain: ['geosite:geolocation-!cn'] }),
    ).toThrow(/Opaque/);
    expect(
      intersectPredicates({ attrs: { ':method': 'GET' } }, { attrs: { ':path': 'foo' } }),
    ).toEqual({ attrs: { ':method': 'GET', ':path': 'foo' } });
    expect(() =>
      intersectPredicates({ attrs: { ':method': 'GET' } }, { attrs: { ':method': 'POST' } }),
    ).toThrow(/Different expressions/);
  });
});
