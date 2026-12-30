import type { GlowMode } from '../trafficDisplay';
import { sourceConnectionKind } from './connectionTypes';
import { isDisabledInbound, isGraphInbound } from './inboundState';
import { getOutputPorts } from './catalog';
import type { TrafficEndpoint } from '../traffic';
import { jsonArray, jsonRecord } from './xrayJson';
import type { GraphState } from './types';
import type { RuntimeCompilation } from './runtime';

export const GRAPH_ACTIVITY_KEY = 'wayrill.appearance.trafficGlow';

type PayloadRate = { uploadPerSecond: number; downloadPerSecond: number };
export type ActivitySnapshot = {
  instanceId: string;
  generation: number | null;
  revision: number | null;
  state: 'collecting' | 'stopped';
  /** Routing matches in the last two seconds, grouped by compiled rule index. */
  rules: { index: number; matches: number }[];
  /** Sparse measured bytes/s. Missing telemetry is distinct from idle. */
  rates?: ({ index: number } & PayloadRate)[] | null;
  resolvers?: { id: string; attempts: number }[];
};
type ActivityPath = { edges: string[]; ports: string[] };
export type ActivityPlan = {
  rules: Map<number, ActivityPath>;
  resolvers: Map<string, ActivityPath>;
  inlets: Map<string, string>;
  trafficEdges: Set<string>;
};
export type GraphActivity = {
  edges: ReadonlyMap<string, number>;
  ports: ReadonlyMap<string, number>;
  rates?: ReadonlyMap<string, PayloadRate>;
  trafficEdges?: ReadonlySet<string>;
};
export const noGraphActivity: GraphActivity = { edges: new Map(), ports: new Map() };
export const activityPortKey = (node: string, type: string, port: string) =>
  JSON.stringify([node, type, port]);

type ActivityWire = { id: string; source: string; target: string };

/** Only explicit compiler provenance may light a wire. Never walk backwards from
 * a busy outbound: separate branches can share it without sharing a decision.
 */
export function graphActivityPlan(
  graph: GraphState,
  compilation: RuntimeCompilation,
): ActivityPlan {
  const nodes = new Map(
    graph.nodes.filter((n) => !isDisabledInbound(n.data)).map((n) => [n.id, n]),
  );
  const outputs = new Map<string, Map<string, ActivityWire[]>>();
  for (const edge of graph.edges) {
    const source = nodes.get(edge.source);
    if (!source || !nodes.has(edge.target)) continue;
    const kind = sourceConnectionKind(source.data, edge.sourceHandle ?? '');
    if (kind !== 'traffic' && kind !== 'dns-traffic' && kind !== 'resolver') continue;
    let ports = outputs.get(edge.source);
    if (!ports) {
      ports = new Map();
      outputs.set(edge.source, ports);
    }
    const handle = edge.sourceHandle ?? '';
    let wires = ports.get(handle);
    if (!wires) {
      wires = [];
      ports.set(handle, wires);
    }
    wires.push({
      id: edge.id,
      source: activityPortKey(edge.source, 'source', handle),
      target: activityPortKey(edge.target, 'target', edge.targetHandle ?? 'in'),
    });
  }
  const routing = jsonRecord(compilation.config.routing) ? compilation.config.routing : {};
  const rules = jsonArray(routing.rules) ? routing.rules : [];
  const plan: ActivityPlan = {
    rules: new Map(),
    resolvers: new Map(),
    inlets: new Map(),
    trafficEdges: new Set(),
  };
  for (const node of nodes.values()) {
    if (!isGraphInbound(node.data.kind)) continue;
    const ports = getOutputPorts(node.data.kind, node.data);
    const port = ports.includes('traffic') ? 'traffic' : 'data';
    if (ports.includes(port))
      plan.inlets.set(String(node.data.settings.tag), activityPortKey(node.id, 'source', port));
  }
  const path = (hops: readonly { nodeId: string; port: string }[]): ActivityPath => {
    const edges = new Set<string>();
    const ports = new Set<string>();
    for (const { nodeId, port } of hops) {
      for (const wire of outputs.get(nodeId)?.get(port) ?? []) {
        edges.add(wire.id);
        ports.add(wire.source);
        ports.add(wire.target);
      }
    }
    return { edges: [...edges], ports: [...ports] };
  };
  // The service can append an observed implicit fallback at rules.length.
  for (let index = 0; index <= rules.length; index++) {
    const input = compilation.activityInputs?.[index];
    const trail =
      index === rules.length
        ? compilation.displayNames?.routingDefault
        : compilation.displayNames?.routing?.[index];
    const hops = (trail ?? []).map((hop) => ({ nodeId: hop.filterId, port: hop.outputId }));
    if (input) hops.unshift(input);
    const route = path(hops);
    if (route.edges.length) plan.rules.set(index, route);
    for (const id of route.edges) plan.trafficEdges.add(id);
  }
  for (const [id, { hops }] of Object.entries(compilation.resolverActivity ?? {})) {
    const route = path(hops);
    if (route.edges.length) plan.resolvers.set(id, route);
  }
  return plan;
}

/** One match is visible; bursts brighten logarithmically rather than flashing. */
export const activityIntensity = (matches: number) =>
  Number.isFinite(matches) && matches > 0
    ? Math.min(1, Math.log1p(matches * 4) / Math.log1p(200))
    : 0;

const throughputIntensity = (bytes: number) =>
  Math.min(1, Math.log1p(bytes / 1024) / Math.log1p(100 * 1024));

type Load = PayloadRate & { matches: number; attempts: number };
function load(totals: Map<string, Load>, key: string) {
  let row = totals.get(key);
  if (!row) {
    row = { matches: 0, attempts: 0, uploadPerSecond: 0, downloadPerSecond: 0 };
    totals.set(key, row);
  }
  return row;
}

function levels(totals: Map<string, Load>, mode: GlowMode) {
  const result = new Map<string, number>();
  for (const [key, row] of totals) {
    if (row.attempts) {
      result.set(key, activityIntensity(row.attempts));
      continue;
    }
    const heat =
      mode === 'connections' ? 0 : throughputIntensity(row.uploadPerSecond + row.downloadPerSecond);
    const flash = mode === 'throughput' ? 0 : activityIntensity(row.matches);
    // A new match can brighten an existing transfer without dimming it or
    // washing out the rate of a busy link with many small connections.
    const level = heat + (1 - heat) * flash * (mode === 'combined' ? 0.65 : 1);
    if (level > 0) result.set(key, level);
  }
  return result;
}

/** Hover-only reads need the exact rates but no visual levels. */
export type ActivityMode = GlowMode | 'hover';

export function graphActivity(
  plan: ActivityPlan,
  activity: Pick<ActivitySnapshot, 'rules' | 'resolvers' | 'rates'> | null,
  endpoints: readonly TrafficEndpoint[] = [],
  mode: ActivityMode = 'combined',
): GraphActivity {
  const { rules = [], resolvers = [], rates } = activity ?? {};
  const edges = new Map<string, Load>(),
    ports = new Map<string, Load>();
  function add(route: ActivityPath | undefined, apply: (row: Load) => void) {
    if (!route) return;
    for (const id of route.edges) apply(load(edges, id));
    if (mode !== 'hover') for (const key of route.ports) apply(load(ports, key));
  }
  if (mode === 'connections' || mode === 'combined') {
    for (const { index, matches } of rules) {
      if (Number.isFinite(matches) && matches > 0)
        add(plan.rules.get(index), (row) => {
          row.matches += matches;
        });
    }
  }
  for (const { index, uploadPerSecond: up, downloadPerSecond: down } of rates ?? []) {
    if (!Number.isFinite(up) || !Number.isFinite(down) || up < 0 || down < 0) continue;
    add(plan.rules.get(index), (row) => {
      row.uploadPerSecond += up;
      row.downloadPerSecond += down;
    });
  }
  if (mode === 'hover')
    return {
      ...noGraphActivity,
      trafficEdges: plan.trafficEdges,
      rates: rates ? edges : undefined,
    };
  // Resolver links represent lookups, including cache hits, in every mode.
  for (const { id, attempts } of resolvers) {
    if (Number.isFinite(attempts) && attempts > 0)
      add(plan.resolvers.get(id), (row) => {
        row.attempts += attempts;
      });
  }
  const display = mode === 'combined' && !rates ? 'connections' : mode;
  const edgeLevels = levels(edges, display);
  const portLevels = levels(ports, display);
  // Input connector totals are measured directly, never redistributed to branches.
  for (const key of plan.inlets.values()) portLevels.delete(key);
  for (const endpoint of endpoints) {
    const key = endpoint.scope === 'inbound' ? plan.inlets.get(endpoint.tag) : undefined;
    if (!key) continue;
    const rate = [endpoint.uploadPerSecond, endpoint.downloadPerSecond].reduce<number>(
      (sum, value) => sum + (value != null && Number.isFinite(value) && value > 0 ? value : 0),
      0,
    );
    if (rate > 0) portLevels.set(key, throughputIntensity(rate));
  }
  return {
    edges: edgeLevels,
    ports: portLevels,
    rates: rates ? edges : undefined,
    trafficEdges: plan.trafficEdges,
  };
}
