import { recordOrEmpty } from '@wayrill/core/xrayJson';
import { createContext, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  desktopServiceAvailable,
  errorText,
  mutationOutcomeUnknown,
  serviceCall,
} from '../serviceClient';
import { protectedWrite } from '../protectedStorage';
import { serializeStash } from './import';
import { toDocument } from '../graph/model';
import {
  readSubscriptionProgress,
  refreshServiceStash,
  sendSubscriptionContext,
  waitSubscriptionJob,
  type SubscriptionStatus,
} from './serviceSubscriptions';
import type { GraphState } from '../graph/types';
import type useStash from './useStash';

export type MaintenanceStatus = SubscriptionStatus['statuses'][string];

// The service needs a parseable graph for Stash references and test settings.
// Keep layout in the editor's saved document only.
function maintenanceDraft(graph: GraphState) {
  const draft = toDocument(graph);
  delete draft.viewport;
  for (const node of draft.nodes) node.position = { x: 0, y: 0 };
  return JSON.stringify(draft);
}

export default function useSubscriptionMaintenance(
  store: Pick<ReturnType<typeof useStash>, 'get' | 'getBase'>,
  graph: GraphState,
  instanceId: string | null,
  paused: boolean,
  testUrl: string,
  egress = '',
  serviceStatus: SubscriptionStatus | null = null,
) {
  const [statuses, setStatuses] = useState<Record<string, MaintenanceStatus>>({});
  const [contextError, setContextError] = useState('');
  const [foregroundBusy, setForegroundBusy] = useState(false);
  const ready = !!instanceId;
  const current = useRef({ store, ready });
  current.current = { store, ready };
  const foreground = useRef({ count: 0, done: Promise.resolve() });
  const testContext = useMemo(
    () => JSON.stringify([graph.defaults, egress]),
    [graph.defaults, egress],
  );
  const acknowledged = useRef<{
    instanceId: string;
    draft: string;
    testUrl: string;
    testContext: string;
  } | null>(null);
  const activeRun = serviceStatus?.activeRun;
  function cancel(id: string, automaticOnly = false) {
    if (
      !activeRun ||
      activeRun.groupId !== id ||
      activeRun.cancelling ||
      (automaticOnly && !activeRun.automatic)
    )
      return;
    void readSubscriptionProgress('subscriptions.cancel', { job: activeRun.job }).catch(
      (error: unknown) =>
        setStatuses((previous) => ({
          ...previous,
          [id]: { state: 'error', message: errorText(error) },
        })),
    );
  }
  const clearStatus = useCallback((id: string) => {
    setStatuses((previous) => {
      const next = { ...previous };
      delete next[id];
      return next;
    });
  }, []);
  const withForeground = useCallback(
    async <T>(action: () => T | Promise<T>, signal?: AbortSignal) => {
      const previous = foreground.current.done;
      let release!: () => void;
      foreground.current.done = new Promise<void>((resolve) => {
        release = resolve;
      });
      foreground.current.count++;
      setForegroundBusy(true);
      try {
        await previous;
        signal?.throwIfAborted();
        return await action();
      } finally {
        foreground.current.count--;
        setForegroundBusy(!!foreground.current.count);
        release();
      }
    },
    [],
  );
  const run = useCallback(
    async (
      id: string,
      operation: 'refresh' | 'test',
      entryIds?: string[],
      signal?: AbortSignal,
    ) => {
      const viewClosed = () =>
        signal?.reason instanceof DOMException && signal.reason.name === 'ViewClosed';
      const checkCancelled = () => {
        if (!viewClosed()) signal?.throwIfAborted();
      };
      checkCancelled();
      if (!current.current.ready || !desktopServiceAvailable())
        throw new Error('The subscription service is unavailable.');
      const store = current.current.store;
      await protectedWrite('stash', serializeStash(store.get()), store.getBase());
      checkCancelled();
      const { job } = await serviceCall('subscriptions.prepareRun');
      let cancellation: Promise<unknown> | undefined;
      const isCancelling = () => cancellation !== undefined;
      const abort = () => {
        if (!viewClosed()) {
          cancellation ??= readSubscriptionProgress('subscriptions.cancel', { job }).catch(
            (error: unknown) => error,
          );
        }
      };
      signal?.addEventListener('abort', abort, { once: true });
      if (signal?.aborted) abort();
      try {
        if (!isCancelling()) {
          try {
            await serviceCall('subscriptions.run', {
              job,
              groupId: id,
              operation,
              ...(entryIds ? { entryIds } : {}),
            });
          } catch (error) {
            // The job query settles a lost start reply. An unused reservation
            // is closed by the query so a late submission cannot run.
            if (!mutationOutcomeUnknown(error) && !isCancelling()) throw error;
          }
        }
        if (cancellation) await cancellation;
        await waitSubscriptionJob(job, undefined);
      } finally {
        signal?.removeEventListener('abort', abort);
      }
      const state = await serviceCall<SubscriptionStatus>('subscriptions.status');
      await refreshServiceStash(state.version);
    },
    [],
  );
  useEffect(() => {
    if (!ready || !serviceStatus) return;
    let cancelled = false;
    setStatuses(serviceStatus.statuses);
    if (serviceStatus.error) {
      setStatuses({
        ...serviceStatus.statuses,
        service: { state: 'error', message: errorText(serviceStatus.error) },
      });
      return;
    }
    void refreshServiceStash(serviceStatus.version).catch((e: unknown) => {
      if (!cancelled)
        setStatuses((previous) => ({
          ...previous,
          service: { state: 'error', message: errorText(e) },
        }));
    });
    return () => {
      cancelled = true;
    };
  }, [ready, serviceStatus]);
  useEffect(() => {
    if (!instanceId || !desktopServiceAvailable()) return;
    let active = true;
    let timer = setTimeout(() => {
      const draft = maintenanceDraft(graph);
      const last = acknowledged.current;
      if (
        last?.instanceId === instanceId &&
        last.draft === draft &&
        last.testUrl === testUrl &&
        last.testContext === testContext
      )
        return;
      // A pending write can still land after the user undoes the change.
      acknowledged.current = null;
      const sync = async () => {
        try {
          await sendSubscriptionContext({ draft, testUrl, testContext });
          if (!active) return;
          acknowledged.current = { instanceId, draft, testUrl, testContext };
          setContextError('');
        } catch (error) {
          if (!active) return;
          setContextError(errorText(error));
          const failure = recordOrEmpty(error);
          if (failure.retryable || failure.code === 'BUSY' || mutationOutcomeUnknown(error))
            timer = setTimeout(() => void sync(), 15000);
        }
      };
      void sync();
    }, 1500);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [graph, instanceId, testUrl, testContext]);
  return {
    appliedRevision: serviceStatus?.appliedRevision ?? null,
    appliedSourceHash: serviceStatus?.appliedSourceHash ?? null,
    statuses:
      contextError && !Object.hasOwn(statuses, 'service')
        ? { ...statuses, service: { state: 'error' as const, message: contextError } }
        : statuses,
    run,
    cancel,
    cancelAutomatic: (id: string) => cancel(id, true),
    cancellableGroup: activeRun?.cancelling ? undefined : activeRun?.groupId,
    clearStatus,
    withForeground,
    foregroundBusy,
    available: ready && !paused && desktopServiceAvailable(),
  };
}
export type SubscriptionMaintenanceController = ReturnType<typeof useSubscriptionMaintenance>;
export const SubscriptionMaintenanceContext =
  createContext<SubscriptionMaintenanceController | null>(null);
