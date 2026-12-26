import { dnsFilterSettings, readDnsFilter } from '../graph/dns';
import { detachDnsSource } from '../graph/dnsRuleSource';
import { parseGraph } from '../graph/model';
import type { GraphState } from '../graph/types';
import { jsonRecord, parseJson } from '../graph/xrayJson';
import { parseStash, serializeStash } from '../profiles/import';
import { syncStashEdits } from '../profiles/workspace';
import { checkedPoolGraph, planPoolFilter, poolFilterTargets, type FilterLayer } from './exports';
import {
  parsePoolBundle,
  editablePoolGraph,
  publishedTrafficTable,
  type PoolBundle,
} from './model';
import { readRuleTable, tableSettings } from '../graph/rules';
import { detachTrafficSource } from '../graph/trafficRuleSource';
import { isDeviceLayer, readDeviceLayer, type DeviceLayerData } from './deviceLayers';
import { generatedTag } from '../graph/tags';

export type LayerData = { kind: 'stash'; stash: string } | DeviceLayerData | FilterLayer;
export type PoolLayer = { id: string; name: string; data: LayerData };
export type LayerAssignment = { id: string; target?: string };
export type PoolTransfer = { name: string } & ({ kind: 'graph'; bundle: PoolBundle } | LayerData);
export const layerNames = {
  graph: 'Graph',
  stash: 'Stash',
  traffic: 'Traffic filter',
  dns: 'DNS filter',
  loopback: 'Loopback exemptions',
  'app-protection': 'App protection',
};

export const linkedStashGroupId = (layerId: string, groupId: string) =>
  generatedTag('pool-layer', JSON.stringify([layerId, groupId]));

export function isBundle(value: unknown): value is PoolBundle {
  return (
    jsonRecord(value) &&
    value.format === 'wayrill.pool' &&
    (value.version === 1 || value.version === 2 || value.version === 3) &&
    typeof value.name === 'string' &&
    typeof value.graph === 'string' &&
    typeof value.stash === 'string' &&
    (value.version !== 1 || jsonRecord(value.routes))
  );
}

export function isLayer(value: unknown): value is LayerData {
  if (!jsonRecord(value)) return false;
  if (value.kind === 'loopback' || value.kind === 'app-protection') {
    try {
      readDeviceLayer(value);
      return true;
    } catch {
      return false;
    }
  }
  if (value.kind === 'stash') return typeof value.stash === 'string';
  if (value.kind === 'traffic')
    return (
      jsonRecord(value.filter) &&
      typeof value.filter.nodeId === 'string' &&
      jsonRecord(value.filter.table) &&
      Array.isArray(value.filter.table.outputs) &&
      Array.isArray(value.filter.table.rules)
    );
  return (
    value.kind === 'dns' &&
    typeof value.nodeId === 'string' &&
    jsonRecord(value.filter) &&
    Array.isArray(value.filter.outputs) &&
    Array.isArray(value.filter.rules)
  );
}

export function parseTransfer(text: string): PoolTransfer {
  const value = parseJson(text);
  if (
    !jsonRecord(value) ||
    typeof value.name !== 'string' ||
    !value.name.trim() ||
    value.name.length > 128
  )
    throw new Error('This Pool export has an invalid name.');
  const { name } = value;
  if (value.kind === 'graph' && isBundle(value.bundle)) {
    const bundle = parsePoolBundle(value.bundle);
    editablePoolGraph(bundle);
    parseStash(bundle.stash);
    return { name, kind: 'graph', bundle };
  }
  if (!isLayer(value)) throw new Error('This file is not a Wayrill Pool export.');
  if (isDeviceLayer(value)) return { name, ...readDeviceLayer(value) };
  if (value.kind === 'stash') {
    parseStash(value.stash);
    return { kind: 'stash', name, stash: value.stash };
  }
  if (value.kind === 'traffic')
    return {
      name,
      kind: 'traffic',
      filter: {
        nodeId: value.filter.nodeId,
        table: publishedTrafficTable(
          detachTrafficSource(readRuleTable(tableSettings(value.filter.table))),
        ),
      },
    };
  return {
    name,
    kind: 'dns',
    nodeId: value.nodeId,
    filter: detachDnsSource(readDnsFilter(dnsFilterSettings(value.filter))),
  };
}

export function layerTargets(
  bundle: PoolBundle,
  data: LayerData,
  byName = false,
  graph?: GraphState,
) {
  if (data.kind === 'stash' || isDeviceLayer(data)) return [];
  if (data.kind === 'traffic') return poolFilterTargets(bundle, data.filter, byName, graph);
  return (graph ?? parseGraph(bundle.graph)).nodes.filter((node) =>
    planPoolFilter(node, data, byName),
  );
}

export function defaultLayerTarget(bundle: PoolBundle, data: LayerData) {
  const targets = layerTargets(bundle, data);
  const source =
    data.kind === 'traffic' ? data.filter.nodeId : data.kind === 'dns' ? data.nodeId : '';
  return (
    targets.find((node) => node.id === source)?.id ?? (targets.length === 1 ? targets[0].id : '')
  );
}

export function composePoolLayers(
  bundle: PoolBundle,
  layers: readonly PoolLayer[],
  assignments: readonly LayerAssignment[],
) {
  const stashAliases = new Map<string, string[]>();
  if (!assignments.length) return { bundle, stashAliases };
  function alias(from: string, to: string) {
    const aliases = stashAliases.get(from) ?? [];
    if (!aliases.includes(to)) aliases.push(to);
    stashAliases.set(from, aliases);
  }
  const byId = new Map(layers.map((layer) => [layer.id, layer]));
  const filters = new Map<string, { name: string; data: FilterLayer }>(),
    stashGroups = new Set<string>();
  const base = parseStash(bundle.stash);
  const groups = new Map(base.groups.map((group) => [group.id, group]));
  for (const assignment of assignments) {
    const layer = byId.get(assignment.id);
    if (!layer) throw new Error('An assigned layer is missing.');
    const { data } = layer;
    if (isDeviceLayer(data)) continue;
    if (data.kind === 'stash') {
      for (const group of parseStash(data.stash).groups.filter((group) => group.entries.length)) {
        const linked = linkedStashGroupId(layer.id, group.id);
        if (groups.has(linked)) {
          // The graph already carries this layer. Keep its group ID and let
          // existing subscribers resolve choices saved against the old copy.
          alias(group.id, linked);
          continue;
        }
        // A graph may later unlink the layer while it remains assigned to the user.
        alias(linked, group.id);
        const previous = groups.get(group.id);
        if (stashGroups.has(group.id) && previous) {
          const entries = new Map(previous.entries.map((entry) => [entry.id, entry]));
          for (const entry of group.entries) {
            const old = entries.get(entry.id);
            if (old && JSON.stringify(old) !== JSON.stringify(entry))
              throw new Error(
                `Selected Stashes contain different versions of ${entry.name}. Choose one Stash.`,
              );
            entries.set(entry.id, entry);
          }
          groups.set(group.id, { ...previous, entries: [...entries.values()] });
          continue;
        }
        stashGroups.add(group.id);
        groups.set(group.id, group);
      }
      continue;
    }
    const target = assignment.target;
    if (!target) throw new Error(`Choose a compatible destination filter for ${layer.name}.`);
    if (filters.has(target)) throw new Error('Choose one layer for each destination filter.');
    filters.set(target, { name: layer.name, data });
  }
  if (!filters.size && !stashGroups.size) return { bundle, stashAliases };
  let graph = parseGraph(bundle.graph);
  const nodes = new Map(graph.nodes.map((node) => [node.id, node]));
  for (const [target, { name, data }] of filters) {
    const node = nodes.get(target);
    const apply = node && planPoolFilter(node, data, true);
    if (!apply) throw new Error(`Choose a compatible destination filter for ${name}.`);
    apply();
  }
  let stash = bundle.stash;
  if (stashGroups.size) {
    const merged = { ...base, groups: [...groups.values()] };
    graph = syncStashEdits(graph, base, merged, stashGroups);
    stash = serializeStash(merged);
  }
  return { bundle: { ...bundle, graph: checkedPoolGraph(graph), stash }, stashAliases };
}
