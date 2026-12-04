import { Position } from '@xyflow/react';
import { expect, it } from 'vitest';
import { previewEdgePaths } from './edgeRoutePreview';
import type { RoutingGeometry } from './edgeRoutingClient';
import type { EdgePath } from './edgePaths';
const from: RoutingGeometry = {
  nodes: [],
  edges: [
    {
      id: 'wire',
      source: 'a',
      target: 'b',
      sourceX: 200,
      sourceY: 40,
      targetX: 500,
      targetY: 160,
      sourcePosition: Position.Right,
      targetPosition: Position.Left,
    },
  ],
};
const route: EdgePath = {
  path: 'M200 40L350 40L350 160L500 160',
  points: [
    { x: 200, y: 40 },
    { x: 350, y: 40 },
    { x: 350, y: 160 },
    { x: 500, y: 160 },
  ],
  labelX: 350,
  labelY: 100,
  junctions: [],
  sharedWires: [],
};
const paths = new Map([['wire', route]]);
it('does not resurrect deleted links, show a new link before routing, or reuse a replaced endpoint', () => {
  expect(previewEdgePaths(paths, from, { edges: [], nodes: [] }).size).toBe(0);
  expect(
    previewEdgePaths(paths, from, { edges: [{ ...from.edges[0], target: 'c' }], nodes: [] }).size,
  ).toBe(0);
  expect(previewEdgePaths(paths, null, from).size).toBe(0);
  expect(
    previewEdgePaths(new Map([['wire', { ...route, blocked: true, path: '' }]]), from, {
      ...from,
    }).get('wire')!.blocked,
  ).toBe(true);
});

it('omits the preview when coincident ports leave no valid local route', () => {
  const edge = {
    ...from.edges[0],
    targetX: 200,
    targetY: 40,
    targetPosition: Position.Right,
  };
  expect(previewEdgePaths(paths, from, { nodes: [], edges: [edge] }).has('wire')).toBe(false);
});

it('preserves a shared input only while its wires move together', () => {
  const wire = { ...from.edges[0], kind: 'traffic' as const };
  const peer = { ...wire, id: 'peer', source: 'c', sourceY: 80, kind: 'dns-traffic' as const };
  const graph = { nodes: [], edges: [wire, peer] };
  const decorated: EdgePath = {
    ...route,
    junctions: [{ x: 350, y: 160 }],
    sharedWires: [{ path: 'M350 160L500 160', kinds: ['traffic', 'dns-traffic'] }],
  };
  const routed = new Map([['wire', decorated]]);
  const translated = {
    nodes: [],
    edges: graph.edges.map((edge) => ({
      ...edge,
      sourceX: edge.sourceX + 20,
      targetX: edge.targetX + 20,
    })),
  };
  const translatedWire = previewEdgePaths(routed, graph, translated).get('wire');
  expect(translatedWire?.junctions).toEqual([{ x: 370, y: 160 }]);
  expect(translatedWire?.sharedWires[0]?.path).toBe('M370 160L520 160');

  for (const edges of [
    [wire, { ...peer, sourceY: 96 }],
    [wire, { ...peer, kind: 'traffic' as const }],
    [wire],
  ]) {
    const preview = previewEdgePaths(routed, graph, { nodes: [], edges }).get('wire');
    expect(preview?.path).toBe(route.path);
    expect(preview?.junctions).toEqual([]);
    expect(preview?.sharedWires).toEqual([]);
  }
});

it('keeps all port-direction combinations orthogonal, attached and free of retraced segments', () => {
  const sides = [Position.Left, Position.Right, Position.Top, Position.Bottom];
  for (const sourcePosition of sides)
    for (const targetPosition of sides) {
      const base = { ...from.edges[0], sourcePosition, targetPosition };
      for (let step = 0; step < 24; step++) {
        const e = {
          ...base,
          sourceX: 200 + step * 32,
          sourceY: 40 - step * 16,
          targetX: 500 - step * 16,
          targetY: 160 + step * 32,
        };
        const p = previewEdgePaths(paths, from, { nodes: [], edges: [e] }).get('wire')!.points;
        expect(p[0]).toEqual({ x: e.sourceX, y: e.sourceY });
        expect(p.at(-1)).toEqual({ x: e.targetX, y: e.targetY });
        for (const [end, next, side] of [
          [p[0], p[1], sourcePosition],
          [p.at(-1)!, p.at(-2)!, targetPosition],
        ] as const) {
          if (side === Position.Right) expect(next.x).toBeGreaterThan(end.x);
          if (side === Position.Left) expect(next.x).toBeLessThan(end.x);
          if (side === Position.Bottom) expect(next.y).toBeGreaterThan(end.y);
          if (side === Position.Top) expect(next.y).toBeLessThan(end.y);
        }
        for (let i = 1; i < p.length; i++) {
          const a = p[i - 1],
            b = p[i],
            c = p[i + 1];
          expect(Number.isFinite(b.x) && Number.isFinite(b.y)).toBe(true);
          expect(a.x === b.x || a.y === b.y).toBe(true);
          if (c && a.x === b.x && b.x === c.x)
            expect((b.y - a.y) * (c.y - b.y)).toBeGreaterThanOrEqual(0);
          if (c && a.y === b.y && b.y === c.y)
            expect((b.x - a.x) * (c.x - b.x)).toBeGreaterThanOrEqual(0);
        }
      }
    }
});
