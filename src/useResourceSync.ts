import { effectLifetime } from './effectLifetime';
import { useEffect, useEffectEvent, useMemo, useState } from 'react';
import {
  desktopServiceAvailable,
  errorText,
  mutationOutcomeUnknown,
  serviceCall,
} from './serviceClient';
import { readResources, resourceFiles } from './graph/resources';
import type { GraphState } from './graph/types';
let pending: Promise<unknown> = Promise.resolve();
/** Serialize schedule writes; rapid Apply/Undo must leave the latest schedule installed. */
export default function useResourceSync(graph: GraphState | null, instanceId: string | null) {
  const [error, setError] = useState('');
  const loaded = graph !== null;
  const defaults = graph?.defaults;
  const plan = useMemo(() => {
    if (!loaded) return null;
    try {
      const resources = readResources(defaults);
      const schedule = {
        files: resourceFiles(resources),
        reloadAfterAutoUpdates: resources.reloadAfterAutoUpdates,
      };
      return { schedule, key: JSON.stringify(schedule) };
    } catch {
      // Graph diagnostics report invalid drafts.
      return null;
    }
  }, [loaded, defaults]);
  // A graph refresh can recreate identical defaults. Only a new schedule or
  // service instance should interrupt a pending write.
  const key = plan?.key;
  const currentSchedule = useEffectEvent(() => plan?.schedule);
  useEffect(() => {
    const schedule = currentSchedule();
    if (!schedule || !instanceId || !desktopServiceAvailable()) return;
    const lifetime = effectLifetime();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let wake: (() => void) | undefined;
    pending = pending
      .catch(() => {})
      .then(async () => {
        if (!lifetime.active()) return;
        for (let delay = 250; lifetime.active(); delay = Math.min(delay * 2, 5000)) {
          try {
            const base = await serviceCall('resources.scheduleVersion');
            if (!lifetime.active() || base.instanceId !== instanceId) return;
            await serviceCall('resources.configure', { base, schedule });
            if (lifetime.active()) setError('');
            return;
          } catch (e) {
            if (!lifetime.active()) return;
            const busy = !!e && typeof e === 'object' && 'code' in e && e.code === 'BUSY';
            const conflict =
              !!e && typeof e === 'object' && 'code' in e && e.code === 'RESOURCE_SCHEDULE_CHANGED';
            if (!busy && !conflict) setError('Resource files: ' + errorText(e));
            const retryable = !!e && typeof e === 'object' && 'retryable' in e && e.retryable;
            // Read a fresh revision while this schedule is still current. The
            // service rejects any older request that arrives after it commits.
            if (!busy && !retryable && !mutationOutcomeUnknown(e)) return;
            await new Promise<void>((resolve) => {
              wake = resolve;
              timer = setTimeout(resolve, delay);
            });
            wake = undefined;
          }
        }
      });
    return () => {
      lifetime.dispose();
      clearTimeout(timer);
      wake?.();
    };
  }, [key, instanceId]);
  return error;
}
