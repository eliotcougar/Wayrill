/** Display names and editor IDs stay outside the configuration. */
export type RoutingHop = {
  filterId: string;
  ruleId: string | null;
  rule: string;
  outputId: string;
  output: string;
};
export type RoutingInput = { nodeId: string; port: string };

/** A rule stays together with its decisions through scope splitting and cloning.
 * Only fields and (for the bundled router) numeric decisions reach Xray. */
export type CompiledRule = {
  fields: Record<string, unknown>;
  input?: RoutingInput;
  trail?: RoutingHop[];
  path?: number[];
  required?: number[];
};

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
