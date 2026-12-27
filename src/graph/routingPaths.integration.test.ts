import { spawnSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, it } from 'vitest';
import { fixtureDir } from '../test/coreIntegration';
import {
  expectedRoute,
  routingPackets,
  routingScenario,
  routingSeeds,
  routingBaseConfig,
} from '../test/routingScenarios';
import { compileRuntimeGraph } from './runtime';
import { routingPaths } from './routingPaths';
import { emitRouting } from './routingTrace';
import { createTrafficExample } from './example';
import { enableDefaults } from './defaults';
import { makeNode } from './catalog';
import { readRuleTable, tableSettings, type TableRule } from './rules';
import { importTrafficRules, parseTrafficRules } from './trafficRuleImport';
import { parseGraph, serializeGraph } from './model';
import {
  parseGraph as parseAquiferGraph,
  serializeGraph as serializeAquiferGraph,
} from '../../aquifer/src/graph/model';
import { compileXrayGraph as compileAquiferGraph } from '../../aquifer/src/graph/xrayCompiler';
import { importXrayConfig as importAquiferConfig } from '../../aquifer/src/graph/xrayImport';

// Encode only literal IPs used by the fixtures as protobuf bytes, independently
// of Wayrill's diagnostic request conversion.
function ipBytes(ip: string) {
  if (!ip.includes(':')) return Buffer.from(ip.split('.').map(Number)).toString('base64');
  const [left, right] = ip.split('::').map((part) => (part ? part.split(':') : []));
  const words = [...left, ...Array<string>(8 - left.length - right.length).fill('0'), ...right];
  return Buffer.from(
    words.flatMap((word) => {
      const n = Number.parseInt(word, 16);
      return [n >> 8, n & 255];
    }),
  ).toString('base64');
}

function testRoutes(name: string, scenarios: unknown[]) {
  const oracle = process.env.WAYRILL_ROUTING_TEST_EXE;
  if (!oracle) throw new Error('Run npm run test:core to build the routing oracle.');
  const input = JSON.stringify(scenarios);
  const file = join(fixtureDir, name + '.json');
  writeFileSync(file, input);
  const result = spawnSync(oracle, [], {
    input,
    encoding: 'utf8',
    timeout: 20000,
    windowsHide: true,
    maxBuffer: 8 * 1024 * 1024,
  });
  writeFileSync(file + '.log', `${result.stdout || ''}\n${result.stderr || ''}`);
  expect(result.error).toBeUndefined();
  expect(result.status, result.stderr).toBe(0);
  return JSON.parse(result.stdout) as string[][];
}

it('retries only the unmatched filter and retains its own fallback on DNS failure', () => {
  const graph = enableDefaults(createTrafficExample());
  graph.defaults!.settings.routingDomainStrategy = 'IPIfNonMatch';
  const root = graph.nodes.find((n) => n.id === 'routes')!;
  const child = makeNode('routing-filter', { x: 0, y: 0 }, 'child');
  graph.nodes.push(child);
  const table = readRuleTable(root.data.settings);
  const row = (id: string, conditions: TableRule['conditions'], output: string): TableRule => ({
    id,
    name: id,
    conditions,
    output,
    enabled: true,
    matchAll: false,
  });
  Object.assign(
    root.data.settings,
    tableSettings({
      ...table,
      rules: [
        row('ip', { ip: '192.0.2.0/24' }, 'blocked'),
        row('web', { port: '443' }, 'preferred'),
      ],
      defaultOutput: 'direct',
    }),
  );
  Object.assign(
    child.data.settings,
    tableSettings({
      ...table,
      rules: [
        row('ip6', { ip: '2001:db8::/32' }, 'direct'),
        row('known', { domain: 'full:known.test' }, 'blocked'),
      ],
      defaultOutput: 'preferred',
    }),
  );
  for (const edge of graph.edges.filter((e) => e.source === root.id))
    graph.edges.push({ ...edge, source: child.id, id: 'child-' + edge.id });
  graph.edges.find((e) => e.id === 'routes-vless')!.target = child.id;
  graph.edges.find((e) => e.id === 'http-data')!.target = child.id;
  const flow = (TargetDomain: string, TargetPort = 443, InboundTag = 'local-socks') => ({
    TargetDomain,
    TargetPort,
    InboundTag,
    Network: 'TCP',
  });
  const flows = [
    flow('parent.test', 80),
    flow('parent.test'),
    flow('unknown.test', 80),
    flow('unknown.test'),
    flow('child.test'),
    flow('known.test'),
    flow('child.test', 80, 'local-http'),
    { ...flow('', 80), TargetIPs: [ipBytes('192.0.2.1')] },
  ];
  const answers = {
    'parent.test': ['192.0.2.1'],
    'child.test': ['2001:db8::1'],
    'known.test': ['2001:db8::1'],
  };
  const { routing } = compileRuntimeGraph(graph).config;
  expect(testRoutes('filter-fallbacks', [{ routing, flows, answers }])).toEqual([
    ['block', 'preferred', 'direct', 'preferred', 'direct', 'block', 'direct', 'block'],
  ]);

  // The same child can also be the parent's default. Retry the parent first,
  // then honor an explicit child match before considering the child's IP rules.
  root.data.settings.defaultOutput = 'preferred';
  const chained = compileRuntimeGraph(graph).config.routing;
  expect(
    testRoutes('chained-defaults', [
      {
        routing: chained,
        answers,
        flows: ['parent.test', 'known.test', 'child.test', 'unknown.test'].map((name) =>
          flow(name, 80),
        ),
      },
    ]),
  ).toEqual([['block', 'block', 'direct', 'preferred']]);

  // Both the web branch and an explicit catch-all enter the same child.
  // Transport each rule separately to break all shared object identities.
  const explicit = readRuleTable(root.data.settings);
  explicit.rules.push({ ...row('all', {}, 'preferred'), matchAll: true });
  Object.assign(root.data.settings, tableSettings(explicit));
  const expanded = routingPaths(graph).expand(
    root,
    { inboundTag: ['local-socks'] },
    {
      input: { nodeId: 'socks', port: 'data' },
      terminal: (node) => ({ outboundTag: node.data.settings.tag }),
    },
  );
  const copied = expanded.map((rule) => structuredClone(rule));
  const strategy = 'IPIfNonMatch';
  const projected = emitRouting(copied, strategy);
  expect(projected).toEqual(emitRouting(expanded, strategy));
  const probes = [443, 80].flatMap((port) =>
    ['parent.test', 'child.test', 'unknown.test'].map((name) => flow(name, port)),
  );
  const expected = ['preferred', 'direct', 'preferred', 'preferred', 'direct', 'preferred'];
  expect(
    testRoutes('explicit-shared-child', [
      { routing: { domainStrategy: strategy, rules: projected.fields }, flows: probes, answers },
      { routing: compileRuntimeGraph(graph).config.routing, flows: probes, answers },
    ]),
  ).toEqual([expected, expected]);
});

it('routes v2rayN profiles using their own match semantics and final outbound', () => {
  const graph = enableDefaults(createTrafficExample());
  const node = graph.nodes.find((n) => n.id === 'routes')!;
  const table = readRuleTable(node.data.settings);
  const flow = (TargetDomain: string) => ({
    TargetDomain,
    InboundTag: 'local-http',
    Network: 'TCP',
    TargetPort: 443,
  });
  const flows = ['both.test', 'name.test', 'address.test', 'neither.test'].map(flow);
  const answers = {
    'both.test': ['192.0.2.1'],
    'name.test': ['203.0.113.1'],
    'address.test': ['192.0.2.1'],
  };
  const cases = [0, 1].map((RuleVersion) => {
    const source = parseTrafficRules(
      JSON.stringify({
        RuleVersion,
        DomainStrategy: 'IPIfNonMatch',
        FinalOutboundTag: 'block',
        RuleSet: JSON.stringify([
          {
            Domain: ['full:both.test', 'full:name.test'],
            Ip: ['192.0.2.0/24'],
            OutboundTag: 'direct',
          },
        ]),
      }),
    );
    graph.defaults!.settings.routingDomainStrategy = source.domainStrategy!;
    const imported = importTrafficRules(
      table,
      source,
      { 'outbound:direct': 'direct', 'outbound:block': 'blocked' },
      'replace',
    );
    Object.assign(node.data.settings, tableSettings(imported));
    return { routing: compileRuntimeGraph(graph).config.routing, flows, answers };
  });
  expect(testRoutes('v2rayn-versions', cases)).toEqual([
    ['direct', 'direct', 'direct', 'block'],
    ['direct', 'block', 'block', 'block'],
  ]);
});

it('agrees with Xray TestRoute for generated graph paths and imported native predicates', () => {
  const graphs = [false, true].flatMap((native) =>
    routingSeeds.map((seed) => routingScenario(seed, native)),
  );
  const packets = routingPackets();
  // Both consumers exercise the same native graph fixtures. Shared predicates
  // must remain wired into each compiler, not merely pass isolated helper tests.
  const cases = graphs.flatMap((graph) => {
    const text = serializeGraph(graph);
    // Share the routing topology, but let Aquifer import its own listeners and
    // outbounds. The apps intentionally have different inheritance settings.
    const remote = importAquiferConfig(JSON.stringify(routingBaseConfig));
    remote.nodes = [
      ...remote.nodes.filter((node) => node.data.kind !== 'routing-filter'),
      ...graph.nodes.flatMap((node) =>
        node.data.kind === 'routing-filter'
          ? [{ ...node, data: { ...node.data, kind: 'routing-filter' as const } }]
          : [],
      ),
    ];
    remote.edges = graph.edges;
    return [
      { graph, app: 'Wayrill', routing: compileRuntimeGraph(parseGraph(text)).config.routing },
      ...(graph.xray
        ? [
            {
              graph,
              app: 'Aquifer',
              routing: compileAquiferGraph(parseAquiferGraph(serializeAquiferGraph(remote))).config
                .routing,
            },
          ]
        : []),
    ];
  });
  const flows = packets.map((p) => ({
    InboundTag: p.inboundTag,
    Network: p.network.toUpperCase(),
    TargetPort: p.port,
    TargetDomain: p.domain,
    Protocol: p.protocol,
    User: p.user,
    SourcePort: p.sourcePort,
    TargetIPs: [ipBytes(p.ip!)],
    SourceIPs: [ipBytes(p.sourceIP!)],
  }));
  const actual = testRoutes(
    'routing-decisions',
    cases.map(({ routing }) => ({ routing, flows })),
  );
  expect(actual).toHaveLength(cases.length);
  for (const [index, { graph, app }] of cases.entries()) {
    expect(actual[index]).toHaveLength(packets.length);
    for (const [n, packet] of packets.entries())
      expect(actual[index][n], `${app}/${graph.name}: ${JSON.stringify(packet)}`).toBe(
        expectedRoute(graph, packet),
      );
  }
});
