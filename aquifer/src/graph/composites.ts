import { settingText } from '@wayrill/core/settings';
import { makeNode, validateSettings } from './catalog';
import { resolveNodeData, bindingsFor } from './defaults';
import { allOutboundNodes } from './nativePool';
import { runtimeOutboundBundle } from './xrayCompiler';
import type { Profile } from '@wayrill/core/profileImport';
import {
  readPolicySources,
  policyProfileId,
  policyReferenceSet,
  type PolicyReference,
  type PolicySources,
} from './policySources';
import { policyNeedsObservation } from './policies';
import { parseJsonObject } from './xrayJson';
import { copyOutboundBundle, attachChainUnderlay } from '@wayrill/core/outboundReferences';
import { isOutboundKind } from './outbounds';
import { LIMITS } from '../limits';
import type { GraphState, RuleNode } from './types';

import { readProxyChain, isCompositeKind } from './proxyChains';

export function profileNode(
  profile: Profile,
  name: string,
  graph: GraphState,
  id: string,
): RuleNode {
  const node = makeNode(profile.kind, { x: 0, y: 0 }, id);
  node.data.label = name;
  node.data.settings = validateSettings(profile.kind, {
    ...node.data.settings,
    ...profile.settings,
  });
  node.data.overrides = bindingsFor(profile.kind)
    .filter((b) => Object.hasOwn(profile.settings, b.nodeKey))
    .map((b) => b.nodeKey);
  node.data = resolveNodeData(node.data, graph.defaults);
  return node;
}

export interface CompositeExpansion {
  graph: GraphState;
  rules: Record<string, unknown>[];
  origins: Map<string, string>;
  references: Set<string>;
  changed: boolean;
}
export { graphError, compositeDiagnostics } from '@wayrill/core/graphDiagnostics';

export function expandCompositeOutbounds(source: GraphState): CompositeExpansion {
  const original = allOutboundNodes(source);
  const byId = new Map(original.map((n) => [n.id, n]));
  const nodes = [...source.nodes],
    edges = [...source.edges];
  const rules: Record<string, unknown>[] = [],
    origins = new Map<string, string>();
  const tags = new Set(original.map((n) => settingText(n.data.settings, 'tag')));
  const built = new Map<string, RuleNode>();
  const references = new Set<string>();
  let serial = 0;
  const allocate = (origin: string) => {
    if (++serial > LIMITS.maxOutbounds)
      throw new Error('Prepared outbounds exceed the executable outbound budget.');
    const id = 'prepared-' + serial + '-' + origin.slice(0, 90);
    let tag = 'wayrill-chain-' + serial + '-' + origin.slice(0, 90);
    while (tags.has(tag)) tag += '-x';
    tags.add(tag);
    origins.set(id, origin);
    return { id, tag };
  };
  const materialize = (config: Record<string, unknown>, id: string, label: string): RuleNode => {
    const { tag, ...options } = config;
    const node = makeNode('xray-outbound', { x: 0, y: 0 }, id);
    node.data.label = label;
    node.data.settings = { tag: String(tag), json: JSON.stringify(options) };
    return node;
  };
  const connectObservation = (group: RuleNode, owner: RuleNode) => {
    if (!policyNeedsObservation(group.data)) return;
    const edge = source.edges.find(
      (e) => e.source === owner.id && e.sourceHandle === 'observation',
    );
    const observer = edge
      ? source.nodes.find((n) => n.id === edge.target && n.data.kind === 'observatory')
      : undefined;
    if (!observer)
      throw new Error(
        owner.data.label + ': connect its Observation port to the shared observatory.',
      );
    if (!edges.some((e) => e.source === group.id && e.sourceHandle === 'observation'))
      edges.push({
        id: 'prepared-observation-' + group.id,
        source: group.id,
        sourceHandle: 'observation',
        target: observer.id,
        targetHandle: 'in',
      });
  };
  const nodeFor = (ref: PolicyReference, owner: RuleNode): RuleNode => {
    if (ref.type === 'node') {
      references.add(ref.nodeId);
      const node = byId.get(ref.nodeId);
      if (!node || !isOutboundKind(node.data.kind))
        throw new Error(owner.data.label + ': a referenced outbound is missing.');
      return node;
    }
    if (policyProfileId(ref.profile) !== ref.id)
      throw new Error('A prepared outbound has an inconsistent configuration identity.');
    return profileNode(ref.profile, ref.name, source, 'copy-' + ref.id);
  };
  const emit = (
    node: RuleNode,
    owner: RuleNode,
    underlay: string | undefined,
    path: Set<string>,
    publicRoot = false,
  ): RuleNode => {
    if (path.has(node.id) || path.size >= 16)
      throw new Error(
        owner.data.label + ': outbound definitions contain a cycle or exceed 16 nested levels.',
      );
    const next = new Set(path);
    next.add(node.id);
    const key =
      owner.id + ':' + node.id + ':' + (underlay ?? '') + ':' + (publicRoot ? 'root' : 'copy');
    const cached = built.get(key);
    if (cached) return cached;
    const allocated = publicRoot
      ? { id: node.id, tag: String(node.data.settings.tag) }
      : allocate(owner.id);
    if (node.data.kind === 'proxy-chain') {
      const chain = readProxyChain(node.data);
      if (chain.steps.length < 2)
        throw new Error(node.data.label + ': add at least two chain hops.');
      let via = underlay;
      let exit: RuleNode | undefined;
      chain.steps.forEach((step, index) => {
        const hop = nodeFor(step.outbound, owner);
        exit = emit(hop, owner, via, next);
        via = String(exit.data.settings.tag);
        if (
          index < chain.steps.length - 1 &&
          ['blackhole', 'dns'].includes(
            String(parseJsonObject(String(exit.data.settings.json)).protocol),
          )
        )
          throw new Error(
            node.data.label + ': Block and DNS handlers cannot relay an intermediate chain hop.',
          );
      });
      const config = { ...parseJsonObject(String(exit!.data.settings.json)), tag: allocated.tag };
      const result = materialize(config, allocated.id, node.data.label);
      if (publicRoot) nodes[nodes.findIndex((n) => n.id === node.id)] = result;
      else nodes.push(result);
      edges.splice(
        0,
        edges.length,
        ...edges.filter((e) => e.source !== allocated.id || e.sourceHandle !== 'observation'),
      );
      built.set(key, result);
      return result;
    }
    if (node.data.kind === 'policy-group') {
      const groupAllocation = publicRoot && !underlay ? allocated : allocate(owner.id);
      const group = { ...structuredClone(node), id: groupAllocation.id };
      group.data.settings.tag = groupAllocation.tag;
      const sources: PolicySources = structuredClone(readPolicySources(group.data));
      group.data.preparedWeightTags = {};
      const transform = (ref: PolicyReference): PolicyReference => {
        const destination = nodeFor(ref, owner);
        if (!underlay && !isCompositeKind(destination.data.kind)) return ref;
        const prepared = emit(destination, owner, underlay, next);
        group.data.preparedWeightTags![prepared.id] = String(
          ref.type === 'profile'
            ? ref.profile.settings.tag || ref.name
            : destination.data.settings.tag,
        );
        return { type: 'node', nodeId: prepared.id };
      };
      sources.manual = policyReferenceSet(source, node).map(({ reference }) =>
        transform(reference),
      );
      sources.subscriptions = [];
      group.data.settings.selection = 'manual';
      if (group.data.native) delete group.data.native;
      if (sources.fallback) sources.fallback = transform(sources.fallback);
      group.data.settings.sources = JSON.stringify(sources);
      if (publicRoot && !underlay) nodes[nodes.findIndex((n) => n.id === node.id)] = group;
      else nodes.push(group);
      byId.set(group.id, group);
      connectObservation(group, owner);
      if (publicRoot && !underlay) {
        built.set(key, group);
        return group;
      }
      const reinjection = 'wayrill-chain-route-' + group.id;
      rules.push({ type: 'field', inboundTag: [reinjection], balancerTag: groupAllocation.tag });
      const result = materialize(
        { tag: allocated.tag, protocol: 'loopback', settings: { inboundTag: reinjection } },
        allocated.id,
        node.data.label,
      );
      nodes.push(result);
      byId.set(result.id, result);
      built.set(key, result);
      return result;
    }
    const bundle = runtimeOutboundBundle(node.data);
    const originalTag = String(node.data.settings.tag);
    const rename = new Map(
      bundle.map((o) => [
        String(o.tag),
        o.tag === originalTag ? allocated.tag : allocate(owner.id).tag,
      ]),
    );
    const internal = new Set(rename.values());
    let result: RuleNode | undefined;
    for (const config of copyOutboundBundle(bundle, rename)) {
      if (underlay) attachChainUnderlay(config, internal, underlay, node.data.label);
      const id = config.tag === allocated.tag ? allocated.id : allocate(owner.id).id;
      const rendered = materialize(config, id, node.data.label);
      nodes.push(rendered);
      byId.set(id, rendered);
      if (config.tag === allocated.tag) result = rendered;
    }
    if (!result) throw new Error(node.data.label + ': no executable outbound was generated.');
    built.set(key, result);
    return result;
  };
  for (const node of source.nodes) {
    try {
      if (node.data.kind === 'proxy-chain') emit(node, node, undefined, new Set(), true);
      else if (node.data.kind === 'policy-group') {
        const sources = readPolicySources(node.data);
        const refs = [
          ...policyReferenceSet(source, node).map((r) => r.reference),
          ...(sources.fallback ? [sources.fallback] : []),
        ];
        if (refs.some((ref) => isCompositeKind(nodeFor(ref, node).data.kind)))
          emit(node, node, undefined, new Set(), true);
      }
    } catch (error) {
      throw Object.assign(error instanceof Error ? error : new Error(String(error)), {
        nodeId: node.id,
        fieldKey: node.data.kind === 'proxy-chain' ? 'steps' : 'sources',
      });
    }
  }
  if (!built.size) return { graph: source, rules, origins, references, changed: false };
  const xray = source.xray && {
    ...source.xray,
    outboundOrder: nodes
      .filter((n) => isOutboundKind(n.data.kind) && n.data.kind !== 'policy-group')
      .map((n) => n.id),
    balancerOrder: nodes.filter((n) => n.data.kind === 'policy-group').map((n) => n.id),
  };
  return {
    graph: { ...source, nodes, edges, ...(xray ? { xray } : {}) },
    rules,
    origins,
    references,
    changed: true,
  };
}
