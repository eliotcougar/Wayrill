import { isProfileNode } from '@wayrill/core/profileImport';
import { readPolicySources, type PolicyReference } from '../graph/policySources';
import { readProxyChain } from '../graph/proxyChains';
import type { GraphState } from '../graph/types';
import type { Profile, Stash } from './import';

type Reference = (groupId: string, entryId?: string) => void;

/** Export follows live subscriptions. Restore must also remap references embedded
 * in frozen membership snapshots, even if the subscription has since changed. */
export function visitProfileReferences(
  profile: Profile,
  onReference: Reference,
  scope: 'live' | 'stored',
  depth = 0,
) {
  if (depth >= 16 || (profile.kind !== 'policy-group' && profile.kind !== 'proxy-chain')) return;
  const reference = (ref: PolicyReference) => {
    if (ref.type !== 'profile') return;
    if (ref.source) onReference(ref.source.groupId, ref.source.entryId);
    visitProfileReferences(ref.profile, onReference, scope, depth + 1);
  };
  const data = { ...profile, label: '', description: '' };
  if (profile.kind === 'proxy-chain') {
    for (const step of readProxyChain(data).steps) reference(step.outbound);
    return;
  }
  // Older profiles can omit the default policy, which has no Stash links.
  if (!Object.hasOwn(profile.settings, 'sources')) return;
  const sources = readPolicySources(data);
  for (const ref of sources.manual) reference(ref);
  if (sources.fallback) reference(sources.fallback);
  for (const sub of sources.subscriptions) {
    onReference(sub.groupId);
    if (scope === 'stored') sub.entries.forEach(reference);
  }
}

/** Include referenced entries and complete dynamic subscription pools, not unrelated groups. */
export function graphDependencies(
  graph: GraphState,
  stash: Stash,
  wholeGroups = new Set<string>(),
  profiles: readonly Profile[] = [],
  onReference?: Reference,
): Stash {
  const groups = new Map(stash.groups.map((g) => [g.id, g]));
  const selected = new Map<string, Set<string>>();
  const visited = new Set<Profile>();
  const entry = (groupId: string, entryId?: string) => {
    onReference?.(groupId, entryId);
    const group = groups.get(groupId);
    if (!group) return;
    if (entryId === undefined) wholeGroups.add(groupId);
    const ids = selected.get(groupId) ?? new Set<string>();
    selected.set(groupId, ids);
    for (const row of group.entries) {
      if ((entryId !== undefined && row.id !== entryId) || ids.has(row.id)) continue;
      ids.add(row.id);
      if (row.profile) visit(row.profile);
      if (row.draft) visit(row.draft);
    }
  };
  const visit = (profile: Profile) => {
    if (visited.has(profile)) return;
    visited.add(profile);
    visitProfileReferences(profile, entry, 'live');
  };
  for (const group of [...wholeGroups]) entry(group);
  for (const profile of profiles) visit(profile);
  for (const node of graph.nodes) {
    if (node.data.stashLink) entry(node.data.stashLink.groupId, node.data.stashLink.entryId);
    if (isProfileNode(node.data)) visit(node.data);
  }
  return {
    ...stash,
    groups: stash.groups
      .filter((g) => selected.has(g.id))
      .map((g) => ({ ...g, entries: g.entries.filter((e) => selected.get(g.id)!.has(e.id)) })),
  };
}
