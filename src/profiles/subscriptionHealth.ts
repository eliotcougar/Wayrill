import { mapChanged } from '@wayrill/core/collections';
import { policyProfileId } from '../graph/profileIdentity';
import { protectedSubscriptionEntries, stashLinkKey } from './subscriptionReferences';
import { newTestCycle, type HealthObservation } from './subscriptionState';
import type { GraphState } from '../graph/types';
import type { Stash } from './import';
import { reusePolicyMembership } from '../graph/policySources';

/** Results are conditional on exact connection identity, not a name or a row index. */
export function applySubscriptionHealth(
  stash: Stash,
  graph: GraphState,
  groupId: string,
  observations: HealthObservation[],
  removeDead: boolean,
): Stash {
  const updates = new Map(observations.map((r) => [r.entryId, r.health]));
  const protectedIds = removeDead ? protectedSubscriptionEntries(stash, graph) : new Set<string>();
  const groups = mapChanged(stash.groups, (group) => {
    if (group.id !== groupId) return group;
    // A legacy scan has a start time but no identity. Resume with a fresh pass.
    const testCycleId =
      group.testCycleId ??
      (group.testCycleAt !== undefined ? newTestCycle().testCycleId : undefined);
    const entries: typeof group.entries = [];
    let changed = false;
    for (const entry of group.entries) {
      const health = updates.get(entry.id);
      if (!health || !entry.profile || policyProfileId(entry.profile) !== health.profileId) {
        entries.push(entry);
        continue;
      }
      changed = true;
      if (
        removeDead &&
        health.status === 'dead' &&
        !entry.locked &&
        !entry.manual &&
        !protectedIds.has(stashLinkKey({ groupId, entryId: entry.id }))
      )
        continue;
      entries.push({ ...entry, health: { ...health, cycleId: testCycleId } });
    }
    if (!changed) return group;
    const next = { ...group, testCycleId, entries };
    if (entries.length === group.entries.length) reusePolicyMembership(group, next);
    return next;
  });
  return groups === stash.groups ? stash : { ...stash, groups };
}
