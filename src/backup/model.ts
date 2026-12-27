import { isProfileNode } from '@wayrill/core/profileImport';
import { suffixedName } from '../text';
import { graphDependencies, visitProfileReferences } from '../profiles/workspaceDependencies';
import { appVersion } from '../version';
import { parseGraph, toDocument, updateGraphNode } from '../graph/model';
import { factoryDefaults } from '../graph/defaults';
import { readRuleTable, type NamedOutput } from '../graph/rules';
import { remapSourceOutputs } from '../graph/ruleSourceRemap';
import { readDnsFilter } from '../graph/dns';
import { remapPreparedSubscriptions } from '../graph/composites';
import { stableProfileKey } from '../graph/profileIdentity';
import { clearNodePosition } from '../graph/placement';
import {
  stringArray,
  jsonArray,
  jsonRecord,
  jsonEqual,
  checkJson,
  parseJson,
} from '../graph/xrayJson';
import {
  checkStashCapacity,
  MAX_STASH_GROUPS,
  parseStash,
  remapStashEntry,
  serializeStash,
  type Stash,
  type StashGroup,
} from '../profiles/import';
import { syncGraphEdits, syncStashEdits } from '../profiles/workspace';
import { validatePreferences, type Preferences } from './preferences';
import type { GraphDocument, GraphState, RuleNodeData } from '../graph/types';

export type BackupScope = 'full' | 'graph' | 'stash' | 'filters';
export const isBackupFilter = (kind: string) =>
  kind === 'routing-filter' || kind === 'dns-routing-filter';
export interface BackupContent {
  createdAt: string;
  appVersion: string;
  graph?: GraphDocument;
  stash?: unknown;
  linkedStash?: { document: unknown; partialGroups: string[] };
  preferences?: Preferences;
  preferencesSkipped?: boolean;
  filters?: RuleNodeData[];
}
export interface RestoreSelection {
  graph: boolean;
  stash: boolean;
  preferences: boolean;
  filters: boolean;
  stashMode: 'merge' | 'replace';
  targetId?: string;
  filterIndex?: number;
}
export interface RestoredWorkspace {
  resetViewport?: boolean;
  graph?: GraphState;
  stash?: Stash;
  preferences?: Preferences;
}
const savedStash = (stash: Stash): unknown => parseJson(serializeStash(stash));
const loadStash = (value: unknown) => parseStash(JSON.stringify(value));

function filterData(value: unknown): RuleNodeData {
  if (!jsonRecord(value) || !isBackupFilter(String(value.kind)))
    throw new Error('A filter backup can contain only Traffic and DNS routing filters.');
  const graph = parseGraph(
    JSON.stringify({
      format: 'wayrill.graph',
      version: 2,
      name: 'Filter',
      defaults: factoryDefaults(),
      nodes: [{ id: 'filter', position: { x: 0, y: 0 }, data: value }],
      edges: [],
    }),
  );
  const data = graph.nodes[0].data;
  if (data.kind === 'routing-filter') readRuleTable(data.settings);
  else readDnsFilter(data.settings);
  return data;
}
export function validateContent(
  value: unknown,
  purpose: 'restore' | 'create' = 'restore',
): BackupContent {
  if (
    !jsonRecord(value) ||
    typeof value.createdAt !== 'string' ||
    !Number.isFinite(Date.parse(value.createdAt)) ||
    typeof value.appVersion !== 'string' ||
    value.appVersion.length > 64
  )
    throw new Error('Invalid backup metadata.');
  checkJson(value);
  const content: BackupContent = { createdAt: value.createdAt, appVersion: value.appVersion };
  if (value.graph !== undefined)
    content.graph = toDocument(parseGraph(JSON.stringify(value.graph)));
  if (value.stash !== undefined) content.stash = savedStash(loadStash(value.stash));
  if (value.linkedStash !== undefined) {
    if (!content.graph) throw new Error('Linked configurations require a graph.');
    if (!jsonRecord(value.linkedStash) || !stringArray(value.linkedStash.partialGroups))
      throw new Error('Invalid graph dependencies.');
    const dependency = loadStash(value.linkedStash.document);
    const partialGroups = value.linkedStash.partialGroups;
    if (
      partialGroups.length > MAX_STASH_GROUPS ||
      partialGroups.some((id) => !dependency.groups.some((g) => g.id === id))
    )
      throw new Error('Invalid partial dependency groups.');
    content.linkedStash = {
      document: savedStash(dependency),
      partialGroups,
    };
  }
  if (value.filters !== undefined) {
    if (
      !jsonArray(value.filters) ||
      !value.filters.length ||
      value.filters.length > 500 ||
      content.graph
    )
      throw new Error('Invalid filter backup.');
    content.filters = value.filters.map(filterData);
  }
  if (value.preferences !== undefined) {
    try {
      content.preferences = validatePreferences(value.preferences);
    } catch (error) {
      if (purpose === 'create' || (!content.graph && !content.stash && !content.filters))
        throw error;
      content.preferencesSkipped = true;
    }
  }
  if (!content.graph && !content.stash && !content.preferences && !content.filters)
    throw new Error('The backup has no restorable configuration.');
  return content;
}
export function createContent(
  scope: BackupScope,
  graph: GraphState,
  stash: Stash,
  preferences: Preferences,
  filterIds: string[],
): BackupContent {
  const content: BackupContent = { createdAt: new Date().toISOString(), appVersion };
  if (scope === 'full' || scope === 'graph') content.graph = toDocument(graph);
  if (scope === 'full' || scope === 'stash') content.stash = savedStash(stash);
  if (scope === 'graph') content.linkedStash = dependencyBundle(graph, stash);
  if (scope === 'full') content.preferences = preferences;
  if (scope === 'filters')
    content.filters = toDocument(graph)
      .nodes.filter((n) => filterIds.includes(n.id) && isBackupFilter(n.data.kind))
      .map((n) => n.data);
  return validateContent(content, 'create');
}

function dependencyBundle(graph: GraphState, stash: Stash) {
  const whole = new Set<string>();
  const dependencies = graphDependencies(graph, stash, whole);
  return {
    document: savedStash(dependencies),
    partialGroups: dependencies.groups.filter((g) => !whole.has(g.id)).map((g) => g.id),
  };
}

// A graph-only backup may deliberately omit unreferenced entries from a group.
function compatibleGroup(previous: StashGroup, group: StashGroup, partial: boolean) {
  if (!partial) return jsonEqual(previous, group);
  if (!jsonEqual({ ...previous, entries: [] }, { ...group, entries: [] })) return false;
  const entries = new Map(previous.entries.map((e) => [e.id, e]));
  return group.entries.every((e) => jsonEqual(entries.get(e.id), e));
}

function groupParents(groups: StashGroup[]) {
  const parents = new Map<string, Set<StashGroup>>();
  for (const group of groups) {
    const record = (child: string) => {
      const owners = parents.get(child) ?? new Set<StashGroup>();
      owners.add(group);
      parents.set(child, owners);
    };
    for (const { profile, draft } of group.entries) {
      if (profile) visitProfileReferences(profile, record, 'stored');
      if (draft) visitProfileReferences(draft, record, 'stored');
    }
  }
  return parents;
}

function restoredGroup(group: StashGroup, mapping: ReadonlyMap<string, string>): StashGroup {
  if (!mapping.size) return group;
  const id = mapping.get(group.id);
  return {
    ...group,
    ...(id ? { id, name: suffixedName(group.name, ' (restored)') } : {}),
    entries: group.entries.map((entry) => remapStashEntry(entry, mapping)),
  };
}

function restoreOrder(forks: Set<StashGroup>, parents: Map<string, Set<StashGroup>>) {
  // Compare children first. A parent's saved copy number can differ from
  // its children's after partial restores, local edits or deletions.
  const unresolved = new Map<StashGroup, number>();
  for (const group of forks) {
    for (const parent of parents.get(group.id) ?? []) {
      forks.add(parent);
      unresolved.set(parent, (unresolved.get(parent) ?? 0) + 1);
    }
  }
  const order = new Set([...forks].filter((group) => !unresolved.has(group)));
  for (const group of order) {
    for (const parent of parents.get(group.id) ?? []) {
      const remaining = unresolved.get(parent)! - 1;
      unresolved.set(parent, remaining);
      if (!remaining) order.add(parent);
    }
  }
  // Include cycles and their dependents last. They need provisional IDs.
  for (const group of forks) order.add(group);
  return order;
}

function restoreGroupIds(
  byId: ReadonlyMap<string, StashGroup>,
  incoming: Stash,
  partialGroups: ReadonlySet<string>,
  createdAt: string,
) {
  const shared = incoming.groups.filter((group) => byId.has(group.id));
  const forks = new Set(
    shared.filter(
      (group) => !compatibleGroup(byId.get(group.id)!, group, partialGroups.has(group.id)),
    ),
  );
  const mapping = new Map<string, string>();
  if (!forks.size) return mapping;
  const parents = groupParents(shared);
  const pending = restoreOrder(forks, parents);

  // Start with the most recent restore of each group. A parent can already
  // point to the second copy of a child, even if the parent has only one.
  const reserved = new Set(incoming.groups.map((g) => g.id));
  const slots = new Map<string, { copies: { id: string; copy: number }[]; latest: number }>();
  for (const id of byId.keys()) {
    const match = /^(restored-[0-9a-f]+)(?:-(\d+))?$/.exec(id);
    if (!match || reserved.has(id)) continue;
    const base = match[1];
    const copy = Number(match.at(2) ?? 1);
    // Imported IDs need not be ours. Leave room to skip every occupied ID.
    if (!Number.isSafeInteger(copy + byId.size + reserved.size + 1)) continue;
    const slot = slots.get(base) ?? { copies: [], latest: 0 };
    slot.copies.push({ id, copy });
    slot.latest = Math.max(slot.latest, copy);
    slots.set(base, slot);
  }
  for (const { copies } of slots.values()) copies.sort((a, b) => a.copy - b.copy);
  function allocate(id: string) {
    const base = 'restored-' + stableProfileKey(JSON.stringify([createdAt, id]));
    const slot = slots.get(base);
    let next = slot?.copies.pop()?.id;
    if (!next) {
      // A new copy must be tried first next time, even after older copies were deleted.
      let copy = (slot?.latest ?? 0) + 1;
      next = copy === 1 ? base : `${base}-${copy}`;
      while (reserved.has(next) || byId.has(next)) next = `${base}-${++copy}`;
    }
    reserved.add(next);
    mapping.set(id, next);
  }
  // Each move consumes a distinct occupied slot, even around a cycle.
  for (const group of pending) allocate(group.id);
  for (const group of pending) {
    pending.delete(group);
    const initial = mapping.get(group.id)!;
    let previous = byId.get(initial);
    while (previous && !jsonEqual(previous, restoredGroup(group, mapping))) {
      allocate(group.id);
      previous = byId.get(mapping.get(group.id)!);
    }
    if (mapping.get(group.id) !== initial)
      for (const parent of parents.get(group.id) ?? []) pending.add(parent);
  }
  return mapping;
}

function mergeStash(
  current: Stash,
  incoming: Stash,
  partialGroups: ReadonlySet<string>,
  createdAt: string,
) {
  const byId = new Map(current.groups.map((g) => [g.id, g]));
  const mapping = restoreGroupIds(byId, incoming, partialGroups, createdAt);
  const additions = incoming.groups.filter((g) => !byId.has(mapping.get(g.id) ?? g.id));
  if (!additions.length) return { stash: current, mapping };
  checkStashCapacity([...current.groups, ...additions]);
  const added = additions.map((group) => restoredGroup(group, mapping));
  return { stash: { ...current, groups: [...current.groups, ...added] }, mapping };
}

function mapGraph(graph: GraphState, mapping: Map<string, string>): GraphState {
  return {
    ...graph,
    nodes: graph.nodes.map((n) => ({
      ...n,
      data: {
        ...n.data,
        settings: isProfileNode(n.data)
          ? remapPreparedSubscriptions(n.data, mapping).settings
          : n.data.settings,
        ...(n.data.stashLink
          ? {
              stashLink: {
                ...n.data.stashLink,
                groupId: mapping.get(n.data.stashLink.groupId) ?? n.data.stashLink.groupId,
              },
            }
          : {}),
      },
    })),
  };
}

function restoredOutputIds(old: NamedOutput[], incoming: NamedOutput[], dns: boolean) {
  // The permanent DNS fallback has a role, never a name-based identity.
  const key = (port: NamedOutput) =>
    dns && 'fallback' in port && port.fallback ? null : port.name;
  const existing = new Map(old.map((port) => [port.id, key(port)]));
  const exact = new Set(
    incoming.filter((port) => existing.get(port.id) === key(port)).map((port) => port.id),
  );
  const mapping = new Map<string, string>();
  for (const port of incoming) {
    if (exact.has(port.id)) {
      mapping.set(port.id, port.id);
      continue;
    }
    const sameRole = (other: NamedOutput) => !exact.has(other.id) && key(other) === key(port);
    const candidates = old.filter(sameRole);
    if (candidates.length > 1 || (candidates.length === 1 && incoming.filter(sameRole).length > 1))
      throw new Error(
        `Ambiguous output “${port.name}”. Give the outputs distinct names before restoring.`,
      );
    // A reused ID with a different role must not inherit the previous wire.
    mapping.set(
      port.id,
      candidates.at(0)?.id ?? (existing.has(port.id) ? crypto.randomUUID() : port.id),
    );
  }
  return mapping;
}

function restoreFilter(graph: GraphState, data: RuleNodeData, targetId?: string): GraphState {
  if (!targetId) {
    if (graph.nodes.length >= 500) throw new Error('The graph supports at most 500 nodes.');
    if (graph.xray)
      throw new Error('Restore into the existing routing filter in an imported Xray graph.');
    return {
      ...graph,
      nodes: [
        ...graph.nodes.map((n) => ({ ...n, selected: false })),
        {
          id: crypto.randomUUID(),
          type: 'rule',
          selected: true,
          position: clearNodePosition(graph.nodes, { x: 100, y: 100 }),
          data,
        },
      ],
    };
  }
  const target = graph.nodes.find((n) => n.id === targetId);
  if (!target || target.data.kind !== data.kind)
    throw new Error('Choose an existing filter of the same type.');
  const dns = data.kind === 'dns-routing-filter';
  const read = dns ? readDnsFilter : readRuleTable;
  const incoming = read(data.settings);
  const mapping = restoredOutputIds(read(target.data.settings).outputs, incoming.outputs, dns);
  const table = remapSourceOutputs(incoming, mapping);
  const outputs = table.outputs.map((output) => ({ ...output, id: mapping.get(output.id)! }));
  const settings: RuleNodeData['settings'] = {
    ...data.settings,
    outputs: JSON.stringify(outputs),
    rules: JSON.stringify(table.rules),
    ruleSource: table.source ? JSON.stringify(table.source) : '',
  };
  if ('defaultOutput' in table) {
    settings.defaultOutput = mapping.get(table.defaultOutput)!;
    if (table.tunAmbiguity)
      settings.tunAmbiguity = JSON.stringify({
        ...table.tunAmbiguity,
        output: mapping.get(table.tunAmbiguity.output) ?? '',
      });
  }
  const restored = updateGraphNode(graph, targetId, { ...data, settings });
  return { ...restored, nodes: restored.nodes.map((n) => ({ ...n, selected: n.id === targetId })) };
}

export function prepareRestore(
  content: BackupContent,
  selection: RestoreSelection,
  currentGraph: GraphState,
  currentStash: Stash,
): RestoredWorkspace {
  let graph = currentGraph,
    stash = currentStash;
  const restoringGraph = selection.graph && !!content.graph;
  const restoringStash = selection.stash && content.stash !== undefined;
  const dependency =
    restoringGraph && !restoringStash
      ? (content.linkedStash ??
        (content.stash ? dependencyBundle(content.graph!, loadStash(content.stash)) : undefined))
      : undefined;
  const library = restoringStash
    ? loadStash(content.stash)
    : dependency
      ? loadStash(dependency.document)
      : undefined;
  if (restoringGraph) graph = parseGraph(JSON.stringify(content.graph));
  if (library) {
    if (restoringStash && selection.stashMode === 'replace') stash = library;
    else {
      const merged = mergeStash(
        stash,
        library,
        new Set(restoringStash ? [] : dependency?.partialGroups),
        content.createdAt,
      );
      stash = merged.stash;
      if (restoringGraph && merged.mapping.size) graph = mapGraph(graph, merged.mapping);
    }
  }
  if (selection.filters && content.filters) {
    const previousIds = new Set(graph.nodes.map((n) => n.id));
    const index = selection.filterIndex;
    if (
      index !== undefined &&
      (!Number.isInteger(index) || index < 0 || index >= content.filters.length)
    )
      throw new Error('Choose a filter from the backup.');
    const filters = index === undefined ? content.filters : [content.filters[index]];
    if (selection.targetId && filters.length !== 1)
      throw new Error('Choose one filter to restore into this node.');
    for (const filter of filters) {
      graph = restoreFilter(graph, filter, selection.targetId);
    }
    if (!selection.targetId)
      graph = {
        ...graph,
        nodes: graph.nodes.map((n) => ({ ...n, selected: !previousIds.has(n.id) })),
      };
  }
  if (!restoringGraph && stash !== currentStash) graph = syncStashEdits(graph, currentStash, stash);
  if (restoringGraph || stash !== currentStash) {
    const adopted = syncGraphEdits(graph, graph, stash, true);
    graph = adopted.graph;
    stash = adopted.stash;
  }
  // Use the normal strict boundaries before making any workspace change.
  const graphChanged = graph !== currentGraph,
    stashChanged = stash !== currentStash;
  if (stashChanged) stash = loadStash(savedStash(stash));
  if (graphChanged) {
    const selected = new Set(graph.nodes.filter((n) => n.selected).map((n) => n.id));
    graph = parseGraph(JSON.stringify(toDocument(graph)));
    graph.nodes = graph.nodes.map((n) => ({ ...n, selected: selected.has(n.id) }));
  }
  return {
    ...(restoringGraph ? { resetViewport: true } : {}),
    ...(graphChanged ? { graph } : {}),
    ...(stashChanged ? { stash } : {}),
    ...(selection.preferences && content.preferences ? { preferences: content.preferences } : {}),
  };
}
