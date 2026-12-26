import { parseGraph, toDocument } from '../graph/model';
import { readRuleTable, tableSettings, type RuleTable } from '../graph/rules';
import { detachTrafficSource } from '../graph/trafficRuleSource';
import { applyStashedProfile } from '../profiles/graph';
import { parseEntry, parseStash, serializeStash } from '../profiles/import';
import { defaultGroup } from '../profiles/stashModel';
import { graphDependencies } from '../profiles/workspaceDependencies';
import { publishedTrafficTable, type PoolBundle } from './model';
import { dnsFilterSettings, readDnsFilter, type DnsFilter } from '../graph/dns';
import { detachDnsSource } from '../graph/dnsRuleSource';
import type { GraphState, RuleNode } from '../graph/types';
import { remapSourceOutputs } from '../graph/ruleSourceRemap';

export type PoolUser = {
  id: string;
  name: string;
  outbound: Record<string, unknown>;
};
export type FilterExport = { nodeId: string; table: RuleTable };

export function serverEntry(name: string, outbound: Record<string, unknown>) {
  const entry = parseEntry(JSON.stringify(outbound));
  if (
    !entry.profile ||
    ['direct-outbound', 'block-outbound', 'policy-group', 'proxy-chain'].includes(
      entry.profile.kind,
    )
  )
    throw new Error('The user connection must be an executable server outbound.');
  return { ...entry, name, raw: '' };
}

export function withPoolUser(bundle: PoolBundle, memberId: string, user: PoolUser): PoolBundle {
  const graph = parseGraph(bundle.graph);
  const main = graph.nodes.find((node) => node.id === graph.mainOutboundId);
  if (
    !main ||
    !main.data.kind.endsWith('-outbound') ||
    ['direct-outbound', 'block-outbound', 'dns-outbound', 'loopback-outbound'].includes(
      main.data.kind,
    )
  ) {
    throw new Error('Mark a dedicated server placeholder as Main in this Pool configuration.');
  }
  const stash = parseStash(bundle.stash);
  const entry = { ...serverEntry(user.name, user.outbound), id: memberId };
  const groupId = `aquifer-${memberId}`;
  const placeholder = {
    ...graph,
    nodes: graph.nodes.map((node) =>
      node.id === main.id ? { ...node, data: { ...node.data, description: '' } } : node,
    ),
  };
  const personalized = applyStashedProfile(placeholder, entry, main.position, main.id, {
    groupId,
    entryId: entry.id,
  });
  const template = main.data.stashLink;
  const isTemplate = (groupId: string, entryId: string) =>
    template?.groupId === groupId && template.entryId === entryId;
  if (template) {
    const profiles = stash.groups.flatMap((group) =>
      group.entries.flatMap((entry) =>
        isTemplate(group.id, entry.id)
          ? []
          : [entry.profile, entry.draft].filter((profile) => profile != null),
      ),
    );
    const reused = graphDependencies(personalized, stash, new Set(), profiles).groups.some(
      (group) => group.entries.some((entry) => isTemplate(group.id, entry.id)),
    );
    if (reused)
      throw new Error(
        'Another route or Stash entry uses the Main placeholder. Choose a dedicated server for the user connections.',
      );
  }
  const shared = stash.groups.flatMap((group) => {
    if (group.id !== template?.groupId) return [group];
    const entries = group.entries.filter((entry) => !isTemplate(group.id, entry.id));
    return entries.length ? [{ ...group, entries }] : [];
  });
  return {
    ...bundle,
    graph: JSON.stringify(toDocument(personalized)),
    stash: serializeStash({
      ...stash,
      groups: [
        ...shared,
        {
          ...defaultGroup(),
          id: groupId,
          name: 'Your server',
          entries: [entry],
        },
      ],
    }),
  };
}

export type FilterLayer =
  { kind: 'traffic'; filter: FilterExport } | { kind: 'dns'; nodeId: string; filter: DnsFilter };

function poolOutputMap(
  from: { id: string; name: string; fallback?: boolean }[],
  to: { id: string; name: string; fallback?: boolean }[],
  byName: boolean,
) {
  if (!byName && from.length !== to.length) return;
  const names = new Map<string, typeof to>();
  const byId = new Map(to.map((port) => [port.id, port]));
  const name = (port: (typeof to)[number]) => port.name.trim().toLowerCase();
  for (const port of to) names.set(name(port), [...(names.get(name(port)) ?? []), port]);
  const map = new Map<string, string>();
  const used = new Set<string>();
  for (const port of from) {
    const candidates = names.get(name(port));
    const match = !byName
      ? byId.get(port.id)
      : port.fallback
        ? to.find((target) => target.fallback)
        : (byId.get(port.id) ?? (candidates?.length === 1 ? candidates[0] : undefined));
    if (!match || !!match.fallback !== !!port.fallback || used.has(match.id)) return;
    map.set(port.id, match.id);
    used.add(match.id);
  }
  return map;
}

/** Resolve wiring once. Only the selected targets are written, on a private parsed graph. */
export function planPoolFilter(target: RuleNode, layer: FilterLayer, byName: boolean) {
  const { data } = target;
  if (layer.kind === 'dns') {
    if (data.kind !== 'dns-routing-filter') return;
    const outputs = readDnsFilter(data.settings).outputs;
    const map = poolOutputMap(layer.filter.outputs, outputs, byName);
    if (!map) return;
    return () => {
      const filter = remapSourceOutputs(detachDnsSource(layer.filter), map);
      data.settings = dnsFilterSettings({ ...filter, outputs }, data.settings);
    };
  }
  if (data.kind !== 'routing-filter') return;
  const outputs = readRuleTable(data.settings).outputs;
  const map = poolOutputMap(layer.filter.table.outputs, outputs, byName);
  if (!map) return;
  return () => {
    const filter = remapSourceOutputs(
      publishedTrafficTable(detachTrafficSource(layer.filter.table)),
      map,
    );
    data.settings = tableSettings(
      {
        ...filter,
        outputs,
        defaultOutput: map.get(filter.defaultOutput)!,
        ...(filter.tunAmbiguity?.output && {
          tunAmbiguity: { ...filter.tunAmbiguity, output: map.get(filter.tunAmbiguity.output)! },
        }),
      },
      data.settings,
    );
  };
}

export function poolFilterTargets(
  bundle: PoolBundle,
  filter: FilterExport,
  byName = false,
  graph?: GraphState,
) {
  return (graph ?? parseGraph(bundle.graph)).nodes.filter((node) =>
    planPoolFilter(node, { kind: 'traffic', filter }, byName),
  );
}

export function checkedPoolGraph(graph: GraphState) {
  const document = JSON.stringify(toDocument(graph));
  parseGraph(document);
  return document;
}

export function withPoolFilter(
  bundle: PoolBundle,
  filter: FilterExport,
  targetId: string,
  byName = false,
): PoolBundle {
  const graph = parseGraph(bundle.graph);
  const target = graph.nodes.find((node) => node.id === targetId);
  const apply = target && planPoolFilter(target, { kind: 'traffic', filter }, byName);
  if (!apply)
    throw new Error(
      'Choose a Pool filter with the same output IDs. Export the graph if its wiring changed.',
    );
  apply();
  return { ...bundle, graph: checkedPoolGraph(graph) };
}
