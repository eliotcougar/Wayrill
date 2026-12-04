import { useEffect, useState } from 'react';

export const UPDATE_DIRECT_KEY = 'wayrill.update.downloadDirect';

export function useUpdateDownloadPreference() {
  const [direct, setDirect] = useState(() => {
    try {
      return localStorage.getItem(UPDATE_DIRECT_KEY) === 'true';
    } catch {
      return false;
    }
  });
  const [error, setError] = useState('');

  useEffect(() => {
    const stored = (event: StorageEvent) => {
      if (event.key !== UPDATE_DIRECT_KEY && event.key !== null) return;
      setDirect(event.newValue === 'true');
      setError('');
    };
    window.addEventListener('storage', stored);
    return () => window.removeEventListener('storage', stored);
  }, []);

  return {
    direct,
    error,
    change(value: boolean) {
      setDirect(value);
      try {
        localStorage.setItem(UPDATE_DIRECT_KEY, String(value));
        setError('');
      } catch {
        setError('The download preference changed for this session but could not be saved.');
      }
    },
  };
}

export type UpdateDownloadPreference = ReturnType<typeof useUpdateDownloadPreference>;
