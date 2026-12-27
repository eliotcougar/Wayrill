import { jsonArray } from './xrayJson';
import { graphError, type Diagnostic } from './graphDiagnostics';
import { predicateIntersection, routingPredicateKeys } from './routingPredicates';

type Fields = Record<string, unknown>;
type Filter = { id: string; data: { label: string } };
type IncomingPath = { node: Filter; guard: Fields; entering: string; description?: string };
type Rule = { id: string; name: string };

export class RoutingPathError extends Error {
  constructor(
    public nodeId: string,
    message: string,
    public fieldKey = 'ruleTable',
    public rowId?: string,
  ) {
    super(message);
  }
}

// Both graph compilers cache each filter table for the entire walk. A row object
// identifies one rule across all its incoming paths, even when IDs repeat across filters.
class RoutingPathAnalysis {
  private readonly matched = new Set<Rule>();
  private readonly misses = new Map<Rule, { node: Filter; paths: Map<string, string> }>();

  constructor(private readonly maxTerms: number) {}

  forEachMatch(
    path: IncomingPath,
    row: Rule,
    variants: Fields[],
    childFilter: boolean,
    visit: (intersection: Fields, fields: Fields) => void,
  ) {
    const { node, entering, guard } = path;
    let matched = false;
    let inboundOnly = true;
    for (const projected of variants) {
      if (childFilter) {
        const extra = Object.keys(projected).filter(
          (k) =>
            !routingPredicateKeys.has(k) &&
            !['type', 'domainMatcher', 'outboundTag', 'balancerTag'].includes(k),
        );
        if (extra.length)
          throw new RoutingPathError(
            node.id,
            `${node.data.label}: ${row.name} has native ${extra.join(', ')} metadata that cannot be expanded across a child filter.`,
            'ruleTable',
            row.id,
          );
      }
      const fields = { ...projected };
      delete fields.outboundTag;
      delete fields.balancerTag;
      let intersection: Fields | string;
      try {
        intersection = predicateIntersection(guard, fields, this.maxTerms);
      } catch (e) {
        throw new RoutingPathError(
          node.id,
          `${node.data.label}: ${row.name} cannot combine its predicate with the path from ${entering} (${e instanceof Error ? e.message : String(e)}). Use different fields, identical opaque predicates, or compatible full/domain names and literal IP ranges.`,
          'ruleTable',
          row.id,
        );
      }
      if (typeof intersection === 'string') {
        if (intersection !== 'inboundTag') inboundOnly = false;
        continue;
      }
      matched = true;
      visit(intersection, fields);
    }
    // Alternatives within one row are ORed. A single match satisfies this path.
    if (matched) {
      this.matched.add(row);
      return;
    }
    const miss = this.misses.get(row) ?? { node, paths: new Map<string, string>() };
    path.description ??= `${entering} (${JSON.stringify(guard)})`;
    miss.paths.set(path.description, inboundOnly ? 'inboundTag' : 'ruleTable');
    this.misses.set(row, miss);
  }

  warnings(): Diagnostic[] {
    const issues: Diagnostic[] = [];
    for (const [row, { node, paths }] of this.misses) {
      const location = { nodeId: node.id, rowId: row.id };
      const label = `${node.data.label}: ${row.name}`;
      if (!this.matched.has(row) && [...paths.values()].every((field) => field === 'inboundTag')) {
        issues.push({
          ...location,
          severity: 'warning',
          code: 'excluded-inbounds',
          fieldKey: 'inboundTag',
          message: `${label} excludes every inbound reaching this rule.`,
        });
        continue;
      }
      for (const [path, fieldKey] of paths)
        issues.push({
          ...location,
          severity: 'warning',
          code: 'disjoint-path',
          fieldKey,
          message: `${label} cannot match the path from ${path}. Its predicates are disjoint.`,
        });
    }
    return issues;
  }
}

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

type DecisionRow = Rule & { enabled: boolean; matchAll: boolean; output: string };
type DecisionTable<Row> = {
  outputs: { id: string; name: string }[];
  defaultOutput: string;
  rules: Row[];
  tunAmbiguity?: { action: 'block' | 'allow'; output: string };
};

/** Expand once in rule order. Each backend lowers the same guarded decisions. */
export function createRoutingPaths<
  Node extends Filter & { data: { kind: string } },
  Row extends DecisionRow,
>(
  graph: {
    nodes: Node[];
    edges: { source: string; sourceHandle?: string | null; target: string }[];
  },
  limits: { maxPathVisits: number; maxRoutingRules: number; maxPredicateTerms: number },
  readTable: (node: Node) => DecisionTable<Row>,
  defaultProjection: (row: Row) => Fields[],
  initialRules = 0,
) {
  const byId = new Map(graph.nodes.map((n) => [n.id, n])),
    edges = new Map<string, string[]>();
  for (const edge of graph.edges) {
    const key = `${edge.source}\0${edge.sourceHandle}`;
    edges.set(key, [...(edges.get(key) ?? []), edge.target]);
  }
  const connected = (node: Node, port: string) => {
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
  const tables = new Map<Node, DecisionTable<Row>>();
  // Allocate at entry. A shared filter can be reached through several parents.
  // Zero is reserved for fall-through. Explicit catch-all rules get ordinary IDs.
  let nextDecision = 1;
  let visits = 0,
    emitted = initialRules;
  const analysis = new RoutingPathAnalysis(limits.maxPredicateTerms);
  let defaultTrace: RoutingHop[] | undefined;
  function expand(
    start: Node,
    scope: Fields,
    options: {
      terminal: (node: Node) => Fields;
      input?: RoutingInput;
      /** A separate authenticated TUN identity follows only explicit ambiguity paths. */
      tunAmbiguity?: { blockTag: string };
      project?: (node: Node, row: Row) => Fields | Fields[];
      rootFallback?: boolean;
      implicitFallbackId?: string;
      defaultType?: boolean;
      onRule?: (node: Node, row: Row, fields: Fields) => void;
    },
  ): CompiledRule[] {
    const rules: CompiledRule[] = [],
      active = new Set<string>();
    const visit = (
      node: Node,
      guard: Fields,
      root = false,
      entering = 'inbound scope',
      trail: RoutingHop[] = [],
      decisions: number[] = [nextDecision++],
    ) => {
      if (++visits > limits.maxPathVisits)
        throw new RoutingPathError(
          node.id,
          `${node.data.label}: routing path expansion exceeds ${limits.maxPathVisits} steps. Reduce repeated branches.`,
        );
      if (node.data.kind !== 'routing-filter') {
        if (node.id === options.implicitFallbackId && !Object.keys(guard).length) {
          defaultTrace = trail;
          return;
        }
        if (++emitted > limits.maxRoutingRules)
          throw new RoutingPathError(
            node.id,
            `${node.data.label}: expanded routing exceeds ${limits.maxRoutingRules} rules.`,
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
        table = readTable(node);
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
          if (++emitted > limits.maxRoutingRules)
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
          projection = options.project?.(node, row) ?? defaultProjection(row);
        } catch (error) {
          if (error instanceof RoutingPathError) throw error;
          const { message, fieldKey } = graphError(error);
          throw new RoutingPathError(node.id, message, fieldKey, row.id);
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
