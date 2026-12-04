import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { previewEdgePaths } from './edgeRoutePreview';
import type { RoutingGeometry } from './edgeRoutingClient';
import { EdgeRoutingClient } from './edgeRoutingClient';
import {
  Position,
  useEdgesStore,
  useEqualSelector,
  useNodesStore,
  type EdgesStore,
  type InternalNode,
  type NodesStore,
} from '@xyflow/react';
import type { EdgeGeometry } from './edgeGeometry';
import { type EdgePath, type NodeBounds } from './edgePaths';
import { connectionTypes, type ConnectionKind } from './connectionKinds';

function endpoint(node: InternalNode | undefined, type: 'source' | 'target', id?: string | null) {
  if (!node || node.hidden) return;
  const handles = node.internals.handleBounds?.[type];
  const handle = id ? handles?.find((h) => h.id === id) : handles?.[0];
  if (!handle) return;
  const { position, width, height } = handle;
  return {
    position,
    x:
      node.internals.positionAbsolute.x +
      handle.x +
      (position === Position.Right ? width : position === Position.Left ? 0 : width / 2),
    y:
      node.internals.positionAbsolute.y +
      handle.y +
      (position === Position.Bottom ? height : position === Position.Top ? 0 : height / 2),
  };
}

type RoutingStore = Pick<EdgesStore, 'edges'> & Pick<NodesStore, 'nodeLookup'>;

function edgeGeometry(state: RoutingStore): EdgeGeometry[] {
  const geometry: EdgeGeometry[] = [];
  for (const edge of state.edges) {
    if (edge.hidden) continue;
    const source = endpoint(state.nodeLookup.get(edge.source), 'source', edge.sourceHandle);
    const target = endpoint(state.nodeLookup.get(edge.target), 'target', edge.targetHandle);
    if (source && target) {
      geometry.push({
        id: edge.id,
        source: edge.source,
        target: edge.target,
        sourceHandle: edge.sourceHandle,
        targetHandle: edge.targetHandle,
        sourceX: source.x,
        sourceY: source.y,
        targetX: target.x,
        targetY: target.y,
        sourcePosition: source.position,
        targetPosition: target.position,
        ...(typeof edge.label === 'string' ? { label: edge.label } : {}),
        ...(typeof edge.data?.connectionKind === 'string' &&
        Object.hasOwn(connectionTypes, edge.data.connectionKind)
          ? { kind: edge.data.connectionKind as ConnectionKind }
          : {}),
      });
    }
  }
  return geometry;
}

function routingGeometry(state: RoutingStore) {
  const edges = edgeGeometry(state);
  const nodes: NodeBounds[] = [];
  if (!edges.length) return { edges, nodes, dragging: false };
  let dragging = false;
  for (const node of state.nodeLookup.values()) {
    if (node.dragging) dragging = true;
    const { width, height } = node.measured;
    const { x, y } = node.internals.positionAbsolute;
    if (
      !node.hidden &&
      width &&
      height &&
      width > 0 &&
      height > 0 &&
      [x, y, width, height].every(Number.isFinite)
    ) {
      nodes.push({ id: node.id, x, y, width, height });
    }
  }
  return { edges, nodes, dragging };
}

const sameGeometry = (
  a: ReturnType<typeof routingGeometry>,
  b: ReturnType<typeof routingGeometry>,
) =>
  a.dragging === b.dragging &&
  a.edges.length === b.edges.length &&
  a.nodes.length === b.nodes.length &&
  a.edges.every(
    (e, index) =>
      e.id === b.edges[index].id &&
      e.source === b.edges[index].source &&
      e.target === b.edges[index].target &&
      e.sourceHandle === b.edges[index].sourceHandle &&
      e.targetHandle === b.edges[index].targetHandle &&
      e.sourceX === b.edges[index].sourceX &&
      e.sourceY === b.edges[index].sourceY &&
      e.targetX === b.edges[index].targetX &&
      e.targetY === b.edges[index].targetY &&
      e.sourcePosition === b.edges[index].sourcePosition &&
      e.targetPosition === b.edges[index].targetPosition &&
      e.label === b.edges[index].label &&
      e.kind === b.edges[index].kind,
  ) &&
  a.nodes.every(
    (n, i) =>
      n.id === b.nodes[i].id &&
      n.x === b.nodes[i].x &&
      n.y === b.nodes[i].y &&
      n.width === b.nodes[i].width &&
      n.height === b.nodes[i].height,
  );

export default function useEdgeRouting() {
  const edges = useEdgesStore((state) => state.edges);
  const geometry = useNodesStore(
    useEqualSelector(
      ({ nodeLookup }: NodesStore) => routingGeometry({ edges, nodeLookup }),
      sameGeometry,
    ),
  );
  const [liveDragRouting] = useState(
    () => typeof navigator !== 'undefined' && navigator.hardwareConcurrency >= 4,
  );
  const client = useRef<EdgeRoutingClient | null>(null);
  const [retry, setRetry] = useState(0);
  const retryLayout = useCallback(() => setRetry((current) => current + 1), []);
  const alive = useRef(false);
  const latestGeometry = useRef(geometry);
  latestGeometry.current = geometry;
  const [state, setState] = useState<{
    paths: ReadonlyMap<string, EdgePath>;
    geometry: RoutingGeometry | null;
    attempt: number;
    error: string;
  }>({ paths: new Map(), geometry: null, attempt: -1, error: '' });
  useEffect(() => {
    const router = new EdgeRoutingClient();
    alive.current = true;
    client.current = router;
    return () => {
      alive.current = false;
      client.current = null;
      router.dispose();
    };
  }, []);
  useEffect(() => {
    if (!geometry.edges.length) {
      client.current?.dispose();
      setState({ paths: new Map(), geometry, attempt: retry, error: '' });
      return;
    }
    // On smaller machines, project the last layout until the drag settles.
    // Otherwise the worker keeps only the newest geometry while it solves.
    if (geometry.dragging && !liveDragRouting) return;
    client.current?.request(geometry, (paths, error) => {
      if (
        !alive.current ||
        !latestGeometry.current.edges.length ||
        (error && geometry !== latestGeometry.current)
      )
        return;
      // Completed drag frames can supply useful lanes, without ever clearing
      // visible links between worker transactions. Live endpoints are projected below.
      setState((previous) => {
        if (geometry === latestGeometry.current && !geometry.dragging)
          return { paths, geometry, attempt: retry, error };

        const provisional = { paths, geometry, attempt: retry, error: '' };
        const unresolved = geometry.edges.filter(({ id }) => {
          const route = paths.get(id);
          return !route || route.blocked;
        });
        if (!unresolved.length) return provisional;

        // Preserve the stroke of a blocked provisional route while the graph is
        // moving. Its old merges may no longer describe the other routes.
        const carried = previewEdgePaths(previous.paths, previous.geometry, geometry);
        const visible = new Map(paths);
        for (const { id } of unresolved) {
          const route = carried.get(id);
          if (route && !route.blocked)
            visible.set(id, { ...route, junctions: [], sharedWires: [] });
          else visible.delete(id);
        }
        return { ...provisional, paths: visible };
      });
    });
  }, [geometry, liveDragRouting, retry]);
  const paths = useMemo(
    () => previewEdgePaths(state.paths, state.geometry, geometry),
    [state.paths, state.geometry, geometry],
  );
  const pending = state.geometry !== geometry || state.attempt !== retry;
  return {
    paths,
    blocked: !pending && [...paths.values()].some((route) => route.blocked),
    pending: pending && geometry.edges.length > 0,
    error: pending ? '' : state.error,
    retry: retryLayout,
  };
}
