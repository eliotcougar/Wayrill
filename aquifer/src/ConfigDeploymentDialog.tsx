import { useEffect, useRef, useState } from 'react';
import { CheckCheck, Upload, X } from 'lucide-react';
import {
  errorMessage,
  planDeadline,
  type ConfigSnapshot,
  type ConfigValidation,
  type RemoteClient,
} from './remoteClient';
import { useServerJob } from './useServerJob';
import ServerJobProgress from './ServerJobProgress';
import { bindDocument, restoreRemoteDocument } from './remoteDocument';

async function sha256(text: string) {
  const bytes = new Uint8Array(
    await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text)),
  );
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

export default function ConfigDeploymentDialog({
  client,
  sessionId,
  server,
  path,
  expectedSha256,
  configText,
  wayrillText,
  wayrillPath,
  expectedWayrillSha256,
  companionAvailable = true,
  configChanged = true,
  services,
  changed,
  onApplied,
  onClose,
}: {
  client: RemoteClient;
  sessionId: string;
  server: string;
  path: string;
  expectedSha256: string;
  configText: string;
  wayrillText?: string;
  wayrillPath?: string;
  expectedWayrillSha256?: string | null;
  companionAvailable?: boolean;
  configChanged?: boolean;
  services: string[];
  changed: boolean;
  onApplied: (sha256: string, wayrillSha256: string | null, installed?: ConfigSnapshot) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [service, setService] = useState(
    services.includes('xray.service') ? 'xray.service' : (services[0] ?? 'xray.service'),
  );
  const [validation, setValidation] = useState<(ConfigValidation & { deadline: number }) | null>(
    null,
  );
  const [validating, setValidating] = useState(false);
  const [error, setError] = useState('');
  const [confirming, setConfirming] = useState(false);
  const [expired, setExpired] = useState(false);
  const pending = useRef<AbortController | null>(null);
  const [reconciled, setReconciled] = useState('');
  useEffect(() => {
    setValidating(false);
    setValidation(null);
    setConfirming(false);
    return () => {
      pending.current?.abort();
      pending.current = null;
    };
  }, [client, sessionId, path, configText, wayrillText, expectedSha256, expectedWayrillSha256]);
  const operation = useServerJob(client, sessionId, () => {}, 'deployment');
  const { acknowledge, job } = operation;
  const receipt =
    job?.state === 'succeeded' &&
    job.configResult?.path === path &&
    job.configResult.planId === operation.request?.planId
      ? job.configResult
      : null;
  const locked = validating || operation.active || (!!receipt && reconciled !== job?.id);
  const ready =
    !!validation?.valid &&
    !!validation.id &&
    !expired &&
    changed &&
    companionAvailable &&
    !locked &&
    validation.service === service &&
    validation.sourceSha256 === expectedSha256;
  useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);
  useEffect(() => {
    setExpired(false);
    if (!validation?.id || !validation.valid) return;
    const timer = setTimeout(
      () => {
        setExpired(true);
        setConfirming(false);
      },
      Math.max(0, validation.deadline - performance.now()),
    );
    return () => clearTimeout(timer);
  }, [validation]);
  useEffect(() => {
    if (!receipt || !job || reconciled === job.id) return;
    const controller = new AbortController();
    const { signal } = controller;
    const reconcile = async () => {
      const installedCompanion = receipt.wayrillSha256 ?? expectedWayrillSha256 ?? null;
      const alreadyRead =
        expectedSha256 === receipt.installedSha256 &&
        (expectedWayrillSha256 ?? null) === installedCompanion;
      if (!alreadyRead && receipt.originalSha256 === expectedSha256) {
        const configHash = await sha256(configText);
        const graphHash =
          wayrillText === undefined ? null : await sha256(bindDocument(wayrillText, configHash));
        signal.throwIfAborted();
        if (
          configHash === receipt.installedSha256 &&
          graphHash === (receipt.wayrillSha256 ?? null)
        ) {
          onApplied(receipt.installedSha256, installedCompanion);
        } else {
          // The editor has newer work. Verify the actual deployed files and
          // advance only the baseline, without replacing the current draft.
          const installed = await client.read(sessionId, path, signal);
          signal.throwIfAborted();
          if (
            installed.path !== path ||
            installed.sha256 !== receipt.installedSha256 ||
            installed.companion?.error ||
            (installed.companion?.sha256 ?? null) !== installedCompanion
          )
            throw new Error('The deployed files have changed again.');
          onApplied(receipt.installedSha256, installedCompanion, installed);
        }
      }
      acknowledge(job.id);
      setReconciled(job.id);
    };
    void reconcile().catch(() => {
      if (!signal.aborted)
        setError(
          'Could not verify the completed deployment. Reopen this window to retry, or read the current server configuration.',
        );
    });
    return () => controller.abort();
  }, [
    acknowledge,
    client,
    configText,
    expectedSha256,
    expectedWayrillSha256,
    job,
    onApplied,
    path,
    receipt,
    reconciled,
    sessionId,
    wayrillText,
  ]);
  useEffect(() => {
    if (
      job &&
      ['failed', 'interrupted'].includes(job.state) &&
      operation.request?.planId === validation?.id
    ) {
      setValidation(null);
      setConfirming(false);
    }
  }, [job, operation.request, validation]);
  const validate = async () => {
    if (pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setValidating(true);
    setValidation(null);
    setConfirming(false);
    setError('');
    try {
      if (wayrillText !== undefined) restoreRemoteDocument(configText, wayrillText);
      const document =
        wayrillText === undefined ? undefined : bindDocument(wayrillText, await sha256(configText));
      controller.signal.throwIfAborted();
      const result = await client.validateConfig(
        sessionId,
        {
          path,
          service,
          expectedSha256,
          configText,
          ...(document !== undefined
            ? { wayrillText: document, expectedWayrillSha256: expectedWayrillSha256 ?? null }
            : {}),
          stage: true,
        },
        controller.signal,
      );
      if (pending.current === controller)
        setValidation({ ...result, deadline: planDeadline(result.checkedAt, result.expiresAt) });
    } catch (reason) {
      if (pending.current === controller) setError(errorMessage(reason));
    } finally {
      if (pending.current === controller) {
        pending.current = null;
        setValidating(false);
      }
    }
  };
  return (
    <dialog
      ref={dialog}
      className="rule-editor-window user-library-dialog config-deploy-dialog"
      aria-label="Validate and apply configuration"
      onCancel={(event) => {
        event.preventDefault();
        if (confirming) setConfirming(false);
        else onClose();
      }}
    >
      <header className="dialog-header">
        <h2>Validate and apply configuration</h2>
        <button
          className="icon-button"
          aria-label="Close configuration deployment"
          onClick={onClose}
        >
          <X size={18} />
        </button>
      </header>
      <div className="dialog-body remote-settings-body config-deploy-body">
        <dl className="config-deploy-target">
          <div>
            <dt>Server</dt>
            <dd>{server}</dd>
          </div>
          <div>
            <dt>Configuration</dt>
            <dd>{path}</dd>
          </div>
          {wayrillPath && (
            <div>
              <dt>Wayrill file</dt>
              <dd>{wayrillPath}</dd>
            </div>
          )}
        </dl>
        <label className="editor-field">
          Xray service
          <input
            className="text-control"
            aria-label="Xray service"
            list="deployment-services"
            value={service}
            disabled={locked}
            onChange={(event) => {
              setService(event.target.value);
              setValidation(null);
              setConfirming(false);
              setError('');
            }}
          />
          <datalist id="deployment-services">
            {services.map((name) => (
              <option key={name} value={name} />
            ))}
          </datalist>
        </label>
        {!companionAvailable && (
          <p className="status-error">
            The Wayrill file could not be read. Resolve its access error and reconnect before
            applying.
          </p>
        )}
        {wayrillText !== undefined && (
          <p className="muted">
            Saves the graph and layout beside the Xray configuration.
            {!configChanged && ' Xray will keep running.'}
          </p>
        )}
        {!changed && <p className="muted">The draft matches the loaded configuration.</p>}
        {validating && (
          <div role="status">
            <strong>Validating with the server’s Xray…</strong>
            <progress aria-label="Configuration validation progress" />
          </div>
        )}
        {error && (
          <p className="status-error" role="alert">
            {error}
          </p>
        )}
        {validation && (
          <section className="config-validation-result" aria-label="Server validation result">
            <strong>
              {validation.valid ? 'Validation passed' : 'Validation failed'}
              {validation.coreVersion ? ` · Xray ${validation.coreVersion}` : ''}
            </strong>
            <p className={validation.valid ? 'muted' : 'status-error'}>{validation.message}</p>
            {expired && (
              <p className="status-warning">Validation expired. Validate again before applying.</p>
            )}
            {!!validation.logs.length && (
              <details>
                <summary>Validation output</summary>
                <pre className="code-block" tabIndex={0}>
                  {validation.logs.join('\n')}
                </pre>
              </details>
            )}
          </section>
        )}
        {operation.request && (
          <section className="server-job" aria-label="Configuration deployment progress">
            {operation.request.action !== 'applyConfig' && (
              <p className="status-warning">
                Another server job is selected: {operation.request.action}.
              </p>
            )}
            <ServerJobProgress
              operation={operation}
              progressLabel="Configuration apply progress"
              dismissDisabled={!!receipt && reconciled !== job?.id}
            >
              {job?.configResult && (
                <label className="editor-field">
                  Backup on server
                  <input
                    className="text-control"
                    aria-label="Backup on server"
                    readOnly
                    value={job.configResult.backupPath}
                  />
                </label>
              )}
            </ServerJobProgress>
          </section>
        )}
        {confirming && (
          <section
            className="server-confirm"
            role="alertdialog"
            aria-label="Confirm configuration apply"
          >
            <strong>
              {configChanged
                ? `Apply to ${server} and restart ${service}?`
                : `Save graph and layout on ${server}?`}
            </strong>
            <p>
              {configChanged
                ? 'Both files will be backed up. If Xray fails to start or remain running, Wayrill restores the backups and restarts the previous configuration.'
                : 'The Wayrill file will be backed up. No Xray restart is needed.'}
            </p>
            <div className="server-actions">
              <button className="secondary-button" onClick={() => setConfirming(false)}>
                Cancel apply
              </button>
              <button
                className="primary-button"
                disabled={!ready}
                onClick={() => {
                  if (!validation?.id || !ready || performance.now() >= validation.deadline) return;
                  setConfirming(false);
                  void operation.start({ action: 'applyConfig', planId: validation.id });
                }}
              >
                {configChanged ? 'Apply & restart' : 'Save graph'}
              </button>
            </div>
          </section>
        )}
      </div>
      <footer className="dialog-footer">
        <button
          className="secondary-button"
          disabled={
            !companionAvailable || locked || !/^[A-Za-z0-9_@.-]{1,180}\.service$/.test(service)
          }
          onClick={() => {
            void validate();
          }}
        >
          <CheckCheck size={16} />
          Validate on server
        </button>
        <span className="config-deploy-spacer" />
        <button className="secondary-button" onClick={onClose}>
          Close
        </button>
        <button
          className="primary-button"
          disabled={!ready || confirming}
          onClick={() => setConfirming(true)}
        >
          <Upload size={16} />
          Apply…
        </button>
      </footer>
    </dialog>
  );
}
