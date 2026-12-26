import { RoutingPathAnalysis, RoutingPathError } from '@wayrill/core/routingPaths';
import { intersectPredicates as intersect } from '@wayrill/core/routingPredicates';
import { LIMITS } from '../limits';
import { readRuleTable, type TableRule } from './rules';
import type { GraphState, RuleNode } from './types';

type Fields = Record<string, unknown>;
export { RoutingPathError };
export const intersectPredicates = (a: Fields, b: Fields): Fields | null =>
  intersect(a, b, LIMITS.maxPredicateTerms);

export function routingPaths(graph: GraphState) {
  const byId = new Map(graph.nodes.map((n) => [n.id, n])),
    edges = new Map<string, string[]>();
  for (const edge of graph.edges) {
    const key = `${edge.source}\0${edge.sourceHandle}`;
    edges.set(key, [...(edges.get(key) ?? []), edge.target]);
  }
  const connected = (node: RuleNode, port: string) => {
    const targets = edges.get(`${node.id}\0${port}`) ?? [],
      target = targets.length === 1 && byId.get(targets[0]);
    if (!target)
      throw new RoutingPathError(
        node.id,
        `${node.data.label}: Connect the ${port} output to exactly one destination.`,
      );
    return target;
  };
  // One compiler invocation can enter the same filter through many branches.
  const tables = new Map<RuleNode, ReturnType<typeof readRuleTable>>();
  let visits = 0,
    emitted = 0;
  const analysis = new RoutingPathAnalysis(LIMITS.maxPredicateTerms);
  function expand(
    start: RuleNode,
    scope: Fields,
    options: {
      terminal: (node: RuleNode) => Fields;
      project: (node: RuleNode, row: TableRule) => Fields[];
      rootFallback?: boolean;
      implicitFallbackId?: string;
      defaultType?: boolean;
    },
  ): Fields[] {
    const rules: Fields[] = [],
      active = new Set<string>();
    const visit = (node: RuleNode, guard: Fields, root = false, entering = 'inbound scope') => {
      if (++visits > LIMITS.maxPathVisits)
        throw new RoutingPathError(
          node.id,
          `${node.data.label}: routing path expansion exceeds ${LIMITS.maxPathVisits} steps. Reduce repeated branches.`,
        );
      if (node.data.kind !== 'routing-filter') {
        if (node.id === options.implicitFallbackId && !Object.keys(guard).length) return;
        if (++emitted > LIMITS.maxRoutingRules)
          throw new RoutingPathError(
            node.id,
            `${node.data.label}: expanded routing exceeds ${LIMITS.maxRoutingRules} rules.`,
          );
        rules.push({
          ...(options.defaultType === false ? {} : { type: 'field' }),
          ...guard,
          ...options.terminal(node),
        });
        return;
      }
      if (active.has(node.id))
        throw new RoutingPathError(node.id, `${node.data.label}: routing filter cycle detected.`);
      active.add(node.id);
      let table = tables.get(node);
      if (!table) {
        table = readRuleTable(node.data.settings);
        tables.set(node, table);
      }
      const path = { node, guard, entering };
      let matchedAll = false;
      for (const row of table.rules) {
        if (!row.enabled) continue;
        const variants = options.project(node, row);
        if (!variants.length) continue;
        const child = connected(node, row.output);
        analysis.forEachMatch(
          path,
          row,
          variants,
          child.data.kind === 'routing-filter',
          (intersection) => {
            const output = table.outputs.find((o) => o.id === row.output)?.name ?? row.output;
            visit(child, intersection, false, `${node.data.label} / ${row.name} → ${output}`);
          },
        );
        if (row.matchAll) {
          matchedAll = true;
          break;
        }
      }
      if (!matchedAll && (!root || options.rootFallback !== false))
        visit(
          connected(node, table.defaultOutput),
          guard,
          false,
          `${node.data.label} / Unmatched traffic`,
        );
      active.delete(node.id);
    };
    visit(start, scope, true);
    return rules;
  }
  return { connected, expand, warnings: () => analysis.warnings() };
}
