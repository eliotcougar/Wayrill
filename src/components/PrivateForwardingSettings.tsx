import { useEffect, useRef, useState, type FormEvent } from 'react';
import { Clipboard, Copy, Pencil, Play, Square, Trash2 } from 'lucide-react';
import Dialog from './Dialog';
import { errorText, serviceCall, type ServiceError } from '../serviceClient';
import type { PrivateService } from '@wayrill/core/privateForwarding';

type Profile = {
  id: string;
  name: string;
  role: 'host' | 'viewer';
  relay: string;
  relayPort: number;
  services: PrivateService[];
  enabled: boolean;
  state: 'running' | 'starting' | 'waiting' | 'stopped';
  error: ServiceError | null;
};
type Status = { profiles: Profile[]; error: ServiceError | null };

const loopback = (port: number) => `127.0.0.1:${port}`;
type Change = 'start' | 'stop' | 'import' | 'port' | 'remove';
const method = (name: Change | 'list') => `privateForwarding.${name}` as const;

export default function PrivateForwardingSettings({ onClose }: { onClose: () => void }) {
  const [status, setStatus] = useState<Status>();
  const [showImport, setShowImport] = useState(false);
  const [profileText, setProfileText] = useState('');
  const [editing, setEditing] = useState<{ profile: string; service: string; port: string }>();
  const [busy, setBusy] = useState(false);
  const [loadError, setLoadError] = useState('');
  const [error, setError] = useState('');
  const [message, setMessage] = useState('');
  const mutation = useRef({ pending: false, revision: 0 });
  useEffect(() => {
    let open = true;
    let reading = false;
    const operations = mutation.current;
    const refresh = async () => {
      if (reading || operations.pending) return;
      reading = true;
      const revision = operations.revision;
      try {
        const state = await serviceCall<Status>(method('list'));
        if (open && revision === operations.revision) {
          setStatus(state);
          setLoadError('');
        }
      } catch (reason) {
        if (open && revision === operations.revision) setLoadError(errorText(reason));
      } finally {
        reading = false;
      }
    };
    void refresh();
    const timer = window.setInterval(() => void refresh(), 2000);
    return () => {
      open = false;
      window.clearInterval(timer);
    };
  }, []);

  const change = async (operation: Change, params: Record<string, unknown>) => {
    if (mutation.current.pending) return false;
    mutation.current.pending = true;
    mutation.current.revision += 1;
    setBusy(true);
    setError('');
    setMessage('');
    try {
      setStatus(await serviceCall<Status>(method(operation), params));
      return true;
    } catch (reason) {
      setError(errorText(reason));
      return false;
    } finally {
      mutation.current.pending = false;
      setBusy(false);
    }
  };
  const importProfile = async (event: FormEvent) => {
    event.preventDefault();
    let profile: unknown;
    try {
      if (profileText.length > 32768) throw new Error();
      profile = JSON.parse(profileText);
    } catch {
      setError('Paste a valid private forwarding profile copied from Aquifer.');
      return;
    }
    if (await change('import', { profile })) {
      setProfileText('');
      setShowImport(false);
      setMessage('Profile imported. Review the ports before starting it.');
    }
  };
  const copyAddress = async (port: number) => {
    try {
      await navigator.clipboard.writeText(loopback(port));
      setMessage(`Copied ${loopback(port)}.`);
    } catch (reason) {
      setError(errorText(reason));
    }
  };
  return (
    <Dialog
      title="Private port forwarding"
      className="private-forwarding"
      busy={busy}
      onClose={onClose}
    >
      {(loadError || status?.error) && <p role="alert">{loadError || status?.error?.message}</p>}
      {error && <p role="alert">{error}</p>}
      {message && <p role="status">{message}</p>}
      {showImport ? (
        <form onSubmit={(event) => void importProfile(event)}>
          <label>
            Profile copied from Aquifer
            <textarea
              value={profileText}
              onChange={(event) => setProfileText(event.target.value)}
              maxLength={32768}
              rows={4}
              spellCheck={false}
              autoComplete="off"
            />
          </label>
          <div className="dialog-actions">
            <button type="submit" className="primary-button" disabled={!profileText.trim() || busy}>
              Import profile
            </button>
            <button
              type="button"
              className="secondary-button"
              disabled={busy}
              onClick={() => {
                setShowImport(false);
                setProfileText('');
              }}
            >
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <button
          type="button"
          className="secondary-button"
          disabled={busy || !!status?.error}
          onClick={() => setShowImport(true)}
        >
          <Clipboard size={16} /> Import from Aquifer…
        </button>
      )}
      {status && !status.error && status.profiles.length === 0 && (
        <p>Import a host or viewer profile to set up a private connection.</p>
      )}
      {status?.profiles.map((profile) => (
        <fieldset key={profile.id}>
          <legend>{profile.name}</legend>
          <p>
            {profile.role === 'host' ? 'Host' : 'Viewer'} · {profile.relay}:{profile.relayPort}
          </p>
          <p>
            {profile.state === 'running'
              ? profile.role === 'viewer'
                ? 'Local listeners ready'
                : 'Publisher running'
              : { starting: 'Starting…', stopped: 'Stopped', waiting: 'Waiting to retry' }[
                  profile.state
                ]}
            {profile.error && ` · ${profile.error.message}`}
          </p>
          <ul>
            {profile.services.map((service) => (
              <li key={service.id}>
                {service.name} · <code>{loopback(service.localPort)}</code>
                {profile.role === 'viewer' && (
                  <button
                    type="button"
                    className="icon-button"
                    aria-label={`Copy address for ${service.name}`}
                    onClick={() => void copyAddress(service.localPort)}
                  >
                    <Copy size={15} />
                  </button>
                )}
                {!profile.enabled && (
                  <button
                    type="button"
                    className="icon-button"
                    disabled={busy}
                    aria-label={`Change local port for ${service.name}`}
                    onClick={() =>
                      setEditing({
                        profile: profile.id,
                        service: service.id,
                        port: String(service.localPort),
                      })
                    }
                  >
                    <Pencil size={15} />
                  </button>
                )}
                {editing?.profile === profile.id &&
                  editing.service === service.id &&
                  !profile.enabled && (
                    <form
                      onSubmit={(event) => {
                        event.preventDefault();
                        void change('port', {
                          id: profile.id,
                          service: service.id,
                          localPort: Number(editing.port),
                        }).then((saved) => {
                          if (saved) setEditing(undefined);
                        });
                      }}
                    >
                      <label>
                        Local TCP port{' '}
                        <input
                          type="number"
                          min={1}
                          max={65535}
                          required
                          value={editing.port}
                          onChange={(event) => setEditing({ ...editing, port: event.target.value })}
                        />
                      </label>
                      <button type="submit" className="primary-button" disabled={busy}>
                        Save port
                      </button>
                      <button
                        type="button"
                        className="secondary-button"
                        onClick={() => setEditing(undefined)}
                      >
                        Cancel
                      </button>
                    </form>
                  )}
              </li>
            ))}
          </ul>
          <div className="dialog-actions">
            <button
              type="button"
              className="secondary-button"
              disabled={busy || editing?.profile === profile.id}
              onClick={() => void change(profile.enabled ? 'stop' : 'start', { id: profile.id })}
            >
              {profile.enabled ? (
                <>
                  <Square size={15} /> Stop
                </>
              ) : (
                <>
                  <Play size={15} /> Start
                </>
              )}
            </button>
            <button
              type="button"
              className="icon-button"
              disabled={busy}
              aria-label={`Remove ${profile.name}`}
              onClick={() => {
                if (
                  window.confirm(
                    `Remove the private forwarding profile “${profile.name}” from this PC?`,
                  )
                )
                  void change('remove', { id: profile.id });
              }}
            >
              <Trash2 size={15} />
            </button>
          </div>
        </fieldset>
      ))}
    </Dialog>
  );
}
