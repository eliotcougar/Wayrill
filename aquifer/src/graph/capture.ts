import { copyRoutingTrace } from './routingTrace';
import { jsonArray, parseJson } from './xrayJson';
import { isDisabledInbound } from './inboundState';
import type { GraphState } from './types';
import { intersectNativeProcesses } from '@wayrill/core/nativePredicates';
import { LIMITS } from '../limits';
import { readRuleTable } from './rules';

import {
  parseApplicationSelectors,
  nativeProcessSelectors,
  selectorKey,
  processProfiles,
  processMaskPattern,
  type ApplicationSelector as CaptureSelector,
} from './applications';
export interface CapturePlan {
  version: 2;
  tunSharing?: {
    tag: string;
    expectedVersion: string;
    publicId: string;
    privateId: string;
    upstreamTags: string[];
    ipv6: boolean;
  };
  inputs: {
    source: 'tun';
    tag: string;
    predicates: CaptureSelector[][];
    masks: string[];
  }[];
}
/** Only enabled traffic paths grant a shared filter access to capture metadata. */
export function captureReachableFilters(graph: GraphState): Set<string> {
  const byId = new Map(graph.nodes.map((node) => [node.id, node]));
  const edges = new Map<string, typeof graph.edges>();
  for (const edge of graph.edges) {
    const outgoing = edges.get(edge.source) ?? [];
    outgoing.push(edge);
    edges.set(edge.source, outgoing);
  }
  const pending = graph.nodes.filter(
    (node) => node.data.kind === 'tun-inbound' && !isDisabledInbound(node.data),
  );
  const filters = new Set<string>();
  while (pending.length) {
    const node = pending.pop()!;
    const table =
      node.data.kind === 'routing-filter' ? readRuleTable(node.data.settings) : undefined;
    const outputs =
      table &&
      new Set([
        table.defaultOutput,
        ...table.rules.filter((rule) => rule.enabled).map((rule) => rule.output),
      ]);
    for (const edge of edges.get(node.id) ?? []) {
      if (outputs && !outputs.has(edge.sourceHandle!)) continue;
      const target = byId.get(edge.target);
      if (target?.data.kind !== 'routing-filter' || filters.has(target.id)) continue;
      filters.add(target.id);
      pending.push(target);
    }
  }
  return filters;
}
export function compileCapturePlan(graph: GraphState): CapturePlan | undefined {
  const tuns = graph.nodes.filter(
    (n) => n.data.kind === 'tun-inbound' && !isDisabledInbound(n.data),
  );
  const shared = graph.nodes.find((n) => n.data.kind === 'ics-tun' && !isDisabledInbound(n.data));
  if (!tuns.length && !shared) return undefined;
  return {
    version: 2,
    ...(shared
      ? {
          tunSharing: {
            tag: String(shared.data.settings.tag),
            expectedVersion: String(shared.data.settings.sharingVersion),
            publicId: String(shared.data.settings.publicId),
            privateId: String(shared.data.settings.privateId),
            ipv6: shared.data.settings.shareIpv6 === true,
            upstreamTags: graph.nodes
              .filter(
                (n) => n.data.kind === 'direct-outbound' && n.data.settings.icsUpstream === true,
              )
              .map((n) => String(n.data.settings.tag)),
          },
        }
      : {}),
    inputs: tuns.map((n) => ({
      source: 'tun',
      tag: String(n.data.settings.tag),
      predicates: [],
      masks: ['0'],
    })),
  };
}

/** Keep Xray's first-match rules intact; carry every matching Windows predicate
 * in TUN identity metadata so Xray chooses the route. */
export function compileCaptureRouting(
  graph: GraphState,
  config: Record<string, unknown>,
): CapturePlan | undefined {
  const plan = compileCapturePlan(graph);
  const routing = config.routing as { rules?: Record<string, unknown>[] } | undefined;
  const rules = routing?.rules ?? [];
  if (!plan) {
    if (rules.some((r) => r._wayrillApplications))
      throw new Error(
        'Windows apps, services and child-process conditions require a connected TUN source.',
      );
    return undefined;
  }
  const predicates: CaptureSelector[][] = [],
    keys = new Map<string, number>();
  const index = (rows: CaptureSelector[]) => {
    const key = selectorKey(rows);
    const old = keys.get(key);
    if (old !== undefined) return old;
    if (predicates.reduce((n, p) => n + p.length, 0) + rows.length > 4096)
      throw new Error(
        'Windows routing supports at most 4,096 selectors across distinct application conditions.',
      );
    keys.set(key, predicates.length);
    predicates.push(rows);
    return predicates.length - 1;
  };
  const captureTags = new Set(plan.inputs.map((i) => i.tag));
  const allTags = (config.inbounds as Record<string, unknown>[]).map((i) => String(i.tag));
  const icsTag = plan.tunSharing?.tag;
  const output: Record<string, unknown>[] = [];
  for (const rule of rules) {
    const groups =
      (rule._wayrillApplications as string[] | undefined)?.map((s) =>
        parseApplicationSelectors(parseJson(s)),
      ) ?? [];
    if (jsonArray(rule.process) && rule.process.length)
      groups.push(nativeProcessSelectors(rule.process.map(String)));
    const clean = copyRoutingTrace(rule, { ...rule });
    delete clean._wayrillApplications;
    if (!groups.length) {
      output.push(clean);
      continue;
    }
    const tags = jsonArray(rule.inboundTag) ? rule.inboundTag.map(String) : allTags;
    const captured = tags.filter((t) => captureTags.has(t)),
      ordinary = tags.filter((t) => !captureTags.has(t) && t !== icsTag);
    if (ordinary.length) {
      const nativeGroups = groups.map((rows) =>
        rows
          .filter((r) => r.enabled && r.kind === 'process' && !r.children)
          .map((r) => (r.mode === 'folder' ? r.value.replace(/[\\/]?$/, '/') : r.value)),
      );
      // Every entering group is required (AND). An unrepresentable service or
      // package group must not disappear and broaden the remaining predicates.
      if (nativeGroups.every((names) => names.length)) {
        const processes = nativeGroups.reduce(
          (previous, names) =>
            intersectNativeProcesses(previous, names, LIMITS.maxPredicateTerms) ?? [],
        );
        if (processes.length)
          output.push(
            copyRoutingTrace(clean, { ...clean, inboundTag: ordinary, process: processes }),
          );
      }
    }
    if (captured.length) {
      if (rule.user)
        throw new Error(
          'A local capture application condition cannot also match an inbound account email.',
        );
      delete clean.process;
      output.push(
        copyRoutingTrace(clean, {
          ...clean,
          inboundTag: captured,
          _wayrillRequired: groups.map(index),
        }),
      );
    }
  }
  const masks = processProfiles(predicates);
  for (const rule of output) {
    if (rule._wayrillRequired) {
      rule.user = [processMaskPattern(rule._wayrillRequired as number[], predicates.length)];
      delete rule._wayrillRequired;
    }
  }
  if (routing) routing.rules = output;
  for (const input of plan.inputs) {
    input.predicates = predicates;
    input.masks = masks;
  }
  if (new TextEncoder().encode(JSON.stringify(plan)).length > 2 * 1024 * 1024)
    throw new Error('Windows capture plan exceeds 2 MiB.');
  plan.inputs = plan.inputs.filter((input) => input.predicates.length > 0);
  return plan.inputs.length || plan.tunSharing ? plan : undefined;
}
