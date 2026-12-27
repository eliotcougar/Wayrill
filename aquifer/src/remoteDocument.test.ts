import { describe, expect, it } from 'vitest';
import { demoConfig, sharedUsersExample } from './demo';
import { remoteView } from './remoteModel';
import { compileRemote } from './remoteExport';
import { createUserWorkspace, emptyLibrary } from './users/model';
import {
  bindDocument,
  emptyLayout,
  restoreRemoteDocument,
  saveRemoteDocument,
} from './remoteDocument';

describe('server companion documents', () => {
  it('restores edited positions, viewport and shared user-set identity on reconnection', () => {
    const config = sharedUsersExample;
    const source = JSON.stringify(config);
    const view = remoteView(source);
    const users = createUserWorkspace(view.original, emptyLibrary());
    const layout = {
      positions: { 'native-in-0': { x: -240, y: 775 }, 'native-routing': { x: 900, y: -80 } },
      shown: ['native-out-0'],
      viewport: { x: 53, y: -96, zoom: 0.7 },
    };
    const saved = saveRemoteDocument(view, users, layout);
    const restored = restoreRemoteDocument(source, saved);
    expect(restored.layout).toEqual(layout);
    expect(restored.users).toEqual(users);
    expect(compileRemote(restored.view, restored.users).config).toEqual(config);
    expect(saveRemoteDocument(restored.view, restored.users, restored.layout)).toBe(saved);
    // A second layout-only save must supersede the first on the next connection.
    restored.layout.positions['native-in-0'] = { x: 642, y: 321 };
    const reconnected = restoreRemoteDocument(
      source,
      saveRemoteDocument(restored.view, restored.users, restored.layout),
    );
    expect(reconnected.layout.positions['native-in-0']).toEqual({ x: 642, y: 321 });
  });

  it('recovers display identity only for unchanged, uniquely bound listeners', () => {
    const source = JSON.stringify(sharedUsersExample);
    const view = remoteView(source);
    const users = createUserWorkspace(view.original, emptyLibrary());
    users.sets[0].name = 'Studio';
    const position = { x: 12, y: 34 };
    const saved = saveRemoteDocument(view, users, {
      positions: { 'native-in-0': position },
      shown: [],
    });
    const bound = bindDocument(saved, '1'.repeat(64));
    const reopen = (config: unknown) =>
      restoreRemoteDocument(JSON.stringify(config), bound, '2'.repeat(64), emptyLibrary());
    expect(() => restoreRemoteDocument(source, bound, '2'.repeat(64))).toThrow();
    expect(restoreRemoteDocument(source, bound, '1'.repeat(64)).warning).toBe('');
    const edited = { ...sharedUsersExample, log: { loglevel: 'debug' } };
    const opened = reopen(edited);
    expect(opened.users.sets[0].name).toEqual('Studio');
    expect(opened.layout.positions['native-in-0']).toEqual(position);
    expect(compileRemote(opened.view, opened.users).config).toEqual(edited);
    const inbounds = [...edited.inbounds].reverse();
    const moved = reopen({ ...edited, inbounds });
    expect(moved.layout.positions).toEqual({ 'native-in-2': position });
    expect(moved.users.sets[0].id).toBe(users.sets[0].id);
    expect(compileRemote(moved.view, moved.users).config.inbounds).toEqual(inbounds);
    expect(() => reopen({ ...edited, inbounds: [...edited.inbounds, edited.inbounds[0]] })).toThrow(
      'Duplicate native inbound tag',
    );
    const changed = [
      { ...edited.inbounds[0], settings: { clients: [], decryption: 'none' } },
      ...edited.inbounds.slice(1),
    ];
    const reduced = reopen({ ...edited, inbounds: changed });
    expect(reduced.users.sets.some((s) => s.name === 'Studio')).toBe(false);
    expect(compileRemote(reduced.view, reduced.users).config.inbounds).toEqual(changed);
  });

  it('drops broken coordinates independently without losing a valid user set', () => {
    const source = JSON.stringify(sharedUsersExample);
    const view = remoteView(source);
    const users = createUserWorkspace(view.original, emptyLibrary());
    const saved = JSON.parse(saveRemoteDocument(view, users, emptyLayout()));
    saved.layout = {
      positions: { bad: { x: 'bad', y: 0 }, good: { x: 3, y: 4 } },
      shown: [],
      viewport: { x: 0, y: 0, zoom: 2 },
    };
    const opened = restoreRemoteDocument(source, JSON.stringify(saved));
    expect(opened.users).toEqual(users);
    expect(opened.layout).toEqual({ positions: { good: { x: 3, y: 4 } }, shown: [] });
  });

  it('compares JSON structurally, keeping rule and outbound order significant', () => {
    const source = JSON.stringify(demoConfig);
    const view = remoteView(source);
    const saved = saveRemoteDocument(
      view,
      createUserWorkspace(view.original, emptyLibrary()),
      emptyLayout(),
    );
    expect(() => restoreRemoteDocument(source, '\ufeff' + saved)).not.toThrow();
    const reordered = Object.fromEntries(Object.entries(demoConfig).reverse());
    expect(() => restoreRemoteDocument(JSON.stringify(reordered, null, 4), saved)).not.toThrow();
    expect(() =>
      restoreRemoteDocument(
        JSON.stringify({ ...demoConfig, outbounds: [...demoConfig.outbounds].reverse() }),
        saved,
      ),
    ).toThrow('does not compile');
  });

  it('rejects unsupported documents, corrupt graphs, and bad bindings', () => {
    const source = JSON.stringify(sharedUsersExample);
    const view = remoteView(source);
    const saved = saveRemoteDocument(
      view,
      createUserWorkspace(view.original, emptyLibrary()),
      emptyLayout(),
    );
    expect(() => restoreRemoteDocument(source, '{"password":"private-test-value" invalid')).toThrow(
      /^Invalid Xray JSON near character \d+\./,
    );
    for (const change of [
      (d: Record<string, unknown>) => {
        d.version = 999;
      },
      (d: Record<string, unknown>) => {
        d.graph = {};
      },
      (d: Record<string, unknown>) => {
        d.users = { sets: [], bindings: [{ set: 'missing', inbound: 0 }] };
      },
    ]) {
      const document = JSON.parse(saved) as Record<string, unknown>;
      change(document);
      expect(() => restoreRemoteDocument(source, JSON.stringify(document))).toThrow();
    }
  });
});
