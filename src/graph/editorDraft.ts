import { jsonEqual, jsonRecord } from './xrayJson';
import { resolveGraph } from './defaults';
import { isOutboundKind } from '@wayrill/core/profileImport';
import type { GraphState, RuleNodeData } from './types';

/** Settings and native configuration together describe one endpoint and its credentials. */
export function conflictingOutboundEdit(
  before: RuleNodeData,
  draft: RuleNodeData,
  latest: RuleNodeData,
) {
  if (!isOutboundKind(before.kind)) return false;
  const same = (a: RuleNodeData, b: RuleNodeData) =>
    a.kind === b.kind &&
    jsonEqual(a.settings, b.settings) &&
    jsonEqual(a.native, b.native) &&
    jsonEqual(a.overrides ?? [], b.overrides ?? []) &&
    jsonEqual(a.stashLink, b.stashLink);
  return !same(before, draft) && !same(before, latest) && !same(draft, latest);
}

const conflict = (): never => {
  throw new Error(
    'This configuration changed while this editor was open. Your draft is preserved; reopen the editor to use the current configuration.',
  );
};

/** Unedited fields follow refreshes; conflicting authored values require a new draft. */
function fields<T>(before: T, draft: T, latest: T): T {
  if (jsonEqual(before, draft)) return latest;
  if (jsonEqual(before, latest) || jsonEqual(draft, latest)) return draft;
  if (!jsonRecord(before) || !jsonRecord(draft) || !jsonRecord(latest)) return conflict();
  const result = { ...latest };
  const merged: Record<string, unknown> = result;
  const keys = new Set([...Object.keys(before), ...Object.keys(draft), ...Object.keys(latest)]);
  for (const key of keys) {
    const value = fields(before[key], draft[key], latest[key]);
    if (value === undefined) delete merged[key];
    else
      Object.defineProperty(merged, key, {
        value,
        enumerable: true,
        writable: true,
        configurable: true,
      });
  }
  return result;
}

function rows<T extends { id: string }>(
  before: T[],
  draft: T[],
  latest: T[],
  check?: (before: T, draft: T, latest: T) => void,
): T[] {
  const originals = new Map(before.map((row) => [row.id, row]));
  const edits = new Map(draft.map((row) => [row.id, row]));
  const current = new Map(latest.map((row) => [row.id, row]));
  const order = jsonEqual(
    before.map((row) => row.id),
    draft.map((row) => row.id),
  )
    ? [...current.keys(), ...edits.keys()]
    : [...edits.keys(), ...current.keys()];
  return [...new Set(order)].flatMap((id) => {
    const original = originals.get(id),
      edit = edits.get(id),
      now = current.get(id);
    if (original && edit && now) check?.(original, edit, now);
    const value = fields(original, edit, now);
    return value === undefined ? [] : [value];
  });
}

/** Commit an atomic modal draft without replacing changes made while it was open. */
export function commitEditorDraft(
  before: GraphState,
  draft: GraphState,
  latest: GraphState,
): GraphState {
  const metadata = ({ nodes: _nodes, edges: _edges, ...rest }: GraphState) => rest;
  const merged = fields(metadata(before), metadata(draft), metadata(latest));
  // Materialize inherited values against the same defaults on all three sides.
  // Changing a global default does not edit every server that inherits it.
  const nodes = (graph: GraphState) =>
    graph.defaults &&
    merged.defaults &&
    !jsonEqual(graph.defaults.settings, merged.defaults.settings)
      ? resolveGraph({ ...graph, defaults: merged.defaults }).nodes
      : graph.nodes;
  return {
    ...merged,
    nodes: rows(nodes(before), nodes(draft), nodes(latest), (before, draft, latest) => {
      if (before.data.kind !== latest.data.kind && !jsonEqual(before.data, draft.data)) conflict();
      if (conflictingOutboundEdit(before.data, draft.data, latest.data)) conflict();
    }),
    edges: rows(before.edges, draft.edges, latest.edges),
  };
}
