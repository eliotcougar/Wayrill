import { invoke, isTauri } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useEffect, useEffectEvent, useLayoutEffect } from 'react';

// Each WebView has one installer handoff. Nested editors can own drafts
// before the document knows about them, including during the same commit.
let blockers = 0;

export function useInstallerExitBlocker(active = true) {
  useLayoutEffect(() => {
    if (!active) return;
    blockers++;
    return () => {
      blockers--;
    };
  }, [active]);
}

export function useInstallerExit(canClose: () => boolean) {
  const reply = useEffectEvent(() =>
    invoke('installer_exit_reply', { safe: blockers === 0 && canClose() }),
  );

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
