import { createRoutingPaths } from '@wayrill/core/routingPaths';
import { intersectPredicates as intersect } from '@wayrill/core/routingPredicates';
import { LIMITS } from '../limits';
import { routingRuleVariants, readRuleTable, type TableRule } from './rules';
import type { GraphState, RuleNode } from './types';

export { RoutingPathError } from '@wayrill/core/routingPaths';
type Fields = Record<string, unknown>;
export const intersectPredicates = (a: Fields, b: Fields): Fields | null =>
  intersect(a, b, LIMITS.maxPredicateTerms);

export function routingPaths(graph: GraphState, initialRules = 0) {
  return createRoutingPaths<RuleNode, TableRule>(
    graph,
    LIMITS,
    (node) => readRuleTable(node.data.settings),
    routingRuleVariants,
    initialRules,
  );
}
