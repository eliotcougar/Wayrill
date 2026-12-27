import { useEffect, useState } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { appVersion } from '../version';
import {
  cancelUpdateDownload,
  checkForUpdates,
  installRelease,
  openReleasePage,
  type ReleaseUpdates,
  type UpdateProgress,
} from '../releaseUpdates';
import type { UpdateDownloadPreference } from '../useUpdateDownloadPreference';
import Dialog from './Dialog';
import UpdateDownloadOption from './UpdateDownloadOption';

type Result = { updates: ReleaseUpdates } | { error: string } | null;

export default function UpdateDialog({
  onClose,
  preference,
}: {
  onClose: () => void;
  preference: UpdateDownloadPreference;
}) {
  const [request, setRequest] = useState(0);
  const [result, setResult] = useState<Result>(null);
  const [linkError, setLinkError] = useState(false);
  const [progress, setProgress] = useState<UpdateProgress | { phase: 'starting' } | null>(null);
  const [installMessage, setInstallMessage] = useState<{ text: string; error?: boolean } | null>(
    null,
  );
  const [cancelling, setCancelling] = useState(false);
  const busy = progress !== null;
  const canCancel = progress?.phase === 'preparing' || progress?.phase === 'downloading';

  useEffect(() => {
    const controller = new AbortController();
    let active = true;
    const timeout = window.setTimeout(() => controller.abort(), 15000);
    setResult(null);
    void checkForUpdates(appVersion, controller.signal, preference.direct)
      .then((updates) => {
        if (active) setResult({ updates });
      })
      .catch((error: unknown) => {
        if (active)
          setResult({
            error: controller.signal.aborted
              ? 'The update check timed out.'
              : typeof error === 'string'
                ? error
                : 'Could not check GitHub for updates.',
          });
      })
      .finally(() => window.clearTimeout(timeout));
    return () => {
      active = false;
      window.clearTimeout(timeout);
      controller.abort();
    };
  }, [request, preference.direct]);

  function openPage(tag?: string) {
    setLinkError(false);
    void openReleasePage(tag).catch(() => setLinkError(true));
  }

  async function install(tag: string) {
    setProgress({ phase: 'starting' });
    setInstallMessage(null);
    try {
      await installRelease(tag, preference.direct, setProgress);
      setInstallMessage({ text: 'The installer completed.' });
    } catch (error) {
      const text = typeof error === 'string' ? error : 'Could not install the update.';
      setInstallMessage({ text, error: text !== 'Update download cancelled.' });
    } finally {
      setProgress(null);
      setCancelling(false);
    }
  }

  async function cancelDownload() {
    setCancelling(true);
    try {
      await cancelUpdateDownload();
    } catch {
      setCancelling(false);
      setInstallMessage({ text: 'Could not cancel the download.', error: true });
    }
  }

  return (
    <Dialog
      title="Check for updates"
      onClose={onClose}
      busy={busy}
      footer={
        busy ? (
          <button
            className="secondary-button"
            disabled={!canCancel || cancelling}
            onClick={() => void cancelDownload()}
          >
            Cancel download
          </button>
        ) : (
          <>
            <button className="secondary-button" onClick={() => openPage()}>
              All releases on GitHub
            </button>
            <button
              className="secondary-button"
              disabled={!result}
              onClick={() => {
                setLinkError(false);
                setInstallMessage(null);
                setRequest((value) => value + 1);
              }}
            >
              {result && 'error' in result ? 'Retry' : 'Check again'}
            </button>
            <button className="primary-button" onClick={onClose}>
              Done
            </button>
          </>
        )
      }
    >
      <p>Installed version {appVersion}</p>
      <div role="status" aria-live="polite">
        {!result && <p className="dialog-note">Checking GitHub for updates…</p>}
        {result && 'error' in result && <p className="notice notice--error">{result.error}</p>}
        {result && 'updates' in result && (
          <div className="item-list">
            {(['stable', 'prerelease'] as const).map((channel) => {
              const release = result.updates[channel];
              const label = channel === 'stable' ? 'Stable release' : 'Prerelease';
              return (
                <div className="item-row" key={channel}>
                  <div className="item-content">
                    <strong>{label}</strong>
                    <small>
                      {release
                        ? `${release.version} · ${release.comparison > 0 ? 'Update available' : release.comparison < 0 ? 'Older than installed' : 'Installed version'}`
                        : 'None published'}
                    </small>
                  </div>
                  {release && release.comparison > 0 && isTauri() && (
                    <button
                      className="primary-button"
                      disabled={busy}
                      aria-label={`Install update ${release.version}`}
                      onClick={() => void install(release.tag)}
                    >
                      Install update
                    </button>
                  )}
                  {release && (
                    <button
                      className="secondary-button"
                      aria-label={`View ${label.toLowerCase()} ${release.version} on GitHub`}
                      onClick={() => openPage(release.tag)}
                    >
                      View on GitHub
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
      <UpdateDownloadOption preference={preference} disabled={busy} />
      {progress && (
        <div className="dialog-note">
          <div role="status">
            {cancelling && canCancel
              ? 'Cancelling download…'
              : progress.phase === 'downloading'
                ? 'Downloading installer…'
                : progress.phase === 'verifying'
                  ? 'Verifying installer…'
                  : progress.phase === 'installing'
                    ? 'Installing update. Approve the Windows prompt if shown.'
                    : 'Preparing download…'}
          </div>
          {progress.phase === 'downloading' && (
            <progress
              aria-label="Installer download"
              value={progress.received}
              max={progress.total}
            />
          )}
        </div>
      )}
      {installMessage && (
        <p
          className={installMessage.error ? 'notice notice--error' : 'dialog-note'}
          role={installMessage.error ? 'alert' : 'status'}
        >
          {installMessage.text}
        </p>
      )}
      {linkError && (
        <p className="notice notice--error" role="alert">
          Could not open the GitHub page.
        </p>
      )}
    </Dialog>
  );
}
