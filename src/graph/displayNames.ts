import { jsonArray, jsonRecord } from './xrayJson';
import { observedTag } from './tags';
import type { GraphState } from './types';
import { getDefinition } from './catalog';
import type { RoutingHop } from './routingTrace';
export type DisplayNames = {
  inbound: Record<string, string>;
  outbound: Record<string, string>;
  routing?: Record<string, RoutingHop[]>;
  routingDefault?: RoutingHop[];
  routingPredicates?: Record<string, number[]>;
  observed?: Record<string, string>;
};
/** Names belong to the applied revision, never to subsequently edited graph labels. */
export function displayNames(
  graph: GraphState,
  config: Record<string, unknown>,
  aliases: Record<string, string> = {},
  traces: Record<string, RoutingHop[]> = {},
  routingPredicates?: Record<string, number[]>,
): DisplayNames {
  const dictionary = () => {
    const labels: Record<string, string> = {};
    Object.setPrototypeOf(labels, null);
    return labels;
  };
  const names: DisplayNames = {
    inbound: dictionary(),
    outbound: dictionary(),
  };
  const nodeNames = { inbound: new Map<string, string>(), outbound: new Map<string, string>() };
  const monitored = new Set(
    graph.edges.filter((edge) => edge.sourceHandle === 'observation').map((edge) => edge.source),
  );
  const outboundTags = new Set(
    (jsonArray(config.outbounds) ? config.outbounds : [])
      .filter(jsonRecord)
      .map((outbound) => outbound.tag),
  );
  for (const node of graph.nodes) {
    const category = getDefinition(node.data.kind).category;
    if (
      (category === 'inbound' || category === 'outbound' || node.data.kind === 'dns-handler') &&
      typeof node.data.settings.tag === 'string'
    ) {
      nodeNames[category === 'inbound' ? 'inbound' : 'outbound'].set(
        node.data.settings.tag,
        node.data.label,
      );
      if (category === 'outbound' && monitored.has(node.id)) {
        const tag = observedTag(node.data.settings.tag);
        if (outboundTags.has(tag)) (names.observed ??= {})[tag] = node.data.settings.tag;
      }
    }
  }
  for (const [key, list] of [
    ['inbound', config.inbounds],
    ['outbound', config.outbounds],
    ['outbound', jsonRecord(config.routing) ? config.routing.balancers : undefined],
  ] as const) {
    if (!jsonArray(list)) continue;
    for (const item of list) {
      if (!jsonRecord(item) || typeof item.tag !== 'string') continue;
      const name =
        key === 'outbound' && Object.hasOwn(aliases, item.tag)
          ? aliases[item.tag]
          : nodeNames[key].get(item.tag);
      if (name) names[key][item.tag] = Array.from(name).slice(0, 160).join('');
    }
  }
  if (routingPredicates && Object.keys(routingPredicates).length)
    names.routingPredicates = routingPredicates;
  if (Object.keys(traces).length) names.routing = traces;
  return names;
}

export function endpointDisplayName(
  names: DisplayNames | undefined,
  scope: 'inbound' | 'outbound',
  tag: string,
): string {
  const map = names?.[scope];
  return map && Object.hasOwn(map, tag) && typeof map[tag] === 'string' ? map[tag] : tag;
}
