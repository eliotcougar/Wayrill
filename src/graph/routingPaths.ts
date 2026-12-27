import { RoutingPathAnalysis, RoutingPathError } from '@wayrill/core/routingPaths';
import { intersectPredicates as intersect } from '@wayrill/core/routingPredicates';
import type { CompiledRule, RoutingHop, RoutingInput } from './routingTrace';
import { LIMITS } from '../limits';
import { readRuleTable, routingRuleVariants, RuleFieldError, type TableRule } from './rules';
import { jsonArray } from './xrayJson';
import type { GraphState, RuleNode } from './types';

type Fields = Record<string, unknown>;
export { RoutingPathError };
export const intersectPredicates = (a: Fields, b: Fields): Fields | null =>
  intersect(a, b, LIMITS.maxPredicateTerms);

export function routingPaths(graph: GraphState, initialRules = 0) {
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
  // Allocate at entry. A shared filter can be reached through several parents.
  // Zero is reserved for fall-through. Explicit catch-all rules get ordinary IDs.
  let nextDecision = 1;
  let visits = 0,
    emitted = initialRules;
  const analysis = new RoutingPathAnalysis(LIMITS.maxPredicateTerms);
  let defaultTrace: RoutingHop[] | undefined;
  function expand(
    start: RuleNode,
    scope: Fields,
    options: {
      terminal: (node: RuleNode) => Fields;
      input?: RoutingInput;
      /** A separate authenticated TUN identity follows only explicit ambiguity paths. */
      tunAmbiguity?: { blockTag: string };
      project?: (node: RuleNode, row: TableRule) => Fields | Fields[];
      rootFallback?: boolean;
      implicitFallbackId?: string;
      defaultType?: boolean;
      onRule?: (node: RuleNode, row: TableRule, fields: Fields) => void;
    },
  ): CompiledRule[] {
    const rules: CompiledRule[] = [],
      active = new Set<string>();
    const visit = (
      node: RuleNode,
      guard: Fields,
      root = false,
      entering = 'inbound scope',
      trail: RoutingHop[] = [],
      decisions: number[] = [nextDecision++],
    ) => {
      if (++visits > LIMITS.maxPathVisits)
        throw new RoutingPathError(
          node.id,
          `${node.data.label}: routing path expansion exceeds ${LIMITS.maxPathVisits} steps. Reduce repeated branches.`,
        );
      if (node.data.kind !== 'routing-filter') {
        if (node.id === options.implicitFallbackId && !Object.keys(guard).length) {
          defaultTrace = trail;
          return;
        }
        if (++emitted > LIMITS.maxRoutingRules)
          throw new RoutingPathError(
            node.id,
            `${node.data.label}: expanded routing exceeds ${LIMITS.maxRoutingRules} rules.`,
          );
        rules.push({
          fields: {
            ...(options.defaultType === false ? {} : { type: 'field' }),
            ...guard,
            ...options.terminal(node),
          },
          input: options.input,
          trail,
          path: options.tunAmbiguity || !trail.length ? undefined : decisions,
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
      if (options.tunAmbiguity) {
        const policy = table.tunAmbiguity;
        const outputId = policy?.output || table.defaultOutput;
        const output = table.outputs.find((o) => o.id === outputId)?.name ?? outputId;
        const hop: RoutingHop = {
          filterId: node.id,
          ruleId: null,
          rule: 'Ambiguous TUN ownership',
          outputId: policy?.action === 'allow' ? outputId : '',
          output: policy?.action === 'allow' ? output : 'Block',
        };
        if (policy?.action === 'allow') {
          visit(
            connected(node, outputId),
            guard,
            false,
            `${node.data.label} / Ambiguous TUN ownership`,
            [...trail, hop],
            decisions,
          );
        } else {
          if (++emitted > LIMITS.maxRoutingRules)
            throw new RoutingPathError(node.id, 'Ambiguous TUN routing exceeds the rule limit.');
          rules.push({
            fields: { type: 'field', ...guard, outboundTag: options.tunAmbiguity.blockTag },
            input: options.input,
            trail: [...trail, hop],
          });
        }
        active.delete(node.id);
        return;
      }
      const path = { node, guard, entering };
      let matchedAll = false;
      for (const row of table.rules) {
        if (!row.enabled) continue;
        let projection: Fields | Fields[];
        try {
          projection = options.project?.(node, row) ?? routingRuleVariants(row);
        } catch (error) {
          if (error instanceof RoutingPathError) throw error;
          throw new RoutingPathError(
            node.id,
            error instanceof Error ? error.message : String(error),
            error instanceof RuleFieldError ? error.fieldKey : 'ruleTable',
            row.id,
          );
        }
        const variants = jsonArray(projection) ? projection : [projection];
        if (!variants.length) continue;
        const child = connected(node, row.output);
        analysis.forEachMatch(
          path,
          row,
          variants,
          child.data.kind === 'routing-filter',
          (intersection, fields) => {
            options.onRule?.(node, row, fields);
            const output = table.outputs.find((o) => o.id === row.output)?.name ?? row.output;
            visit(
              child,
              intersection,
              false,
              `${node.data.label} / ${row.name} → ${output}`,
              [
                ...trail,
                { filterId: node.id, ruleId: row.id, rule: row.name, outputId: row.output, output },
              ],
              [...decisions, nextDecision++],
            );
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
          [
            ...trail,
            {
              filterId: node.id,
              ruleId: null,
              rule: 'Unmatched traffic',
              outputId: table.defaultOutput,
              output:
                table.outputs.find((o) => o.id === table.defaultOutput)?.name ??
                table.defaultOutput,
            },
          ],
          [...decisions, 0],
        );
      active.delete(node.id);
    };
    visit(start, scope, true);
    return rules;
  }
  return {
    connected,
    expand,
    warnings: () => analysis.warnings(),
    get defaultTrace() {
      return defaultTrace;
    },
  };
}
