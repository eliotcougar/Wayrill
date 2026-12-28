import { jsonArray, jsonRecord, ownValue } from './xrayJson';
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
  const nodeNames = { inbound: new Map<string, string>(), outbound: new Map<string, string>() };
  const observed = new Map<string, string>();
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
        if (outboundTags.has(tag)) observed.set(tag, node.data.settings.tag);
      }
    }
  }
  // Imported tags are data, including names such as "__proto__".
  function labels(scope: 'inbound' | 'outbound', ...lists: unknown[]) {
    const entries = new Map<string, string>();
    for (const list of lists) {
      if (!jsonArray(list)) continue;
      for (const item of list) {
        if (!jsonRecord(item) || typeof item.tag !== 'string') continue;
        const alias = scope === 'outbound' ? ownValue(aliases, item.tag) : undefined;
        const name = alias ?? nodeNames[scope].get(item.tag);
        if (name) entries.set(item.tag, Array.from(name).slice(0, 160).join(''));
      }
    }
    return Object.fromEntries(entries);
  }
  const names: DisplayNames = {
    inbound: labels('inbound', config.inbounds),
    outbound: labels(
      'outbound',
      config.outbounds,
      jsonRecord(config.routing) ? config.routing.balancers : undefined,
    ),
  };
  if (observed.size) names.observed = Object.fromEntries(observed);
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
  const label = ownValue(names?.[scope], tag);
  return typeof label === 'string' ? label : tag;
}
