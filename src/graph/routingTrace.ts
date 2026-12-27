import type { CompiledRule, RoutingHop, RoutingInput } from '@wayrill/core/routingPaths';

export type { CompiledRule, RoutingHop, RoutingInput } from '@wayrill/core/routingPaths';

export function emitRouting(rules: CompiledRule[], domainStrategy: unknown) {
  const activityInputs: Record<string, RoutingInput> = {};
  const traces: Record<string, RoutingHop[]> = {};
  const routingPredicates: Record<string, number[]> = {};
  const ip = new Set<number>(),
    fallbacks = new Set<number>();
  if (String(domainStrategy).toLowerCase() === 'ipifnonmatch') {
    for (const { fields, path } of rules) {
      if (!path) continue;
      if (fields.ip) ip.add(path[0]);
      if (path.includes(0)) fallbacks.add(path[0]);
    }
  }
  const fields = rules.map(({ fields, input, trail, path, required }, index) => {
    if (input) activityInputs[index] = input;
    if (required?.length) routingPredicates[index] = required;
    if (trail?.length) traces[index] = trail;
    if (path && ip.has(path[0]) && fallbacks.has(path[0]) && (fields.ip || path.includes(0)))
      return { ...fields, wayrillPath: path };
    return fields;
  });
  return { fields, activityInputs, traces, routingPredicates };
}
