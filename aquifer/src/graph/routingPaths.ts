import {
  createRoutingPaths,
  RoutingPathError,
  type CompiledRule,
  type RoutingHop,
} from '@wayrill/core/routingPaths';
import { intersectPredicates as intersect } from '@wayrill/core/routingPredicates';
import { LIMITS } from '../limits';
import { captureRuleVariants, readRuleTable, type TableRule } from './rules';
import type { GraphState, RuleNode } from './types';

export { RoutingPathError } from '@wayrill/core/routingPaths';
type Fields = Record<string, unknown>;
export const intersectPredicates = (a: Fields, b: Fields): Fields | null =>
  intersect(a, b, LIMITS.maxPredicateTerms);

export function routingPaths(graph: GraphState) {
  return createRoutingPaths<RuleNode, TableRule>(
    graph,
    LIMITS,
    (node) => readRuleTable(node.data.settings),
    captureRuleVariants,
  );
}

/** Stock Xray retries IP rules only if no rule matched at all. In particular
 * a port guard inherited from a parent can turn a child's miss into a match. */
export function stockRoutingRules(decisions: CompiledRule[], strategy: unknown, firstTag: unknown) {
  const rules: Fields[] = [];
  const retry = String(strategy).toLowerCase() === 'ipifnonmatch';
  // Count earlier IP alternatives at each fork. A different explicit branch
  // in the parent cannot displace the choice to enter this child.
  const alternatives = new Map<string, number>();
  let ipRules = 0;
  for (const decision of decisions) {
    const { fields, path, trail } = decision;
    if (retry && path && trail) {
      let prefix = String(path[0]);
      let retries = 0;
      let fallback: RoutingHop | undefined;
      for (const [i, hop] of trail.entries()) {
        const branch = path[i + 1];
        const count = alternatives.get(prefix) ?? 0;
        if (branch === 0 && count) {
          retries += count;
          fallback = hop;
        } else if (branch && fields.ip) alternatives.set(prefix, count + 1);
        prefix += '/' + branch;
      }
      if (fields.ip) ipRules++;
      else if (fallback) {
        // Leaving the final miss to Xray is equivalent only if every earlier
        // IP rule may participate and the first outbound is the same.
        if (
          decision === decisions.at(-1) &&
          path.at(-1) === 0 &&
          retries === ipRules &&
          fields.outboundTag &&
          fields.outboundTag === firstTag &&
          !fields.ruleTag
        )
          continue;
        throw new RoutingPathError(
          fallback.filterId,
          'Stock Xray would select the unmatched output before checking IP rules with IPIfNonMatch. Use IPOnDemand or move the IP rules into a flat filter with the first outbound as its default.',
        );
      }
    }
    rules.push(
      fields.balancerTag && Object.keys(fields).length === 1
        ? { network: 'tcp,udp', ...fields }
        : fields,
    );
  }
  return rules;
}
