import { isDisabledInbound } from './graph/inboundState';
import { canSupersedeRoutingCommand, runtimeProgress } from './runtimeProgress';
import { routingCommandSuperseded } from './runtimeSession';
import { runtimePresentation } from './runtimePresentation';
import { parseGraph, serializeGraph } from './graph/model';
import { readSubscriptionDocument, stageSubscriptionGraph } from './profiles/serviceSubscriptions';
import { jsonArray, jsonEqual } from './graph/xrayJson';
import { poolRoutingState } from './pool/model';
import type { ConfigValidationResult } from './serviceClient';
import type { GraphState } from './graph/types';
import type useGraphAnalysis from './useGraphAnalysis';
import type { RuntimeController } from './useRuntime';

export default function createGraphRuntimeActions(
  graph: GraphState,
  checks: ReturnType<typeof useGraphAnalysis>,
  runtime: RuntimeController,
  poolDocumentMatches?: boolean,
  syncingPool = false,
  layerPreferences = false,
) {
  const { snapshot, connected, busy, desktop } = runtime;
  const serviceReady = desktop && connected && !!snapshot && !busy;
  const progress = runtimeProgress(runtime);
  const canCall = serviceReady && !progress;
  const compiled = checks.compilation,
    issues = checks.issues;
  const errors = issues.filter((i) => i.severity === 'error');
  const canStop =
    (desktop &&
      connected &&
      canSupersedeRoutingCommand(runtime.pendingOperation, runtime.commandStage)) ||
    (serviceReady &&
      (!progress ||
        (snapshot.lifecycle?.recovering && snapshot.recovery?.desiredState === 'running')) &&
      (snapshot.recovery?.desiredState === 'running' ||
        snapshot.recovery?.state === 'waiting' ||
        snapshot.core.state !== 'stopped' ||
        snapshot.systemProxy.managed ||
        snapshot.systemCapture?.managed ||
        snapshot.systemProxy.recoveryPending ||
        snapshot.tun?.sharing?.managed ||
        snapshot.tun?.sharing?.recoveryPending));

  const tunApplications = !!compiled?.capture?.inputs.length;
  const captureAvailable =
    (!tunApplications || runtime.capabilities.includes('windows.tun.applications')) &&
    (!compiled?.capture?.tunSharing || runtime.capabilities.includes('windows.ics.graph'));
  const view = runtimePresentation(runtime, compiled, poolDocumentMatches, syncingPool);
  const mode = view.appliedMatch
    ? snapshot?.core.state === 'stopped'
      ? 'start'
      : 'restart'
    : 'apply';
  const activationLabel =
    !view.current || snapshot?.core.state === 'stopped'
      ? 'Start'
      : mode === 'restart'
        ? 'Restart'
        : 'Apply';
  const activationTitle =
    mode === 'start'
      ? 'Start the applied graph'
      : mode === 'restart'
        ? 'Restart the applied graph'
        : 'Apply and start this draft';
  const activationMessage =
    mode === 'start'
      ? 'Graph started.'
      : mode === 'restart'
        ? 'Graph restarted.'
        : 'Graph applied and started.';
  const activationAvailable = runtime.capabilities.includes(
    mode === 'apply' ? 'config.applyAndStart' : 'xray.lifecycle',
  );
  const nativeAvailable = !graph.xray || runtime.capabilities.includes('xray.nativeImport');
  const observationAvailable =
    runtime.capabilities.includes('xray.observatory') ||
    (!compiled?.config.observatory && !compiled?.config.burstObservatory);
  const protocolAvailable = (
    [
      ['inbounds', 'inbound'],
      ['outbounds', 'outbound'],
    ] as const
  ).every(
    ([key, direction]) =>
      !jsonArray(compiled?.config[key]) ||
      (compiled.config[key] as Record<string, unknown>[]).every((p) =>
        ((runtime.protocols?.[direction] ?? []) as readonly string[]).includes(
          String(p.protocol).toLowerCase(),
        ),
      ),
  );
  const adapterInput =
    jsonArray(compiled?.config.inbounds) &&
    (compiled.config.inbounds as Record<string, unknown>[]).some(
      (i) => String(i.protocol).toLowerCase() === 'tun',
    );
  const capacityAvailable =
    !compiled ||
    (!!runtime.limits &&
      checks.configBytes <= runtime.limits.configBytes &&
      compiled.summary.outboundCount <= runtime.limits.outbounds &&
      compiled.summary.trafficRuleCount <= runtime.limits.routingRules);
  const adapterAvailable = !adapterInput || runtime.protocols?.adapterRuntime === true;

  const draftUnavailable = checks.pending
    ? 'Checking graph…'
    : !compiled || errors.length
      ? 'Resolve the graph errors first.'
      : !nativeAvailable ||
          !captureAvailable ||
          !observationAvailable ||
          !protocolAvailable ||
          !capacityAvailable
        ? 'The service does not support this draft. Open Run graph for details.'
        : '';
  const serviceUnavailable = !desktop
    ? 'Requires the Windows app.'
    : !connected || !snapshot
      ? 'Service offline.'
      : busy || progress
        ? 'Wait for the current operation.'
        : '';
  const validateReason = serviceUnavailable || draftUnavailable;
  const startReason =
    (syncingPool && 'Loading the applied Pool graph…') ||
    validateReason ||
    (!adapterAvailable ? 'The service cannot run this adapter input.' : '');
  const applyReason =
    startReason || (!activationAvailable ? 'Update the service to enable this action.' : '');
  const setupOutbounds = graph.nodes.filter(
    (node) =>
      node.data.kind === 'vless-outbound' &&
      (node.data.settings.address === 'edge.example.net' ||
        node.data.settings.id === 'wayrill-example') &&
      node.data.description ===
        'Fictional placeholder. Replace with a working VLESS profile before testing.',
  );
  const setupReason = setupOutbounds.length
    ? 'Replace the example outbound with a working profile from Stash.'
    : '';
  const canValidate = !validateReason,
    canApply = !applyReason && !setupReason;
  const rebuildReason = startReason || setupReason;
  const rebuildAvailable = runtime.capabilities.includes('config.rebuildRouting');
  async function validate() {
    if (!canValidate || !compiled) return false;
    const result = await runtime.run('config.validate', {
      config: compiled.config,
      ...(compiled.resources ? { resources: compiled.resources } : {}),
      ...(compiled.capture ? { capture: compiled.capture } : {}),
    });
    return (result ?? {}) as ConfigValidationResult;
  }
  async function activate() {
    if (!canApply || !compiled || !snapshot) return false;
    if (mode !== 'apply') {
      const result = await runtime.run(mode === 'start' ? 'core.start' : 'core.restart', {
        revision: snapshot.config.revision,
      });
      return result !== routingCommandSuperseded;
    }
    return applyDraft('config.applyAndStart');
  }
  async function rebuild() {
    if (!rebuildAvailable || rebuildReason || !compiled || !snapshot) return false;
    if (
      !window.confirm(
        `Rebuild routing from “${graph.name}”? Wayrill will recreate its capture adapters and clear its old traffic-leak protections. Connections will be interrupted and affected apps may connect directly during the rebuild.`,
      )
    )
      return false;
    return applyDraft('config.rebuildRouting');
  }
  async function applyDraft(method: 'config.applyAndStart' | 'config.rebuildRouting') {
    if (!compiled || !snapshot) return false;
    if (graph.poolId) {
      const { text } = await readSubscriptionDocument('applied');
      if (
        (!text ||
          !jsonEqual(
            poolRoutingState(parseGraph(text), layerPreferences),
            poolRoutingState(graph, layerPreferences),
          )) &&
        !window.confirm(
          'Apply changes to Pool-managed routes? This will pause automatic routing updates. To keep updates, use personal Before or After traffic rules, or edit your choices in Pool connection.',
        )
      )
        return false;
    }
    const result = await runtime.run(
      method,
      {
        config: compiled.config,
        ...(compiled.resources ? { resources: compiled.resources } : {}),
        ...(runtime.capabilities.includes('config.displayNames')
          ? { displayNames: compiled.displayNames }
          : {}),
        ...(compiled.capture ? { capture: compiled.capture } : {}),
        expectedRevision: snapshot.config.revision,
      },
      runtime.capabilities.includes('subscriptions.service')
        ? async () => ({ sourceGraphToken: await stageSubscriptionGraph(serializeGraph(graph)) })
        : undefined,
    );
    return result !== routingCommandSuperseded;
  }
  async function stop() {
    if (!canStop) return false;
    await runtime.run(
      'core.stop',
      graph.nodes.some((n) => n.data.kind === 'ics-tun' && isDisabledInbound(n.data))
        ? { disableSharing: true }
        : {},
    );
    return true;
  }
  return {
    view,
    checks,
    compiled,
    errors,
    canCall,
    canStop,
    canValidate,
    canApply,
    activationLabel,
    activationTitle,
    activationMessage,
    validateReason,
    applyReason: applyReason || setupReason,
    setupOutbounds,
    validate,
    activate,
    rebuild,
    rebuildAvailable,
    rebuildReason,
    stop,
    captureAvailable,

    activationAvailable,
    nativeAvailable,
    observationAvailable,
    protocolAvailable,
    capacityAvailable,
    adapterAvailable,
  };
}
export type GraphRuntimeActions = ReturnType<typeof createGraphRuntimeActions>;
