import { jsonEqual, jsonRecord } from './xrayJson';
import { resolveGraph } from './defaults';
import { isOutboundKind } from '@wayrill/core/profileImport';
import { readRuleTable, tableSettings } from './rules';
import type { GraphState, RuleNode, RuleNodeData } from './types';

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
  merge: (before: T, draft: T, latest: T) => T = fields,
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
    const value =
      original && edit && now ? merge(original, edit, now) : fields(original, edit, now);
    return value === undefined ? [] : [value];
  });
}

// First-match order is policy. If both editors changed it differently, merging
// their arrays by appending the missing IDs could silently move a blocking rule.
function orderedRows<T extends { id: string }>(before: T[], draft: T[], latest: T[]) {
  const ids = (items: T[]) => items.map((item) => item.id);
  fields(ids(before), ids(draft), ids(latest));
  // The match and its destination are one decision. Combining two different
  // edits to the same row could forward traffic neither author intended.
  return rows(before, draft, latest, (original, edit, now) => {
    if (jsonEqual(original, edit)) return now;
    if (jsonEqual(original, now) || jsonEqual(edit, now)) return edit;
    return conflict();
  });
}

function filterDraft({ settings }: RuleNodeData) {
  const extra = { ...settings };
  for (const key of ['outputs', 'rules', 'defaultOutput', 'ruleSource', 'tunAmbiguity'])
    delete extra[key];
  const { outputs: ports, rules: entries, ...policy } = readRuleTable(settings);
  return { ports, entries, policy, extra };
}

function mergeNode(before: RuleNode, draft: RuleNode, latest: RuleNode): RuleNode {
  if (before.data.kind !== latest.data.kind && !jsonEqual(before.data, draft.data)) conflict();
  if (conflictingOutboundEdit(before.data, draft.data, latest.data)) conflict();
  if (
    before.data.kind !== 'routing-filter' ||
    draft.data.kind !== before.data.kind ||
    latest.data.kind !== before.data.kind ||
    jsonEqual(before.data.settings, draft.data.settings) ||
    jsonEqual(before.data.settings, latest.data.settings)
  )
    return fields(before, draft, latest);

  const base = filterDraft(before.data),
    edit = filterDraft(draft.data),
    now = filterDraft(latest.data);
  const settings = tableSettings(
    {
      ...fields(base.policy, edit.policy, now.policy),
      outputs: orderedRows(base.ports, edit.ports, now.ports),
      rules: orderedRows(base.entries, edit.entries, now.entries),
    },
    fields(base.extra, edit.extra, now.extra),
  );
  // Independently valid edits can combine into a dangling output or source.
  readRuleTable(settings);
  const withTable = (node: RuleNode) => ({ ...node, data: { ...node.data, settings } });
  return fields(withTable(before), withTable(draft), withTable(latest));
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
    nodes: rows(nodes(before), nodes(draft), nodes(latest), mergeNode),
    edges: rows(before.edges, draft.edges, latest.edges),
  };
}
