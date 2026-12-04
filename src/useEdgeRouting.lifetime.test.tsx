// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Position, type InternalNode } from '@xyflow/react';
import useEdgeRouting from './useEdgeRouting';
import type { RoutingGeometry } from './graph/edgeRoutingClient';
import type { EdgePath } from './graph/edgePaths';
let store: {
  edges: { id: string; source: string; target: string }[];
  nodeLookup: Map<string, InternalNode>;
};
const jobs = vi.hoisted(
  () =>
    [] as {
      geometry: RoutingGeometry;
      complete: (paths: ReadonlyMap<string, EdgePath>, error: string) => void;
    }[],
);
const disposeRouting = vi.hoisted(() => vi.fn());
vi.mock('@xyflow/react', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@xyflow/react')>()),
  useEdgesStore: (select: (s: Pick<typeof store, 'edges'>) => unknown) => select(store),
  useNodesStore: (select: (s: Pick<typeof store, 'nodeLookup'>) => unknown) => select(store),
}));
vi.mock('@wayrill/ui/schematic/edgeRoutingClient', () => ({
  EdgeRoutingClient: class {
    request(
      geometry: RoutingGeometry,
      complete: (paths: ReadonlyMap<string, EdgePath>, error: string) => void,
    ) {
      jobs.push({ geometry, complete });
    }
    dispose = disposeRouting;
  },
}));
let root: Root, host: HTMLDivElement, current: ReturnType<typeof useEdgeRouting>, frames: number[];
let logicalProcessors: ReturnType<typeof vi.fn<() => number>>;
function Harness({ tick }: { tick: number }) {
  current = useEdgeRouting();
  frames.push(current.paths.size);
  return <span>{tick}</span>;
}
function node(id: string, x: number): InternalNode {
  const n = { id, position: { x, y: 0 }, data: {} };
  return {
    ...n,
    measured: { width: 200, height: 150 },
    internals: {
      positionAbsolute: { x, y: 0 },
      z: 0,
      isParent: false,
      userNode: n,
      handleBounds: {
        source: [
          {
            id: 'data',
            type: 'source',
            nodeId: id,
            position: Position.Right,
            x: 194,
            y: 30,
            width: 12,
            height: 12,
          },
        ],
        target: [
          {
            id: 'in',
            type: 'target',
            nodeId: id,
            position: Position.Left,
            x: -6,
            y: 30,
            width: 12,
            height: 12,
          },
        ],
      },
    },
  };
}
beforeEach(() => {
  (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  logicalProcessors = vi.fn(() => 2);
  vi.spyOn(window.navigator, 'hardwareConcurrency', 'get').mockImplementation(logicalProcessors);
  host = document.createElement('div');
  document.body.append(host);
  root = createRoot(host);
  frames = [];
  jobs.length = 0;
  disposeRouting.mockClear();
  store = {
    edges: [{ id: 'wire', source: 'a', target: 'b' }],
    nodeLookup: new Map([
      ['a', node('a', 0)],
      ['b', node('b', 500)],
    ]),
  };
});
afterEach(async () => {
  await act(() => root.unmount());
  host.remove();
  vi.restoreAllMocks();
});
function finish(index: number, blocked = false) {
  const e = jobs[index].geometry.edges[0];
  const p: EdgePath = {
    path: blocked ? '' : 'ready',
    points: [
      { x: e.sourceX, y: e.sourceY },
      { x: 350, y: e.sourceY },
      { x: 350, y: e.targetY },
      { x: e.targetX, y: e.targetY },
    ],
    labelX: 350,
    labelY: e.sourceY,
    junctions: [],
    sharedWires: [],
    ...(blocked ? { blocked: true } : {}),
  };
  jobs[index].complete(new Map([['wire', p]]), '');
}
it('moves visible endpoints during a drag and sends only the final geometry to the worker', async () => {
  await act(() => root.render(<Harness tick={0} />));
  await act(() => finish(0));
  const mark = frames.length;
  const moving = store.nodeLookup.get('a')!;
  moving.dragging = true;
  moving.internals.positionAbsolute.x = 16;
  await act(() => root.render(<Harness tick={1} />));
  expect(current.pending).toBe(true);
  expect(current.paths.get('wire')!.points[0].x).toBe(222);
  moving.internals.positionAbsolute.x = 32;
  await act(() => root.render(<Harness tick={2} />));
  expect(jobs).toHaveLength(1);
  expect(current.pending).toBe(true);
  expect(current.paths.get('wire')!.points[0].x).toBe(238);
  moving.dragging = false;
  await act(() => root.render(<Harness tick={3} />));
  expect(jobs).toHaveLength(2);
  expect(jobs[1].geometry.edges[0].sourceX).toBe(238);
  await act(() => finish(1));
  expect(current.pending).toBe(false);
  expect(current.paths.get('wire')!.path).toBe('ready');
  expect(frames.slice(mark).every((n) => n === 1)).toBe(true);
});

it('on four logical processors routes while dragging and confirms a blocked path only at release', async () => {
  logicalProcessors.mockReturnValue(4);
  await act(() => root.render(<Harness tick={0} />));
  await act(() => finish(0));

  const moving = store.nodeLookup.get('a')!;
  moving.dragging = true;
  moving.internals.positionAbsolute.x = 16;
  await act(() => root.render(<Harness tick={1} />));
  expect(jobs).toHaveLength(2);
  expect(jobs[1].geometry.edges[0].sourceX).toBe(222);
  await act(() => finish(1));
  expect(current.paths.get('wire')?.path).toBe('ready');
  expect(current.pending).toBe(false);

  moving.internals.positionAbsolute.x = 32;
  await act(() => root.render(<Harness tick={2} />));
  expect(jobs).toHaveLength(3);
  // An unrelated obstacle can block a route without moving either of its ends.
  // Keep the usable stroke and remove the previous merge decorations.
  const decorated = {
    ...current.paths.get('wire')!,
    junctions: [{ x: 350, y: 36 }],
    sharedWires: [{ path: 'M350 36L494 36', kinds: ['traffic' as const] }],
  };
  await act(() => jobs[2].complete(new Map([['wire', decorated]]), ''));
  expect(current.paths.get('wire')?.sharedWires).toHaveLength(1);
  const obstacle = node('obstacle', 320);
  obstacle.dragging = true;
  store.nodeLookup.set('obstacle', obstacle);
  await act(() => root.render(<Harness tick={3} />));
  expect(jobs).toHaveLength(4);
  await act(() => finish(3, true));
  expect(current.blocked).toBe(false);
  expect(current.paths.get('wire')?.blocked).not.toBe(true);
  expect(current.paths.get('wire')?.points[0].x).toBe(238);
  expect(current.paths.get('wire')?.junctions).toEqual([]);
  expect(current.paths.get('wire')?.sharedWires).toEqual([]);

  moving.dragging = false;
  obstacle.dragging = false;
  await act(() => root.render(<Harness tick={4} />));
  expect(jobs).toHaveLength(5);
  expect(jobs[4].geometry.edges[0].sourceX).toBe(238);
  await act(() => finish(4, true));
  expect(current.blocked).toBe(true);
  expect(current.paths.get('wire')?.blocked).toBe(true);
  expect(current.pending).toBe(false);
});
it('discards stale failures and removed links while preserving explicit current failures and retry', async () => {
  await act(() => root.render(<Harness tick={0} />));
  await act(() => finish(0));
  store.nodeLookup.get('a')!.internals.positionAbsolute.x = 16;
  await act(() => root.render(<Harness tick={1} />));
  await act(() => jobs[0].complete(new Map(), 'old failure'));
  expect(current.error).toBe('');
  expect(current.paths.size).toBe(1);
  await act(() => jobs[1].complete(new Map(), 'current failure'));
  expect(current.error).toBe('current failure');
  expect(current.pending).toBe(false);
  await act(() => current.retry());
  expect(jobs).toHaveLength(3);
  await act(() => finish(2));
  expect(current.error).toBe('');
  store.edges = [];
  await act(() => root.render(<Harness tick={2} />));
  expect(current.paths.size).toBe(0);
  expect(current.pending).toBe(false);
  expect(jobs).toHaveLength(3);
});

it('does not revive a removed route when a new connection reuses its ID', async () => {
  await act(() => root.render(<Harness tick={0} />));
  await act(() => finish(0));
  store.nodeLookup.get('a')!.internals.positionAbsolute.x = 16;
  await act(() => root.render(<Harness tick={1} />));

  store.edges = [];
  await act(() => root.render(<Harness tick={2} />));
  expect(disposeRouting).toHaveBeenCalled();
  await act(() => finish(1));
  expect(current.paths.size).toBe(0);

  store.nodeLookup.set('c', node('c', 750));
  store.edges = [{ id: 'wire', source: 'a', target: 'c' }];
  await act(() => root.render(<Harness tick={3} />));
  expect(current.paths.size).toBe(0);
  expect(current.pending).toBe(true);
  await act(() => finish(2));
  expect(current.paths.get('wire')?.points.at(-1)).toEqual({ x: 744, y: 36 });
  expect(current.pending).toBe(false);
});
