import { jsonRecord, oneOf } from '../graph/xrayJson';
import type { StashEntry, StashGroup } from './import';

export interface SubscriptionMaintenance {
  autoRefresh: boolean;
  refreshMinutes: number;
  removeUnreachable: boolean;
  maxRetries: number;
  viaProxy: boolean;
}
export interface SubscriptionHealth {
  status: 'alive' | 'dead' | 'unavailable';
  checkedAt: number;
  cycleId?: string;
  profileId: string;
  latencyMs: number | null;
}
export interface HealthObservation {
  entryId: string;
  health: SubscriptionHealth;
}
export const maintenanceDefaults: SubscriptionMaintenance = {
  autoRefresh: false,
  refreshMinutes: 360,
  removeUnreachable: false,
  maxRetries: 2,
  viaProxy: false,
};
export const validRefreshMinutes = (n: number) => Number.isInteger(n) && n >= 1 && n <= 10080;
export const validMaxRetries = (n: number) => Number.isInteger(n) && n >= 0 && n <= 5;

export function validMaintenance(value: unknown): value is SubscriptionMaintenance {
  return (
    jsonRecord(value) &&
    typeof value.autoRefresh === 'boolean' &&
    typeof value.viaProxy === 'boolean' &&
    typeof value.removeUnreachable === 'boolean' &&
    typeof value.maxRetries === 'number' &&
    validMaxRetries(value.maxRetries) &&
    typeof value.refreshMinutes === 'number' &&
    validRefreshMinutes(value.refreshMinutes)
  );
}
export const validCycleId = (id: unknown) => typeof id === 'string' && /^[a-f0-9]{32}$/.test(id);

export const newTestCycle = () => ({
  testCycleAt: Date.now(),
  testCycleId: crypto.randomUUID().replaceAll('-', ''),
});

export function validHealth(value: unknown): value is SubscriptionHealth {
  if (!jsonRecord(value)) return false;
  const v = value;
  return (
    oneOf(['alive', 'dead', 'unavailable'], v.status) &&
    (v.cycleId === undefined || validCycleId(v.cycleId)) &&
    typeof v.checkedAt === 'number' &&
    Number.isSafeInteger(v.checkedAt) &&
    v.checkedAt >= 0 &&
    typeof v.profileId === 'string' &&
    /^[a-f0-9]{32}$/.test(v.profileId) &&
    (v.latencyMs === null ||
      (typeof v.latencyMs === 'number' && Number.isFinite(v.latencyMs) && v.latencyMs >= 0))
  );
}
/** Reachability reports never disable a saved configuration. */
export const entryAvailable = (entry: StashEntry) => !!entry.profile;

/** Refresh timing changes do not invalidate completed tests or restart a scan. */
export function setGroupMaintenance(group: StashGroup, value: SubscriptionMaintenance): StashGroup {
  const previous = group.maintenance ?? maintenanceDefaults;
  if (
    (value.removeUnreachable || group.testCycleAt === undefined) &&
    previous.autoRefresh === value.autoRefresh &&
    previous.refreshMinutes === value.refreshMinutes &&
    previous.removeUnreachable === value.removeUnreachable &&
    previous.maxRetries === value.maxRetries &&
    previous.viaProxy === value.viaProxy
  )
    return group;
  const retest =
    value.removeUnreachable &&
    (value.removeUnreachable !== previous.removeUnreachable ||
      value.maxRetries !== previous.maxRetries);
  return {
    ...group,
    maintenance: value,
    ...(retest ? { lastTestAt: undefined } : {}),
    ...(retest || !value.removeUnreachable
      ? { testCycleAt: undefined, testCycleId: undefined }
      : {}),
  };
}

/** Normalize the immediately preceding saved setting; all writes use the new policy. */
export function normalizeMaintenance(value: unknown): unknown {
  if (!value || typeof value !== 'object' || !('testMode' in value)) return value;
  if (!['off', 'disable', 'delete'].includes(String(value.testMode))) return value;
  const settings = { ...value } as Record<string, unknown>;
  settings.removeUnreachable = settings.testMode === 'delete';
  delete settings.testMode;
  delete settings.retestMinutes;
  return settings;
}
