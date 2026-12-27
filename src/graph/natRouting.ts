import { NAT_ROUTING_TAG } from './tun';
import { captureRuleVariants, projectNativeRule, type TableRule } from './rules';
import { isDisabledInbound } from './inboundState';
import type { CompiledRule } from './routingTrace';
import type { routingPaths } from './routingPaths';
import type { Diagnostic, GraphState, RuleNode } from './types';

/** Forwarded clients have a recovered source, but no host application/account identity. */
const hostConditions = ['_wayrillApplications', 'process', 'user', 'localOS'];

export function compileNatRouting(
  graph: GraphState,
  paths: ReturnType<typeof routingPaths>,
  terminal: (node: RuleNode, allowDns: boolean) => Record<string, string>,
  warnings: Diagnostic[],
  inboundTagMap?: ReadonlyMap<string, string>,
): CompiledRule[] {
  const rules: CompiledRule[] = [];
  for (const input of graph.nodes.filter(
    (node) => node.data.kind === 'tun-inbound' && !isDisabledInbound(node.data),
  )) {
    const separate = input.data.settings.separateNatTraffic === true;
    const dataPort = separate ? 'nat-data' : 'traffic',
      dnsPort = separate ? 'nat-dns' : 'dns';
    const inputTag = String(input.data.settings.tag);
    const project = (node: RuleNode, row: TableRule) => {
      const variants = captureRuleVariants(row, 'capture').map((fields) =>
        projectNativeRule(row, fields, inboundTagMap),
      );
      const eligible = variants.filter(
        (variant) => !hostConditions.some((key) => Object.hasOwn(variant, key)),
      );
      if (separate && eligible.length !== variants.length)
        warnings.push({
          severity: 'warning',
          nodeId: node.id,
          rowId: row.id,
          fieldKey: 'applications',
          message: `${node.data.label}: ${row.name} — host application and account conditions do not match Windows NAT traffic.`,
        });
      // This branch is a derived copy; keep an imported ruleTag on its original
      // host rule only. The routing trace still identifies the editor's rule.
      return eligible.flatMap((fields) => {
        if (Array.isArray(fields.inboundTag)) {
          if (!fields.inboundTag.includes(inputTag)) return [];
          fields.inboundTag = [NAT_ROUTING_TAG];
        }
        delete fields.ruleTag;
        return [fields];
      });
    };
    if (graph.edges.some((edge) => edge.source === input.id && edge.sourceHandle === dnsPort))
      rules.push(
        ...paths.expand(
          paths.connected(input, dnsPort),
          { inboundTag: [NAT_ROUTING_TAG], network: 'tcp,udp', port: '53' },
          {
            terminal: (node) => terminal(node, true),
            project,
            input: { nodeId: input.id, port: dnsPort },
          },
        ),
      );
    rules.push(
      ...paths.expand(
        paths.connected(input, dataPort),
        { inboundTag: [NAT_ROUTING_TAG] },
        {
          terminal: (node) => terminal(node, false),
          project,
          input: { nodeId: input.id, port: dataPort },
        },
      ),
    );
  }
  return rules;
}
