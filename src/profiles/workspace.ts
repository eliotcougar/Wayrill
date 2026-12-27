import { settingText } from '@wayrill/core/settings';
import { suffixedName } from '../text';
import { isOutboundKind } from '../graph/outbounds';
import { conflictingOutboundEdit } from '../graph/editorDraft';
import { preparedEntry, profileNode, samePreparedDefinition } from '../graph/composites';
import { jsonEqual } from '../graph/xrayJson';
import { applyStashedEntry } from './graph';
import { refreshStashComposites } from '../graph/policySources';
import { DEFAULT_GROUP_ID, findStashEntry, putStashEntries, type StashWrite } from './stashModel';
import { type Stash, type StashEntry } from './import';
import type { GraphState, RuleNode, RuleNodeData, StashLink } from '../graph/types';

export function stashEditorNode(entry: StashEntry, graph: GraphState, id: string): RuleNode {
  if (entry.draft)
    return {
      id,
      type: 'rule',
      position: { x: 0, y: 0 },
      data: {
        ...structuredClone(entry.draft),
        label: entry.name,
      },
    };
  if (!entry.profile) throw new Error('This entry has no editable outbound settings.');
  return profileNode(entry.profile, entry.name, graph, id);
}
export function snapshotGraphEntry(
  graph: GraphState,
  node: RuleNode,
  id: string = crypto.randomUUID(),
  previous?: StashEntry,
): StashEntry {
  if (!isOutboundKind(node.data.kind))
    throw new Error('Only outbound nodes can be saved to Stash.');
  let profile: StashEntry['profile'] = null,
    problem = '';
  try {
    profile = preparedEntry(graph, node.id, id).profile;
  } catch (e) {
    problem = e instanceof Error ? e.message : 'Incomplete outbound settings.';
  }
  // Prepared definitions are portable: graph references become contained snapshots.
  const settings =
    profile && ['policy-group', 'proxy-chain'].includes(node.data.kind)
      ? profile.settings
      : node.data.settings;
  const draft = {
    kind: node.data.kind,
    description: node.data.description,
    settings: structuredClone(settings),
    overrides: [...(node.data.overrides ?? [])],
    ...(node.data.native ? { native: structuredClone(node.data.native) } : {}),
  };
  return {
    ...previous,
    id,
    name: node.data.label,
    protocol: previous?.protocol ?? (profile?.kind ?? node.data.kind).replace(/-outbound$/, ''),
    address: settingText(node.data.settings, 'address'),
    raw: '',
    profile,
    problem,
    draft,
  };
}
const content = (data: RuleNodeData) => ({
  kind: data.kind,
  label: data.label,
  description: data.description,
  // The routing tag belongs to this instance, even for a linked definition.
  settings: { ...data.settings, tag: undefined },
  overrides: data.overrides ?? [],
  native: data.native,
});
const linkKey = (link: StashLink) => JSON.stringify([link.groupId, link.entryId]);

/** Commit edited configurations before publishing the graph; never capture layout/selection edits. */
export function syncGraphEdits(
  before: GraphState,
  after: GraphState,
  library: Stash,
  adopt = false,
  base = library,
) {
  const oldNodes = new Map(before.nodes.map((n) => [n.id, n]));
  const edits = new Map<string, { node: RuleNode; link: StashLink; previous?: StashEntry }>();
  const forks = new Map<string, StashLink>();
  // Assign links before snapshotting so a chain can refer to a later node.
  const nodes = after.nodes.map((node) => {
    if (!isOutboundKind(node.data.kind)) return node;
    const old = oldNodes.get(node.id);
    const changed =
      !old || (old.data !== node.data && !jsonEqual(content(old.data), content(node.data)));
    const link = node.data.stashLink;
    const previous = link && findStashEntry(base, link);
    if (
      previous &&
      (adopt || !old?.data.stashLink || linkKey(old.data.stashLink) !== linkKey(link))
    )
      return node;
    if (!changed && (previous || !adopt)) return node;
    // All instances detached by one conflicting edit still share a definition.
    const origin = !link && old?.data.stashLink ? linkKey(old.data.stashLink) : undefined;
    const fork = origin ? forks.get(origin) : undefined;
    if (fork) return { ...node, data: { ...node.data, stashLink: fork } };
    const nextLink = previous ? link : { groupId: DEFAULT_GROUP_ID, entryId: crypto.randomUUID() };
    if (origin) forks.set(origin, nextLink);
    edits.set(linkKey(nextLink), { node, link: nextLink, previous });
    return previous ? node : { ...node, data: { ...node.data, stashLink: nextLink } };
  });
  if (!edits.size) return { graph: after, stash: library };
  let graph = { ...after, nodes };
  const writes = [...edits.values()].map(({ node, link, previous }): StashWrite => {
    const entry = snapshotGraphEntry(graph, node, link.entryId, previous);
    return previous
      ? { target: 'linked', link, base: previous, entry }
      : { target: 'new', groupId: link.groupId, entry };
  });
  const stash = commitDefinitions(library, writes);
  for (const node of nodes) {
    const link = node.data.stashLink;
    if (!link) continue;
    const edit = edits.get(linkKey(link));
    if (edit && node.id !== edit.node.id)
      graph = applyStashedEntry(graph, findStashEntry(stash, link)!, node, link);
  }
  return { graph, stash };
}

/** Refresh portable references once, after the entire edit is accepted. */
export function commitDefinitions(library: Stash, writes: readonly StashWrite[]) {
  const next = putStashEntries(library, writes);
  const edited = new Set(writes.flatMap((w) => (w.target === 'linked' ? [w.link.groupId] : [])));
  return edited.size ? refreshStashComposites(next, edited) : next;
}

// A derived library snapshot must not replace graph-local references with
// portable copies. Its dependencies are reconciled by refreshPolicyGraph.
function derivedPreparedChange(previous: StashEntry, next: StashEntry): boolean {
  if (
    !previous.profile ||
    !next.profile ||
    !['policy-group', 'proxy-chain'].includes(previous.profile.kind) ||
    previous.name !== next.name ||
    previous.draft?.description !== next.draft?.description
  )
    return false;
  try {
    return samePreparedDefinition(previous.profile, next.profile);
  } catch {
    return false;
  }
}
function detachedData(data: RuleNodeData) {
  const copy = { ...data };
  delete copy.stashLink;
  return copy;
}

/** Library-origin changes update only linked nodes; missing entries detach, retaining the last draft. */
export function syncStashEdits(
  graph: GraphState,
  before: Stash | undefined,
  after: Stash,
  scope?: ReadonlySet<string>,
): GraphState {
  let next = graph;
  const detached = new Set<string>();
  for (const node of graph.nodes) {
    const link = node.data.stashLink;
    if (!link || !isOutboundKind(node.data.kind) || (scope && !scope.has(link.groupId))) continue;
    const entry = findStashEntry(after, link);
    if (!entry) {
      detached.add(node.id);
      continue;
    }
    // On reopen a portable definition can be equal to its graph-local
    // equivalent. Compare against the saved snapshot before replacing node IDs.
    const previous = before
      ? findStashEntry(before, link)
      : ['policy-group', 'proxy-chain'].includes(node.data.kind)
        ? snapshotGraphEntry(graph, node, link.entryId)
        : undefined;
    if (
      entry === previous ||
      (previous && derivedPreparedChange(previous, entry)) ||
      (previous &&
        jsonEqual(
          [entry.name, entry.profile, entry.draft],
          [previous.name, previous.profile, previous.draft],
        ))
    )
      continue;
    next = applyStashedEntry(next, entry, node, link);
  }
  if (!detached.size) return next;
  const nodes = next.nodes.map((node) => {
    if (!detached.has(node.id)) return node;
    return { ...node, data: detachedData(node.data) };
  });
  return { ...next, nodes };
}

function mergeEditedFields<T extends object>(before: T, draft: T, latest: T): T {
  const merged = { ...latest };
  for (const key in draft) {
    if (Object.hasOwn(draft, key) && !jsonEqual(before[key], draft[key])) merged[key] = draft[key];
  }
  for (const key in before) {
    if (Object.hasOwn(before, key) && !Object.hasOwn(draft, key)) delete merged[key];
  }
  return merged;
}

/** Reapply only edited fields after a library refresh; keep layout and untouched settings. */
export function rebaseGraphDraft(
  before: GraphState,
  draft: GraphState,
  latest: GraphState,
): GraphState {
  const originals = new Map(before.nodes.map((node) => [node.id, node]));
  const refreshed = new Map(latest.nodes.map((node) => [node.id, node]));
  return {
    ...draft,
    nodes: draft.nodes.map((node) => {
      const old = originals.get(node.id),
        fresh = refreshed.get(node.id);
      if (!old || !fresh) return node;
      // Inline edits finish on blur. Detach so syncGraphEdits saves the entire
      // edit separately instead of writing it over a refreshed connection.
      if (conflictingOutboundEdit(old.data, node.data, fresh.data)) {
        const data = detachedData(node.data);
        data.label = suffixedName(data.label, ' (local edit)');
        return { ...node, data };
      }
      return {
        ...node,
        data: {
          ...mergeEditedFields(old.data, node.data, fresh.data),
          settings: mergeEditedFields(old.data.settings, node.data.settings, fresh.data.settings),
        },
      };
    }),
  };
}
