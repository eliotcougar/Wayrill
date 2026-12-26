import type { Diagnostic } from './graphDiagnostics';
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
export class RoutingPathAnalysis {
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
