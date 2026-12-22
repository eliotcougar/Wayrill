import {
  routingConditionFields,
  routingRuleFields,
  listEntries,
  routingListEntries,
} from '@wayrill/core/routingFields';
export {
  routingConditionFields,
  routingRuleFields,
  listEntries,
  routingListEntries,
  effectiveRoutingFields,
  projectNativeRule,
} from '@wayrill/core/routingFields';
import { oneOf, stringArray, jsonArray, parseJson } from './xrayJson';
import { portRangeProblem } from './portRanges';
import {
  parseApplicationSelectors,
  nativeProcessSelectors,
  type ApplicationSelector,
} from './applications';
import { LIMITS } from '../limits';
import { ipProblem, domainProblem } from './addressValidation';
export { ipProblem, domainProblem } from './addressValidation';
import { validateNativeProjection } from '@wayrill/core/nativeProjection';
import type {
  NativeProjection,
  Diagnostic,
  NodeDefinition,
  RuleNodeData,
  SettingValue,
} from './types';

export const isRuleTableKind = (kind: string) => kind === 'routing-filter';
export interface NamedOutput {
  id: string;
  name: string;
}
export interface TableRule {
  id: string;
  name: string;
  enabled: boolean;
  output: string;
  matchAll: boolean;
  conditions: Record<string, string>;
  /** Native Xray rules retain AND; authored rules use domain/IP/application alternatives. */
  targetMatch?: 'any' | 'all';
  applications?: ApplicationSelector[];
  native?: NativeProjection;
}
export interface RuleTable {
  outputs: NamedOutput[];
  rules: TableRule[];
  defaultOutput: string;
}
export const detectedProtocols = [
  { value: 'http', label: 'HTTP' },
  { value: 'tls', label: 'TLS' },
  { value: 'quic', label: 'QUIC' },
  { value: 'bittorrent', label: 'BitTorrent' },
];
export const ruleTableDefinitions: NodeDefinition[] = [
  {
    kind: 'routing-filter',
    title: 'Routing filter',
    group: 'Rules & filters',
    category: 'filter',
    summary: 'Ordered traffic routing rules with named output paths',
    defaults: {
      outputs: JSON.stringify([
        { id: 'preferred', name: 'Preferred' },
        { id: 'default', name: 'Default' },
      ]),
      rules: '[]',
      defaultOutput: 'default',
    },
    fields: [
      {
        key: 'outputs',
        label: 'Named outputs',
        type: 'json',
        jsonShape: 'array',
        maxLength: 65536,
      },
      {
        key: 'rules',
        label: 'Ordered rules',
        type: 'json',
        jsonShape: 'array',
        maxLength: LIMITS.configBytes,
      },
      { key: 'defaultOutput', label: 'Default output', type: 'text', maxLength: 128 },
    ],
  },
];

const record = (value: unknown): value is Record<string, unknown> =>
  !!value && typeof value === 'object' && !jsonArray(value);
const id = (value: unknown): value is string =>
  typeof value === 'string' && /^[a-zA-Z0-9_-]{1,128}$/.test(value);
const text = (value: unknown, max = 4096): value is string =>
  typeof value === 'string' && value.length <= max;
export function readRuleTable(settings: Record<string, SettingValue>): RuleTable {
  const outputs: unknown = parseJson(String(settings.outputs));
  const rules: unknown = parseJson(String(settings.rules));
  if (
    !jsonArray(outputs) ||
    outputs.length < 1 ||
    outputs.length > 128 ||
    !jsonArray(rules) ||
    rules.length > LIMITS.maxRoutingRules
  )
    throw new Error(`Use 1–128 outputs and at most ${LIMITS.maxRoutingRules} rules.`);
  const ids = new Set<string>();
  const named = outputs.map((output) => {
    if (!record(output) || !id(output.id) || ids.has(output.id) || !text(output.name, 64))
      throw new Error('Invalid or duplicate output.');
    ids.add(output.id);
    return { ...output, id: output.id, name: output.name };
  });
  if (!ids.has(String(settings.defaultOutput)))
    throw new Error('Choose an existing default output.');
  validateRules(rules, ids);
  return {
    outputs: named,
    rules,
    defaultOutput: String(settings.defaultOutput),
  };
}

function validateRules(rules: unknown[], ids: ReadonlySet<string>): asserts rules is TableRule[] {
  const ruleIds = new Set<string>();
  for (const rule of rules) {
    if (
      !record(rule) ||
      !id(rule.id) ||
      ruleIds.has(rule.id) ||
      !text(rule.name, 128) ||
      typeof rule.enabled !== 'boolean' ||
      !text(rule.output, 128) ||
      !record(rule.conditions)
    )
      throw new Error('Invalid or duplicate rule.');
    ruleIds.add(rule.id);
    if (rule.targetMatch !== undefined && !oneOf(['any', 'all'], rule.targetMatch))
      throw new Error('Invalid destination matching mode.');
    if (rule.applications !== undefined) parseApplicationSelectors(rule.applications);
    if (rule.native !== undefined) validateNativeProjection(rule.native);
    if (typeof rule.matchAll !== 'boolean') throw new Error('Invalid match-all setting.');
    for (const [key, value] of Object.entries(rule.conditions))
      if (!routingConditionFields.some((field) => field.key === key) || !text(value, 16384))
        throw new Error('Invalid rule condition.');
    if (!ids.has(rule.output)) throw new Error('A rule refers to a missing output.');
  }
}

export function tableSettings(table: RuleTable): Record<string, SettingValue> {
  return {
    outputs: JSON.stringify(table.outputs),
    rules: JSON.stringify(table.rules),
    defaultOutput: table.defaultOutput,
  };
}
export function namedOutputs(data: RuleNodeData): NamedOutput[] {
  try {
    return readRuleTable(data.settings).outputs;
  } catch {
    return [];
  }
}
export function ruleTableProblems(data: RuleNodeData): Diagnostic[] {
  if (!isRuleTableKind(data.kind)) return [];
  const issues: Diagnostic[] = [];
  let location: Partial<Diagnostic> = {};
  const add = (message: string, severity: Diagnostic['severity'] = 'error', fieldKey?: string) =>
    issues.push({ ...location, severity, message, ...(fieldKey ? { fieldKey } : {}) });
  let table: RuleTable;
  try {
    table = readRuleTable(data.settings);
  } catch (error) {
    return [
      {
        severity: 'error',
        message: error instanceof Error ? error.message : 'Invalid rule table.',
      },
    ];
  }
  const names = new Set<string>();
  for (const output of table.outputs) {
    location = { outputId: output.id, fieldKey: 'name' };
    if (!output.name.trim()) add('Give every output a name.');
    if (names.has(output.name.trim().toLowerCase()))
      add(`Output name “${output.name}” is already used.`);
    names.add(output.name.trim().toLowerCase());
  }
  for (const [index, rule] of table.rules.entries()) {
    if (!rule.enabled) continue;
    location = { rowId: rule.id, fieldKey: 'name' };
    const prefix = `Rule ${index + 1}${rule.name ? ` (${rule.name})` : ''}`;
    if (!rule.name.trim()) add(`${prefix}: give the rule a name.`);
    if (rule.matchAll) {
      if (table.rules.slice(index + 1).some((item) => item.enabled))
        add(`${prefix}: match-all hides all later rules.`, 'warning', 'matchAll');
      continue;
    }
    const active = Object.entries(rule.conditions).filter(([key, value]) =>
      routingConditionFields.find((f) => f.key === key)?.list
        ? routingListEntries(value, key).length
        : value.trim(),
    );
    if (!active.length && !rule.applications?.some((r) => r.enabled))
      add(
        `${prefix}: add a condition. Use Unmatched traffic for the default route.`,
        'error',
        'domain',
      );
    for (const [key, value] of active) {
      if (['port', 'sourcePort', 'localPort', 'vlessRoute'].includes(key)) {
        const problem = portRangeProblem(value, key === 'vlessRoute' ? 0 : 1);
        if (problem) add(`${prefix}, ${key}: ${problem}`, 'error', key);
      }
      if (
        ['ip', 'sourceIP', 'localIP'].includes(key) &&
        routingListEntries(value, key).some(ipProblem)
      )
        add(`${prefix}, ${key}: invalid IP, CIDR or GeoIP entry.`, 'error', key);
      if (key === 'domain')
        for (const item of routingListEntries(value, key)) {
          const problem = domainProblem(item);
          if (problem) add(`${prefix}: ${problem}`, 'error', 'domain');
        }
      if (key === 'network' && !['tcp', 'udp', 'tcp,udp'].includes(value))
        add(`${prefix}: choose TCP, UDP or both.`, 'error', 'network');
      if (
        key === 'protocol' &&
        listEntries(value).some((item) => !detectedProtocols.some((p) => p.value === item))
      )
        add(`${prefix}: unknown detected protocol.`, 'error', 'protocol');
      if (key === 'attrs') {
        try {
          const parsed: unknown = parseJson(value);
          if (!record(parsed) || Object.values(parsed).some((item) => typeof item !== 'string'))
            throw new Error();
        } catch {
          add(`${prefix}: HTTP attributes must be a JSON object of strings.`, 'error', 'attrs');
        }
      }
    }
  }
  return issues;
}

/** Internal AND marker survives flattening, then becomes authenticated process metadata. */
export function captureRuleFields(rule: TableRule, captured = false): Record<string, unknown> {
  const fields = routingRuleFields(rule);
  const rows = rule.applications?.filter((r) => r.enabled) ?? [];
  if (!rule.matchAll && rows.length) {
    if (rows.every((r) => r.kind === 'process' && !r.children))
      fields.process = rows.map((r) =>
        r.mode === 'folder' ? r.value.replace(/[\\/]?$/, '/') : r.value,
      );
    else fields._wayrillApplications = [JSON.stringify(rows)];
  }
  if (captured && jsonArray(fields.process)) {
    const rows = nativeProcessSelectors(fields.process.map(String));
    fields._wayrillApplications = [
      ...(stringArray(fields._wayrillApplications) ? fields._wayrillApplications : []),
      JSON.stringify(rows),
    ];
    delete fields.process;
  }
  return fields;
}

/** Lower alternatives to Xray's AND predicates while retaining first-match order. */
function fieldVariants(
  rule: TableRule,
  fields: Record<string, unknown>,
): Record<string, unknown>[] {
  if (rule.matchAll || rule.targetMatch === 'all') return [fields];
  const keys = ['domain', 'ip', 'process', '_wayrillApplications'];
  const alternatives = keys.filter((key) => Object.hasOwn(fields, key));
  if (!alternatives.length) return [fields];
  const common = Object.fromEntries(Object.entries(fields).filter(([key]) => !keys.includes(key)));
  return alternatives.map((key) => ({ ...common, [key]: fields[key] }));
}

export const hasCaptureOnlyApplications = (rule: TableRule) =>
  !rule.matchAll &&
  !!rule.applications?.some((r) => r.enabled && (r.kind !== 'process' || r.children));

/** Shared filters retain identity predicates until the compiler separates source scopes. */
export function captureRuleVariants(
  rule: TableRule,
  scope: 'native' | 'capture' | 'shared' = 'native',
): Record<string, unknown>[] {
  if (scope === 'capture') return fieldVariants(rule, captureRuleFields(rule, true));
  if (scope === 'native' && hasCaptureOnlyApplications(rule))
    throw new Error(
      `${rule.name}: package, service and child-process matching requires TUN capture connected to this filter.`,
    );
  return fieldVariants(rule, captureRuleFields(rule));
}

export { portRangeProblem } from './portRanges';
