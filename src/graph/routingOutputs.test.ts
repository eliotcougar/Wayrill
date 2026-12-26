import { expect, it } from 'vitest';
import { makeNode } from './catalog';
import { factoryDefaults } from './defaults';
import { indexRoutingOutputs, resolveTrafficOutputs, type TrafficRole } from './routingOutputs';
import { newPresetOutput } from './routingPresets';

it('requires a choice when a conventional name contradicts the connected destination', () => {
  const direct = makeNode('direct-outbound', { x: 0, y: 0 }, 'direct');
  direct.data.settings.tag = 'custom-direct';
  const block = makeNode('block-outbound', { x: 0, y: 0 }, 'block');
  block.data.settings.tag = 'custom-block';
  const nodes = [direct, block];
  const outputs = [
    { id: 'one', name: 'Block' },
    { id: 'two', name: 'Direct' },
  ];
  const edges = nodes.map(({ id }, i) => ({
    id,
    source: 'filter',
    sourceHandle: outputs[i].id,
    target: id,
  }));
  const { options } = indexRoutingOutputs({ name: 'Test', nodes, edges }, 'filter', outputs);
  const roles: TrafficRole[] = [
    { id: 'outbound:block', name: 'block', kind: 'outbound', tag: 'block' },
    { id: 'outbound:direct', name: 'direct', kind: 'outbound', tag: 'direct' },
  ];
  expect(resolveTrafficOutputs(options, roles, {})).toEqual({
    'outbound:block': '',
    'outbound:direct': '',
  });
  const imported: TrafficRole[] = [
    { id: 'outbound:BLOCK', name: 'BLOCK', kind: 'outbound', tag: 'BLOCK' },
    { id: 'port-id', name: 'Block', kind: 'port' },
  ];
  expect(resolveTrafficOutputs(options, imported, {})).toEqual({
    'outbound:BLOCK': '',
    'port-id': '',
  });
  const chosen = { 'outbound:block': 'two', 'outbound:direct': 'one' };
  expect(resolveTrafficOutputs(options, roles, chosen)).toEqual(chosen);
});

it('keeps port, outbound and policy identities separate regardless of graph order', () => {
  const group = makeNode('policy-group', { x: 0, y: 0 }, 'group');
  const server = makeNode('socks-outbound', { x: 0, y: 0 }, 'server');
  group.data.settings.tag = server.data.settings.tag = 'shared';
  const nodes = [group, server];
  const edges = nodes.map(({ id }) => ({ id, source: 'filter', sourceHandle: id, target: id }));
  const outputs = [
    { id: 'group', name: 'Policy' },
    { id: 'server', name: 'Server' },
    { id: 'free', name: 'Unlinked' },
  ];
  const roles: TrafficRole[] = [
    { id: 'outbound:shared', name: 'shared', kind: 'outbound', tag: 'shared' },
    { id: 'balancer:shared', name: 'shared', kind: 'balancer', tag: 'shared' },
    { id: 'native', name: 'shared', kind: 'port' },
    { id: 'unconnected', name: 'Unlinked', kind: 'port' },
    { id: 'group', name: 'Server', kind: 'port' },
    { id: 'outbound:proxy', name: 'proxy', kind: 'outbound', tag: 'proxy' },
  ];
  for (const order of [outputs, [...outputs].reverse()]) {
    for (const graphNodes of [nodes, [...nodes].reverse()]) {
      for (const graphEdges of [edges, [...edges].reverse()]) {
        const { options } = indexRoutingOutputs(
          { name: 'Test', defaults: factoryDefaults(), nodes: graphNodes, edges: graphEdges },
          'filter',
          order,
        );
        expect(resolveTrafficOutputs(options, roles, {})).toEqual({
          'outbound:shared': 'server',
          'balancer:shared': 'group',
          native: newPresetOutput,
          unconnected: 'free',
          group: '',
          'outbound:proxy': '',
        });
        expect(
          resolveTrafficOutputs(options, roles, {}, { fixed: true, saved: { native: 'removed' } })
            .native,
        ).toBe('');
      }
    }
  }
});
