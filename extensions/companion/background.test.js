import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Capture } from './capture.js';

for (const namespace of ['chrome', 'browser'])
  test(`background checkpoints survive suspension and authorize only the popup (${namespace})`, async (context) => {
    context.mock.timers.enable({ apis: ['setTimeout'] });
    const listeners = {};
    const event = (name) => ({
      addListener(fn) {
        listeners[name] = fn;
      },
    });
    let saved = [];
    let failStorage = false;
    let writes = 0;
    const first = Promise.withResolvers();
    globalThis[namespace] = {
      storage: {
        session: {
          async get() {
            return { pages: structuredClone(saved) };
          },
          async set(value) {
            if (failStorage) throw new Error('quota');
            const next = structuredClone(value.pages);
            if (++writes === 1) await first.promise;
            saved = next;
          },
        },
      },
      tabs: {
        async query() {
          return [{ id: 2 }];
        },
        onRemoved: event('removed'),
        ...(namespace === 'chrome' ? { onReplaced: event('replaced') } : {}),
      },
      webRequest: {
        onBeforeRequest: event('before'),
        onCompleted: event('completed'),
        onErrorOccurred: event('error'),
      },
      webNavigation: { onCommitted: event('committed') },
      runtime: {
        id: 'companion',
        getURL: (path) =>
          `${namespace === 'browser' ? 'moz-extension' : 'chrome-extension'}://companion/${path}`,
        onMessage: event('message'),
      },
    };
    const sender = {
      id: 'companion',
      url: `${namespace === 'browser' ? 'moz-extension' : 'chrome-extension'}://companion/popup.html`,
      tab: { id: 99 },
    };
    const snapshot = (tabId) =>
      new Promise((resolve) => listeners.message({ type: 'snapshot', tabId }, sender, resolve));
    const now = Date.now();
    const request = (tabId, id, host) => ({
      tabId,
      requestId: id,
      url: `https://${host}/private?token=secret`,
      type: 'main_frame',
      timeStamp: now,
    });
    const seed = new Capture();
    seed.before(request(1, 'closed', 'closed.test'));
    seed.before(request(2, 'nav', 'kept.test'));
    saved = [...seed.pages.values()];
    await import(`./background.js?first-${namespace}`);
    assert.equal((await snapshot(1)).page, null);
    assert.equal((await snapshot(2)).page.host, 'kept.test');
    assert.equal(
      listeners.message({ type: 'snapshot', tabId: 2 }, { ...sender, id: 'other' }, () =>
        assert.fail(),
      ),
      false,
    );
    assert.equal(
      listeners.message(
        { type: 'snapshot', tabId: 2 },
        { ...sender, url: 'https://page.test/' },
        () => assert.fail(),
      ),
      false,
    );
    listeners.before(request(2, 'new', 'next.test'));
    listeners.committed({
      tabId: 2,
      frameId: 0,
      documentId: 'next',
      url: 'https://next.test/',
      timeStamp: now + 1,
    });
    listeners.error(request(2, 'nav', 'kept.test')); // Completion from the retired page.
    assert.equal((await snapshot(2)).page.domains[0].errors, 0);
    const checkpoint = async () => {
      await snapshot(2);
      context.mock.timers.tick(500);
      await snapshot(2);
    };
    await checkpoint();
    for (const host of ['a.test', 'b.test', 'next.test']) {
      listeners.before(request(2, host, host));
      await checkpoint();
    }
    listeners.before(request(3, 'temporary', 'closed.test'));
    await checkpoint();
    listeners.removed(3);
    await checkpoint();
    assert.equal(writes, 1);
    first.resolve();
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(writes, 2);
    assert.equal(saved[0].navigationId, 'next.test');
    assert.deepEqual(
      saved.map((page) => page.host),
      ['next.test'],
    );
    await import(`./background.js?resumed-${namespace}`);
    assert.equal((await snapshot(2)).page.host, 'next.test');
    listeners.completed(request(2, 'retired', 'a.test'));
    listeners.committed({ tabId: 2, frameId: 1 });
    await checkpoint();
    assert.equal(writes, 2);
    listeners.removed(2);
    assert.equal((await snapshot(2)).page, null);
    await checkpoint();
    assert.deepEqual(saved, []);
    failStorage = true;
    listeners.before(request(2, 'again', 'active.test'));
    await checkpoint();
    assert.match((await snapshot(2)).storageError, /Session storage is unavailable/);
    delete globalThis[namespace];
  });
