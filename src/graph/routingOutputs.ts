import { isOutboundKind } from './outbounds';
import { newPresetOutput, type PresetBindings } from './routingPresets';
import type { NamedOutput } from './rules';
import type { GraphState, RuleNode } from './types';
import { ownValue } from './xrayJson';

export type TrafficRole = NamedOutput &
  ({ kind: 'port' } | { kind: 'outbound' | 'balancer'; tag: string });

export function indexRoutingOutputs(graph: GraphState, source: string, outputs: NamedOutput[]) {
  const nodes = new Map(graph.nodes.map((node) => [node.id, node]));
  const targets = new Map<string, RuleNode | null | undefined>();
  let connected = false;
  for (const edge of graph.edges) {
    if (edge.source !== source) continue;
    connected = true;
    const id = edge.sourceHandle;
    if (id) targets.set(id, targets.has(id) ? null : nodes.get(edge.target));
  }
  const options = outputs.map(({ id, name }) => {
    const target = targets.get(id);
    const destination =
      target === null ? 'Multiple connections' : (target?.data.label ?? 'Not connected');
    return { id, name, target, label: `${name || 'Unnamed output'} → ${destination}` };
  });
  return { connected, options };
}

type OutputOption = ReturnType<typeof indexRoutingOutputs>['options'][number];

function matchesRole(target: RuleNode | null | undefined, tag: string) {
  const kind = target?.data.kind;
  if (tag === 'direct') return kind === 'direct-outbound';
  if (tag === 'block') return kind === 'block-outbound';
  return (
    tag === 'proxy' &&
    kind !== undefined &&
    isOutboundKind(kind) &&
    kind !== 'direct-outbound' &&
    kind !== 'block-outbound'
  );
}

function suggestOutput(options: OutputOption[], role: TrafficRole) {
  const name = (role.kind === 'port' ? role.name : role.tag).trim().toLowerCase();
  let matches = options.filter((option) => {
    const named = option.name.trim().toLowerCase() === name;
    if (role.kind === 'port') return option.id === role.id || named;
    const target = option.target?.data;
    if (!target) return named;
    const balancer = target.kind === 'policy-group';
    const tagged =
      balancer === (role.kind === 'balancer') &&
      isOutboundKind(target.kind) &&
      target.settings.tag === role.tag;
    return tagged || (named && (role.kind !== 'balancer' || balancer));
  });
  // A case-insensitive label match must never suggest a contradictory route.
  // Only exact conventional tags can infer a destination without a label.
  if (role.kind !== 'balancer' && ['proxy', 'direct', 'block'].includes(name)) {
    if (!matches.length && role.kind === 'outbound' && role.tag === name)
      matches = options.filter(({ target }) => matchesRole(target, name));
    if (
      matches.some(
        ({ target }) => target && isOutboundKind(target.data.kind) && !matchesRole(target, name),
      )
    )
      return '';
  }
  if (!matches.length) return undefined;
  return matches.length === 1 && matches[0].target !== null ? matches[0].id : '';
}

export function resolveTrafficOutputs(
  options: OutputOption[],
  roles: TrafficRole[],
  choices: PresetBindings,
  { saved, fixed = false }: { saved?: PresetBindings; fixed?: boolean } = {},
): PresetBindings {
  const ids = new Set(options.map(({ id }) => id));
  return Object.fromEntries(
    roles.map((role) => {
      const choice = ownValue(choices, role.id);
      const previous = ownValue(saved, role.id);
      if (choice !== undefined)
        return [role.id, ids.has(choice) || (!fixed && choice === newPresetOutput) ? choice : ''];
      if (previous && ids.has(previous)) return [role.id, previous];
      return [role.id, suggestOutput(options, role) ?? (fixed ? '' : newPresetOutput)];
    }),
  );
}
