import { useEffect, useRef, useState } from 'react';
import { RefreshCw, Search, X } from 'lucide-react';
import {
  errorMessage,
  profileSource,
  profileSourceNames,
  type ProfileSource,
  type SavedSession,
} from './remoteClient';
import { configPathProblem, sessionAddress, type ManagedServer } from './serverList';

const sources = ['winscp', 'putty'] as const;

export default function ServerCatalogDialog({
  server,
  servers,
  profiles,
  loading,
  inventoryError,
  onRefresh,
  onSetup,
  onSave,
  onClose,
}: {
  server?: ManagedServer;
  servers: ManagedServer[];
  profiles: SavedSession[];
  loading: boolean;
  inventoryError: string;
  onRefresh: () => void;
  onSetup: () => void;
  onSave: (next: ManagedServer[]) => void;
  onClose: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [checked, setChecked] = useState<string[]>([]);
  const [query, setQuery] = useState('');
  const [chosenSource, setChosenSource] = useState<ProfileSource>();
  const [name, setName] = useState(server?.name ?? '');
  const [path, setPath] = useState(server?.configPath ?? '');
  const [linkId, setLinkId] = useState(server?.link.id ?? '');
  const [error, setError] = useState('');
  const claimed = new Set(servers.filter(({ id }) => id !== server?.id).map(({ link }) => link.id));
  const available = profiles.filter(({ id }) => !claimed.has(id));
  const source =
    chosenSource ??
    sources.find((type) => available.some((profile) => profileSource(profile) === type)) ??
    'winscp';
  const sourceProfiles = available.filter((profile) => profileSource(profile) === source);
  const selected = available.find((profile) => profile.id === linkId);
  const toImport = available.filter(({ id, issue }) => !issue && checked.includes(id));
  const filter = query.trim().toLowerCase();
  const visible = sourceProfiles.filter((profile) =>
    `${profile.name} ${sessionAddress(profile)}`.toLowerCase().includes(filter),
  );
  const relinking = !!server && !!selected && selected.id !== server.link.id;
  const title = server ? 'Edit server' : 'Import servers';
  useEffect(() => {
    const element = dialog.current;
    element?.showModal();
    return () => element?.close();
  }, []);
  const save = (next: ManagedServer[]) => {
    try {
      onSave(next);
    } catch (reason) {
      setError(errorMessage(reason));
    }
  };
  const submit = () => {
    if (!server) {
      save([
        ...servers,
        ...toImport.map((link) => ({
          id: crypto.randomUUID(),
          name: link.name,
          link,
          configPath: '',
        })),
      ]);
      return;
    }
    const problem = configPathProblem(path.trim());
    if (problem) {
      setError(problem);
      return;
    }
    save(
      servers.map((item) =>
        item.id === server.id
          ? {
              ...item,
              name: name.trim(),
              configPath: path.trim(),
              link: selected && !selected.issue ? selected : server.link,
            }
          : item,
      ),
    );
  };
  return (
    <dialog
      ref={dialog}
      className="app-dialog server-catalog-dialog"
      aria-labelledby="server-catalog-title"
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <header className="dialog-header">
          <h2 id="server-catalog-title">{title}</h2>
          <button
            type="button"
            className="icon-button"
            aria-label={`Close ${title.toLowerCase()}`}
            onClick={onClose}
          >
            <X size={18} />
          </button>
        </header>
        <div className="server-catalog-tools">
          <div className="server-catalog-profiles">
            {server ? (
              <strong>Saved profiles</strong>
            ) : (
              <label className="server-catalog-source">
                Source
                <select
                  className="text-control"
                  value={source}
                  onChange={(event) => setChosenSource(event.target.value as ProfileSource)}
                >
                  {sources.map((type) => (
                    <option key={type} value={type}>
                      {profileSourceNames[type]}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <button
              type="button"
              className="icon-button"
              aria-label="Refresh profiles"
              title="Refresh profiles"
              disabled={loading}
              onClick={onRefresh}
            >
              <RefreshCw size={16} className={loading ? 'spin' : undefined} />
            </button>
            <button type="button" className="secondary-button" disabled={loading} onClick={onSetup}>
              WinSCP setup
            </button>
          </div>
          {!server && !!sourceProfiles.length && (
            <label className="search-control">
              <Search size={16} aria-hidden="true" />
              <input
                type="search"
                aria-label="Search profiles"
                placeholder="Find a profile or address…"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter') event.preventDefault();
                }}
              />
            </label>
          )}
        </div>
        <div className="dialog-body" aria-busy={loading}>
          {inventoryError && (
            <p className="status-error" role="alert">
              {inventoryError}
            </p>
          )}
          {!server && source === 'putty' && !!sourceProfiles.length && (
            <p className="muted">
              Use a private key file or Pageant. Verify the server’s host key in WinSCP before
              connecting.
            </p>
          )}
          {server && (
            <>
              <label className="editor-field">
                Name
                <input
                  className="text-control"
                  value={name}
                  required
                  maxLength={160}
                  onChange={(event) => setName(event.target.value)}
                />
              </label>
              <label className="editor-field">
                Configuration file
                <input
                  className="text-control"
                  value={path}
                  placeholder="Discover automatically"
                  spellCheck={false}
                  onChange={(event) => setPath(event.target.value)}
                />
              </label>
            </>
          )}
          {server ? (
            <>
              <label className="editor-field">
                Linked profile
                <select
                  className="text-control"
                  value={linkId}
                  disabled={loading}
                  onChange={(event) => setLinkId(event.target.value)}
                >
                  {!available.some(({ id }) => id === server.link.id) && (
                    <option value={server.link.id}>{server.link.name} · unavailable</option>
                  )}
                  {sources.map((type) => {
                    const options = available.filter((profile) => profileSource(profile) === type);
                    return (
                      options.length > 0 && (
                        <optgroup key={type} label={profileSourceNames[type]}>
                          {options.map((profile) => (
                            <option key={profile.id} value={profile.id} disabled={!!profile.issue}>
                              {profile.name} · {sessionAddress(profile)}
                              {profile.issue ? ' · Needs setup' : ''}
                            </option>
                          ))}
                        </optgroup>
                      )
                    );
                  })}
                </select>
              </label>
              {selected?.issue && <p className="muted">{selected.issue}</p>}
              {selected?.id !== server.link.id && (
                <p className="muted">
                  Previously linked to {server.link.name} ({sessionAddress(server.link)}).{' '}
                  {selected
                    ? `Save to use ${sessionAddress(selected)}.`
                    : 'Choose a profile to relink this server.'}
                </p>
              )}
            </>
          ) : visible.length ? (
            <ul className="server-catalog-options">
              {visible.map((profile) => (
                <li key={profile.id}>
                  <label className="check-control">
                    <input
                      type="checkbox"
                      disabled={loading || !!profile.issue}
                      checked={!profile.issue && checked.includes(profile.id)}
                      onChange={(event) =>
                        setChecked(
                          event.target.checked
                            ? [...checked, profile.id]
                            : checked.filter((id) => id !== profile.id),
                        )
                      }
                    />
                    <span>
                      <strong>{profile.name}</strong>
                      <small>{sessionAddress(profile)}</small>
                      {profile.issue && <small>{profile.issue}</small>}
                    </span>
                  </label>
                </li>
              ))}
            </ul>
          ) : (
            <p className="muted">
              {loading
                ? 'Reading saved profiles…'
                : sourceProfiles.length
                  ? 'No matching profiles.'
                  : profiles.some((profile) => profileSource(profile) === source)
                    ? `All ${profileSourceNames[source]} profiles have been imported.`
                    : `No saved ${profileSourceNames[source]} SSH profiles found.`}
            </p>
          )}
          {error && (
            <p className="status-error" role="alert">
              {error}
            </p>
          )}
        </div>
        <footer className="dialog-footer">
          {!server && !!toImport.length && (
            <span className="server-catalog-selection muted" role="status">
              {toImport.length} selected
            </span>
          )}
          {server && (
            <button
              type="button"
              className="secondary-button server-catalog-remove"
              onClick={() => {
                if (window.confirm(`Remove ${server.name} from Aquifer?`))
                  save(servers.filter(({ id }) => id !== server.id));
              }}
            >
              Remove server…
            </button>
          )}
          <button type="button" className="secondary-button" onClick={onClose}>
            Cancel
          </button>
          <button
            type="submit"
            className="primary-button"
            disabled={
              loading ||
              (server
                ? !name.trim() || (linkId !== server.link.id && (!selected || !!selected.issue))
                : !toImport.length)
            }
          >
            {server ? (relinking ? 'Relink profile' : 'Save server') : 'Import selected'}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
