import { effectiveRoutingFields, routingConditionFields, routingRuleFields } from './routingFields';
import { boundedText } from './text';
import { cloneJson, jsonRecord, jsonArray } from './xrayJson';

export const lines = (v: unknown) =>
  jsonArray(v) ? v.map(String).join('\n') : typeof v === 'string' ? v : '';

type Destination = 'outboundTag' | 'balancerTag';
type Tagged = { id: string; data: { settings: Record<string, unknown> } };

// Native lookup is first-match, with independent namespaces. Hidden outbounds
// have no ports. Explicit destinations and fallbacks are always materialized.
export class Destinations<N extends Tagged> {
  private readonly byTag = {
    outboundTag: new Map<string, N>(),
    balancerTag: new Map<string, N>(),
  };
  private first?: N;

  add(type: Destination, node: N) {
    const { tag } = node.data.settings;
    if (type === 'outboundTag') this.first ??= node;
    const index = this.byTag[type];
    if (typeof tag === 'string' && !index.has(tag)) index.set(tag, node);
  }

  fallback(tag: unknown) {
    const target = typeof tag === 'string' && this.byTag.outboundTag.get(tag);
    if (!target) throw new Error('A balancer fallback references a missing outbound.');
    return target.id;
  }

  routing(rules: unknown[], resolveInternal: (tag: string, index: number) => N | undefined) {
    const named: { id: string; name: string }[] = [];
    const connections = new Map<string, N>();
    const ports = new Map<string, string>();
    const targetPort = (type: Destination, tag: string) => {
      const key = type + ':' + tag;
      const existing = ports.get(key);
      if (existing) return existing;
      const target =
        this.byTag[type].get(tag) ??
        (type === 'outboundTag' ? resolveInternal(tag, named.length) : undefined);
      if (!target) throw new Error('A routing rule references a missing destination.');
      const port = `route-${named.length}`;
      named.push({ id: port, name: boundedText(tag, 64) || 'Default outbound' });
      ports.set(key, port);
      connections.set(port, target);
      return port;
    };
    const rows = rules.map((raw, i) => importRow(raw, i, targetPort));
    const first = this.first;
    let defaultOutput = 'native-default';
    if (first) defaultOutput = targetPort('outboundTag', String(first.data.settings.tag));
    else named.push({ id: defaultOutput, name: 'No default outbound' });
    // Different namespaces may legally share a tag. Keep display names unique.
    const names = new Set<string>();
    for (const o of named) {
      const base = o.name;
      let i = 2;
      while (names.has(o.name.toLowerCase())) {
        const suffix = ` (${i++})`;
        o.name = boundedText(base, 64 - suffix.length) + suffix;
      }
      names.add(o.name.toLowerCase());
    }

    return { table: { outputs: named, rules: rows, defaultOutput }, connections };
  }
}

export type ImportedTable = ReturnType<Destinations<Tagged>['routing']>['table'];

function importRow(
  raw: unknown,
  i: number,
  targetPort: (type: Destination, tag: string) => string,
) {
  if (!jsonRecord(raw)) throw new Error('Every routing rule must be an object.');
  const type =
    typeof raw.balancerTag === 'string' && raw.balancerTag ? 'balancerTag' : 'outboundTag';
  if (raw.outboundTag && raw.balancerTag)
    throw new Error('A rule with both destination types must be resolved before visual import.');
  if (typeof raw[type] !== 'string' || !raw[type])
    throw new Error('Every routing rule needs an outboundTag or balancerTag.');
  const conditions: Record<string, string> = {};
  const effective = effectiveRoutingFields(raw);
  for (const f of routingConditionFields)
    if (effective[f.key] !== undefined)
      conditions[f.key] = f.list
        ? lines(effective[f.key])
        : f.key === 'attrs'
          ? JSON.stringify(effective[f.key])
          : String(effective[f.key]);
  const row = {
    id: `native-rule-${i}`,
    name: `Rule ${i + 1}`,
    enabled: true,
    output: targetPort(type, String(raw[type])),
    conditions,
    targetMatch: 'all' as const,
    matchAll: !Object.values(conditions).some((v) => v.trim()),
    native: { version: 1 as const, original: cloneJson(raw), projection: {} },
  };
  row.native.projection = routingRuleFields(row);
  return row;
}
