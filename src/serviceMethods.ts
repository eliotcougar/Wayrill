// Generated from the protocol registry and service/api.schema.json by tools/Check-ServiceCommands.mjs --write.
import type { CapturePlan } from './graph/capture';
import type { DisplayNames } from './graph/displayNames';
import type { ResourceFilePlan } from './graph/resources';
import type {
  ServiceSnapshot,
  ResourceScheduleVersion,
  ConfigValidationResult as Validation,
  ResourceStatus,
} from './serviceClient';
import type { Health } from './useSharingHealth';
import type { RoutingReceipt as Receipt } from './runtimeSession';
type Ticket = { ticket: string };
type Readiness = { ready: boolean; busy: boolean };
type ScheduleVersion = ResourceScheduleVersion;
type Upload = { upload: string };
type Received = { received: number };
type ImportResult = ResourceStatus | null;
type Preparation = { transactionId: string; revision: number };
type Job = { job: number };
export type RoutingMethod =
  | 'config.apply'
  | 'config.applyAndStart'
  | 'config.rebuildRouting'
  | 'config.refreshOutbounds'
  | 'core.restart'
  | 'core.start'
  | 'core.stop';
export type ServiceMethod =
  | 'appProtection.get'
  | 'appProtection.set'
  | 'browserTimezone.add'
  | 'browserTimezone.list'
  | 'browserTimezone.refresh'
  | 'browserTimezone.remove'
  | 'browserTimezone.set'
  | 'config.apply'
  | 'config.applyAndStart'
  | 'config.get'
  | 'config.rebuildRouting'
  | 'config.refreshOutbounds'
  | 'config.validate'
  | 'core.restart'
  | 'core.start'
  | 'core.stop'
  | 'outbounds.interfaces'
  | 'outbounds.testCancel'
  | 'outbounds.testGet'
  | 'outbounds.testPlanStart'
  | 'outbounds.testStart'
  | 'pool.bind'
  | 'pool.disconnect'
  | 'pool.enroll'
  | 'pool.preview'
  | 'pool.previewResult'
  | 'pool.refresh'
  | 'pool.setInterval'
  | 'pool.status'
  | 'privateForwarding.import'
  | 'privateForwarding.list'
  | 'privateForwarding.port'
  | 'privateForwarding.remove'
  | 'privateForwarding.start'
  | 'privateForwarding.stop'
  | 'resources.browse'
  | 'resources.browseCancel'
  | 'resources.browseGet'
  | 'resources.configure'
  | 'resources.ensure'
  | 'resources.scheduleVersion'
  | 'resources.status'
  | 'resources.update'
  | 'resources.uploadBegin'
  | 'resources.uploadCancel'
  | 'resources.uploadChunk'
  | 'resources.uploadCommit'
  | 'resources.uploadPrepare'
  | 'routing.activity'
  | 'routing.diagnosticCancel'
  | 'routing.diagnosticGet'
  | 'routing.diagnosticPrepare'
  | 'routing.diagnosticStart'
  | 'routing.log'
  | 'service.hello'
  | 'service.operationGet'
  | 'service.operationPrepare'
  | 'service.status'
  | 'service.sync'
  | 'startup.set'
  | 'subscriptions.cancel'
  | 'subscriptions.job'
  | 'subscriptions.prepareRun'
  | 'subscriptions.read'
  | 'subscriptions.replace'
  | 'subscriptions.run'
  | 'subscriptions.status'
  | 'subscriptions.timezoneChoices'
  | 'subscriptions.uploadAbort'
  | 'subscriptions.uploadChunk'
  | 'subscriptions.uploadCommit'
  | 'subscriptions.uploadPrepare'
  | 'subscriptions.uploadStart'
  | 'system.capture.clear'
  | 'system.capture.diagnose'
  | 'system.capture.get'
  | 'system.capture.keepExternal'
  | 'system.capture.restore'
  | 'system.capture.restoreAll'
  | 'system.capture.set'
  | 'system.capture.setScope'
  | 'timezone.probeStart'
  | 'traffic.dns'
  | 'traffic.resetDns'
  | 'traffic.endpoints'
  | 'traffic.get'
  | 'traffic.history'
  | 'traffic.reset'
  | 'traffic.resetPriority'
  | 'tun.adapters.get'
  | 'tun.adapters.remove'
  | 'tun.adapters.set'
  | 'tun.interfaces'
  | 'tun.sharing.get'
  | 'tun.sharing.health'
  | 'tun.sharing.keep'
  | 'tun.sharing.repair'
  | 'tun.sharing.restore'
  | 'windows.catalog'
  | 'windows.describeExecutable'
  | 'windows.loopback.get'
  | 'windows.loopback.set';
export type Contracts = {
  'core.prepareUpgrade': [Record<string, never>, Preparation];
  'core.stopForUpgrade': [Record<string, never>, ServiceSnapshot];
  'resources.scheduleVersion': [Record<string, never>, ScheduleVersion];
  'resources.uploadPrepare': [Record<string, never>, Upload];
  'routing.diagnosticPrepare': [Record<string, never>, Ticket];
  'subscriptions.prepareRun': [Record<string, never>, Job];
  'service.operationPrepare': [{ method: RoutingMethod; instanceId: string }, Ticket];
  'service.operationGet': [{ ticket: string }, Receipt];
  'core.stop': [{ ticket?: string; disableSharing?: boolean }, ServiceSnapshot];
  'config.validate': [
    { config: Record<string, unknown>; capture?: CapturePlan | null },
    Validation,
  ];
  'config.apply': [
    {
      ticket?: string;
      config: Record<string, unknown>;
      expectedRevision: number;
      capture?: CapturePlan | null;
      displayNames?: DisplayNames;
      sourceGraph?: string;
      sourceGraphToken?: string;
    },
    ServiceSnapshot,
  ];
  'config.applyAndStart': [
    {
      ticket?: string;
      config: Record<string, unknown>;
      expectedRevision: number;
      capture?: CapturePlan | null;
      displayNames?: DisplayNames;
      sourceGraph?: string;
      sourceGraphToken?: string;
    },
    ServiceSnapshot,
  ];
  'config.refreshOutbounds': [
    {
      ticket?: string;
      config: Record<string, unknown>;
      expectedRevision: number;
      capture?: CapturePlan | null;
      displayNames?: DisplayNames;
      sourceGraph?: string;
      sourceGraphToken?: string;
    },
    ServiceSnapshot,
  ];
  'config.rebuildRouting': [
    {
      ticket?: string;
      config: Record<string, unknown>;
      expectedRevision: number;
      capture?: CapturePlan | null;
      displayNames?: DisplayNames;
      sourceGraph?: string;
      sourceGraphToken?: string;
    },
    ServiceSnapshot,
  ];
  'core.start': [{ ticket?: string; revision: number }, ServiceSnapshot];
  'core.restart': [{ ticket?: string; revision: number }, ServiceSnapshot];
  'resources.status': [Record<string, never>, ResourceStatus];
  'resources.configure': [
    {
      base: ResourceScheduleVersion;
      schedule: { files: Array<ResourceFilePlan>; reloadAfterAutoUpdates?: boolean };
    },
    ResourceStatus,
  ];
  'resources.update': [
    { base?: ResourceScheduleVersion; files: Array<ResourceFilePlan> },
    ResourceStatus,
  ];
  'resources.ensure': [
    {
      base?: ResourceScheduleVersion;
      routingTicket?: string;
      files: Array<ResourceFilePlan>;
      required: Array<string>;
    },
    Readiness,
  ];
  'resources.uploadBegin': [
    { upload?: string; id?: string; file: string; kind: 'geoip' | 'geosite'; bytes: number },
    Upload,
  ];
  'resources.uploadChunk': [{ upload: string; offset: number; hex: string }, Received];
  'resources.uploadCommit': [{ upload: string }, ResourceStatus];
  'resources.uploadCancel': [{ upload: string }, ImportResult];
  'traffic.dns': [
    { instanceId: string; generation: number; revision: number; ids: Array<string> },
    (
      | { pending: true }
      | {
          pending: false;
          rows: Record<
            string,
            { sinceMs: number; replies: number; micros: number; failed: number; cached: number }
          >;
        }
    ),
  ];
  'traffic.resetDns': [
    { instanceId: string; generation: number; revision: number; ids: Array<string> },
    (
      | { pending: true }
      | {
          pending: false;
          rows: Record<
            string,
            { sinceMs: number; replies: number; micros: number; failed: number; cached: number }
          >;
        }
    ),
  ];
  'tun.sharing.health': [Record<string, never>, Health];
  'tun.sharing.repair': [{ expectedSession: string; routeOnly: boolean }, Health];
  'tun.sharing.restore': [Record<string, never>, ServiceSnapshot];
};
