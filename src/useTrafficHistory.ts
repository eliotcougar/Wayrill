import { useEffect, useRef, useState } from 'react';
import { serviceCall, errorText } from './serviceClient';
import type { RuntimeController } from './useRuntime';
import {
  appendTrafficPoint,
  mergeTrafficPoints,
  type TrafficHistory,
  type TrafficPoint,
} from './traffic';

export default function useTrafficHistory(runtime: RuntimeController, open = true) {
  const traffic = runtime.snapshot?.traffic;
  const revision = traffic?.revision;
  const generation = traffic?.generation;
  const lastSample = traffic?.lastSample;
  const counterEpoch = traffic?.counterEpoch ?? 0;
  const key = `${runtime.snapshot?.instanceId ?? ''}:${traffic?.generation ?? 0}:${counterEpoch}`;
  const request = useRef<((through?: number) => void) | undefined>(undefined);
  const [history, setHistory] = useState<{ key: string; points: TrafficPoint[] }>({
    key,
    points: [],
  });
  const [error, setError] = useState('');
  const supported = runtime.capabilities.includes('xray.statistics');
  useEffect(() => {
    if (!runtime.connected || !supported || generation === undefined) return;
    let active = true;
    let loading = false;
    let pendingThrough = 0;
    // A skipped snapshot has a known last missing ID. On opening or restoring
    // the window there may be no new snapshot yet, so require a fresh read.
    async function recover(through = Infinity) {
      if (document.hidden) return;
      if (loading) {
        pendingThrough = Math.max(pendingThrough, through);
        return;
      }
      loading = true;
      setError('');
      let received = 0;
      try {
        const result = await serviceCall<TrafficHistory>('traffic.history');
        if (
          !active ||
          result.generation !== generation ||
          (result.counterEpoch ?? 0) !== counterEpoch ||
          result.revision !== revision
        )
          return;
        received = result.points.at(-1)?.sampleId ?? 0;
        setHistory((previous) => ({
          key,
          points: mergeTrafficPoints(previous.key === key ? previous.points : [], result.points),
        }));
      } catch (e) {
        if (active) setError(errorText(e));
      } finally {
        loading = false;
        const missed = pendingThrough > received;
        pendingThrough = 0;
        if (active && missed) void recover();
      }
    }
    request.current = (through) => void recover(through);
    const restore = () => void recover();
    document.addEventListener('visibilitychange', restore);
    restore();
    return () => {
      active = false;
      request.current = undefined;
      document.removeEventListener('visibilitychange', restore);
    };
  }, [runtime.connected, supported, key, generation, revision, counterEpoch]);

  const points = history.key === key ? history.points : [];
  const tail = points.at(-1)?.sampleId;
  // Only missing IDs need a backfill. A null rate or a long measurement
  // interval belongs to the service's data and must remain as recorded.
  const skipped =
    tail !== undefined && lastSample && lastSample.sampleId > tail + 1
      ? lastSample.sampleId - 1
      : 0;
  const wasOpen = useRef(open);
  useEffect(() => {
    if (open && !wasOpen.current) request.current?.();
    else if (open && skipped) request.current?.(skipped);
    wasOpen.current = open;
  }, [open, skipped]);

  useEffect(() => {
    setHistory((previous) => {
      const points = appendTrafficPoint(previous.key === key ? previous.points : [], lastSample);
      return previous.key === key && previous.points === points ? previous : { key, points };
    });
  }, [key, lastSample]);
  return {
    points,
    error,
    refresh: () => request.current?.(),
  };
}
