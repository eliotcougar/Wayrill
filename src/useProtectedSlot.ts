import { effectLifetime } from './effectLifetime';
import { useEffect, useRef, useState } from 'react';
import { errorText } from './serviceClient';
import {
  protectedRead,
  protectedStorageAvailable,
  protectedWrite,
  type StorageSlot,
} from './protectedStorage';

function canRetryRead(error: unknown) {
  if (typeof error !== 'object' || error === null || !('code' in error)) return false;
  return [
    'BUSY',
    'DISCONNECTED',
    'OS_ERROR',
    'PROTECTED_STORAGE_BUSY',
    'SERVICE_STOPPING',
    'SERVICE_UNAVAILABLE',
    'SUBSCRIPTION_JOB_UNAVAILABLE',
    'TIMEOUT',
  ].includes(String(error.code));
}

export default function useProtectedSlot(
  slot: StorageSlot,
  serialize: () => string,
  onLoad: (text: string | null) => void | Promise<void>,
  base?: string,
  deferSave = false,
) {
  const desktop = protectedStorageAvailable();
  const [ready, setReady] = useState(!desktop);
  const [loading, setLoading] = useState(desktop);
  const [error, setError] = useState('');
  const [status, setStatus] = useState<'saving' | 'saved' | 'unavailable' | 'session'>(
    desktop ? 'saving' : 'session',
  );
  const load = useRef(onLoad);
  load.current = onLoad;

  useEffect(() => {
    if (!desktop) return;
    const lifetime = effectLifetime();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let delay = 1000;
    const fail = (error: unknown) => {
      setError(errorText(error));
      setStatus('unavailable');
      setLoading(false);
    };
    async function read() {
      let text: string | null;
      try {
        text = await protectedRead(slot);
      } catch (error) {
        if (!lifetime.active()) return;
        if (canRetryRead(error)) {
          setError(errorText(error));
          timer = setTimeout(() => void read(), delay);
          delay = Math.min(delay * 2, 10_000);
        } else fail(error);
        return;
      }
      if (!lifetime.active()) return;
      try {
        await load.current(text);
      } catch (error) {
        // Parsing failures leave the saved document intact and the slot unwritable.
        if (lifetime.active()) fail(error);
        return;
      }
      if (!lifetime.active()) return;
      setError('');
      setReady(true);
      setLoading(false);
    }
    void read();
    return () => {
      lifetime.dispose();
      clearTimeout(timer);
    };
  }, [desktop, slot]);

  useEffect(() => {
    if (!desktop || !ready || deferSave) return;
    const lifetime = effectLifetime();
    setStatus('saving');
    const timer = setTimeout(() => {
      void Promise.resolve()
        .then(() => protectedWrite(slot, serialize(), base))
        .then(() => {
          if (lifetime.active()) {
            setStatus('saved');
            setError('');
          }
        })
        .catch((e) => {
          if (lifetime.active()) {
            setStatus('unavailable');
            setError(errorText(e));
          }
        });
    }, 350);
    return () => {
      lifetime.dispose();
      clearTimeout(timer);
    };
  }, [base, deferSave, desktop, ready, serialize, slot]);

  return { ready, loading, error, status };
}
