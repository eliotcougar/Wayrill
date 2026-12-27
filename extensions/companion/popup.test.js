import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { JSDOM } from 'jsdom';

test('current-tab popup retains last known Block, preserves focus, and recovers a failed worker after upgrade', async (context) => {
  const dom = new JSDOM(readFileSync(new URL('./popup.html', import.meta.url), 'utf8'));
  globalThis.document = dom.window.document;
  globalThis.window = dom.window;
  globalThis.HTMLElement = dom.window.HTMLElement;
  globalThis.Element = dom.window.Element;
  globalThis.HTMLButtonElement = dom.window.HTMLButtonElement;
  let host = 'page.test';
  let failed = false;
  let empty = false;
  let blocked = false;
  let requests = 2;
  let others = [];
  let transports = ['udp', 'tcp', 'udp'];
  let routeVariants = [];
  let instanceId = 'instance-a';
  let serviceStartedAtMs;
  let lastHosts;
  let windows;
  let snapshotCutoff;
  let captureUnavailable = false;
  let extensionVersion;
  let reloads = 0;
  let editRequest;
  const originalFetch = globalThis.fetch;
  globalThis.chrome = {
    tabs: {
      async query() {
        return [{ id: 1, url: `https://${host}/`, title: 'Current page' }];
      },
    },
    runtime: {
      id: 'extension-id',
      getManifest: () => ({ version: '0.2.1', key: 'bundled-key' }),
      getURL: (path) => `chrome-extension://extension-id/${path}`,
      reload() {
        reloads++;
      },
      async sendMessage(message) {
        snapshotCutoff = message.serviceStartedAtMs;
        if (captureUnavailable === 'pending') return new Promise(() => {});
        if (captureUnavailable) throw new Error('Receiving end does not exist.');
        return {
          page: {
            startedAt: host === 'page.test' ? 1 : 2,
            domains: [
              {
                host,
                count: requests,
                types: ['main_frame', 'script'],
                firstSeen: 1,
                lastSeen: 3,
                cached: 0,
                errors: 0,
              },
              ...others,
              ...(serviceStartedAtMs
                ? [
                    {
                      host: 'old-video.test',
                      count: 1,
                      types: ['media'],
                      firstSeen: 1,
                      lastSeen: 1,
                    },
                  ]
                : []),
            ],
          },
          storageError: '',
        };
      },
      connectNative() {
        let receive;
        return {
          onMessage: {
            addListener(fn) {
              receive = fn;
            },
          },
          onDisconnect: { addListener() {} },
          disconnect() {},
          postMessage(message) {
            if (message.method === 'editDomain') {
              editRequest = message;
              queueMicrotask(() =>
                receive({ version: 1, id: message.id, ok: true, result: { opened: true } }),
              );
              return;
            }
            lastHosts = message.params.hosts;
            windows = message.params.windows;
            queueMicrotask(() =>
              receive(
                failed
                  ? {
                      version: 1,
                      extensionVersion,
                      id: message.id,
                      ok: false,
                      error: { message: 'Service unavailable' },
                    }
                  : {
                      version: 1,
                      extensionVersion,
                      id: message.id,
                      ok: true,
                      result: {
                        state: 'collecting',
                        instanceId,
                        generation: 1,
                        revision: 4,
                        serviceStartedAtMs,
                        hosts: [
                          {
                            host: 'page.test',
                            matches: empty
                              ? []
                              : transports.map((transport, index) => ({
                                  outbound: blocked
                                    ? 'Renamed deny output'
                                    : '<img src=x onerror=alert(1)>',
                                  action: blocked ? 'block' : 'route',
                                  generation: 1,
                                  revision: 4,
                                  transport,
                                  port: 443,
                                  timestampMs: 1,
                                  path: [
                                    {
                                      filterId: 'filter',
                                      ruleId: null,
                                      rule: 'Unmatched traffic',
                                      output: 'Work',
                                    },
                                    {
                                      filterId: 'regional',
                                      ruleId: 'foreign',
                                      rule: 'Foreign sites',
                                      output: 'US',
                                    },
                                  ],
                                  source: 'Xray',
                                  ...routeVariants[index],
                                })),
                          },
                        ],
                      },
                    },
              ),
            );
          },
        };
      },
    },
  };
  const text = (id) => document.getElementById(id).textContent;
  const settle = () => new Promise((resolve) => setImmediate(resolve));
  context.mock.timers.enable({ apis: ['setTimeout'] });
  const poll = async () => {
    context.mock.timers.tick(2000);
    await settle();
  };
  try {
    await import('./popup.js');
    await settle();
    assert.equal(document.getElementById('connection').dataset.state, 'connected');
    assert.equal(text('status'), 'Wayrill connected');
    assert.equal(windows.length, lastHosts.length);
    assert.deepEqual(Object.keys(windows[0]).sort(), ['firstSeen', 'lastSeen', 'ports']);
    assert.equal(document.querySelector('.route-quality').textContent, 'Approximate');
    assert.doesNotMatch(text('domains'), /Revision |generation /);
    assert.equal(
      document.querySelector('.route-line').textContent,
      'Unmatched traffic → Work → Foreign sites → US → <img src=x onerror=alert(1)>',
    );
    assert.deepEqual(
      [...document.querySelectorAll('.protocol-badge')].map((badge) => badge.textContent),
      ['TCP', 'UDP'],
    );
    assert.equal(document.querySelectorAll('#domains img').length, 0);
    transports = ['udp', 'tcp', 'udp', 'tcp', 'udp'];
    routeVariants = [
      {},
      { outbound: 'First proxy' },
      { outbound: 'Second proxy' },
      { outbound: 'First proxy' },
      {
        outbound: 'Direct',
        path: [{ rule: 'Local sites', output: 'Direct' }],
      },
    ];
    await poll();
    const shared = document.querySelector('.route-branching');
    assert.equal(
      shared.firstElementChild.textContent,
      'Unmatched traffic → Work → Foreign sites → US',
    );
    assert.deepEqual(
      [...shared.querySelectorAll('[role="listitem"]')].map((branch) => branch.textContent),
      ['<img src=x onerror=alert(1)>', 'First proxy', 'Second proxy'],
    );
    assert.equal(shared.nextElementSibling.textContent, 'Local sites → Direct → Direct');
    assert.equal(document.querySelectorAll('#domains img').length, 0);
    const row = document.querySelector('.domain');
    assert.equal(row.querySelector('.domain-observations'), null);
    row.open = true;
    row.dispatchEvent(new dom.window.Event('toggle'));
    assert.match(
      row.querySelector('.domain-observations').textContent,
      /Requests: main frame, script/,
    );
    const add = document.querySelector('.add-domain');
    const pathText = row.querySelector('.route-branching span').firstChild;
    const selection = dom.window.getSelection();
    add.focus();
    selection.setBaseAndExtent(pathText, 0, pathText, 9);
    others = [{ host: 'static.test', count: 3, firstSeen: 1, lastSeen: 3, types: ['script'] }];
    await poll();
    assert.equal(row.previousElementSibling.dataset.host, 'static.test');
    requests = 4;
    await poll();
    assert.equal(document.querySelector('.domain'), row);
    assert.equal(row.open, true);
    assert.equal(row.querySelector('.request-count').textContent, '4 req');
    assert.equal(document.activeElement, add);
    assert.equal(selection.toString(), 'Unmatched');

    // Expiring a different host must not detach either end of a text selection.
    const active = others;
    others = [...active, { ...active[0], host: 'expired.test', count: 5 }];
    await poll();
    const end = row.nextElementSibling.querySelector('.request-count').firstChild;
    selection.setBaseAndExtent(pathText, 0, end, 1);
    const selected = selection.toString();
    others = active;
    await poll();
    assert.equal(selection.toString(), selected);
    others = [];
    routeVariants = [];
    add.click();
    await settle();
    assert.deepEqual(editRequest.params, { host: 'page.test', filterIds: ['filter'] });
    assert.match(text('edit-status'), /Choose the filter and rule in Wayrill/);
    document.getElementById('setup-button').click();
    assert.equal(document.getElementById('setup').hidden, false);
    assert.equal(text('extension-id'), 'extension-id');
    blocked = true;
    transports = ['udp'];
    routeVariants = [{ evidence: 'browser' }];
    const summary = document.querySelector('.domain summary');
    summary.focus();
    await poll();
    assert.equal(document.activeElement, summary);
    assert.equal(row.querySelector('.route-quality').textContent, '');
    assert.equal(document.querySelector('.add-domain'), add);
    assert.match(
      document.querySelector('.route-line').textContent,
      /US → Blocked \(Renamed deny output\)$/,
    );
    assert.deepEqual(
      [...document.querySelectorAll('.protocol-badge')].map((badge) => badge.textContent),
      ['UDP'],
    );
    assert.ok(!text('domains').includes('Retained observation;'));
    empty = true;
    // A service restart can reuse both generation and applied revision.
    instanceId = 'instance-b';
    await poll();
    assert.match(text('domains'), /Blocked \(Renamed deny output\)/);
    assert.match(text('domains'), /Retained observation; the current route has not been observed/);
    assert.equal(row.querySelector('.route-quality').textContent, 'Earlier');
    assert.equal(row.querySelectorAll('.protocol-badge').length, 0);
    add.click();
    await settle();
    assert.deepEqual(editRequest.params.filterIds, []);
    failed = true;
    await poll();
    assert.match(text('domains'), /Blocked \(Renamed deny output\)/);
    assert.equal(text('connection-error'), 'Service unavailable');
    assert.equal(document.getElementById('connection').dataset.state, 'disconnected');
    failed = false;
    instanceId = 'instance-c';
    serviceStartedAtMs = 3;
    await poll();
    assert.match(text('domains'), /page\.test/);
    assert.match(text('domains'), /No route observed yet/);
    assert.doesNotMatch(text('domains'), /old-video\.test|Renamed deny output/);
    await poll();
    assert.deepEqual(lastHosts, ['page.test']);
    assert.equal(snapshotCutoff, 3);
    // Older services can report a start time in the future after Windows syncs.
    instanceId = 'instance-d';
    serviceStartedAtMs = Date.now() + 60_000;
    await poll();
    assert.match(text('domains'), /page\.test/);
    assert.equal(document.getElementById('empty').hidden, true);
    await poll();
    assert.equal(snapshotCutoff, 0);
    assert.ok(lastHosts.includes('page.test'));
    host = 'next.test';
    await poll();
    assert.match(text('domains'), /next\.test/);
    assert.ok(!text('domains').includes('page.test'));
    assert.match(text('domains'), /No route observed yet/);
    assert.equal(document.querySelectorAll('.protocol-badge').length, 0);
    // An interrupted upgrade can leave the worker unavailable while the service
    // is still stopped. The repaired local package must not depend on either.
    captureUnavailable = true;
    await poll();
    assert.match(text('capture-warning'), /Request capture is unavailable/);
    assert.match(text('status'), /Wayrill connected/);
    captureUnavailable = 'pending';
    failed = true;
    extensionVersion = '0.2.2';
    globalThis.fetch = async () => ({
      ok: true,
      json: async () => ({ version: '0.2.2', key: 'bundled-key' }),
    });
    await poll();
    context.mock.timers.tick(60_000);
    await settle();
    assert.equal(reloads, 1);
  } finally {
    window.dispatchEvent(new dom.window.Event('pagehide'));
    dom.window.close();
    delete globalThis.chrome;
    delete globalThis.document;
    delete globalThis.window;
    delete globalThis.HTMLElement;
    delete globalThis.Element;
    delete globalThis.HTMLButtonElement;
    globalThis.fetch = originalFetch;
  }
});
