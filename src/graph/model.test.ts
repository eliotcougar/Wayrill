import { describe, expect, it } from 'vitest';
import { factoryDefaults as aquiferDefaults } from '../../aquifer/src/graph/defaults';
import { parseGraph as parseAquiferGraph } from '../../aquifer/src/graph/model';
import { createRoutingExample } from './example';
import { parseGraph, serializeGraph, toDocument } from './model';

describe('versioned graph files', () => {
  it('round-trips the graph while removing transient renderer and selection state', () => {
    const graph = createRoutingExample();
    graph.viewport = { x: 42, y: -19, zoom: 0.8 };
    graph.nodes[0].measured = { width: 212, height: 150 };
    graph.edges[0].style = { stroke: 'red' };
    const restored = parseGraph(serializeGraph(graph));
    expect(restored.viewport).toEqual(graph.viewport);
    expect(restored.nodes.some((node) => node.selected)).toBe(false);
    expect(restored.nodes[0].measured).toBeUndefined();
    expect(restored.edges[0].style).toBeUndefined();
    expect(toDocument(restored)).toEqual(toDocument(graph));
  });
  it('rejects incompatible formats and duplicate IDs', () => {
    expect(() => parseGraph(JSON.stringify({ routing: { rules: [] } }))).toThrow(
      /supported Wayrill/,
    );
    const raw = toDocument(createRoutingExample());
    raw.nodes[1].id = raw.nodes[0].id;
    expect(() => parseGraph(JSON.stringify(raw))).toThrow(/duplicate node/);
  });
  it('opens graphs with unsupported node kinds and preserves connections between supported nodes', () => {
    const raw = toDocument(createRoutingExample());
    const document = {
      ...raw,
      mainOutboundId: 'future-outbound',
      nodes: [
        ...raw.nodes.map((node) => ({
          ...node,
          data: { ...node.data, overrides: [] },
        })),
        { id: 'old-capture', data: { kind: 'windivert-inbound' } },
        { id: 'future-outbound', data: { kind: 'future-outbound', settings: ['opaque'] } },
      ],
      edges: [
        ...raw.edges,
        { id: 'old-route', source: 'old-capture', target: 'routes', sourceHandle: 'unknown' },
        { id: 'future-route', source: 'routes', target: 'future-outbound' },
      ],
    };
    for (const [read, defaults] of [
      [parseGraph, raw.defaults],
      [parseAquiferGraph, aquiferDefaults()],
    ] as const) {
      const source = { ...document, defaults };
      const loaded = read(JSON.stringify(source));
      expect(loaded.nodes.map(({ id }) => id)).toEqual(raw.nodes.map(({ id }) => id));
      expect(loaded.edges).toEqual(raw.edges);
      expect(loaded).not.toHaveProperty('mainOutboundId');
      expect(() =>
        read(
          JSON.stringify({
            ...source,
            edges: [...document.edges, { ...raw.edges[0], id: 'broken', target: 'missing' }],
          }),
        ),
      ).toThrow();
    }
  });
});
