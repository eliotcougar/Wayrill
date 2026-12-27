import { invoke } from '@tauri-apps/api/core';
import { parsePoolSettings, type PoolSettings } from '../graph/poolSettings';
import {
  composePoolLayers,
  isBundle,
  isLayer,
  linkedStashGroupId,
  type LayerAssignment,
  type PoolLayer,
} from './layers';
import { LIMITS } from '../limits';
import { jsonArray, jsonRecord, parseJson } from '../graph/xrayJson';
import { parsePoolBundle, type PoolBundle } from './model';
import { resolvePoolDelivery, type PoolDelivery } from './delivery';
import { encodePoolDelivery } from './deliveryCompatibility';
import { validatePublishedGraph } from './validation';
import { graphLinks, resolveGraphLinks } from './graphLinks';
import { formatPoolInvitation, invitePattern, type PoolSource } from './invitation';
import { parseGraph, toDocument } from '../graph/model';
import { parseStash, type StashEntry } from '../profiles/import';
import { stashLinkKey } from '../profiles/subscriptionReferences';
import { withPoolUser, type PoolUser } from './exports';
import {
  isAccountRef,
  accountKey,
  withObservedAccounts,
  type AccountRef,
  type ObservedServer,
} from './accounts';

type Configuration = { id: string; bundle: PoolBundle };
export type DeliveryTransition =
  | { phase: 'publishing'; before: string | null; digest: string; accounts: string; at: number }
  | { phase: 'withdrawing'; before: string | null }
  | { phase: 'rotating'; before: string | null; invite: string };

export type Member = {
  id: string;
  name: string;
  invite: string;
  configurationId: string;
  graphIds?: string[];
  layerIds?: string[];
  publication?: number;
  // The version is a high-water mark, even after an interrupted write.
  // null records a confirmed absence. Older workspaces have no receipt.
  publishedDigest?: string | null;
  publishedAt?: number;
  deliveryChanged?: boolean;
  withdrawn?: boolean;
  deliveryTransition?: DeliveryTransition;
  assignments?: LayerAssignment[];
  aquifer?: PoolUser;
  accounts?: AccountRef[];
  mainAccount?: string;
  publishedAccounts?: string;
  settings?: PoolSettings;
};
export type Publisher = {
  id: string;
  name: string;
  folder: string;
  url?: string;
  subscriberFolder?: string;
  // Private copies occupy the original layer's slot in this recipient's graphs.
  // Only the publisher needs to remember the relationship.
  layers?: (PoolLayer & { privateSource?: string })[];
  configurations: Configuration[];
  members: Member[];
};
const text = (value: unknown): value is string => typeof value === 'string';
const digestText = (value: unknown) => text(value) && /^[a-f0-9]{64}$/.test(value);
function isDeliveryTransition(value: unknown): value is DeliveryTransition {
  return (
    jsonRecord(value) &&
    (value.before === null || digestText(value.before)) &&
    (value.phase === 'withdrawing' ||
      (value.phase === 'rotating' && text(value.invite) && invitePattern.test(value.invite)) ||
      (value.phase === 'publishing' &&
        digestText(value.digest) &&
        text(value.accounts) &&
        typeof value.at === 'number' &&
        Number.isSafeInteger(value.at) &&
        value.at > 0))
  );
}
export const memberGraphs = (member: Member) => [
  ...new Set([member.configurationId, ...(member.graphIds ?? [])].filter(Boolean)),
];
export const memberLayers = (member: Member) => [
  ...new Set([...(member.layerIds ?? []), ...(member.assignments ?? []).map(({ id }) => id)]),
];

function isPublisher(value: unknown): value is Publisher {
  return (
    jsonRecord(value) &&
    [value.id, value.name, value.folder].every(text) &&
    (value.url === undefined || text(value.url)) &&
    (value.subscriberFolder === undefined || text(value.subscriberFolder)) &&
    (value.layers === undefined ||
      (jsonArray(value.layers) &&
        value.layers.every(
          (layer) =>
            jsonRecord(layer) &&
            text(layer.id) &&
            text(layer.name) &&
            isLayer(layer.data) &&
            (layer.privateSource === undefined ||
              (layer.data.kind === 'stash' &&
                text(layer.privateSource) &&
                !!layer.privateSource &&
                layer.privateSource !== layer.id)),
        ))) &&
    jsonArray(value.configurations) &&
    value.configurations.every(
      (item) => jsonRecord(item) && text(item.id) && isBundle(item.bundle),
    ) &&
    jsonArray(value.members) &&
    value.members.every(
      (item) =>
        jsonRecord(item) &&
        [item.id, item.name, item.configurationId].every(text) &&
        [item.graphIds, item.layerIds].every(
          (value) => value === undefined || (Array.isArray(value) && value.every(text)),
        ) &&
        text(item.invite) &&
        invitePattern.test(item.invite) &&
        (item.publishedDigest == null || digestText(item.publishedDigest)) &&
        (item.publishedAt === undefined ||
          (typeof item.publishedAt === 'number' && item.publishedAt > 0)) &&
        (item.deliveryChanged === undefined || typeof item.deliveryChanged === 'boolean') &&
        (item.withdrawn === undefined || typeof item.withdrawn === 'boolean') &&
        (item.deliveryTransition === undefined || isDeliveryTransition(item.deliveryTransition)) &&
        (item.assignments === undefined ||
          (jsonArray(item.assignments) &&
            item.assignments.every(
              (entry) =>
                jsonRecord(entry) &&
                text(entry.id) &&
                (entry.target === undefined || text(entry.target)),
            ))) &&
        (item.publication === undefined ||
          (Number.isSafeInteger(item.publication) && Number(item.publication) > 0)) &&
        (item.accounts === undefined ||
          (Array.isArray(item.accounts) && item.accounts.every(isAccountRef))) &&
        (item.mainAccount === undefined || text(item.mainAccount)) &&
        (item.publishedAccounts === undefined || text(item.publishedAccounts)) &&
        (item.aquifer === undefined ||
          (jsonRecord(item.aquifer) &&
            text(item.aquifer.id) &&
            text(item.aquifer.name) &&
            jsonRecord(item.aquifer.outbound))),
    )
  );
}

export async function readPublishers(): Promise<{ pools: Publisher[]; acceptedImports: string[] }> {
  const data = await invoke<string | null>('pool_read');
  if (!data) return { pools: [], acceptedImports: [] };
  const value = parseJson(data);
  if (
    !jsonRecord(value) ||
    value.version !== 1 ||
    !jsonArray(value.pools) ||
    !value.pools.every(isPublisher) ||
    (value.acceptedImports !== undefined &&
      (!jsonArray(value.acceptedImports) || !value.acceptedImports.every(text)))
  )
    throw new Error('The protected Pool settings could not be read.');
  for (const pool of value.pools) {
    for (const { bundle } of pool.configurations) parsePoolBundle(bundle);
    for (const member of pool.members) parsePoolSettings(member.settings);
  }
  return { pools: value.pools, acceptedImports: value.acceptedImports ?? [] };
}
export function writePublishers(pools: Publisher[], acceptedImports: string[]) {
  return invoke<void>('pool_write', {
    text: JSON.stringify({ version: 1, pools, acceptedImports }),
  });
}

const hex = (size: number) =>
  Array.from(crypto.getRandomValues(new Uint8Array(size)), (byte) =>
    byte.toString(16).padStart(2, '0'),
  ).join('');
export const createPoolInvite = () => `wp1.${hex(16)}.${hex(32)}`;

function base64(bytes: Uint8Array) {
  const chunks: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += 32768)
    chunks.push(String.fromCharCode(...bytes.subarray(offset, offset + 32768)));
  return btoa(chunks.join(''));
}

export function prepareMember(
  pool: Publisher,
  member: Member,
  servers: readonly ObservedServer[] = [],
): PoolBundle {
  return resolvePoolDelivery(prepareDelivery(pool, member, servers)).bundle;
}

function* stashEntries(text: string, source?: string) {
  for (const group of parseStash(text).groups) {
    const ids = source ? [group.id, linkedStashGroupId(source, group.id)] : [group.id];
    for (const groupId of ids)
      for (const entry of group.entries)
        yield { key: stashLinkKey({ groupId, entryId: entry.id }), entry };
  }
}

// Resolve private copies before materializing any graph. Graph links and saved
// subscriber choices use the source layer ID, even when the editor has a copy.
function recipientLayers(pool: Publisher, member: Member, graphs: readonly PoolBundle[]) {
  const byId = new Map(pool.layers?.map((layer) => [layer.id, layer]));
  const linked = new Set(graphs.flatMap((graph) => graphLinks(graph).map(({ id }) => id)));
  const defaults = new Set(member.assignments?.map(({ id }) => id));
  const slots = new Map<string, PoolLayer>();
  const graphLayers = new Map<string, PoolLayer>();
  const entries = new Map<string, StashEntry | undefined>();
  const optional = new Map<string, StashEntry | undefined>();
  const unmarked = new Set<string>();
  for (const id of memberLayers(member)) {
    const layer = byId.get(id);
    if (!layer) throw new Error('An assigned layer was removed.');
    const { privateSource, name, data } = layer;
    const slot = privateSource && linked.has(privateSource) ? privateSource : id;
    if (graphLayers.has(slot))
      throw new Error('Choose only one copy of each graph-linked Stash for this user.');
    const published = { id: slot, name, data };
    slots.set(id, published);
    graphLayers.set(slot, published);
    if (data.kind !== 'stash') continue;
    // Invalidate both raw and linked snapshots, including groups removed from
    // the copy. Live graph links will supply their own remapped credentials.
    const target = defaults.has(id) ? entries : optional;
    const original = privateSource && byId.get(privateSource)?.data;
    if (original && original.kind === 'stash') {
      for (const { key } of stashEntries(original.stash, privateSource)) target.set(key, undefined);
    }
    for (const { key, entry } of stashEntries(data.stash)) {
      if (!privateSource && !linked.has(id)) unmarked.add(key);
      if (privateSource || defaults.has(id)) target.set(key, entry);
    }
  }
  // A subscriber choice must never undo a deletion in a default private copy.
  for (const [key, entry] of optional) if (!entries.has(key)) entries.set(key, entry);
  for (const id of linked) {
    if (graphLayers.has(id)) continue;
    const layer = byId.get(id);
    if (!layer) throw new Error('A linked layer is unavailable. Review the graph’s linked layers.');
    // Older publishers did not record the source of a private copy. Never guess
    // from its display name, or silently publish both versions of the same entry.
    if (unmarked.size && layer.data.kind === 'stash')
      for (const { key } of stashEntries(layer.data.stash))
        if (unmarked.has(key))
          throw new Error(
            `A selected Stash shares entries with “${layer.name}”. Recreate the private copy, or explicitly assign both Stashes to share both versions.`,
          );
    graphLayers.set(id, layer);
  }
  return { slots, graphLayers: [...graphLayers.values()], entries };
}

export function prepareDelivery(
  pool: Publisher,
  member: Member,
  servers: readonly ObservedServer[] = [],
): PoolDelivery {
  const chosenGraphs = memberGraphs(member);
  if (!member.configurationId) throw new Error('Choose a default graph for this user.');
  const settings = parsePoolSettings(member.settings);
  const accounts = new Set(member.accounts?.map(accountKey));
  if (
    pool.members.some(
      (other) =>
        other.id !== member.id && other.accounts?.some((ref) => accounts.has(accountKey(ref))),
    )
  )
    throw new Error(
      'An Aquifer account is assigned to another user. Choose an account for this user.',
    );
  const personalize = (bundle: PoolBundle, primary: boolean) => {
    const legacy =
      primary && member.aquifer && !member.mainAccount
        ? withPoolUser(bundle, member.id, member.aquifer)
        : bundle;
    const result = member.accounts?.length
      ? withObservedAccounts(
          legacy,
          member.id,
          servers,
          member.accounts,
          primary ? member.mainAccount : undefined,
        )
      : legacy;
    if (!primary || (!member.mainAccount && !member.aquifer)) return result;
    const graph = parseGraph(result.graph);
    const main = graph.nodes.find((node) => node.id === graph.mainOutboundId);
    if (main) main.data.poolOutbound = true;
    return { ...result, graph: JSON.stringify(toDocument(graph)) };
  };
  const configurations = chosenGraphs.map((id) => {
    const graph = pool.configurations.find((item) => item.id === id);
    if (!graph) throw new Error('An assigned graph was removed.');
    return graph;
  });
  const { slots, graphLayers, entries } = recipientLayers(
    pool,
    member,
    configurations.map(({ bundle }) => bundle),
  );
  const graphs = configurations.map(({ id, bundle }) => {
    const base = resolveGraphLinks(parsePoolBundle(bundle), graphLayers, entries);
    return {
      id,
      bundle: personalize(
        settings ? { ...base, settings: { ...base.settings, ...settings } } : base,
        id === member.configurationId,
      ),
    };
  });
  const layers = [...slots.values()];
  const defaultLayers = (member.assignments ?? []).flatMap<LayerAssignment>(({ id, target }) => {
    const layer = slots.get(id)!;
    if (layer.data.kind === 'stash') return [{ id: layer.id }];
    if (layer.data.kind !== 'traffic' && layer.data.kind !== 'dns') return [];
    return target ? [{ id, target }] : [];
  });
  for (const { bundle } of graphs) validatePublishedGraph(bundle);
  const base = graphs.find(({ id }) => id === member.configurationId)!.bundle;
  const { bundle: defaults } = composePoolLayers(base, layers, defaultLayers);
  if (defaults.graph !== base.graph) validatePublishedGraph(defaults);
  const privateGroup = `aquifer-${member.id}`;
  if (
    layers.some(
      ({ data }) =>
        data.kind === 'stash' &&
        parseStash(data.stash).groups.some(({ id }) => id === privateGroup),
    )
  )
    throw new Error('A Stash layer uses this user’s reserved private Stash identity.');
  return {
    format: 'wayrill.pool.catalog',
    version: graphs.some(({ bundle }) => bundle.settings) ? 2 : 1,
    poolName: pool.name,
    defaultGraph: member.configurationId,
    graphs,
    layers,
    defaultLayers,
  };
}

async function encryptDelivery(member: Member, prepared: PoolDelivery) {
  const match = invitePattern.exec(member.invite);
  if (!match) throw new Error('Invalid private Pool access key.');
  const [, recipient, secret] = match;
  const encode = new TextEncoder();
  const bundle = encodePoolDelivery(prepared);
  const clear = encode.encode(JSON.stringify({ ...bundle, publication: member.publication }));
  if (clear.length > (LIMITS.configBytes * 3) / 4 - 1024)
    throw new Error('This Pool configuration is too large. Choose fewer Stash groups.');
  const raw = Uint8Array.from(secret.match(/../g)!, (byte) => Number.parseInt(byte, 16));
  try {
    const key = await crypto.subtle.importKey('raw', raw, 'AES-GCM', false, ['encrypt']);
    const nonce = crypto.getRandomValues(new Uint8Array(12));
    const encrypted = await crypto.subtle.encrypt(
      {
        name: 'AES-GCM',
        iv: nonce,
        additionalData: encode.encode(`wayrill.pool.access:1:${recipient}`),
      },
      key,
      clear,
    );
    return JSON.stringify({
      format: 'wayrill.pool.access',
      version: 1,
      recipient,
      nonce: base64(nonce),
      data: base64(new Uint8Array(encrypted)),
    });
  } finally {
    clear.fill(0);
    raw.fill(0);
  }
}

function deliveryLocation(pool: Publisher, member: Member) {
  const match = invitePattern.exec(member.invite);
  if (!match) throw new Error('Invalid private Pool access key.');
  return { folder: pool.folder, recipient: match[1] };
}

function readDeliveryDigest(pool: Publisher, member: Member) {
  return invoke<string | null>('pool_delivery_digest', deliveryLocation(pool, member));
}

// Only an explicit Check delivery may adopt a different file. Use the same
// authenticated version as subscribers, without importing any remote settings.
async function checkFile(
  pool: Publisher,
  member: Member,
  observed: string | null,
  adopt: boolean,
): Promise<Member> {
  if (member.publishedDigest === observed && !member.deliveryTransition) return member;
  const legacy = member.publishedDigest === undefined && !member.deliveryTransition;
  if (legacy && observed === null && (!member.publishedAt || member.withdrawn))
    return { ...member, publishedDigest: null };
  const version =
    observed === null
      ? 0
      : await invoke<number>('pool_delivery_version', {
          source: { kind: 'folder', address: pool.folder, invite: member.invite },
          expected: observed,
        });
  if (
    legacy &&
    observed &&
    !member.withdrawn &&
    member.publishedAt &&
    version === member.publication
  )
    return { ...member, publishedDigest: observed };
  if (!adopt) {
    const detail =
      observed === null
        ? 'The access file is missing.'
        : `The folder contains a different delivery (version ${version}).`;
    throw new Error(
      `${detail} Use Check delivery in Publishing to accept the folder state before retrying.`,
    );
  }
  return {
    ...member,
    publication: Math.max(version, member.publication ?? 0) || undefined,
    publishedDigest: observed,
    publishedAt: undefined,
    publishedAccounts: undefined,
    deliveryChanged: true,
    withdrawn: observed === null,
    deliveryTransition: undefined,
  };
}

export async function preparePublication(member: Member, prepared: PoolDelivery, accounts: string) {
  const text = await encryptDelivery(member, prepared);
  const bytes = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(text));
  const digest = Array.from(new Uint8Array(bytes), (byte) =>
    byte.toString(16).padStart(2, '0'),
  ).join('');
  const transition: DeliveryTransition = {
    phase: 'publishing',
    before: member.publishedDigest ?? null,
    digest,
    accounts,
    at: Date.now(),
  };
  return { text, transition };
}

export function writeDelivery(
  pool: Publisher,
  member: Member,
  text: string | null,
  expected: string | null,
) {
  return invoke<void>('pool_publish', { ...deliveryLocation(pool, member), text, expected });
}

export function completeDelivery(member: Member, transition: DeliveryTransition): Member {
  if (transition.phase === 'withdrawing') {
    return { ...member, withdrawn: true, publishedDigest: null, deliveryTransition: undefined };
  }
  if (transition.phase === 'rotating') {
    return {
      ...member,
      invite: transition.invite,
      publication: undefined,
      publishedDigest: null,
      publishedAt: undefined,
      publishedAccounts: undefined,
      deliveryChanged: true,
      withdrawn: false,
      deliveryTransition: undefined,
    };
  }
  return {
    ...member,
    publishedAt: transition.at,
    publishedDigest: transition.digest,
    publishedAccounts: transition.accounts,
    withdrawn: false,
    deliveryTransition: undefined,
  };
}

const expectedDelivery = (transition: DeliveryTransition) =>
  transition.phase === 'publishing' ? transition.digest : null;

export function reconcileDelivery(member: Member, observed: string | null): Member {
  const transition = member.deliveryTransition;
  if (!transition) return member;
  if (observed === expectedDelivery(transition)) return completeDelivery(member, transition);
  if (transition.phase === 'publishing' && observed === transition.before) {
    return {
      ...member,
      publishedAt: observed === null ? undefined : member.publishedAt,
      publishedDigest: observed,
      deliveryChanged: true,
      deliveryTransition: undefined,
    };
  }
  throw new Error(
    'The access file differs from both recorded versions. Check the publishing folder before retrying.',
  );
}

export async function recoverDelivery(
  pool: Publisher,
  member: Member,
  mode: 'startup' | 'check' | 'change' = 'startup',
): Promise<Member> {
  const transition = member.deliveryTransition;
  if (!transition && mode === 'startup') return member;
  const observed = await readDeliveryDigest(pool, member);
  if (!transition) return checkFile(pool, member, observed, mode === 'check');
  if (
    mode === 'check' &&
    observed !== transition.before &&
    observed !== expectedDelivery(transition)
  )
    return checkFile(pool, member, observed, true);
  if (transition.phase !== 'publishing' && observed !== null && observed === transition.before) {
    await writeDelivery(pool, member, null, observed);
    return completeDelivery(member, transition);
  }
  return reconcileDelivery(member, observed);
}

export function invitationDestination(pool: Publisher): Omit<PoolSource, 'invite'> {
  return {
    kind: pool.url ? 'url' : 'folder',
    address: pool.url || pool.subscriberFolder || pool.folder,
  };
}

export function copyPoolInvitation(pool: Publisher, member: Member) {
  return navigator.clipboard.writeText(
    formatPoolInvitation({
      ...invitationDestination(pool),
      invite: member.invite,
    }),
  );
}

export function simulatePoolInvitation(pool: Publisher, member: Member) {
  return invoke<void>('pool_simulation_open', {
    setup: {
      user: member.name,
      source: { ...invitationDestination(pool), invite: member.invite },
    },
  });
}
