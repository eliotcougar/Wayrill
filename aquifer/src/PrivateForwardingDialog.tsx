import { useEffect, useMemo, useRef, useState } from 'react';
import { Copy, Plus, Trash2, X } from 'lucide-react';
import { maxPrivateServices } from '@wayrill/core/privateForwarding';
import { useInstallerExitBlocker } from '@wayrill/ui/useInstallerExit';
import { jsonEqual } from './graph/xrayJson';
import {
  parsePrivateForwarding,
  privateForwardingInbounds,
  privateProfile,
  type PrivateForwarding,
  type Publisher,
  type Viewer,
} from './privateForwarding';
import { errorMessage, type ConfigSnapshot } from './remoteClient';
import { localOnlyInbound, nginxCredentialRoutes, nginxRoutes } from './nginxRoutes';
import { inboundObjects } from './users/model';

export default function PrivateForwardingDialog({
  config,
  snapshot,
  address,
  initial,
  onSave,
  onClose,
}: {
  config: Record<string, unknown>;
  snapshot: ConfigSnapshot;
  address: string;
  initial?: PrivateForwarding;
  onSave: (value?: PrivateForwarding) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const inbounds = privateForwardingInbounds(config);
  const [baseline] = useState<PrivateForwarding>(
    () => initial ?? { inboundTag: inbounds[0]?.tag ?? '', publishers: [], viewers: [] },
  );
  const [draft, setDraft] = useState(baseline);
  const [message, setMessage] = useState('');
  const [error, setError] = useState('');
  const [copying, setCopying] = useState(false);
  useInstallerExitBlocker(copying || !jsonEqual(draft, baseline));
  const hasProfiles = Boolean(draft.publishers.length || draft.viewers.length);
  const inbound = inbounds.find((item) => item.tag === draft.inboundTag);
  const routes = useMemo(
    () => nginxCredentialRoutes(nginxRoutes(snapshot.nginx, config, address)),
    [snapshot.nginx, config, address],
  );
  const route = inbound && routes.get(inboundObjects(config).indexOf(inbound));
  const endpoints = inbound && {
    address,
    port: Number(inbound.port),
    serverName: '',
  };
  useEffect(() => {
    dialog.current?.showModal();
  }, []);

  const copy = async (item: Publisher | Viewer) => {
    if (!inbound || !endpoints || copying) return;
    setCopying(true);
    setError('');
    setMessage('');
    try {
      const plan = parsePrivateForwarding(draft);
      if (!route && localOnlyInbound(inbound))
        throw new Error('This inbound is local. Choose an inbound reachable through the relay.');
      const profile = await privateProfile(plan, item, inbound, endpoints, route);
      await navigator.clipboard.writeText(JSON.stringify(profile));
      setMessage(`Copied the profile for ${item.name}.`);
    } catch (reason) {
      setError(errorMessage(reason));
    } finally {
      setCopying(false);
    }
  };
  const save = () => {
    try {
      onSave(hasProfiles ? parsePrivateForwarding(draft) : undefined);
    } catch (reason) {
      setError(errorMessage(reason));
    }
  };
  const changeHost = (id: string, fields: Partial<Publisher>) =>
    setDraft({
      ...draft,
      publishers: draft.publishers.map((host) => (host.id === id ? { ...host, ...fields } : host)),
    });
  const changeViewer = (id: string, fields: Partial<Viewer>) =>
    setDraft({
      ...draft,
      viewers: draft.viewers.map((viewer) =>
        viewer.id === id ? { ...viewer, ...fields } : viewer,
      ),
    });
  return (
    <dialog
      ref={dialog}
      className="app-dialog private-forwarding"
      aria-labelledby="private-forwarding-title"
      onCancel={(event) => {
        event.preventDefault();
        if (!copying) onClose();
      }}
    >
      <header className="dialog-header">
        <h2 id="private-forwarding-title">Private port forwarding</h2>
        <button
          type="button"
          className="icon-button"
          aria-label="Close"
          disabled={copying}
          onClick={onClose}
        >
          <X size={17} />
        </button>
      </header>
      <div className="dialog-body workspace-dialog-body">
        <label>
          Relay inbound
          <select
            value={draft.inboundTag}
            onChange={(event) => setDraft({ ...draft, inboundTag: event.target.value })}
          >
            <option value="" disabled>
              Choose a VLESS inbound
            </option>
            {inbounds.map((item) => (
              <option key={item.tag} value={item.tag}>
                {item.tag}
              </option>
            ))}
          </select>
        </label>
        {inbound ? (
          <>
            <p className="muted">
              Viewer and publisher profiles use{' '}
              {draft.endpoint?.address || route?.address || address}:
              {draft.endpoint?.port ?? route?.port ?? String(inbound.port)}. Save, then apply the
              server configuration before using the profiles.
            </p>
            <details className="private-forwarding-fields">
              <summary>Relay address overrides</summary>
              <label>
                Hostname or IP address
                <input
                  value={draft.endpoint?.address ?? ''}
                  placeholder={route?.address ?? address}
                  onChange={(event) =>
                    setDraft({
                      ...draft,
                      endpoint: { ...draft.endpoint, address: event.target.value },
                    })
                  }
                />
              </label>
              <label>
                Port
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={draft.endpoint?.port ?? ''}
                  placeholder={String(route?.port ?? inbound.port)}
                  onChange={(event) =>
                    setDraft({
                      ...draft,
                      endpoint: {
                        ...draft.endpoint,
                        port: event.target.value ? Number(event.target.value) : undefined,
                      },
                    })
                  }
                />
              </label>
              <label>
                TLS server name
                <input
                  value={draft.endpoint?.serverName ?? ''}
                  placeholder="From the relay configuration"
                  onChange={(event) =>
                    setDraft({
                      ...draft,
                      endpoint: { ...draft.endpoint, serverName: event.target.value },
                    })
                  }
                />
              </label>
            </details>
          </>
        ) : (
          <p className="muted">
            Add a tagged VLESS inbound with sniffing disabled and TLS or REALITY on the public
            endpoint.
          </p>
        )}
        <section>
          <h3>Published services</h3>
          {draft.publishers.map((host) => (
            <fieldset key={host.id}>
              <legend>{host.name || 'Service'}</legend>
              <label>
                Name{' '}
                <input
                  value={host.name}
                  maxLength={100}
                  onChange={(event) => changeHost(host.id, { name: event.target.value })}
                />
              </label>
              <label>
                Local TCP port{' '}
                <input
                  type="number"
                  min={1}
                  max={65535}
                  value={host.localPort || ''}
                  onChange={(event) =>
                    changeHost(host.id, { localPort: Number(event.target.value) })
                  }
                />
              </label>
              <div className="dialog-actions">
                <button
                  type="button"
                  className="secondary-button"
                  disabled={!inbound || copying}
                  onClick={() => void copy(host)}
                >
                  <Copy size={15} /> Copy host profile
                </button>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Remove ${host.name}`}
                  onClick={() =>
                    setDraft({
                      ...draft,
                      publishers: draft.publishers.filter((item) => item.id !== host.id),
                      viewers: draft.viewers.map((viewer) => ({
                        ...viewer,
                        services: viewer.services.filter((id) => id !== host.id),
                      })),
                    })
                  }
                >
                  <Trash2 size={15} />
                </button>
              </div>
            </fieldset>
          ))}
          <button
            type="button"
            className="secondary-button"
            disabled={draft.publishers.length >= maxPrivateServices}
            onClick={() =>
              setDraft({
                ...draft,
                publishers: [
                  ...draft.publishers,
                  {
                    id: crypto.randomUUID(),
                    credential: crypto.randomUUID(),
                    name: `Service ${draft.publishers.length + 1}`,
                    localPort: 5900,
                  },
                ],
              })
            }
          >
            <Plus size={16} /> Add service
          </button>
        </section>
        <section>
          <h3>Viewers</h3>
          {draft.viewers.map((viewer) => (
            <fieldset key={viewer.id}>
              <legend>{viewer.name || 'Viewer'}</legend>
              <label>
                Name{' '}
                <input
                  value={viewer.name}
                  maxLength={100}
                  onChange={(event) => changeViewer(viewer.id, { name: event.target.value })}
                />
              </label>
              <p>Services this viewer can access</p>
              {draft.publishers.map((host) => (
                <label key={host.id} className="check-control">
                  <input
                    type="checkbox"
                    checked={viewer.services.includes(host.id)}
                    onChange={(event) =>
                      changeViewer(viewer.id, {
                        services: event.target.checked
                          ? [...viewer.services, host.id]
                          : viewer.services.filter((id) => id !== host.id),
                      })
                    }
                  />
                  {host.name}
                </label>
              ))}
              <div className="dialog-actions">
                <button
                  type="button"
                  className="secondary-button"
                  disabled={!inbound || !viewer.services.length || copying}
                  onClick={() => void copy(viewer)}
                >
                  <Copy size={15} /> Copy viewer profile
                </button>
                <button
                  type="button"
                  className="icon-button"
                  aria-label={`Remove ${viewer.name}`}
                  onClick={() =>
                    setDraft({
                      ...draft,
                      viewers: draft.viewers.filter((item) => item.id !== viewer.id),
                    })
                  }
                >
                  <Trash2 size={15} />
                </button>
              </div>
            </fieldset>
          ))}
          <button
            type="button"
            className="secondary-button"
            disabled={draft.viewers.length >= maxPrivateServices}
            onClick={() =>
              setDraft({
                ...draft,
                viewers: [
                  ...draft.viewers,
                  {
                    id: crypto.randomUUID(),
                    credential: crypto.randomUUID(),
                    name: `Viewer ${draft.viewers.length + 1}`,
                    services: [],
                  },
                ],
              })
            }
          >
            <Plus size={16} /> Add viewer
          </button>
        </section>
        {error && (
          <p className="user-error" role="alert">
            {error}
          </p>
        )}
        {message && <p role="status">{message}</p>}
      </div>
      <footer className="dialog-footer">
        <button type="button" className="secondary-button" disabled={copying} onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className="primary-button"
          disabled={copying || (hasProfiles && !inbound)}
          onClick={save}
        >
          Save
        </button>
      </footer>
    </dialog>
  );
}
