import { expect, it } from 'vitest';
import { makeNode } from './catalog';
import { factoryDefaults } from './defaults';
import { compileRuntimeGraph } from './runtime';
import { importXrayConfig } from './xrayImport';
import { tableSettings, type TableRule } from './rules';
import { NAT_ROUTING_TAG } from './tun';
import type { GraphState } from './types';

const edge = (source: string, sourceHandle: string, target: string) => ({
  id: source + sourceHandle + target,
  source,
  sourceHandle,
  target,
  targetHandle: 'in',
});
function fixture(separate = true): GraphState {
  const tun = makeNode('tun-inbound', { x: 0, y: 0 }, 'tun');
  tun.data.settings.separateNatTraffic = separate;
  const direct = makeNode('direct-outbound', { x: 400, y: 0 }, 'direct');
  const block = makeNode('block-outbound', { x: 400, y: 200 }, 'block');
  return {
    name: 'NAT',
    defaults: factoryDefaults(),
    nodes: [tun, direct, block],
    edges: [
      edge('tun', 'traffic', 'block'),
      ...(separate ? [edge('tun', 'nat-data', 'direct')] : []),
    ],
  };
}
function rules(g: GraphState) {
  return (compileRuntimeGraph(g).config.routing as { rules: Record<string, unknown>[] }).rules;
}
const row: TableRule = {
  id: 'source',
  name: 'Guest',
  enabled: true,
  matchAll: false,
  output: 'chosen',
  targetMatch: 'all',
  conditions: { sourceIP: '172.30.0.0/16', sourcePort: '53000', domain: 'domain:example.com' },
};
it('preserves guest source conditions, ordered rules and fallback', () => {
  const g = fixture(),
    filter = makeNode('routing-filter', { x: 200, y: 200 }, 'filter');
  filter.data.settings = {
    ...filter.data.settings,
    ...tableSettings({
      outputs: [
        { id: 'chosen', name: 'Guest' },
        { id: 'fallback', name: 'Other' },
      ],
      defaultOutput: 'fallback',
      rules: [row],
    }),
  };
  g.nodes.push(filter);
  g.edges = g.edges.filter((e) => e.sourceHandle !== 'nat-data');
  g.edges.push(
    edge('tun', 'nat-data', 'filter'),
    edge('filter', 'chosen', 'direct'),
    edge('filter', 'fallback', 'block'),
  );
  const selected = rules(g).filter(
    (r) => JSON.stringify(r.inboundTag) === JSON.stringify([NAT_ROUTING_TAG]),
  );
  expect(selected[0]).toMatchObject({
    sourceIP: ['172.30.0.0/16'],
    sourcePort: '53000',
    domain: ['domain:example.com'],
    outboundTag: 'direct',
  });
  expect(selected[1]).toMatchObject({ outboundTag: 'block' });
});

it('warns about application conditions only on a dedicated NAT path', () => {
  const g = fixture(false);
  const filter = makeNode('routing-filter', { x: 200, y: 200 }, 'filter');
  Object.assign(
    filter.data.settings,
    tableSettings({
      outputs: [
        { id: 'chosen', name: 'Application' },
        { id: 'fallback', name: 'Other' },
      ],
      defaultOutput: 'fallback',
      rules: [
        {
          ...row,
          name: 'Specific app',
          conditions: {},
          applications: [
            {
              kind: 'process',
              value: 'launcher.exe',
              mode: 'name',
              children: true,
              enabled: true,
            },
          ],
        },
      ],
    }),
  );
  g.nodes.push(filter);
  g.edges = [
    edge('tun', 'traffic', 'filter'),
    edge('filter', 'chosen', 'direct'),
    edge('filter', 'fallback', 'block'),
  ];

  const shared = compileRuntimeGraph(g);
  expect(shared.warnings.map((w) => w.message).join('\n')).not.toContain(
    'do not match Windows NAT traffic',
  );
  expect(shared.config.routing).toMatchObject({
    rules: expect.arrayContaining([
      expect.objectContaining({ inboundTag: [NAT_ROUTING_TAG], outboundTag: 'block' }),
    ]),
  });

  g.nodes[0].data.settings.separateNatTraffic = true;
  g.edges.push(edge('tun', 'nat-data', 'filter'));
  expect(
    compileRuntimeGraph(g)
      .warnings.map((w) => w.message)
      .join('\n'),
  ).toContain(
    'Specific app — host application and account conditions do not match Windows NAT traffic.',
  );
});

it('keeps the NAT branch of a renamed native TUN scoped to its original rules', () => {
  const graph = importXrayConfig(
    JSON.stringify({
      inbounds: [
        {
          Tag: 'host',
          protocol: 'tun',
          settings: { name: 'Wayrill-TUN', gateway: ['10.90.0.1/30'] },
        },
        { tag: 'proxy', protocol: 'socks', listen: '127.0.0.1', port: 1080 },
      ],
      outbounds: [
        { tag: 'block', protocol: 'blackhole' },
        { tag: 'direct', protocol: 'freedom' },
      ],
      routing: {
        rules: [
          { type: 'field', inboundTag: ['proxy'], port: '80', outboundTag: 'direct' },
          { type: 'field', inboundTag: ['host'], port: '443', outboundTag: 'direct' },
        ],
      },
    }),
  );
  const tun = graph.nodes.find((n) => n.data.kind === 'tun-inbound')!;
  const proxy = graph.nodes.find((n) => n.data.settings.tag === 'proxy')!;
  tun.data.settings.tag = 'proxy';
  proxy.data.settings.tag = 'host';
  const direct = rules(graph).filter((r) => r.outboundTag === 'direct');
  expect(direct).toHaveLength(3);
  expect(direct).toEqual(
    expect.arrayContaining([
      expect.objectContaining({
        inboundTag: [NAT_ROUTING_TAG],
        port: '443',
        outboundTag: 'direct',
      }),
      expect.objectContaining({ inboundTag: ['proxy'], port: '443' }),
      expect.objectContaining({ inboundTag: ['host'], port: '80' }),
    ]),
  );
});

it('shares authenticated app predicates with priority without changing the selected route', () => {
  const g = fixture(false);
  const child = {
    kind: 'process',
    value: 'launcher.exe',
    mode: 'name',
    children: true,
    enabled: true,
  } as const;
  const filter = makeNode('routing-filter', { x: 200, y: 200 }, 'filter');
  Object.assign(
    filter.data.settings,
    tableSettings({
      outputs: [
        { id: 'chosen', name: 'App' },
        { id: 'fallback', name: 'Other' },
      ],
      defaultOutput: 'fallback',
      rules: [{ ...row, conditions: {}, applications: [child] }],
    }),
  );
  g.nodes.push(filter);
  g.edges = [
    edge('tun', 'traffic', 'filter'),
    edge('filter', 'chosen', 'direct'),
    edge('filter', 'fallback', 'block'),
  ];
  const before = compileRuntimeGraph(g);
  expect(before.capture?.priority).toBeUndefined();
  const settings = g.nodes[0].data.settings;
  // Settings can come back from the service with a different JSON key order.
  settings.highPriorityApps = JSON.stringify([child], Object.keys(child).sort());
  settings.highPriorityPorts = '443, 8000-8010';
  settings.uploadLimitMbps = '1.25';
  settings.backgroundPriorityApps = JSON.stringify([
    { ...child, value: 'peer.exe', children: false },
  ]);
  const after = compileRuntimeGraph(g);
  expect(after.capture?.priority).toEqual({
    uploadBytesPerSecond: 156250,
    high: {
      predicate: 0,
      ports: [
        [443, 443],
        [8000, 8010],
      ],
    },
    background: { predicate: 1, ports: [] },
  });
  expect(after.capture?.inputs[0].predicates).toHaveLength(2);
  expect(after.config.routing).toEqual(before.config.routing);
  settings.backgroundPriorityPorts = '8010';
  expect(() => compileRuntimeGraph(g)).toThrow(/priority/);
});
