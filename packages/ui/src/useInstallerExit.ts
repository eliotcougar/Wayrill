import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useEffect, useEffectEvent } from 'react';

export function useInstallerExit(canClose: () => boolean) {
  const reply = useEffectEvent(() => invoke('installer_exit_reply', { safe: canClose() }));

  useEffect(() => {
    if (!isTauri()) return;
    let active = true;
    const subscription = listen('wayrill-installer-exit', () => {
      if (active) void reply().catch(() => {});
    });
    void subscription
      .then(() => (active ? invoke<boolean>('installer_exit_pending') : false))
      .then((pending) => {
        if (active && pending) return reply();
      })
      .catch(() => {});
    return () => {
      active = false;
      void subscription.then(
        (stop) => stop(),
        () => {},
      );
    };
  }, []);
}
