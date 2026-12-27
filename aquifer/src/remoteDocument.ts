import type { Viewport, XYPosition } from '@xyflow/react';
import { parseGraph, toDocument } from './graph/model';
import { jsonEqual, jsonRecord, parseXrayJson } from './graph/xrayJson';
import { compileRemote } from './remoteExport';
import { remoteView, type RemoteView } from './remoteModel';
import { recoverPresentation } from './remotePresentation';
import {
  emptyLibrary,
  parseUserLibrary,
  type UserLibrary,
  type UserWorkspace,
} from './users/model';
import { parsePrivateForwarding, type PrivateForwarding } from './privateForwarding';

export interface RemoteLayout {
  positions: Record<string, XYPosition>;
  shown: string[];
  viewport?: Viewport;
}
export const emptyLayout = (): RemoteLayout => ({ positions: {}, shown: [] });

export function saveRemoteDocument(
  view: RemoteView,
  users: UserWorkspace,
  layout: RemoteLayout,
  forwarding?: PrivateForwarding,
) {
  return JSON.stringify(
    {
      format: 'wayrill.remote',
      version: 1,
      graph: toDocument({
        ...view.graph,
        nodes: view.graph.nodes.map((node) => ({
          ...node,
          position: layout.positions[node.id] ?? node.position,
        })),
        ...(layout.viewport ? { viewport: layout.viewport } : {}),
      }),
      users,
      layout,
      ...(forwarding ? { privateForwarding: forwarding } : {}),
    },
    null,
    2,
  );
}

/** Never trust a companion until its executable graph reproduces the server file. */
export function restoreRemoteDocument(
  source: string,
  text: string,
  nativeSha256?: string,
  library?: UserLibrary,
) {
  if (new TextEncoder().encode(text).length > 16 * 1024 * 1024)
    throw new Error('The Wayrill file exceeds 16 MiB.');
  const raw = parseXrayJson(text);
  if (
    !jsonRecord(raw) ||
    raw.format !== 'wayrill.remote' ||
    raw.version !== 1 ||
    !jsonRecord(raw.users) ||
    !Array.isArray(raw.users.bindings) ||
    raw.users.bindings.length > 10000
  )
    throw new Error('Unsupported Wayrill Aquifer document.');
  const graph = parseGraph(JSON.stringify(raw.graph));
  const sets = parseUserLibrary(JSON.stringify({ ...emptyLibrary(), sets: raw.users.sets })).sets;
  const ids = new Set(sets.map((s) => s.id));
  const bindings = raw.users.bindings.map((binding) => {
    if (
      !jsonRecord(binding) ||
      typeof binding.set !== 'string' ||
      !ids.has(binding.set) ||
      !Number.isSafeInteger(binding.inbound) ||
      Number(binding.inbound) < 0
    )
      throw new Error('Invalid user-set binding in the Wayrill file.');
    return { inbound: Number(binding.inbound), set: binding.set };
  });
  const users = { sets, bindings };
  const view = remoteView(source, graph);
  const forwarding =
    raw.privateForwarding === undefined ? undefined : parsePrivateForwarding(raw.privateForwarding);
  const result = compileRemote(view, users, forwarding);
  if (result.errors.length)
    throw new Error('The saved graph does not compile to the current Xray configuration.');
  const layout = readLayout(raw.layout);
  if (
    (raw.nativeSha256 !== undefined && raw.nativeSha256 !== nativeSha256) ||
    !jsonEqual(result.config, view.normalized)
  ) {
    if (!library)
      throw new Error('The saved graph does not compile to the current Xray configuration.');
    const current = remoteView(source);
    return {
      view: current,
      forwarding: undefined,
      ...recoverPresentation(result.config, current.normalized, users, layout, library),
      warning:
        'The saved graph does not compile to the current Xray configuration. Loaded the native file and kept only verified labels and positions.',
    };
  }
  return { view, users, layout, forwarding, warning: '' };
}

// Only the deployed copy is generation-bound. The editor compares unbound
// documents so the server digest never counts as a local edit.
export function bindDocument(text: string, nativeSha256: string) {
  const document = parseXrayJson(text);
  if (!jsonRecord(document)) throw new Error('Invalid Wayrill document.');
  return JSON.stringify({ ...document, nativeSha256 }, null, 2);
}

function readLayout(raw: unknown): RemoteLayout {
  if (!jsonRecord(raw)) return emptyLayout();
  const point = (v: unknown): v is XYPosition =>
    jsonRecord(v) &&
    typeof v.x === 'number' &&
    Number.isFinite(v.x) &&
    Math.abs(v.x) <= 1e7 &&
    typeof v.y === 'number' &&
    Number.isFinite(v.y) &&
    Math.abs(v.y) <= 1e7;
  const layout = emptyLayout();
  if (jsonRecord(raw.positions) && Object.keys(raw.positions).length <= 1500)
    layout.positions = Object.fromEntries(
      Object.entries(raw.positions).flatMap(([key, value]) =>
        point(value) ? [[key, { x: value.x, y: value.y }]] : [],
      ),
    );
  if (Array.isArray(raw.shown) && raw.shown.length <= 1500)
    layout.shown = raw.shown.filter(
      (id: unknown): id is string => typeof id === 'string' && id.length <= 128,
    );
  const viewport = raw.viewport;
  const zoom = jsonRecord(viewport) ? viewport.zoom : undefined;
  if (point(viewport) && typeof zoom === 'number' && zoom >= 0.12 && zoom <= 1.6)
    layout.viewport = { x: viewport.x, y: viewport.y, zoom };
  return layout;
}
