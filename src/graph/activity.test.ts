import { expect, it } from 'vitest';
import { makeNode } from './catalog';
import { createProxyStarter } from './examples';
import { createDnsExample } from './example';
import { tableSettings } from './rules';
import { compileRuntimeGraph } from './runtime';
import { activityIntensity, activityPortKey, graphActivity, graphActivityPlan } from './activity';
import type { TrafficEndpoint } from '../traffic';
import { configureIcsGraph } from './internetSharing';
import { importXrayConfig } from './xrayImport';
import { FAKE_DNS_PORT } from './fakeDns';
import { resolverActivityId } from './tags';

it('lights only matched branches, even with a shared outbound, and retains provenance across worker cloning', () => {
  const graph = createProxyStarter();
  const filter = makeNode('routing-filter', { x: 260, y: 0 }, 'filter');
  Object.assign(
    filter.data.settings,
    tableSettings({
      outputs: [
        { id: 'web', name: 'Web' },
        { id: 'rest', name: 'Rest' },
      ],
      defaultOutput: 'rest',
      rules: [
        {
          id: 'web-rule',
          name: 'Web',
          enabled: true,
          matchAll: false,
          output: 'web',
          conditions: { domain: 'full:example.org' },
        },
      ],
    }),
  );
  graph.nodes.push(filter);
  graph.edges = [
    { id: 'input', source: 'proxy', sourceHandle: 'data', target: filter.id, targetHandle: 'in' },
    { id: 'dns', source: 'proxy', sourceHandle: 'dns', target: 'direct', targetHandle: 'in' },
    ...['web', 'rest'].map((port) => ({
      id: port,
      source: filter.id,
      sourceHandle: port,
      target: 'direct',
      targetHandle: 'in',
    })),
  ];
  const compilation = structuredClone(compileRuntimeGraph(graph));
  const index = Number(
    Object.entries(compilation.displayNames!.routing!).find(
      ([, hops]) => hops[0].ruleId === 'web-rule',
    )![0],
  );
  const plan = graphActivityPlan(graph, compilation);
  const endpoints: TrafficEndpoint[] = [
    {
      scope: 'inbound',
      tag: 'local-proxy',
      uploadBytes: '99999999',
      downloadBytes: '99999999',
      uploadPerSecond: 65536,
      downloadPerSecond: 65536,
    },
  ];
  const glow = graphActivity(plan, { rules: [{ index, matches: 3 }] }, endpoints);
  expect([...glow.edges.keys()].sort()).toEqual(['input', 'web']);
  expect(glow.ports.get(activityPortKey('filter', 'source', 'rest'))).toBeUndefined();
  expect(glow.ports.get(activityPortKey('direct', 'target', 'in'))).toBe(activityIntensity(3));
  expect(glow.ports.get(activityPortKey('proxy', 'source', 'data'))).toBeGreaterThan(0);
  const rates = [{ index, uploadPerSecond: 100, downloadPerSecond: 900 }];
  const continuous = graphActivity(plan, { rules: [], rates }, endpoints);
  expect([...continuous.edges.keys()].sort()).toEqual(['input', 'web']);
  const rest = [...plan.rules].find(([, path]) => path.edges.includes('rest'))![0];
  const matches = [{ index: rest, matches: 2 }];
  const transfers = graphActivity(plan, { rules: matches, rates }, endpoints, 'throughput');
  expect(transfers.edges).toEqual(continuous.edges);
  const connections = graphActivity(plan, { rules: matches, rates }, endpoints, 'connections');
  expect([...connections.edges.keys()].sort()).toEqual(['input', 'rest']);
  expect(connections.rates?.get('web')?.downloadPerSecond).toBe(900);
  const combined = graphActivity(plan, { rules: matches, rates }, endpoints);
  expect([...combined.edges.keys()].sort()).toEqual(['input', 'rest', 'web']);
  expect(combined.edges.get('input')).toBeGreaterThan(continuous.edges.get('input')!);
  const both = graphActivity(
    plan,
    { rules: [], rates: [...rates, { index: rest, uploadPerSecond: 200, downloadPerSecond: 300 }] },
    endpoints,
  );
  expect(both.rates?.get('input')).toMatchObject({ uploadPerSecond: 300, downloadPerSecond: 1200 });
  expect(both.rates?.get('web')?.uploadPerSecond).toBe(100);
  expect(both.rates?.get('rest')?.downloadPerSecond).toBe(300);
  // High byte counters must never invent a routing match on any branch.
  const throughputOnly = graphActivity(plan, null, endpoints);
  expect(throughputOnly.edges.size).toBe(0);
  expect(throughputOnly.ports.get(activityPortKey('proxy', 'source', 'data'))).toBeGreaterThan(0);
  const idle = graphActivity(
    plan,
    null,
    endpoints.map((e) => ({ ...e, uploadPerSecond: 0, downloadPerSecond: 0 })),
  );
  expect([...idle.ports.values()].every((v) => v === 0)).toBe(true);
  const disabled = structuredClone(graph);
  disabled.nodes.find((n) => n.id === 'proxy')!.data.enabled = false;
  const inactivePlan = graphActivityPlan(disabled, compilation);
  expect(inactivePlan.inlets.size).toBe(0);
  expect(graphActivity(inactivePlan, { rules: [{ index, matches: 3 }] }).edges.has('input')).toBe(
    false,
  );
});

it('keeps Data and DNS input paths distinct when both connect to the same outbound', () => {
  const graph = createProxyStarter();
  const compiled = structuredClone(compileRuntimeGraph(graph));
  const plan = graphActivityPlan(graph, compiled);
  const data = Number(
    Object.entries(compiled.activityInputs!).find(([, input]) => input.port === 'data')![0],
  );
  const dns = Number(
    Object.entries(compiled.activityInputs!).find(([, input]) => input.port === 'dns')![0],
  );
  expect([...graphActivity(plan, { rules: [{ index: data, matches: 1 }] }).edges.keys()]).toEqual([
    'proxy-data',
  ]);
  expect([...graphActivity(plan, { rules: [{ index: dns, matches: 1 }] }).edges.keys()]).toEqual([
    'proxy-dns',
  ]);
});

it('lights routed DNS queries without lighting another resolver that shares the outbound', () => {
  const graph = createDnsExample();
  graph.edges.find((edge) => edge.id === 'remote-query')!.target = 'direct';
  const compiled = structuredClone(compileRuntimeGraph(graph));
  const servers = (compiled.config.dns as { servers: { tag: string }[] }).servers;
  const rules = (compiled.config.routing as { rules: { inboundTag?: string[] }[] }).rules;
  const remote = servers.slice(1).map((server) => ({
    index: rules.findIndex((rule) => rule.inboundTag?.includes(server.tag)),
    matches: 1,
  }));
  expect(remote.every((rule) => rule.index >= 0)).toBe(true);
  const glow = graphActivity(graphActivityPlan(graph, compiled), { rules: remote });
  expect([...glow.edges.keys()]).toEqual(['remote-query']);
  expect(glow.ports.get(activityPortKey('remote-dns', 'source', 'queries'))).toBe(
    activityIntensity(2),
  );
  expect(glow.ports.has(activityPortKey('local-dns', 'source', 'queries'))).toBe(false);
});

it('distinguishes resolver preferences, fallback, and FakeDNS even when the same server is reused', () => {
  const graph = createDnsExample();
  graph.nodes.push(makeNode('fakedns', { x: 0, y: 0 }, 'fake'));
  graph.edges.push({
    id: 'synthetic',
    source: 'dns-routes',
    sourceHandle: FAKE_DNS_PORT,
    target: 'fake',
    targetHandle: 'in',
  });
  graph.edges.find((edge) => edge.id === 'dns-local')!.target = 'remote-dns';
  const compiled = structuredClone(compileRuntimeGraph(graph));
  const servers = (
    compiled.config.dns as { servers: { id?: string; tag?: string; address: string }[] }
  ).servers;
  const sameServer = servers.flatMap(({ address }, index) =>
    address === 'https://1.1.1.1/dns-query' ? [index] : [],
  );
  expect(sameServer).toHaveLength(2);
  expect(servers[sameServer[0]].tag).toBe(servers[sameServer[1]].tag);
  expect(servers.every(({ id }) => id === undefined)).toBe(true);
  const plan = graphActivityPlan(graph, compiled);
  const fake = servers.findIndex(({ address }) => address === 'fakedns');
  for (const [index, edge] of [
    [sameServer[0], 'dns-local'],
    [sameServer[1], 'dns-remote'],
    [fake, 'synthetic'],
  ] as const) {
    const glow = graphActivity(
      plan,
      { rules: [], resolvers: [{ id: resolverActivityId(index), attempts: 2 }], rates: [] },
      [],
      'throughput',
    );
    expect([...glow.edges.keys()].sort()).toEqual([edge, 'handler-resolver'].sort());
    expect(glow.ports.get(activityPortKey('remote-dns', 'source', 'queries'))).toBeUndefined();
  }
});

it('retains the dedicated ICS path added to an imported Xray graph', () => {
  const imported = importXrayConfig(
    JSON.stringify({
      inbounds: [
        { tag: 'proxy', protocol: 'socks', listen: '127.0.0.1', port: 10808, settings: {} },
      ],
      outbounds: [{ tag: 'direct', protocol: 'freedom' }],
      routing: { rules: [] },
    }),
  );
  const graph = configureIcsGraph(
    imported,
    {
      version: 'a'.repeat(64),
      managed: false,
      recoveryPending: false,
      lastError: null,
      supported: true,
      connections: [],
      pair: {
        public: { id: '00000000-0000-0000-0000-000000000001', name: 'Uplink' },
        private: { id: '00000000-0000-0000-0000-000000000002', name: 'LAN' },
      },
    },
    { x: 0, y: 300 },
    false,
  );
  const compiled = structuredClone(compileRuntimeGraph(graph));
  const source = graph.nodes.find((n) => n.data.kind === 'ics-tun')!;
  const rules = (compiled.config.routing as { rules: { inboundTag?: string[] }[] }).rules;
  const index = rules.findIndex((r) => r.inboundTag?.includes(String(source.data.settings.tag)));
  expect(index).toBeGreaterThanOrEqual(0);
  const glow = graphActivity(graphActivityPlan(graph, compiled), {
    rules: [{ index, matches: 1 }],
  });
  expect([...glow.edges.keys()]).toEqual([graph.edges.find((e) => e.source === source.id)!.id]);
});
