import { requireRecords, requireRecord } from '@wayrill/core/xrayJson';
import { resolveNodeData } from './defaults';
import { protocolConfig } from './protocols';
import { isDisabledInbound, isGraphInbound } from './inboundState';
import { captureRuleVariants, readRuleTable, type TableRule } from './rules';
import { RoutingPathError } from './routingPaths';
import type { Diagnostic, GraphState, RuleNode } from './types';

export const unsupportedSharedFields = new Set([
  'process',
  '_wayrillApplications',
  'sourceIP',
  'sourcePort',
  'user',
  'localIP',
  'localPort',
  'localOS',
  'vlessRoute',
]);
const populated = (value: unknown) =>
  value !== undefined && value !== '' && (!Array.isArray(value) || value.length > 0);

/** Evaluate eligibility of complete variants; dropping one AND term would broaden a rule. */
export function sharedRuleVariants(
  row: TableRule,
  host: boolean,
  warnings: Diagnostic[],
  node: RuleNode,
) {
  const variants = captureRuleVariants(row, 'capture');
  const eligible = variants.filter(
    (v) =>
      !Object.entries(v).some(
        ([key, value]) => unsupportedSharedFields.has(key) && populated(value),
      ),
  );
  if (eligible.length !== variants.length) {
    const message = `${node.data.label}: ${row.name} — process and source identity conditions are unsupported for shared traffic.`;
    if (!eligible.length && !host) {
      throw new RoutingPathError(
        node.id,
        `${message} Disable this rule or use destination conditions.`,
        'rules',
        row.id,
      );
    }
    warnings.push({
      severity: 'warning',
      nodeId: node.id,
      rowId: row.id,
      fieldKey: 'rules',
      message: `${message} Only eligible destination alternatives apply to ICS.`,
    });
  }
  return eligible;
}

export function sharedFilterSources(graph: GraphState, filterId: string) {
  const pending = [filterId],
    seen = new Set<string>();
  let shared = false,
    host = false;
  while (pending.length) {
    const id = pending.pop()!;
    if (seen.has(id)) continue;
    seen.add(id);
    for (const edge of graph.edges.filter((e) => e.target === id)) {
      const node = graph.nodes.find((n) => n.id === edge.source);
      if (!node || isDisabledInbound(node.data)) continue;
      if (node.data.kind === 'ics-tun') shared = true;
      else if (isGraphInbound(node.data.kind)) host = true;
      else if (node.data.kind === 'routing-filter') {
        const table = readRuleTable(node.data.settings);
        if (
          table.defaultOutput === edge.sourceHandle ||
          table.rules.some((r) => r.enabled && r.output === edge.sourceHandle)
        )
          pending.push(node.id);
      }
    }
  }
  return { shared, host };
}

export function sharedRuleProblems(graph: GraphState, node: RuleNode): Diagnostic[] {
  const scope = sharedFilterSources(graph, node.id);
  if (!scope.shared) return [];
  const problems: Diagnostic[] = [];
  for (const row of readRuleTable(node.data.settings).rules.filter((r) => r.enabled)) {
    try {
      sharedRuleVariants(row, scope.host, problems, node);
    } catch (error) {
      problems.push({
        severity: 'error',
        nodeId: node.id,
        rowId: row.id,
        fieldKey: 'rules',
        message: error instanceof Error ? error.message : String(error),
      });
    }
  }
  return problems;
}
export function sharedIpv6Ready(graph: GraphState): boolean {
  const node = graph.nodes.find((n) => n.data.kind === 'tun-inbound' && !isDisabledInbound(n.data));
  if (!node) return false;
  try {
    const settings = requireRecord(
      protocolConfig(resolveNodeData(node.data, graph.defaults)).settings,
    );
    const halves = new Set<number>();
    let all = false;
    for (const route of Array.isArray(settings.autoSystemRoutingTable)
      ? settings.autoSystemRoutingTable
      : []) {
      if (typeof route !== 'string' || !route.includes(':')) continue;
      const [ip, bits] = route.split('/');
      const normalized = new URL(`http://[${ip}]/`).hostname.slice(1, -1);
      if (bits === '0') all = true;
      if (bits === '1')
        halves.add(
          normalized.startsWith(':')
            ? 0
            : Number.parseInt(normalized.split(':')[0], 16) >= 0x8000
              ? 1
              : 0,
        );
    }
    return (
      (all || halves.size === 2) &&
      (!settings.mtu ||
        (Number.isInteger(settings.mtu) &&
          Number(settings.mtu) >= 1280 &&
          Number(settings.mtu) <= 65535)) &&
      Array.isArray(settings.gateway) &&
      settings.gateway.some(
        (v) => typeof v === 'string' && v.includes(':') && !/^(::(?:1\/|\/)|fe[89ab]|ff)/i.test(v),
      )
    );
  } catch {
    return false;
  }
}
export function icsNodeProblems(graph: GraphState): Diagnostic[] {
  const nodes = graph.nodes.filter((n) => n.data.kind === 'ics-tun');
  const problems: Diagnostic[] = [];
  if (nodes.length > 1)
    problems.push({
      severity: 'error',
      nodeId: nodes[1].id,
      message: 'Keep only one ICS TUN node, including disabled nodes.',
    });
  for (const n of nodes.filter((n) => !isDisabledInbound(n.data))) {
    if (
      ![n.data.settings.publicId, n.data.settings.privateId].every(
        (v) => typeof v === 'string' && /^[a-f0-9]{8}(-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(v),
      ) ||
      n.data.settings.publicId === n.data.settings.privateId ||
      !/^[a-f0-9]{64}$/.test(String(n.data.settings.sharingVersion))
    )
      problems.push({
        severity: 'error',
        nodeId: n.id,
        message: 'Inspect and confirm Windows sharing in the ICS TUN editor.',
        fieldKey: 'sharingVersion',
      });
    if (n.data.settings.shareIpv6 === true && !sharedIpv6Ready(graph))
      problems.push({
        severity: 'error',
        nodeId: n.id,
        fieldKey: 'shareIpv6',
        message:
          'IPv6 sharing requires an enabled dual-stack host TUN. Use Set up host IPv6 in the ICS TUN editor.',
      });
    if (!graph.edges.some((e) => e.source === n.id && e.sourceHandle === 'traffic'))
      problems.push({
        severity: 'error',
        nodeId: n.id,
        portId: 'traffic',
        message: `${n.data.label}: connect Data to an outbound or traffic filter.`,
      });
  }
  if (nodes.some((n) => !isDisabledInbound(n.data))) {
    for (const node of graph.nodes.filter((n) => n.data.kind === 'routing-filter')) {
      try {
        problems.push(...sharedRuleProblems(graph, node));
      } catch {
        /* Table validation reports malformed drafts. */
      }
    }
  }
  return problems;
}

/** Also guard preserved native rules; unsupported predicates never gain an ICS scope. */
export function sharedConfigRules(graph: GraphState, config: Record<string, unknown>) {
  const node = graph.nodes.find((n) => n.data.kind === 'ics-tun' && !isDisabledInbound(n.data));
  if (!node) return;
  const tag = String(node.data.settings.tag);
  const allTags = requireRecords(config.inbounds).map((i) => String(i.tag));
  const routing = requireRecord(config.routing);
  routing.rules = requireRecords(routing.rules).flatMap((rule) => {
    if (!Object.entries(rule).some(([key, v]) => unsupportedSharedFields.has(key) && populated(v)))
      return [rule];
    const tags = (Array.isArray(rule.inboundTag) ? rule.inboundTag.map(String) : allTags).filter(
      (t) => t !== tag,
    );
    return tags.length ? [{ ...rule, inboundTag: tags }] : [];
  });
}
