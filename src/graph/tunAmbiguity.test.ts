import { describe, expect, it } from 'vitest';
import { makeNode } from './catalog';
import { factoryDefaults } from './defaults';
import { readRuleTable, tableSettings, type RuleTable } from './rules';
import { compileRuntimeGraph } from './runtime';
import { exportWayrillRules } from './trafficRuleExport';
import { importTrafficRules, parseTrafficRules } from './trafficRuleImport';
import { importXrayConfig } from './xrayImport';
import type { GraphState } from './types';
const edge = (source: string, sourceHandle: string, target: string) => ({
  id: source + sourceHandle + target,
  source,
  sourceHandle,
  target,
  targetHandle: 'in',
});
function fixture(): GraphState {
  const tun = makeNode('tun-inbound', { x: 0, y: 0 }, 'tun');
  const filter = makeNode('routing-filter', { x: 300, y: 0 }, 'filter');
  Object.assign(
    filter.data.settings,
    tableSettings({
      outputs: [
        { id: 'selected', name: 'Selected' },
        { id: 'default', name: 'Default' },
      ],
      defaultOutput: 'default',
      rules: [
        {
          id: 'domain',
          name: 'A domain rule',
          enabled: true,
          matchAll: false,
          output: 'selected',
          conditions: { domain: 'full:example.net' },
        },
      ],
    }),
  );
  return {
    name: 'Ambiguous TUN',
    defaults: factoryDefaults(),
    nodes: [
      tun,
      filter,
      makeNode('direct-outbound', { x: 600, y: 0 }, 'direct'),
      makeNode('block-outbound', { x: 600, y: 200 }, 'block'),
    ],
    edges: [
      edge('tun', 'traffic', 'filter'),
      edge('filter', 'selected', 'block'),
      edge('filter', 'default', 'direct'),
    ],
  };
}
function policy(g: GraphState, value: RuleTable['tunAmbiguity'], id = 'filter') {
  const n = g.nodes.find((n) => n.id === id)!;
  const t = readRuleTable(n.data.settings);
  t.tunAmbiguity = value;
  Object.assign(n.data.settings, tableSettings(t));
}
const rulesOf = (g: GraphState) =>
  (compileRuntimeGraph(g).config.routing as { rules: Record<string, unknown>[] }).rules;
describe('ambiguous TUN ownership policy', () => {
  it('replaces the old allow route only when importing a complete Wayrill policy', () => {
    const graph = fixture();
    const filter = graph.nodes[1];
    const incoming = readRuleTable(filter.data.settings);
    const source = parseTrafficRules(exportWayrillRules(incoming, 'Default policy'));
    policy(graph, { action: 'allow', output: 'default' });
    const current = readRuleTable(filter.data.settings);
    const bindings = { selected: 'selected', default: 'default' };
    expect(importTrafficRules(current, source, bindings, 'append').tunAmbiguity).toEqual(
      current.tunAmbiguity,
    );
    const foreign = parseTrafficRules('[{"domain":["example.org"],"outboundTag":"proxy"}]');
    expect(
      importTrafficRules(current, foreign, { 'outbound:proxy': 'selected' }, 'replace')
        .tunAmbiguity,
    ).toEqual(current.tunAmbiguity);
    const replaced = importTrafficRules(current, source, bindings, 'replace');
    filter.data.settings = tableSettings(replaced, filter.data.settings);
    expect(compileRuntimeGraph(graph).capture!.inputs[0].ambiguousMask).toBeUndefined();
    expect(
      Object.values(compileRuntimeGraph(graph).displayNames!.routing ?? {}).some(
        (trail) => trail[0].rule === 'Ambiguous TUN ownership',
      ),
    ).toBe(false);
    const explicit = parseTrafficRules(exportWayrillRules(current, 'Custom policy'));
    const mapped = importTrafficRules(
      replaced,
      explicit,
      { selected: 'default', default: 'selected' },
      'replace',
    );
    filter.data.settings = tableSettings(mapped, filter.data.settings);
    const first = rulesOf(graph)[0];
    expect(compileRuntimeGraph(graph).displayNames!.routing?.[0][0].rule).toBe(
      'Ambiguous TUN ownership',
    );
    expect(first.outboundTag).toBe('block');
  });

  it('reserves a separate identity and routes directly to Unmatched, before matching domain rows', () => {
    const g = fixture();
    policy(g, { action: 'allow', output: '' });
    const c = compileRuntimeGraph(g),
      input = c.capture!.inputs[0];
    expect(input.ambiguousMask).toBe('1');
    expect(input.masks).toEqual(['0']);
    const rules = (c.config.routing as { rules: Record<string, unknown>[] }).rules;
    expect(rules[0]).toMatchObject({
      user: ['regexp:^wr-1-[0-9a-f]{48}$'],
      inboundTag: ['tun-inbound'],
      outboundTag: 'direct',
    });
    expect(rules[0].domain).toBeUndefined();
    expect(c.displayNames!.routing?.[0][0]).toMatchObject({
      filterId: 'filter',
      rule: 'Ambiguous TUN ownership',
      outputId: 'default',
    });
    expect(c.summary.trafficRuleCount).toBe(rules.length);
    expect(c.summary.outboundCount).toBe((c.config.outbounds as unknown[]).length);
  });
  it('does not broaden Proxy scope and pads only TUN process patterns when necessary', () => {
    const g = fixture(),
      n = g.nodes[1],
      table = readRuleTable(n.data.settings);
    // Four compatible conditions fill every one-digit identity. An ambiguity code
    // then requires two digits.
    table.rules = Array.from({ length: 4 }, (_, i) => ({
      id: `app${i}`,
      name: `App ${i}`,
      enabled: true,
      matchAll: false,
      output: 'selected',
      conditions: {},
      applications: [
        {
          kind: 'process' as const,
          value: `parent${i}.exe`,
          mode: 'name' as const,
          children: true,
          enabled: true,
        },
      ],
    }));
    table.tunAmbiguity = { action: 'allow', output: '' };
    Object.assign(n.data.settings, tableSettings(table));
    const source = makeNode('proxy-inbound', { x: 0, y: 300 }, 'proxy-inbound');
    g.nodes.push(source);
    g.edges.push(edge(source.id, 'data', 'filter'), edge(source.id, 'dns', 'direct'));
    const c = compileRuntimeGraph(g),
      inputs = c.capture!.inputs;
    expect(inputs).toMatchObject([{ source: 'tun', ambiguousMask: '10' }]);
    const rules = (c.config.routing as { rules: Record<string, unknown>[] }).rules;
    expect(rules[0].inboundTag).toEqual(['tun-inbound']);
    const normal = rules.filter((r) => r.user && r !== rules[0]);
    expect(normal.every((r) => (r.inboundTag as string[]).includes('tun-inbound'))).toBe(true);
    const tun = normal.find((r) => (r.inboundTag as string[]).includes('tun-inbound'))!;
    const match = (r: Record<string, unknown>, mask: string) =>
      new RegExp(String((r.user as string[])[0]).slice(7)).test(`wr-${mask}-${'a'.repeat(48)}`);
    expect(match(tun, '01')).toBe(true);
    expect(match(tun, '1')).toBe(false);
    // Two routing predicates plus the two priority lists can also fill a digit.
    table.rules = table.rules.slice(0, 2);
    Object.assign(n.data.settings, tableSettings(table));
    const adapter = g.nodes[0].data.settings;
    const priority = (service: string) =>
      JSON.stringify([
        { kind: 'service', value: service, mode: 'name', children: false, enabled: true },
        { kind: 'process', value: service + '.exe', mode: 'name', children: false, enabled: true },
      ]);
    adapter.highPriorityApps = priority('Dnscache');
    adapter.backgroundPriorityApps = priority('BITS');
    const updated = compileRuntimeGraph(g);
    expect(updated.capture).toMatchObject({
      inputs: [{ ambiguousMask: '10' }],
      priority: { high: { predicate: 2 }, background: { predicate: 3 } },
    });
    const route = rulesOf(g).find((r, i) => i > 0 && r.user)!;
    expect(match(route, '0d')).toBe(true);
    expect(match(route, '0c')).toBe(false);
    expect(match(route, '10')).toBe(false);
  });
  it('keeps downstream Block and requires an explicit downstream Allow', () => {
    const g = fixture();
    policy(g, { action: 'allow', output: '' });
    const child = makeNode('routing-filter', { x: 450, y: 0 }, 'child');
    g.nodes.push(child);
    g.edges = g.edges.filter((e) => e.id !== 'filterdefaultdirect');
    g.edges.push(edge('filter', 'default', 'child'), edge('child', 'default', 'direct'));
    expect(rulesOf(g)[0].outboundTag).toBe('wr-a');
    policy(g, { action: 'allow', output: '' }, 'child');
    expect(rulesOf(g)[0].outboundTag).toBe('direct');
  });
  it('supports a native imported TUN graph', () => {
    const g = importXrayConfig(
      JSON.stringify({
        inbounds: [
          {
            tag: 'host',
            protocol: 'tun',
            settings: { name: 'Wayrill-TUN', gateway: ['10.90.0.1/30'] },
          },
        ],
        outbounds: [
          { tag: 'direct', protocol: 'freedom' },
          { tag: 'block', protocol: 'blackhole' },
        ],
        routing: { rules: [{ domain: ['full:example.net'], outboundTag: 'block' }] },
      }),
    );
    const n = g.nodes.find((n) => n.data.kind === 'routing-filter')!;
    policy(g, { action: 'allow', output: '' }, n.id);
    expect(compileRuntimeGraph(g).capture?.inputs[0].ambiguousMask).toBe('1');
  });
});

it('preserves a connected DNS branch before the ambiguous Data output', () => {
  const g = fixture();
  g.edges.push(edge('tun', 'dns', 'direct'));
  policy(g, { action: 'allow', output: 'selected' });
  const compiled = compileRuntimeGraph(g);
  const rules = (compiled.config.routing as { rules: Record<string, unknown>[] }).rules;
  expect(rules[0]).toMatchObject({
    port: '53',
    outboundTag: 'direct',
    user: ['regexp:^wr-1-[0-9a-f]{48}$'],
  });
  expect(rules[1]).toMatchObject({ outboundTag: 'block', user: ['regexp:^wr-1-[0-9a-f]{48}$'] });
  expect(compiled.activityInputs?.[0]).toEqual({ nodeId: 'tun', port: 'dns' });
  expect(compiled.activityInputs?.[1]).toEqual({ nodeId: 'tun', port: 'traffic' });
});
