import { useState } from 'react';
import {
  Activity,
  ArrowDown,
  ArrowUp,
  GripVertical,
  Network,
  Plus,
  RefreshCw,
  Server,
  Settings2,
} from 'lucide-react';
import { profileRelinkMessage, type SavedSession } from './remoteClient';
import type { ManagedServer, ServerHealth } from './serverList';

export type HealthResult = { health: ServerHealth } | { error: string };
export type ServerRefresh =
  | { phase: 'profiles' | 'cancelling' }
  | { phase: 'checking'; serverId: string; name: string; index: number; total: number };
const cardType = 'application/x-wayrill-server';

export default function ServerDashboard({
  servers,
  sessions,
  results,
  refresh,
  busy,
  canRefresh,
  connection,
  error,
  onImport,
  onSetup,
  onEdit,
  onMove,
  onOpen,
  onControl,
  onRefresh,
  onCancel,
  onNew,
  onExample,
}: {
  servers: ManagedServer[];
  sessions: SavedSession[];
  results: Record<string, HealthResult>;
  refresh: ServerRefresh | null;
  busy: boolean;
  canRefresh: boolean;
  connection: 'loading' | 'unavailable' | 'ready';
  error: string;
  onImport: () => void;
  onSetup: () => void;
  onEdit: (server: ManagedServer) => void;
  onMove: (id: string, target: string) => void;
  onOpen: (server: ManagedServer) => void;
  onControl: (server: ManagedServer) => void;
  onRefresh: () => void;
  onCancel: () => void;
  onNew: () => void;
  onExample: () => void;
}) {
  const [dragged, setDragged] = useState('');
  const [dropTarget, setDropTarget] = useState('');
  const linked = new Map(sessions.map((profile) => [profile.id, profile]));
  const refreshMessage =
    refresh?.phase === 'checking'
      ? `Checking ${refresh.index} of ${refresh.total} · ${refresh.name}`
      : refresh?.phase === 'cancelling'
        ? 'Cancelling refresh…'
        : 'Reading saved profiles…';
  return (
    <section className="server-dashboard" aria-label="Servers">
      <header className="server-dashboard-header">
        <h1>Servers</h1>
        <div className="action-row">
          {refresh ? (
            <button
              className="secondary-button"
              disabled={refresh.phase === 'cancelling'}
              onClick={onCancel}
            >
              Cancel refresh
            </button>
          ) : (
            servers.length > 0 && (
              <button className="secondary-button" disabled={!canRefresh} onClick={onRefresh}>
                <RefreshCw size={16} /> Refresh all
              </button>
            )
          )}
          <button className="primary-button" disabled={busy} onClick={onImport}>
            <Plus size={16} /> Import servers
          </button>
        </div>
        {refresh && (
          <p className="server-refresh-progress" role="status">
            <RefreshCw size={14} className="spin" /> {refreshMessage}
          </p>
        )}
      </header>
      {error && (
        <p className="status-error" role="alert">
          {error}
        </p>
      )}
      {!!servers.length && connection === 'unavailable' && !refresh && (
        <div className="server-dashboard-notice">
          <p>WinSCP is unavailable. Check setup to connect to your servers.</p>
          <button className="secondary-button" onClick={onSetup} disabled={busy}>
            WinSCP setup
          </button>
        </div>
      )}
      {servers.length ? (
        <ul className="server-cards" aria-label="Saved servers">
          {servers.map((server, index) => {
            const info = results[server.id];
            const profile = linked.get(server.link.id);
            const linkProblem =
              connection === 'ready' &&
              (profile ? profile.issue : profileRelinkMessage(server.link));
            const needsRelink = !!linkProblem;
            const enabled = connection === 'ready' && !needsRelink && !busy;
            const checking = refresh?.phase === 'checking' && refresh.serverId === server.id;
            const titleId = `server-card-${server.id}`;
            const health = info && 'health' in info ? info.health : undefined;
            return (
              <li
                key={server.id}
                className="server-card"
                data-dragging={dragged === server.id || undefined}
                data-drop-target={dropTarget === server.id || undefined}
                onDragOver={(event) => {
                  if (!busy && dragged && dragged !== server.id) {
                    event.preventDefault();
                    event.dataTransfer.dropEffect = 'move';
                    if (dropTarget !== server.id) setDropTarget(server.id);
                  }
                }}
                onDragLeave={(event) => {
                  if (
                    dropTarget === server.id &&
                    !(
                      event.relatedTarget instanceof Node &&
                      event.currentTarget.contains(event.relatedTarget)
                    )
                  )
                    setDropTarget('');
                }}
                onDrop={(event) => {
                  if (!busy && dragged && event.dataTransfer.getData(cardType) === dragged) {
                    event.preventDefault();
                    onMove(dragged, server.id);
                    setDragged('');
                    setDropTarget('');
                  }
                }}
              >
                <div className="server-card-heading">
                  <Server size={20} />
                  <h2 id={titleId}>{server.name}</h2>
                  <div className="server-card-order">
                    {servers.length > 1 && (
                      <>
                        <button
                          className="icon-button"
                          disabled={busy || index === 0}
                          title="Move earlier"
                          aria-label={`Move ${server.name} earlier`}
                          onClick={() => onMove(server.id, servers[index - 1].id)}
                        >
                          <ArrowUp size={15} />
                        </button>
                        <button
                          className="icon-button"
                          disabled={busy || index === servers.length - 1}
                          title="Move later"
                          aria-label={`Move ${server.name} later`}
                          onClick={() => onMove(server.id, servers[index + 1].id)}
                        >
                          <ArrowDown size={15} />
                        </button>
                        <span
                          className="server-card-grip"
                          draggable={!busy}
                          title="Drag to reorder"
                          aria-hidden="true"
                          onDragStart={(event) => {
                            event.dataTransfer.effectAllowed = 'move';
                            event.dataTransfer.setData(cardType, server.id);
                            setDragged(server.id);
                          }}
                          onDragEnd={() => {
                            setDragged('');
                            setDropTarget('');
                          }}
                        >
                          <GripVertical size={17} />
                        </span>
                      </>
                    )}
                  </div>
                </div>
                <div className="server-card-status" aria-busy={checking}>
                  {checking ? (
                    <p className="muted">Checking server…</p>
                  ) : needsRelink ? (
                    <p className="server-card-attention">{linkProblem}</p>
                  ) : info && 'error' in info ? (
                    <p className="server-card-attention">{info.error}</p>
                  ) : health ? (
                    <>
                      <p className={health.reboot ? 'server-card-attention' : undefined}>
                        {health.reboot === null
                          ? 'Reboot status unavailable'
                          : health.reboot
                            ? 'Reboot required'
                            : 'No reboot required'}
                      </p>
                      {health.restartXray && (
                        <p className="server-card-attention">Xray restart needed</p>
                      )}
                      {health.reloadSystemd && (
                        <p className="server-card-attention">systemd reload needed</p>
                      )}
                      <p
                        className={
                          health.updates || health.heldBack ? 'server-card-attention' : undefined
                        }
                      >
                        {!health.aptAvailable
                          ? 'APT unavailable'
                          : health.updates === null
                            ? 'Update status unavailable'
                            : `Updates · ${health.updates} ready · ${health.heldBack ?? '—'} kept back`}
                      </p>
                      <p className="muted">
                        Checked {new Date(health.checkedAt * 1000).toLocaleString()}
                      </p>
                    </>
                  ) : (
                    <p className="muted">Status unchecked</p>
                  )}
                </div>
                <div className="server-card-actions">
                  {needsRelink ? (
                    <button
                      className="primary-button"
                      disabled={busy}
                      aria-describedby={titleId}
                      onClick={() => onEdit(server)}
                    >
                      Relink profile
                    </button>
                  ) : (
                    <>
                      <button
                        className="primary-button"
                        disabled={!enabled}
                        aria-describedby={titleId}
                        onClick={() => onOpen(server)}
                      >
                        <Network size={16} /> Open graph
                      </button>
                      <button
                        className="secondary-button"
                        disabled={!enabled}
                        aria-describedby={titleId}
                        onClick={() => onControl(server)}
                      >
                        <Activity size={16} /> Server status
                      </button>
                      <button
                        className="icon-button"
                        disabled={busy}
                        title="Edit server"
                        aria-label={`Edit ${server.name}`}
                        onClick={() => onEdit(server)}
                      >
                        <Settings2 size={16} />
                      </button>
                    </>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      ) : (
        <div className="server-dashboard-empty">
          <Server size={35} />
          <h2>No servers saved</h2>
          <p className="muted">
            Import the WinSCP or PuTTY profiles you want to manage in Aquifer.
          </p>
        </div>
      )}
      <div className="server-dashboard-local action-row">
        <button className="secondary-button" disabled={busy} onClick={onNew}>
          New configuration
        </button>
        <button className="secondary-button" disabled={busy} onClick={onExample}>
          Explore an example
        </button>
      </div>
    </section>
  );
}
