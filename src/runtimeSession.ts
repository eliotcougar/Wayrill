import type { SubscriptionStatus } from './profiles/serviceSubscriptions';
import {
  canSupersedeRoutingCommand,
  runtimeCommands,
  type RuntimeCommand,
  type CommandStage,
  type RuntimeOperation,
  isNativeActivity,
  type NativeActivity,
} from './runtimeProgress';
import { interruptible, waitForTestJob } from './outboundTestJobs';
import { resourceDependencies } from './graph/resources';
import { oneOf, jsonEqual, jsonRecord } from './graph/xrayJson';
import type { CapturePlan } from './graph/capture';
import type { DisplayNames } from './graph/displayNames';
import {
  isServiceBusy,
  mutationOutcomeUnknown,
  errorText,
  type ResourceScheduleVersion,
  type ServiceMessage,
  type ServiceSnapshot,
  type TransportState,
} from './serviceClient';

export interface ServiceProtocols {
  inbound: string[];
  outbound: string[];
  adapterRuntime: boolean;
}
interface Hello {
  instanceId: string;
  capabilities: string[];
  protocols?: ServiceProtocols;
  maxConfigBytes?: number;
  maxOutbounds?: number;
  maxRoutingRules?: number;
}
export interface ServiceView {
  snapshot: ServiceSnapshot;
  subscriptions: SubscriptionStatus;
  profile: {
    revision: number;
    config: Record<string, unknown> | null;
    capture?: CapturePlan | null;
    displayNames?: DisplayNames;
  };
  hello: Hello;
  sequence: number;
}
export type ServiceRequest = <T>(
  method: import('./serviceMethods').ServiceMethod,
  params?: Record<string, unknown>,
) => Promise<T>;
export interface RuntimeState {
  snapshot: ServiceSnapshot | null;
  subscriptions: SubscriptionStatus | null;
  savedConfig: Record<string, unknown> | null;
  savedCapture: CapturePlan | null;
  savedRevision: number;
  savedDisplayNames?: DisplayNames;
  connected: boolean;
  busy: boolean;
  pendingOperation?: RuntimeOperation;
  nativeActivity?: NativeActivity;
  commandStage?: CommandStage;
  error: string;
  errorAction?: string;
  notice: string;
  capabilities: string[];
  protocols: ServiceProtocols | null;
  limits: { configBytes: number; outbounds: number; routingRules: number } | null;
}

export type RoutingReceipt =
  | { state: 'pending' | 'succeeded' | 'notSubmitted' | 'unavailable' }
  | { state: 'failed'; error: import('./serviceClient').ServiceError };

export const routingCommandSuperseded = Symbol();

function commandOutcomeError(code: string, message: string) {
  return Object.assign(new Error(message), { code });
}

function commandNotice(method: RuntimeCommand, snapshot: ServiceSnapshot | null): string {
  if (method === 'config.validate')
    return 'The submitted configuration passed Xray validation. The running configuration was not changed.';
  if (!snapshot) return 'Command completed. Refresh to check the current runtime state.';
  if (method === 'config.refreshOutbounds') return 'Running outbounds updated.';
  if (method === 'config.rebuildRouting')
    return `Routing rebuilt from the selected graph. Applied revision ${snapshot.config.revision}.`;
  if (method === 'config.applyAndStart')
    return `Apply completed. Service reported revision ${snapshot.config.revision}; Xray: ${snapshot.core.state}.`;
  if (method === 'core.start' || method === 'core.restart')
    return `${method === 'core.start' ? 'Start' : 'Restart'} completed. Service reported revision ${snapshot.config.revision}; Xray: ${snapshot.core.state}.`;
  if (method === 'core.stop') {
    const proxy = snapshot.systemProxy;
    return `Stop completed. Xray: ${snapshot.core.state}. ${
      proxy.conflict
        ? 'External Windows proxy settings were preserved; review ownership.'
        : proxy.recoveryPending || proxy.managed || snapshot.systemCapture?.managed
          ? 'Windows proxy restoration needs attention; review ownership.'
          : 'Wayrill no longer owns Windows proxy settings.'
    }`;
  }
  return '';
}

const syncRetryDelays = [250, 500, 1000, 2000, 4000];

function changedFields<T>(before: T, patch: Partial<T>) {
  for (const key in patch)
    if (key !== 'snapshot' && Object.hasOwn(patch, key) && before[key] !== patch[key]) return true;
  return false;
}
function isSubscriptionStatus(value: unknown): value is SubscriptionStatus {
  if (!jsonRecord(value)) return false;
  const { error, activeRun, statuses } = value;
  return (
    Number.isSafeInteger(value.version) &&
    typeof value.initialized === 'boolean' &&
    typeof value.busy === 'boolean' &&
    typeof value.automatic === 'boolean' &&
    (value.appliedRevision === null || Number.isSafeInteger(value.appliedRevision)) &&
    (value.appliedSourceHash === null || typeof value.appliedSourceHash === 'string') &&
    (error === null ||
      (jsonRecord(error) &&
        typeof error.code === 'string' &&
        typeof error.message === 'string' &&
        typeof error.retryable === 'boolean')) &&
    (activeRun == null ||
      (jsonRecord(activeRun) &&
        Number.isSafeInteger(activeRun.job) &&
        typeof activeRun.groupId === 'string' &&
        typeof activeRun.automatic === 'boolean' &&
        typeof activeRun.cancelling === 'boolean')) &&
    jsonRecord(statuses) &&
    Object.values(statuses).every(
      (item) =>
        jsonRecord(item) &&
        oneOf(['refreshing', 'testing', 'idle', 'error'], item.state) &&
        typeof item.message === 'string',
    )
  );
}
function isRuntimeSnapshot(value: unknown, instanceId: string): value is ServiceSnapshot {
  // Upgrade receipts also have a core field but cannot replace a snapshot.
  return (
    jsonRecord(value) &&
    value.instanceId === instanceId &&
    jsonRecord(value.config) &&
    typeof value.config.revision === 'number' &&
    jsonRecord(value.core) &&
    typeof value.core.state === 'string'
  );
}

function editorStatus(snapshot: ServiceSnapshot | null) {
  return (
    snapshot && {
      ...snapshot,
      uptimeSeconds: undefined,
      traffic: undefined,
      observation: undefined,
      fakeDns: undefined,
    }
  );
}

// Command replies and subscription events arrive independently. An event snapshot
// must never be replaced by an older status request that was already in flight.
export class RuntimeSession {
  private state: RuntimeState = {
    snapshot: null,
    subscriptions: null,
    savedConfig: null,
    savedRevision: -1,
    savedCapture: null,
    connected: false,
    busy: false,
    error: '',
    notice: '',
    capabilities: [],
    protocols: null,
    limits: null,
  };
  private listeners = new Set<() => void>();
  private editorState = this.state;
  private editorStatus = editorStatus(this.state.snapshot);
  private epoch = 0;
  private transportEpoch = 0;
  private cursor = { instanceId: '', sequence: 0 };
  private fetching: Promise<void> | null = null;
  private refreshVersion = 0;
  private command = 0;
  private receiptWait?: AbortController;

  constructor(private request: ServiceRequest) {}

  getSnapshot = () => this.state;
  getLiveSnapshot = () => this.state.snapshot;
  getEditorState = () => this.editorState;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
  update = (patch: Partial<RuntimeState>) => {
    const before = this.state;
    this.state = {
      ...this.state,
      ...('error' in patch ? { errorAction: undefined } : {}),
      ...patch,
    };
    // Polling snapshots also carry real lifecycle and ownership transitions.
    // Compare those fields by value, and leave rate/probe consumers on the live store.
    const { snapshot } = this.state;
    if (snapshot !== before.snapshot) {
      const status = editorStatus(snapshot);
      if (!jsonEqual(this.editorStatus, status)) {
        this.editorStatus = status;
        this.editorState = this.state;
      }
    }
    if (before.errorAction !== this.state.errorAction || changedFields(before, patch))
      this.editorState = this.state;
    for (const listener of this.listeners) listener();
  };

  transport = (state: TransportState) => {
    this.transportEpoch++;
    this.update({
      connected: state.connected,
      ...(!state.connected ? { nativeActivity: undefined } : {}),
      ...(state.connected ? { error: '' } : state.error ? { error: errorText(state.error) } : {}),
    });
  };

  message = (message: ServiceMessage) => {
    if (message.type === 'response') {
      if (!message.ok || !message.result.snapshot) return;
      const snapshot = message.result.snapshot,
        sequence = message.result.sequence ?? 0;
      if (snapshot.instanceId === this.cursor.instanceId && sequence < this.cursor.sequence) return;
      this.cursor = { instanceId: snapshot.instanceId, sequence };
      this.epoch++;
      this.update({
        snapshot,
        subscriptions: message.result.subscriptions ?? null,
        nativeActivity: undefined,
        ...(message.result.replayGap
          ? { notice: 'Service state was refreshed after reconnection.' }
          : {}),
      });
      void this.refresh().catch(() => {});
      return;
    }
    // Only newer frames from the acknowledged instance can advance runtime state.
    if (this.cursor.instanceId && message.instanceId !== this.cursor.instanceId) return;
    if (message.sequence <= this.cursor.sequence || message.kind === 'core.log') return;
    this.cursor = { instanceId: message.instanceId, sequence: message.sequence };
    if (message.kind === 'subscriptions.changed' || message.kind === 'subscriptions.progress') {
      if (!isSubscriptionStatus(message.payload)) return;
      this.epoch++;
      this.update({ subscriptions: message.payload });
      return;
    }
    if (message.kind === 'runtime.activity') {
      if (isNativeActivity(message.payload)) this.update({ nativeActivity: message.payload });
      return;
    }
    if (isRuntimeSnapshot(message.payload, message.instanceId)) {
      const snapshot = message.payload;
      this.epoch++;
      this.update({ snapshot, nativeActivity: undefined });
      if (snapshot.config.revision !== this.state.savedRevision)
        void this.refresh().catch(() => {});
    }
  };

  private async readView(transportEpoch: number): Promise<ServiceView | undefined> {
    let retries = 0;
    while (transportEpoch === this.transportEpoch) {
      try {
        return await this.request<ServiceView>('service.sync');
      } catch (error) {
        const delay = syncRetryDelays.at(retries++);
        if (!isServiceBusy(error) || delay === undefined) throw error;
        if (transportEpoch !== this.transportEpoch) return;
        await new Promise<void>((resolve) => setTimeout(resolve, delay));
      }
    }
    return undefined;
  }

  refresh = (): Promise<void> => {
    ++this.refreshVersion;
    return (this.fetching ??= this.refreshUntilCurrent());
  };

  private async refreshUntilCurrent() {
    let requestEpoch = this.epoch;
    try {
      for (;;) {
        const version = this.refreshVersion;
        requestEpoch = this.epoch;
        const transportEpoch = this.transportEpoch;
        let view: ServiceView | undefined;
        try {
          view = await this.readView(transportEpoch);
        } catch (error) {
          // A reconnect/manual refresh queued behind this request still needs
          // its turn, but repeated snapshots must not reset the busy retry budget.
          if (
            version !== this.refreshVersion &&
            (!isServiceBusy(error) || transportEpoch !== this.transportEpoch)
          )
            continue;
          throw error;
        }
        if (!view || transportEpoch !== this.transportEpoch) {
          if (this.state.connected || version !== this.refreshVersion) continue;
          throw Object.assign(new Error('Service disconnected during synchronization.'), {
            code: 'DISCONNECTED',
          });
        }
        const { snapshot, profile, hello, subscriptions, sequence } = view;
        const newer =
          snapshot.instanceId === this.cursor.instanceId && sequence < this.cursor.sequence;
        const current = this.state.snapshot;
        if (
          (requestEpoch !== this.epoch && current?.instanceId !== snapshot.instanceId) ||
          (newer &&
            (profile.revision !== current?.config.revision ||
              snapshot.config.sha256 !== current.config.sha256))
        ) {
          continue;
        }
        // Progress can arrive faster than a large profile reply is decoded. A
        // matching profile is still valid; keep newer live state instead of
        // requesting the same full document indefinitely.
        if (!newer) this.cursor = { instanceId: snapshot.instanceId, sequence };
        this.update({
          ...(!newer ? { snapshot, subscriptions } : {}),
          savedConfig: profile.config,
          savedCapture: profile.capture ?? null,
          savedDisplayNames: profile.displayNames ?? undefined,
          savedRevision: profile.revision,
          capabilities: hello.capabilities,
          protocols: hello.protocols ?? null,
          limits:
            typeof hello.maxConfigBytes === 'number' &&
            typeof hello.maxOutbounds === 'number' &&
            typeof hello.maxRoutingRules === 'number'
              ? {
                  configBytes: hello.maxConfigBytes,
                  outbounds: hello.maxOutbounds,
                  routingRules: hello.maxRoutingRules,
                }
              : null,
          connected: true,
        });
        if (version === this.refreshVersion) return;
      }
    } catch (error) {
      this.update({
        connected: this.state.connected && (isServiceBusy(error) || requestEpoch !== this.epoch),
        error: errorText(error),
      });
      throw error;
    } finally {
      // Clear in the same turn as the last version check. A subscriber may
      // already have queued another refresh in the next microtask.
      this.fetching = null;
    }
  }

  private async reconcile(ticket: string, instanceId: string, signal: AbortSignal) {
    for (;;) {
      signal.throwIfAborted();
      if (this.state.connected && this.state.snapshot?.instanceId !== instanceId)
        throw commandOutcomeError(
          'COMMAND_OUTCOME_UNAVAILABLE',
          'The service restarted before the command outcome could be confirmed. Review the current routing state.',
        );
      let receipt: RoutingReceipt | undefined;
      try {
        receipt = await interruptible(signal, () =>
          this.request<RoutingReceipt>('service.operationGet', { ticket }),
        );
      } catch (error) {
        signal.throwIfAborted();
        if (jsonRecord(error) && error.code === 'METHOD_NOT_FOUND')
          throw commandOutcomeError(
            'COMMAND_OUTCOME_UNAVAILABLE',
            'The command outcome is unavailable. Review the current routing state.',
          );
        if (
          !mutationOutcomeUnknown(error) &&
          !isServiceBusy(error) &&
          !(jsonRecord(error) && error.code === 'SERVICE_STOPPING')
        )
          throw error;
      }
      switch (receipt?.state) {
        case 'pending':
          await waitForTestJob(250, signal);
          break;
        case 'succeeded':
          return;
        case 'failed':
          throw Object.assign(new Error(receipt.error.message), receipt.error);
        case 'notSubmitted':
          throw commandOutcomeError(
            'COMMAND_NOT_SUBMITTED',
            'The routing command did not reach the service. You can try it again.',
          );
        case 'unavailable':
          throw commandOutcomeError(
            'COMMAND_OUTCOME_UNAVAILABLE',
            'The command outcome is unavailable. Review the current routing state.',
          );
        case undefined:
        default:
          // A missing reply or an unfamiliar service state must not spin.
          await waitForTestJob(1000, signal);
      }
    }
  }

  run = async (
    method: RuntimeCommand,
    params: Record<string, unknown> = {},
    prepare?: () => Promise<Record<string, unknown>>,
  ) => {
    if (
      this.state.busy &&
      !(
        method === 'core.stop' &&
        canSupersedeRoutingCommand(this.state.pendingOperation, this.state.commandStage)
      )
    )
      throw new Error('Wait for the current service operation to finish.');
    this.receiptWait?.abort();
    this.receiptWait = undefined;
    const command = ++this.command;
    const current = () => this.command === command;
    const operation = runtimeCommands[method];
    this.update({
      busy: true,
      pendingOperation: operation,
      commandStage: operation && operation !== 'stop' ? 'prepare' : 'request',
      error: '',
      notice: '',
    });
    let acknowledged = false;
    let dispatched = false;
    const instanceId = this.state.snapshot?.instanceId;
    const tracked =
      !!instanceId && !!operation && this.state.capabilities.includes('routing.commandReceipts');
    let ticket: string | undefined;
    try {
      // Register the intent before any preflight can block on a slow download or
      // graph transfer. A Stop from the tray can revoke this same ticket.
      if (tracked) {
        ticket = (
          await this.request<{ ticket: string }>('service.operationPrepare', {
            method,
            instanceId,
          })
        ).ticket;
      }
      if (!current()) return routingCommandSuperseded;
      let payload = params;
      if (params.resources && params.config) {
        const { resources, ...rest } = params;
        const required = resourceDependencies(params.config);
        if (required.length) {
          this.update({ commandStage: 'resources' });
          const deadline = Date.now() + 300_000;
          const base = await this.request<ResourceScheduleVersion>('resources.scheduleVersion');
          for (;;) {
            if (!current()) return routingCommandSuperseded;
            const prepared = await this.request<{ ready: boolean; busy: boolean }>(
              'resources.ensure',
              { files: resources, required, base, ...(ticket ? { routingTicket: ticket } : {}) },
            );
            if (!current()) return routingCommandSuperseded;
            if (prepared.ready && !prepared.busy) break;
            if (!prepared.busy || Date.now() > deadline)
              throw new Error(
                'Resource files are not ready. Review Settings → General settings → Resource files.',
              );
            this.update({ notice: 'Preparing resource files…' });
            await new Promise((resolve) => setTimeout(resolve, 1000));
          }
        }
        payload = rest;
      }
      if (operation && operation !== 'stop') this.update({ commandStage: 'prepare' });
      if (prepare) payload = { ...payload, ...(await prepare()) };
      if (!current()) return routingCommandSuperseded;
      this.update({ commandStage: 'request' });
      dispatched = true;
      let result: unknown;
      try {
        result = await this.request<unknown>(method, ticket ? { ...payload, ticket } : payload);
      } catch (error) {
        if (!current()) return routingCommandSuperseded;
        if (!ticket || !instanceId || !mutationOutcomeUnknown(error)) throw error;
        const wait = new AbortController();
        this.receiptWait = wait;
        this.update({ commandStage: 'reconcile' });
        try {
          await this.reconcile(ticket, instanceId, wait.signal);
        } finally {
          if (this.receiptWait === wait) this.receiptWait = undefined;
        }
      }
      if (this.command !== command) return routingCommandSuperseded;
      acknowledged = true;
      this.update({ commandStage: 'refresh' });
      await this.refresh();
      if (!current()) return routingCommandSuperseded;
      this.update({ notice: commandNotice(method, this.state.snapshot) });
      return result;
    } catch (error) {
      if (this.command !== command) return routingCommandSuperseded;
      if (!acknowledged) {
        try {
          await this.refresh();
        } catch {
          /* Keep the command failure alongside offline state. */
        }
      }
      if (!current()) return routingCommandSuperseded;
      this.update({
        errorAction: method,
        error: acknowledged
          ? `The command completed, but runtime status could not be refreshed: ${errorText(error)}`
          : dispatched && !tracked && method !== 'config.validate' && mutationOutcomeUnknown(error)
            ? `The command outcome is unknown. Check the current runtime state before retrying. ${errorText(error)}`
            : errorText(error),
      });
      throw error;
    } finally {
      if (ticket && !dispatched) {
        // A failed or superseded preparation cannot leave an unused live ticket.
        void this.request('service.operationGet', { ticket }).catch(() => {});
      }
      if (current())
        this.update({
          busy: false,
          pendingOperation: undefined,
          commandStage: undefined,
          nativeActivity: undefined,
        });
    }
  };
}
