import type { RemoteLayout } from './remoteDocument';
import { jsonArray, jsonRecord, jsonEqual } from './graph/xrayJson';
import {
  createUserWorkspace,
  sameSet,
  setContent,
  stable,
  type UserWorkspace,
  type UserLibrary,
} from './users/model';
import { userNodeId } from './users/view';

// A tag (or listener for untagged inputs) identifies a candidate. The complete
// entry must still match. Array offsets alone never establish identity.
function endpoints(config: Record<string, unknown>) {
  const byKey = new Map<string, { id: string; raw: unknown } | null>();
  for (const [section, prefix] of [
    ['inbounds', 'native-in-'],
    ['outbounds', 'native-out-'],
  ] as const) {
    const entries = config[section];
    if (!jsonArray(entries)) continue;
    entries.forEach((raw, i) => {
      if (!jsonRecord(raw)) return;
      const key =
        prefix +
        stable(raw.tag || (section === 'inbounds' ? [raw.listen, raw.port, raw.protocol] : raw));
      byKey.set(key, byKey.has(key) ? null : { id: prefix + i, raw });
    });
  }
  return byKey;
}

export function recoverPresentation(
  previous: Record<string, unknown>,
  current: Record<string, unknown>,
  saved: UserWorkspace,
  layout: RemoteLayout,
  library: UserLibrary,
) {
  const ids = new Map<string, string>();
  const now = endpoints(current);
  for (const [key, old] of endpoints(previous)) {
    const match = now.get(key);
    if (old && match && jsonEqual(old.raw, match.raw)) ids.set(old.id, match.id);
  }
  for (const [id, section] of [
    ['native-routing', 'routing'],
    ['native-dns', 'dns'],
    ['native-observatory', 'observatory'],
  ] as const) {
    if (previous[section] && jsonEqual(previous[section], current[section])) ids.set(id, id);
  }

  const users = createUserWorkspace(current, library);
  function bindings(workspace: UserWorkspace) {
    const index = new Map<string, string[]>();
    for (const { set, inbound } of workspace.bindings) {
      const inputs = index.get(set) ?? [];
      inputs.push('native-in-' + inbound);
      index.set(set, inputs);
    }
    return index;
  }
  const before = bindings(saved),
    after = bindings(users);
  const taken = new Map(users.sets.map((set) => [set.id, set]));
  const existing = new Map(library.sets.map((set) => [set.id, set]));
  const labels = new Map<string, string>();
  const originals = new Map<string, UserWorkspace['sets'][number] | null>();
  for (const set of saved.sets) {
    const key = setContent(set);
    originals.set(key, originals.has(key) ? null : set);
  }
  for (const set of users.sets) {
    const old = originals.get(setContent(set));
    if (!old) continue;
    const oldInputs = (before.get(old.id) ?? []).map((id) => ids.get(id)).sort();
    const inputs = (after.get(set.id) ?? []).sort();
    if (!oldInputs.length || !jsonEqual(oldInputs, inputs)) continue;
    const conflict = existing.get(old.id);
    if ((conflict && !sameSet(conflict, old)) || (taken.has(old.id) && taken.get(old.id) !== set))
      continue;
    labels.set(set.id, old.id);
    ids.set(userNodeId(old.id), userNodeId(old.id));
    set.id = old.id;
    set.name = old.name;
    set.users.forEach((user, index) => {
      user.name = old.users[index].name;
      user.id = old.users[index].id;
    });
  }
  for (const binding of users.bindings) binding.set = labels.get(binding.set) ?? binding.set;
  const positions: RemoteLayout['positions'] = {};
  for (const [old, id] of ids)
    if (Object.hasOwn(layout.positions, old)) positions[id] = layout.positions[old];
  const shown = layout.shown.flatMap((id) => ids.get(id) ?? []);
  return {
    users,
    layout: {
      positions,
      shown,
      ...(ids.size && layout.viewport ? { viewport: layout.viewport } : {}),
    },
  };
}
