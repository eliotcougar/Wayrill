import { importNativeXray } from '@wayrill/core/xrayImport';
import { virtualDestinations } from './virtualDestinations';
import { boundedText } from '../text';
import { parseGraph, serializeGraph } from './model';
import { LIMITS } from '../limits';
import { makeNode, getOutputPorts } from './catalog';
import { bindingsFor, factoryDefaults } from './defaults';
import { outboundBundle } from './outbounds';
import { xrayOutbound } from '../profiles/import';
import { importProxyInbound, projectProxyInbound } from './xrayInbound';
import { hydrateCoreDefaults } from './nativeCore';
import { tableSettings } from './rules';
import { strategies } from './policies';
import { isFakeDnsAddress } from './fakeDns';
import { emptyPolicySources } from './policySources';
import { nativeConfig } from './xrayNodes';
import { jsonRecord, parseXrayJson, jsonEqual } from './xrayJson';
import { coreProjection } from './xrayProjection';
import {
  compileXrayGraph,
  projectBalancer,
  projectObserver,
  syncXrayConnections,
} from './xrayCompiler';
import type { GraphState, RuleNode } from './types';
import { specForProtocol, protocolPreview } from './protocols';

export function importXrayConfig(
  textInput: string,
  name = 'Imported Xray configuration',
): GraphState {
  const value = parseXrayJson(textInput);
  if (!jsonRecord(value)) throw new Error('Supply a complete Xray JSON object.');

  const { nodes, edges, metadata } = importNativeXray<RuleNode>(value, LIMITS, {
    makeNode,
    overrideKeys: (kind) => bindingsFor(kind).map((b) => b.nodeKey),
    outputPorts: ({ data }) => getOutputPorts(data.kind, data),
    specForProtocol,
    nativeConfig,
    protocolPreview,
    importProxyInbound,
    projectProxyInbound,
    xrayOutbound,
    outboundBundle,
    strategies,
    emptyPolicySources,
    projectBalancer,
    projectObserver,
    tableSettings,
    isFakeDnsAddress,
    internalDestinations(api, inputs) {
      const internal = virtualDestinations(api, inputs);
      return (tag, index) => {
        const endpoint = internal.get(tag);
        if (!endpoint) return;
        const target = makeNode('xray-internal', { x: 1080, y: -230 - index * 180 }, endpoint.id);
        target.data.label = boundedText(tag, 128);
        target.data.settings = { tag, title: endpoint.title };
        return target;
      };
    },
  });
  const defaults = hydrateCoreDefaults(value, factoryDefaults());
  const graph: GraphState = {
    name: boundedText(name, 128),
    defaults,
    nodes,
    edges,
    xray: { ...metadata, defaultsProjection: coreProjection(defaults) },
  };
  // A successful conversion must also survive protected save/load, including
  // node/field/position budgets. Reject it before touching the current workspace.
  const synced = parseGraph(serializeGraph(syncXrayConnections(graph)));
  // Fail explicitly if the imported shape cannot meet the no-change contract.
  const exported = compileXrayGraph(synced).config;
  if (!jsonEqual(value, exported))
    throw new Error(
      'This native configuration cannot yet be imported without changing fields; the current workspace is preserved.',
    );
  if (JSON.stringify(exported).length > LIMITS.configBytes)
    throw new Error('The exported configuration exceeds the service size limit.');
  return synced;
}
