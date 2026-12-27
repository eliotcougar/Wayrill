import { parseJsonObject } from '@wayrill/core/xrayJson';
import { invoke, isTauri } from '@tauri-apps/api/core';
import {
  readServiceStash,
  restoreServiceStash,
  writeServiceStash,
} from './profiles/serviceSubscriptions';
import { writePreferences, type Preferences } from './backup/preferences';

export const protectedStorageAvailable = () =>
  isTauri() && document.documentElement.dataset.app !== 'pool';
export type StorageSlot = 'workspace' | 'stash' | 'pool-base' | 'pool-previous';
const operations = new Map<StorageSlot, Promise<unknown>>();
let savedWorkspace: string | null | undefined;
type RestoreIntent = { id: string; workspace: boolean; stash: boolean; preferences?: unknown };
type RestoreDocuments = {
  workspace?: string;
  stash?: { base: string; document: string };
  preferences?: Preferences;
};
let restorePhase: 'idle' | 'committing' | 'pending' = 'idle';
let startupRecovery: Promise<void> | undefined;
let recoveryNotice: string | undefined;
const restoreInProgress = () => restorePhase === 'committing';
export const backupRestorePending = () => restorePhase === 'pending';
export function takeBackupRecoveryNotice() {
  const notice = recoveryNotice;
  recoveryNotice = undefined;
  return notice;
}

const readSlot = (key: string) => invoke<string | null>('protected_read', { key });
const writeSlot = (key: string, text: string) => invoke<void>('protected_write', { key, text });

async function requiredSlot(key: string) {
  const text = await readSlot(key);
  if (text === null) throw new Error('A staged backup document is missing.');
  return text;
}

async function finishRestore() {
  await invoke('protected_finish_restore');
  restorePhase = 'idle';
}

function readRestore(text: string): RestoreIntent {
  const intent = parseJsonObject(text);
  if (
    typeof intent.id !== 'string' ||
    !/^[0-9a-f]{32}$/.test(intent.id) ||
    typeof intent.workspace !== 'boolean' ||
    typeof intent.stash !== 'boolean'
  )
    throw new Error('The backup restore record is invalid.');
  return {
    id: intent.id,
    workspace: intent.workspace,
    stash: intent.stash,
    preferences: intent.preferences,
  };
}
async function replayRestore(intent: RestoreIntent) {
  const workspace = intent.workspace ? await requiredSlot('restore-workspace') : undefined;
  let stash: string | undefined;
  if (intent.stash) {
    const document = await requiredSlot('restore-stash');
    const base = await requiredSlot('restore-base');
    // Only a confirmed rejection can clear the checkpoint. A lost reply must
    // leave it available for reconciliation with the same restore identity.
    stash = await restoreServiceStash(intent.id, base, document, finishRestore);
  }
  if (workspace !== undefined) {
    await writeSlot('workspace', workspace);
    savedWorkspace = workspace;
  }
  await finishRestore();
  return stash;
}

function recoverRestore() {
  startupRecovery ??= (async () => {
    const pending = await readSlot('restore');
    if (pending !== null) {
      restorePhase = 'committing';
      try {
        const intent = readRestore(pending);
        await replayRestore(intent);
        // On a normal restore the dialog applies these after publishing the draft.
        // An interrupted restore may carry preferences from an older version.
        if (intent.preferences !== undefined) {
          try {
            writePreferences(intent.preferences);
          } catch {
            recoveryNotice =
              'Application preferences could not be restored. Reopen the backup and select only Application preferences to retry.';
          }
        }
      } catch (error) {
        if (restoreInProgress()) {
          restorePhase = 'pending';
          throw error;
        }
        recoveryNotice = `The previous backup restore was rejected. ${error instanceof Error ? error.message : String(error)}`;
      }
    }
  })().catch((error: unknown) => {
    startupRecovery = undefined;
    throw error;
  });
  return startupRecovery;
}

export async function restoreProtectedWorkspace(documents: RestoreDocuments) {
  await recoverRestore();
  if (restoreInProgress()) throw new Error('A backup restore is already running.');
  restorePhase = 'committing';
  return enqueue('workspace', async () => {
    try {
      const pending = await readSlot('restore');
      if (pending !== null) {
        const intent = readRestore(pending);
        if (
          (intent.workspace ? await requiredSlot('restore-workspace') : undefined) !==
            documents.workspace ||
          (intent.stash ? await requiredSlot('restore-stash') : undefined) !==
            documents.stash?.document ||
          JSON.stringify(intent.preferences) !== JSON.stringify(documents.preferences)
        )
          throw new Error(
            'A different backup restore is pending. Finish that restore before opening another backup.',
          );
        return await replayRestore(intent);
      }
      if (documents.workspace !== undefined)
        await writeSlot('restore-workspace', documents.workspace);
      if (documents.stash) {
        await writeSlot('restore-base', documents.stash.base);
        await writeSlot('restore-stash', documents.stash.document);
      }
      const intent: RestoreIntent = {
        id: crypto.randomUUID().replaceAll('-', ''),
        workspace: documents.workspace !== undefined,
        stash: documents.stash !== undefined,
        preferences: documents.preferences,
      };
      await writeSlot('restore', JSON.stringify(intent));
      return await replayRestore(intent);
    } catch (error) {
      restorePhase =
        (await readSlot('restore').catch(() => 'unknown')) === null ? 'idle' : 'pending';
      throw error;
    }
  });
}

function enqueue<T>(key: StorageSlot, operation: () => Promise<T>): Promise<T> {
  const next = (operations.get(key) ?? Promise.resolve()).catch(() => {}).then(operation);
  operations.set(key, next);
  return next;
}

export function protectedRead(key: StorageSlot): Promise<string | null> {
  const restored = recoverRestore();
  return enqueue(key, async () => {
    await restored;
    let text: string | null;
    if (key === 'stash') {
      text = await readServiceStash();
      if (text === null) {
        const legacy = await invoke<string | null>('protected_read', { key });
        if (legacy !== null) {
          await writeServiceStash(legacy);
          text = await readServiceStash();
        }
      }
    } else text = await invoke<string | null>('protected_read', { key });
    if (key === 'workspace') savedWorkspace = text;
    return text;
  });
}

export function saveCompanionDraft(text: string, request: number): Promise<void> {
  return protectedWrite('workspace', text, undefined, request);
}

export function protectedWrite(
  key: StorageSlot,
  text: string,
  base?: string,
  companionRequest?: number,
): Promise<void> {
  // The service library already owns its ordered lane. Capture its snapshot
  // provenance now, before another queued read can acknowledge a newer base.
  if ((key === 'stash' || key === 'workspace') && restorePhase !== 'idle')
    return Promise.reject(new Error('Finish the pending backup restoration before saving.'));
  if (key === 'stash') return writeServiceStash(text, base);
  return enqueue(key, async () => {
    // Compare after earlier operations finish: a reverted draft may follow an
    // in-flight write. Only successful reads/writes establish the saved value.
    // The service owns Stash and can update it independently. Its versioned
    // client handles deduplication; only the desktop-owned workspace is cached.
    if (key === 'workspace' && savedWorkspace === text && companionRequest === undefined) return;
    await invoke<void>('protected_write', {
      key,
      text,
      ...(companionRequest === undefined ? {} : { companionRequest }),
    });
    if (key === 'workspace') savedWorkspace = text;
  });
}
