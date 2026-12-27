import { errorMessage, type ConfigSnapshot } from './remoteClient';
import {
  emptyLayout,
  restoreRemoteDocument,
  saveRemoteDocument,
  type RemoteLayout,
} from './remoteDocument';
import { remoteView, type RemoteView } from './remoteModel';
import { createUserWorkspace, stable, type UserLibrary, type UserWorkspace } from './users/model';
import type { PrivateForwarding } from './privateForwarding';
import type { ManagedServer } from './serverList';

export interface EditorDocument {
  view: RemoteView | null;
  users: UserWorkspace | null;
  layout: RemoteLayout;
  forwarding?: PrivateForwarding;
  usersBaseline: string;
  documentBaseline: string;
  settingsDirty: boolean;
  inlineDirty: boolean;
}

// An observed file owns its path and both expected hashes. Selecting a server
// or typing a new path in the sidebar never retargets an existing observation.
export interface ConfigurationSource {
  snapshot: ConfigSnapshot;
  label: string;
  server?: ManagedServer;
}

export interface EditorWorkspace {
  source: ConfigurationSource | null;
  draft: EditorDocument;
  documentSynced: boolean;
}

export function emptyWorkspace(): EditorWorkspace {
  return {
    source: null,
    draft: {
      view: null,
      users: null,
      layout: emptyLayout(),
      usersBaseline: '',
      documentBaseline: '',
      settingsDirty: false,
      inlineDirty: false,
    },
    documentSynced: false,
  };
}

export function targetsServer(
  source: ConfigurationSource | null,
  server: ManagedServer | undefined,
) {
  return !!server && source?.server?.id === server.id && source.server.link.id === server.link.id;
}

export function remoteSource(server: ManagedServer, snapshot: ConfigSnapshot): ConfigurationSource {
  return { server, label: server.name, snapshot };
}

export function openConfiguration(source: ConfigurationSource, library: UserLibrary) {
  const { text, companion } = source.snapshot;
  const workspace = emptyWorkspace();
  workspace.source = source;
  let warning = '';
  try {
    let graph;
    if (typeof companion?.text === 'string') {
      try {
        graph = restoreRemoteDocument(text, companion.text, source.snapshot.sha256, library);
        warning = graph.warning;
      } catch (reason) {
        warning =
          'Wayrill file ignored: ' +
          errorMessage(reason) +
          ' Loaded the Xray configuration instead.';
      }
    }
    const view = graph?.view ?? remoteView(text);
    const users = graph?.users ?? createUserWorkspace(view.original, library);
    const layout = graph?.layout ?? emptyLayout();
    const forwarding = graph?.forwarding;
    if (warning) view.notices.push(warning);
    if (companion?.error) view.notices.push('Wayrill file: ' + companion.error);
    workspace.draft = {
      view,
      users,
      layout,
      forwarding,
      documentBaseline: saveRemoteDocument(view, users, layout, forwarding),
      usersBaseline: stable(users),
      settingsDirty: false,
      inlineDirty: false,
    };
    workspace.documentSynced = !!graph && !warning;
    return { workspace, notices: !!warning || !!companion?.error, error: '' };
  } catch (reason) {
    return { workspace, notices: false, error: 'Graph conversion: ' + errorMessage(reason) };
  }
}

export function newConfigurationFor(source: ConfigurationSource | null, library: UserLibrary) {
  const result = openConfiguration(
    {
      label: 'New configuration',
      snapshot: { text: '{}', path: 'new-config.json', bytes: 2, sha256: '' },
    },
    library,
  );
  if (source?.server) {
    result.workspace.source = source;
    result.workspace.draft.settingsDirty = true;
  }
  return result;
}

export function bindTarget(
  current: EditorWorkspace,
  server: ManagedServer,
  snapshot: ConfigSnapshot,
): EditorWorkspace {
  return { ...current, source: remoteSource(server, snapshot), documentSynced: false };
}

// A receipt for the submitted draft can mark it clean. A verified read-back
// for an earlier submission must only advance the baselines.
export function confirmDeployment(
  current: EditorWorkspace,
  snapshot: ConfigSnapshot,
  submitted: boolean,
): EditorWorkspace {
  const { source, draft } = current;
  if (!source?.server || snapshot.path !== source.snapshot.path)
    throw new Error('Deployment target changed.');
  const document = snapshot.companion?.text;
  const restored =
    !submitted && document !== undefined
      ? restoreRemoteDocument(snapshot.text, document, snapshot.sha256)
      : null;
  const submittedDraft = submitted ? draft : restored;
  const users = submittedDraft?.users;
  const baseline =
    document !== undefined && submittedDraft?.view && users
      ? saveRemoteDocument(
          submittedDraft.view,
          users,
          submittedDraft.layout,
          submittedDraft.forwarding,
        )
      : '';
  return {
    source: { ...source, snapshot },
    draft: {
      ...draft,
      documentBaseline: baseline,
      usersBaseline: users ? stable(users) : draft.usersBaseline,
      settingsDirty: !submitted && draft.settingsDirty,
      inlineDirty: !submitted && draft.inlineDirty,
    },
    documentSynced: document !== undefined,
  };
}
