import { Position } from '@xyflow/react';
import { AvoidLib, type ConnRef, type Router, type ShapeRef } from 'libavoid-js';
import type { EdgeGeometry } from './edgeGeometry';
import { connectionKinds, type ConnectionKind } from './connectionKinds';

export type Point = { x: number; y: number };
export type NodeBounds = { id: string; x: number; y: number; width: number; height: number };
export type EdgePath = {
  path: string;
  labelX: number;
  labelY: number;
  points: Point[];
  junctions: Point[];
  sharedWires: { path: string; kinds: ConnectionKind[] }[];
  blocked?: boolean;
};
type Rect = { id: string; left: number; right: number; top: number; bottom: number };
const SPACING = 16;
const [PREFERRED_PADDING, ...TIGHTER_PADDINGS] = [16, 8, 0];
const EPSILON = 0.00001;
const distance = (a: Point, b: Point) => Math.abs(a.x - b.x) + Math.abs(a.y - b.y);
const equal = (a: Point, b: Point) => distance(a, b) < EPSILON;
const nodeRect = (node: NodeBounds): Rect => ({
  id: node.id,
  left: node.x,
  right: node.x + node.width,
  top: node.y,
  bottom: node.y + node.height,
});
const clean = (value: number) => Math.round(value * 1e6) / 1e6;

function simplify(points: Point[]): Point[] {
  const result: Point[] = [];
  for (const p of points) {
    if (result.length && equal(result[result.length - 1], p)) continue;
    const a = result.at(-2),
      b = result[result.length - 1];
    if (
      a &&
      ((a.x === b.x && b.x === p.x) || (a.y === b.y && b.y === p.y)) &&
      Math.abs(distance(a, p) - distance(a, b) - distance(b, p)) < EPSILON
    )
      result.pop();
    result.push(p);
  }
  return result;
}

function intersects(a: Point, b: Point, r: Rect) {
  return a.x === b.x
    ? a.x > r.left + EPSILON &&
        a.x < r.right - EPSILON &&
        Math.min(a.y, b.y) < r.bottom - EPSILON &&
        Math.max(a.y, b.y) > r.top + EPSILON
    : a.y > r.top + EPSILON &&
        a.y < r.bottom - EPSILON &&
        Math.min(a.x, b.x) < r.right - EPSILON &&
        Math.max(a.x, b.x) > r.left + EPSILON;
}
const pathClear = (points: Point[], rects: Rect[]) =>
  points.length >= 2 &&
  points.every((p) => Number.isFinite(p.x) && Number.isFinite(p.y)) &&
  points
    .slice(1)
    .every(
      (b, i) =>
        (points[i].x === b.x || points[i].y === b.y) &&
        rects.every((r) => !intersects(points[i], b, r)),
    );

function validRoute(points: Point[], e: EdgeGeometry, rects: Rect[]) {
  if (
    !pathClear(points, rects) ||
    !equal(points[0], { x: e.sourceX, y: e.sourceY }) ||
    !equal(points[points.length - 1], { x: e.targetX, y: e.targetY })
  )
    return false;
  const outward = (a: Point, b: Point, position: Position) =>
    position === Position.Right
      ? b.x > a.x && b.y === a.y
      : position === Position.Left
        ? b.x < a.x && b.y === a.y
        : position === Position.Top
          ? b.y < a.y && b.x === a.x
          : b.y > a.y && b.x === a.x;
  return (
    outward(points[0], points[1], e.sourcePosition) &&
    outward(points[points.length - 1], points[points.length - 2], e.targetPosition)
  );
}

function endpointKey(e: EdgeGeometry, type: 'source' | 'target') {
  return JSON.stringify([
    type,
    e[type] ?? e.id,
    e[`${type}Handle`] ?? '',
    e[`${type}X`],
    e[`${type}Y`],
    e[`${type}Position`],
  ]);
}

type RoutingShape = { rect: Rect; ref: ShapeRef; pins: Map<string, number> };

class OrthogonalRouter {
  private readonly router: Router;
  private readonly shapes = new Map<string, ShapeRef>();
  private readonly connectors = new Map<string, ConnRef>();

  constructor(
    private edges: readonly EdgeGeometry[],
    private nodes: readonly NodeBounds[],
    padding: number,
    merge: boolean,
  ) {
    const { Router, RouterFlag, RoutingParameter, RoutingOption, ConnDirFlag } =
      AvoidLib.getInstance();
    const router = (this.router = new Router(RouterFlag.OrthogonalRouting));
    try {
      router.setRoutingParameter(RoutingParameter.segmentPenalty, 40);
      router.setRoutingParameter(RoutingParameter.idealNudgingDistance, SPACING);
      router.setRoutingParameter(RoutingParameter.shapeBufferDistance, padding);
      router.setRoutingOption(RoutingOption.nudgeSharedPathsWithCommonEndPoint, !merge);
      router.setRoutingOption(RoutingOption.nudgeOrthogonalTouchingColinearSegments, true);
      const directions = {
        [Position.Right]: ConnDirFlag.ConnDirRight,
        [Position.Left]: ConnDirFlag.ConnDirLeft,
        [Position.Top]: ConnDirFlag.ConnDirUp,
        [Position.Bottom]: ConnDirFlag.ConnDirDown,
      };
      const bounds = new Map(nodes.map((n) => [n.id, nodeRect(n)]));
      // Measured handles may protrude from a card. Expand the routing shape to
      // the actual ports without changing the card bounds used for validation.
      for (const e of edges)
        for (const type of ['source', 'target'] as const) {
          const rect = bounds.get(e[type] ?? '');
          if (rect) {
            rect.left = Math.min(rect.left, e[`${type}X`]);
            rect.right = Math.max(rect.right, e[`${type}X`]);
            rect.top = Math.min(rect.top, e[`${type}Y`]);
            rect.bottom = Math.max(rect.bottom, e[`${type}Y`]);
          }
        }

      const addShape = (rect: Rect): RoutingShape => ({
        rect,
        ref: router.addShape({
          x: rect.left,
          y: rect.top,
          width: rect.right - rect.left,
          height: rect.bottom - rect.top,
        }),
        pins: new Map(),
      });
      const shapes = new Map<string, RoutingShape>();
      for (const rect of [...bounds.values()].sort((a, b) => a.id.localeCompare(b.id))) {
        const shape = addShape(rect);
        shapes.set(rect.id, shape);
        this.shapes.set(rect.id, shape.ref);
      }

      const virtualShapes = new Map<string, RoutingShape>();
      const endpoint = (e: EdgeGeometry, type: 'source' | 'target') => {
        const key = endpointKey(e, type);
        const x = e[`${type}X`],
          y = e[`${type}Y`],
          position = e[`${type}Position`];
        let shape = shapes.get(e[type] ?? '') ?? virtualShapes.get(key);
        if (!shape) {
          // Direction-constrained pins also support endpoints without a measured card.
          const left = position === Position.Right ? x - 1 : x;
          const top = position === Position.Bottom ? y - 1 : y;
          shape = addShape({ id: key, left, right: left + 1, top, bottom: top + 1 });
          virtualShapes.set(key, shape);
        }

        let pin = shape.pins.get(key);
        if (pin === undefined) {
          pin = shape.pins.size + 1;
          shape.pins.set(key, pin);
          shape.ref
            .addPin({
              classId: pin,
              x: x - shape.rect.left,
              y: y - shape.rect.top,
              proportional: false,
              directions: directions[position],
            })
            .setExclusive(false);
        }
        return { shape: shape.ref, pin };
      };

      for (const e of edges) {
        const connector = router.addConnector(endpoint(e, 'source'), endpoint(e, 'target'));
        this.connectors.set(e.id, connector);
      }
    } catch (error) {
      router.delete();
      throw error;
    }
  }

  /** Reuse native geometry only when every port translates with its card. */
  move(edges: readonly EdgeGeometry[], nodes: readonly NodeBounds[]): boolean {
    if (edges.length !== this.edges.length || nodes.length !== this.nodes.length) return false;
    const moves = new Map<string, Point>();
    for (const [i, node] of nodes.entries()) {
      const old = this.nodes[i];
      if (node.id !== old.id || node.width !== old.width || node.height !== old.height)
        return false;
      if (node.x !== old.x || node.y !== old.y)
        moves.set(node.id, { x: node.x - old.x, y: node.y - old.y });
    }
    for (const [i, edge] of edges.entries()) {
      const old = this.edges[i];
      if (edge.id !== old.id) return false;
      for (const type of ['source', 'target'] as const) {
        if (
          edge[type] !== old[type] ||
          edge[`${type}Handle`] !== old[`${type}Handle`] ||
          edge[`${type}Position`] !== old[`${type}Position`]
        )
          return false;
        const move = moves.get(edge[type] ?? '');
        if (
          !equal(
            { x: edge[`${type}X`], y: edge[`${type}Y`] },
            { x: old[`${type}X`] + (move?.x ?? 0), y: old[`${type}Y`] + (move?.y ?? 0) },
          )
        )
          return false;
      }
    }

    for (const [id, move] of moves) this.router.moveShape(this.shapes.get(id)!, move.x, move.y);
    this.nodes = nodes;
    this.edges = edges;
    return true;
  }

  layout() {
    this.router.processTransaction();
    const routes = new Map<string, Point[]>();
    // The nudger can move neighboring lanes even when their route search did not run.
    for (const [id, connector] of this.connectors) {
      const points = connector.hasValidRoute() ? connector.displayRoute() : [];
      if (points.length > 4096) throw new Error('Invalid route vertex count.');
      routes.set(id, simplify(points));
    }
    return normalizeRoutes(routes, this.edges);
  }

  dispose() {
    this.router.delete();
  }
}

function solve(
  edges: readonly EdgeGeometry[],
  nodes: readonly NodeBounds[],
  padding: number,
  merge: boolean,
) {
  const router = new OrthogonalRouter(edges, nodes, padding, merge);
  try {
    return router.layout();
  } finally {
    router.dispose();
  }
}

// The constraint solver uses epsilon offsets for coincident segments. Collapse
// only numerical noise globally; measured port coordinates remain exact.
function normalizeRoutes(routes: Map<string, Point[]>, edges: readonly EdgeGeometry[]) {
  for (const axis of ['x', 'y'] as const) {
    const ports = [
      ...new Set(
        edges.flatMap((e) => (axis === 'x' ? [e.sourceX, e.targetX] : [e.sourceY, e.targetY])),
      ),
    ];
    const values = [
      ...new Set([...routes.values()].flatMap((points) => points.map((p) => p[axis]))),
    ].sort((a, b) => a - b);
    const normalized = new Map<number, number>();
    let previous = -Infinity;
    for (const value of values) {
      const port = ports.includes(value) ? value : ports.find((p) => Math.abs(p - value) < EPSILON);
      const result = port ?? (Math.abs(previous - value) < EPSILON ? previous : clean(value));
      normalized.set(value, result);
      previous = result;
    }
    for (const points of routes.values())
      for (const p of points) p[axis] = normalized.get(p[axis])!;
  }
  for (const [id, points] of routes) routes.set(id, simplify(points));
  return routes;
}

// Walk backwards from a common input. Only a contiguous common suffix is a
// legitimate wire merge; an overlap followed by divergence is never a merge.
function sharedTail(a: Point[], b: Point[]): Point[] {
  let i = a.length - 1,
    j = b.length - 1;
  if (i < 1 || j < 1 || !equal(a[i], b[j])) return [];
  let p = a[i];
  const tail = [p];
  while (i > 0 && j > 0) {
    const u = a[i - 1],
      v = b[j - 1];
    const dx = Math.sign(u.x - p.x),
      dy = Math.sign(u.y - p.y);
    if (dx !== Math.sign(v.x - p.x) || dy !== Math.sign(v.y - p.y)) break;
    const length = Math.min(distance(p, u), distance(p, v));
    p = { x: clean(p.x + dx * length), y: clean(p.y + dy * length) };
    tail.push(p);
    if (equal(p, u)) i--;
    if (equal(p, v)) j--;
  }
  return simplify(tail.reverse());
}

// Resolve only the hovered wire. Reuse the router's merge definition, even
// when a common suffix bends or additional branches join farther along it.
export function wireSections(
  id: string,
  edges: readonly Pick<EdgeGeometry, 'id' | 'target' | 'targetHandle'>[],
  paths: ReadonlyMap<string, EdgePath>,
) {
  const wire = paths.get(id);
  const edge = edges.find((e) => e.id === id);
  if (!edge || !wire || wire.blocked) return;
  const siblings = [{ id, points: wire.points }];
  for (const other of edges) {
    if (
      other.id === id ||
      other.target !== edge.target ||
      (other.targetHandle ?? '') !== (edge.targetHandle ?? '')
    )
      continue;
    const route = paths.get(other.id);
    if (route && !route.blocked && sharedTail(wire.points, route.points).length >= 2)
      siblings.push({ id: other.id, points: route.points });
  }
  if (siblings.length === 1) return;

  // The transparent hit area of a joining edge can cover the trunk just
  // before its junction. Prefer the nearest stroke, keeping the event
  // target on a tie. Rebuild the join list only when that stroke changes.
  let anchor: Point[] | undefined;
  let joins: { id: string; length: number }[] = [];
  let section: string[] = [];
  return (point: Point) => {
    let closest = wire.points;
    let hit = project(closest, point);
    for (let i = 1; i < siblings.length && hit.offset > EPSILON; i++) {
      const candidate = project(siblings[i].points, point);
      if (candidate.offset < hit.offset) {
        hit = candidate;
        closest = siblings[i].points;
      }
    }
    if (closest !== anchor) {
      anchor = closest;
      joins = siblings
        .map(({ id, points }) => {
          if (points === closest) return { id, length: Infinity };
          const tail = sharedTail(closest, points);
          let length = 0;
          for (let i = 1; i < tail.length; i++) length += distance(tail[i - 1], tail[i]);
          return { id, length };
        })
        .sort((a, b) => b.length - a.length);
      section = [];
    }
    let count = 1;
    while (count < joins.length && joins[count].length + EPSILON >= hit.remaining) count++;
    if (section.length !== count) section = joins.slice(0, count).map((j) => j.id);
    return section;
  };
}

function project(points: Point[], point: Point) {
  let length = 0,
    nearest = Infinity,
    remaining = 0;
  for (let i = points.length - 1; i > 0; i--) {
    const a = points[i],
      b = points[i - 1];
    const x = Math.max(Math.min(a.x, b.x), Math.min(point.x, Math.max(a.x, b.x)));
    const y = Math.max(Math.min(a.y, b.y), Math.min(point.y, Math.max(a.y, b.y)));
    const offset = (point.x - x) ** 2 + (point.y - y) ** 2;
    if (offset < nearest) {
      nearest = offset;
      remaining = length + distance(a, { x, y });
    }
    length += distance(a, b);
  }
  return { offset: nearest, remaining };
}

function overlap(a: Point, b: Point, c: Point, d: Point) {
  if (a.x === b.x && c.x === d.x && a.x === c.x)
    return (
      Math.min(Math.max(a.y, b.y), Math.max(c.y, d.y)) -
        Math.max(Math.min(a.y, b.y), Math.min(c.y, d.y)) >
      EPSILON
    );
  if (a.y === b.y && c.y === d.y && a.y === c.y)
    return (
      Math.min(Math.max(a.x, b.x), Math.max(c.x, d.x)) -
        Math.max(Math.min(a.x, b.x), Math.min(c.x, d.x)) >
      EPSILON
    );
  return false;
}
function sameTarget(a: EdgeGeometry, b: EdgeGeometry) {
  return (
    !!a.target &&
    a.target === b.target &&
    (a.targetHandle ?? '') === (b.targetHandle ?? '') &&
    a.targetX === b.targetX &&
    a.targetY === b.targetY &&
    a.targetPosition === b.targetPosition
  );
}
function conflictingRoutes(edges: readonly EdgeGeometry[], routes: Map<string, Point[]>) {
  const invalid = new Set<string>();
  for (let i = 0; i < edges.length; i++)
    for (let j = i + 1; j < edges.length; j++) {
      const a = routes.get(edges[i].id) ?? [],
        b = routes.get(edges[j].id) ?? [];
      const tail = sameTarget(edges[i], edges[j]) ? sharedTail(a, b) : [];
      for (let u = 1; u < a.length; u++)
        for (let v = 1; v < b.length; v++)
          if (overlap(a[u - 1], a[u], b[v - 1], b[v])) {
            const from =
              a[u - 1].x === a[u].x
                ? {
                    x: a[u].x,
                    y: Math.max(Math.min(a[u - 1].y, a[u].y), Math.min(b[v - 1].y, b[v].y)),
                  }
                : {
                    x: Math.max(Math.min(a[u - 1].x, a[u].x), Math.min(b[v - 1].x, b[v].x)),
                    y: a[u].y,
                  };
            const to =
              a[u - 1].x === a[u].x
                ? {
                    x: a[u].x,
                    y: Math.min(Math.max(a[u - 1].y, a[u].y), Math.max(b[v - 1].y, b[v].y)),
                  }
                : {
                    x: Math.min(Math.max(a[u - 1].x, a[u].x), Math.max(b[v - 1].x, b[v].x)),
                    y: a[u].y,
                  };
            if (
              !tail
                .slice(1)
                .some(
                  (p, k) =>
                    Math.abs(
                      distance(tail[k], from) +
                        distance(from, to) +
                        distance(to, p) -
                        distance(tail[k], p),
                    ) < EPSILON ||
                    Math.abs(
                      distance(tail[k], to) +
                        distance(to, from) +
                        distance(from, p) -
                        distance(tail[k], p),
                    ) < EPSILON,
                )
            ) {
              invalid.add(edges[i].id);
              invalid.add(edges[j].id);
            }
          }
    }
  return invalid;
}
function midpoint(points: Point[]) {
  const lengths = points.slice(1).map((p, i) => distance(points[i], p));
  let remaining = lengths.reduce((sum, n) => sum + n, 0) / 2;
  for (let i = 0; i < lengths.length; i++) {
    if (remaining <= lengths[i]) {
      const a = points[i],
        b = points[i + 1];
      return {
        x: a.x + Math.sign(b.x - a.x) * remaining,
        y: a.y + Math.sign(b.y - a.y) * remaining,
      };
    }
    remaining -= lengths[i];
  }
  return points[0];
}

// Different roles can enter one compatible input. Paint their common suffix as
// a striped bundle instead of allowing the last SVG stroke to hide other roles.
function bundleSharedWires(edges: readonly EdgeGeometry[], paths: Map<string, EdgePath>) {
  type Run = { start: number; end: number; kinds: ConnectionKind[]; owner: string };
  const lines = new Map<string, { vertical: boolean; coordinate: number; runs: Run[] }>();
  for (let i = 0; i < edges.length; i++)
    for (let j = i + 1; j < edges.length; j++) {
      const e = edges[i],
        f = edges[j],
        a = paths.get(e.id)!,
        b = paths.get(f.id)!;
      if (!e.kind || !f.kind || e.kind === f.kind || a.blocked || b.blocked || !sameTarget(e, f))
        continue;
      const tail = sharedTail(a.points, b.points);
      for (let k = 1; k < tail.length; k++) {
        const p = tail[k - 1],
          q = tail[k],
          vertical = p.x === q.x,
          coordinate = vertical ? p.x : p.y;
        const key = JSON.stringify([endpointKey(e, 'target'), vertical, coordinate]);
        let line = lines.get(key);
        if (!line) {
          line = { vertical, coordinate, runs: [] };
          lines.set(key, line);
        }
        line.runs.push({
          start: vertical ? Math.min(p.y, q.y) : Math.min(p.x, q.x),
          end: vertical ? Math.max(p.y, q.y) : Math.max(p.x, q.x),
          kinds: [e.kind, f.kind],
          // Edges render in ID order. The final participant paints the bundle
          // after every solid base stroke that shares this suffix.
          owner: f.id,
        });
      }
    }
  for (const { vertical, coordinate, runs } of lines.values()) {
    const cuts = [...new Set(runs.flatMap((r) => [r.start, r.end]))].sort((a, b) => a - b);
    for (let i = 1; i < cuts.length; i++) {
      const start = cuts[i - 1],
        end = cuts[i],
        mid = (start + end) / 2;
      const covers = runs
        .filter((r) => r.start <= mid && r.end >= mid)
        .sort((a, b) => b.owner.localeCompare(a.owner));
      if (!covers.length) continue;
      const kinds = connectionKinds.filter((kind) => covers.some((r) => r.kinds.includes(kind)));
      const p = vertical ? { x: coordinate, y: start } : { x: start, y: coordinate },
        q = vertical ? { x: coordinate, y: end } : { x: end, y: coordinate };
      paths.get(covers[0].owner)!.sharedWires.push({ path: `M${p.x} ${p.y}L${q.x} ${q.y}`, kinds });
    }
  }
}
function placeLabels(edges: readonly EdgeGeometry[], paths: Map<string, EdgePath>, rects: Rect[]) {
  const placed: { x: number; y: number; width: number }[] = [];
  for (const e of edges) {
    const path = paths.get(e.id);
    if (!path || path.blocked || !e.label) continue;
    const width = Math.max(28, e.label.length * 8 + 14);
    const preferred = { x: path.labelX, y: path.labelY };
    const candidates = path.points
      .slice(1)
      .flatMap((b, i) => {
        const a = path.points[i],
          vertical = a.x === b.x;
        const margin = vertical ? 12 : width / 2 + 6;
        const low = Math.min(vertical ? a.y : a.x, vertical ? b.y : b.x) + margin;
        const high = Math.max(vertical ? a.y : a.x, vertical ? b.y : b.x) - margin;
        if (low > high) return [];
        const center = Math.max(low, Math.min(high, vertical ? preferred.y : preferred.x));
        return [0, -28, 28, -56, 56].map((shift) => {
          const value = Math.max(low, Math.min(high, center + shift));
          return vertical ? { x: a.x, y: value } : { x: value, y: a.y };
        });
      })
      .sort((a, b) => distance(a, preferred) - distance(b, preferred));
    let best = candidates[0] ?? preferred,
      bestScore = Infinity;
    for (const p of candidates) {
      const nodeCollisions = rects.filter(
        (r) =>
          p.x + width / 2 + 4 > r.left &&
          p.x - width / 2 - 4 < r.right &&
          p.y + 14 > r.top &&
          p.y - 14 < r.bottom,
      ).length;
      const labelCollisions = placed.filter(
        (other) =>
          Math.abs(p.x - other.x) < (width + other.width) / 2 + 6 && Math.abs(p.y - other.y) < 28,
      ).length;
      const score = nodeCollisions * 1000 + labelCollisions;
      if (score < bestScore) {
        best = p;
        bestScore = score;
      }
      if (score === 0) break;
    }
    paths.set(e.id, { ...path, labelX: best.x, labelY: best.y });
    placed.push({ ...best, width });
  }
}

/** Derived schematic geometry; never serialized or used by the Xray compiler. */
export class EdgePathRouter {
  private preferred?: OrthogonalRouter;

  route(
    edges: readonly EdgeGeometry[],
    nodes: readonly NodeBounds[],
  ): ReadonlyMap<string, EdgePath> {
    const ordered = edges
      .filter((e) => [e.sourceX, e.sourceY, e.targetX, e.targetY].every(Number.isFinite))
      .sort((a, b) => a.id.localeCompare(b.id));
    if (!ordered.length) {
      this.dispose();
      return new Map();
    }

    const rects = nodes.map(nodeRect);
    const check = (routes: Map<string, Point[]>) => validateLayout(ordered, routes, rects);
    if (this.preferred?.move(ordered, nodes)) {
      const layout = check(this.preferred.layout());
      if (!layout.blocked.size) return renderRoutes(ordered, layout, rects);
    }

    // A cold solve clears history after structural edits or if the incremental
    // transaction cannot satisfy Wayrill's obstacle and shared-wire rules.
    this.dispose();
    this.preferred = new OrthogonalRouter(ordered, nodes, PREFERRED_PADDING, true);
    let layout = check(this.preferred.layout());
    if (!layout.blocked.size) return renderRoutes(ordered, layout, rects);
    this.dispose();

    let best = layout;
    const retry = (padding: number, merge: boolean) => {
      const candidate = check(solve(ordered, nodes, padding, merge));
      if (candidate.blocked.size <= best.blocked.size) best = candidate;
      return candidate;
    };
    if (layout.overlaps) layout = retry(PREFERRED_PADDING, false);
    for (const padding of TIGHTER_PADDINGS) {
      if (!layout.blocked.size) break;
      layout = retry(padding, true);
      if (layout.overlaps) layout = retry(padding, false);
    }
    return renderRoutes(ordered, best, rects);
  }

  dispose() {
    this.preferred?.dispose();
    this.preferred = undefined;
  }
}

function validateLayout(
  edges: readonly EdgeGeometry[],
  routes: Map<string, Point[]>,
  rects: Rect[],
) {
  const blocked = conflictingRoutes(edges, routes);
  const overlaps = blocked.size > 0;
  for (const edge of edges)
    if (!blocked.has(edge.id) && !validRoute(routes.get(edge.id) ?? [], edge, rects))
      blocked.add(edge.id);
  return { routes, blocked, overlaps };
}

export function routeEdgePaths(
  edges: readonly EdgeGeometry[],
  nodes: readonly NodeBounds[],
): ReadonlyMap<string, EdgePath> {
  const router = new EdgePathRouter();
  try {
    return router.route(edges, nodes);
  } finally {
    router.dispose();
  }
}

function renderRoutes(
  ordered: readonly EdgeGeometry[],
  { routes, blocked }: ReturnType<typeof validateLayout>,
  rects: Rect[],
) {
  const paths = new Map<string, EdgePath>();
  for (const e of ordered) {
    const points = routes.get(e.id) ?? [],
      clear = !blocked.has(e.id);
    const center = points.length ? midpoint(points) : { x: e.sourceX, y: e.sourceY };
    paths.set(e.id, {
      path: clear ? points.map((p, i) => `${i ? 'L' : 'M'}${p.x} ${p.y}`).join('') : '',
      points,
      labelX: center.x,
      labelY: center.y,
      junctions: [],
      sharedWires: [],
      ...(!clear ? { blocked: true } : {}),
    });
  }
  const junctions = new Set<string>();
  for (let i = 0; i < ordered.length; i++)
    for (let j = i + 1; j < ordered.length; j++) {
      const a = paths.get(ordered[i].id)!,
        b = paths.get(ordered[j].id)!;
      if (a.blocked || b.blocked || !sameTarget(ordered[i], ordered[j])) continue;
      const tail = sharedTail(a.points, b.points),
        p = tail[0];
      if (tail.length < 2 || equal(p, a.points[0]) || equal(p, b.points[0])) continue;
      const key = `${p.x}:${p.y}`;
      if (junctions.has(key)) continue;
      junctions.add(key);
      a.junctions.push(p);
    }
  placeLabels(ordered, paths, rects);
  bundleSharedWires(ordered, paths);
  return paths;
}
