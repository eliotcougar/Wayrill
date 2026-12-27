import { hostname, serviceCutoff } from './capture.js';
import { extensionApi } from './api.js';
import { BridgeError, NativeClient, reloadUpdatedBundle } from './native.js';

const api = extensionApi();

/** @param {string} id */
function element(id) {
  const value = document.getElementById(id);
  if (!value) throw new Error(`Missing popup element: ${id}`);
  return value;
}
const client = new NativeClient();
let editClient = /** @type {NativeClient|null} */ (null);
const domains = element('domains');
/** @type {Omit<import('./capture.js').Page, 'pending'>|null} */
let page = null;
/** @typedef {import('./native.js').Routes} Routes */
/** @typedef {Routes['hosts'][number]} Evidence */
/** @typedef {import('./capture.js').Domain} Domain */
/** @typedef {Omit<Routes, 'hosts'> & {hosts: Map<string, Evidence>}} IndexedRoutes */
/** @type {IndexedRoutes|null} */
let routes = null;
let serviceStartedAtMs = 0;
let busy = false;
let closed = false;
const isClosed = () => closed;
let connected = false;
let pageKey = '';
/** @type {ReturnType<typeof setTimeout>|undefined} */
let timer;
/** @typedef {{page:Omit<import('./capture.js').Page, 'pending'>|null, storageError:string}} Snapshot */
/** @type {{tabId:number, promise:Promise<Snapshot|null>}|undefined} */
let snapshotRequest;

/** @param {'connected'|'disconnected'|'idle'} state @param {string} label */
function showConnection(state, label) {
  connected = state === 'connected';
  const indicator = element('connection');
  indicator.dataset.state = state;
  indicator.title = label;
  const status = element('status');
  if (status.textContent !== label) status.textContent = label;
}

// A service with a start time owns its own history. Older bridges rely on
// capture expiry, so retain the observing instance on the match itself.
/** @param {Routes} next @returns {IndexedRoutes} */
function indexRoutes(next) {
  /** @type {Map<string, Evidence>} */
  const hosts = new Map();
  const retain = next.instanceId === routes?.instanceId || next.serviceStartedAtMs === undefined;
  for (const host of next.hosts) {
    for (const match of host.matches) match.instanceId = next.instanceId;
    const known = retain && !host.matches.length ? routes?.hosts.get(host.host) : undefined;
    if (known) {
      // A cached route can explain an earlier connection, never the current
      // protocols or the filter to edit after a missed observation.
      const ports = page?.domains.find((domain) => domain.host === host.host)?.ports;
      host.matches = known.matches
        .filter((m) => !ports?.length || ports.includes(m.port))
        .map((m) => ({ ...m, evidence: 'earlier' }));
    }
    hosts.set(host.host, host);
  }
  return { ...next, hosts };
}

function recentDomains() {
  const cutoff = serviceCutoff(serviceStartedAtMs);
  return (page?.domains ?? []).filter((domain) => domain.lastSeen >= cutoff);
}

/** A worker that failed to start can leave its message channel pending. Keep
 * one request per current tab rather than enqueue another on every refresh.
 * @param {number} tabId @returns {Promise<Snapshot|null>} */
async function readSnapshot(tabId) {
  if (snapshotRequest?.tabId !== tabId) {
    const promise = api.runtime
      .sendMessage({ type: 'snapshot', tabId, serviceStartedAtMs })
      .catch(() => null);
    snapshotRequest = { tabId, promise };
    void promise.finally(() => {
      if (snapshotRequest?.promise === promise) snapshotRequest = undefined;
    });
  }
  /** @type {ReturnType<typeof setTimeout>|undefined} */
  let timeout;
  try {
    /** @type {Promise<null>} */
    const expired = new Promise((resolve) => {
      timeout = setTimeout(() => resolve(null), 3000);
    });
    return await Promise.race([snapshotRequest.promise, expired]);
  } finally {
    clearTimeout(timeout);
  }
}

/** @param {string|undefined} version */
async function tryReloadBundle(version) {
  if (!(await reloadUpdatedBundle(version))) return false;
  closed = true;
  client.close();
  return true;
}

/** @template {keyof HTMLElementTagNameMap} K
 * @param {K} tag @param {string} text @param {string} [className] */
function node(tag, text, className = '') {
  const value = document.createElement(tag);
  value.textContent = text;
  value.className = className;
  return value;
}
/** @param {number} timestamp */
function time(timestamp) {
  return new Date(timestamp).toLocaleTimeString([], {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}
/** @param {import('./native.js').Match[]} matches */
function routeLine(matches) {
  const route = node('div', '', `route-line${matches.length ? ' observed' : ''}`);
  if (!matches.length) {
    route.append(node('span', 'No route observed yet'));
    return route;
  }

  /** @type {Map<string, {prefix:string, outbounds:Set<string>}>} */
  const groups = new Map();
  for (const match of matches) {
    const outbound = match.action === 'block' ? `Blocked (${match.outbound})` : match.outbound;
    const path = match.path.map(({ filterId, ruleId, rule, output }) => [
      filterId,
      ruleId,
      rule,
      output,
    ]);
    // A truncated path does not establish that two observed outbounds share all its hops.
    const key = JSON.stringify([path, !path.length || match.pathTruncated ? outbound : null]);
    let group = groups.get(key);
    if (!group) {
      group = {
        prefix: match.path.flatMap((hop) => [hop.rule, hop.output]).join(' → '),
        outbounds: new Set(),
      };
      groups.set(key, group);
    }
    group.outbounds.add(outbound);
  }

  const paths = node('span', '', 'route-paths');
  for (const { prefix, outbounds } of groups.values()) {
    if (outbounds.size === 1) {
      const outbound = [...outbounds][0];
      paths.append(node('span', prefix ? `${prefix} → ${outbound}` : outbound));
      continue;
    }
    const path = node('span', '', 'route-branching');
    const branches = node('span', '', 'route-branches');
    branches.setAttribute('role', 'list');
    branches.setAttribute('aria-label', 'Observed outbounds');
    for (const outbound of outbounds) {
      const branch = node('span', '', 'route-branch');
      branch.setAttribute('role', 'listitem');
      const arrow = node('span', '', 'route-branch-arrow');
      arrow.setAttribute('aria-hidden', 'true');
      branch.append(arrow, node('span', outbound));
      branches.append(branch);
    }
    path.append(node('span', prefix), branches);
    paths.append(path);
  }
  route.append(paths);
  return route;
}
/** @param {Evidence['matches']} a @param {Evidence['matches']} b */
function samePaths(a, b) {
  return (
    a === b ||
    (a.length === b.length &&
      a.every((match, i) => {
        const other = b[i];
        return (
          match.action === other.action &&
          match.outbound === other.outbound &&
          match.pathTruncated === other.pathTruncated &&
          match.path.length === other.path.length &&
          match.path.every((hop, j) => {
            const next = other.path[j];
            return (
              hop.filterId === next.filterId &&
              hop.ruleId === next.ruleId &&
              hop.rule === next.rule &&
              hop.output === next.output
            );
          })
        );
      }))
  );
}

/** @param {import('./native.js').Match} match */
function historical(match) {
  return (
    !connected ||
    routes?.state !== 'collecting' ||
    match.evidence === 'earlier' ||
    match.instanceId !== routes.instanceId ||
    match.revision !== routes.revision ||
    match.generation !== routes.generation
  );
}

/** @param {Domain} domain @param {Evidence|undefined} evidence */
function details(domain, evidence) {
  const matches = evidence?.matches ?? [];
  const observations = node('div', '', 'domain-observations');
  observations.append(node('p', `Requests: ${domain.types.join(', ').replaceAll('_', ' ')}`));
  observations.append(node('p', `First ${time(domain.firstSeen)} · Last ${time(domain.lastSeen)}`));
  if (domain.cached || domain.errors)
    observations.append(node('p', `${domain.cached} from cache · ${domain.errors} failed`));
  for (const match of matches) {
    const detail = node('div', '', 'match');
    detail.append(
      node('strong', `${match.outbound} · ${match.transport.toUpperCase()}:${match.port}`),
    );
    detail.append(
      node('p', `Observed ${new Date(match.timestampMs).toLocaleString()} · ${match.source}`),
    );
    if (historical(match))
      detail.append(node('p', 'Retained observation; the current route has not been observed.'));
    else if (match.evidence === 'browser')
      detail.append(
        node('p', 'Observed for this browser. Another tab or profile may share the connection.'),
      );
    else
      detail.append(
        node('p', 'Destination match only. Another application may have used this route.'),
      );
    for (const hop of match.path) detail.append(node('p', `${hop.rule} → ${hop.output}`));
    if (match.pathTruncated) detail.append(node('p', 'Further routing steps omitted.'));
    observations.append(detail);
  }
  if (evidence?.truncated) observations.append(node('p', 'Additional route observations omitted.'));
  if (!matches.length)
    observations.append(
      node(
        'p',
        'This may be cached, outside Wayrill capture, or logged by IP instead of domain. No observation does not establish a direct route.',
      ),
    );
  return observations;
}

/** @param {Domain} domain */
function domainRow(domain) {
  const row = document.createElement('details');
  row.className = 'domain';
  row.dataset.host = domain.host;
  const summary = document.createElement('summary');
  const title = node('div', '', 'domain-title');
  const protocols = node('span', '', 'protocols');
  const quality = node('span', '', 'route-quality');
  title.append(node('span', domain.host, 'domain-name'), protocols, quality);
  const heading = node('div', '', 'domain-heading');
  heading.append(title);
  const count = node('span', '', 'request-count');
  summary.append(heading, count);
  const body = node('div', '', 'domain-body');
  /** @type {HTMLButtonElement|undefined} */
  let add;
  if (!domain.host.includes(':') && !/^[\d.]+$/.test(domain.host)) {
    add = node('button', 'Add to rule…', 'quiet add-domain');
    add.type = 'button';
    add.dataset.domain = domain.host;
    body.append(add);
  }
  row.append(summary, body);

  let detailKey = '';
  function showDetails() {
    if (!row.open) return;
    const evidence = routes?.hosts.get(domain.host);
    const key = JSON.stringify([
      domain.types,
      domain.firstSeen,
      domain.lastSeen,
      domain.cached,
      domain.errors,
      evidence,
      connected,
      routes?.state,
      routes?.instanceId,
      routes?.revision,
      routes?.generation,
    ]);
    if (key === detailKey) return;
    const observations = details(domain, evidence);
    if (detailKey) body.firstElementChild?.replaceWith(observations);
    else body.prepend(observations);
    detailKey = key;
  }
  row.addEventListener('toggle', showDetails);

  /** @type {Evidence['matches']|undefined} */
  let previous;
  let badges = '';
  /** @param {Domain} next */
  function update(next) {
    if (!previous || next.count !== domain.count) count.textContent = `${next.count} req`;
    domain = next;
    if (add && add.disabled !== (editClient !== null)) add.disabled = editClient !== null;
    const matches = routes?.hosts.get(domain.host)?.matches ?? [];
    const earlier = matches.some(historical);
    const label = earlier
      ? 'Earlier'
      : matches.some((m) => m.evidence !== 'browser')
        ? 'Approximate'
        : '';
    if (quality.textContent !== label) {
      quality.textContent = label;
      row.classList.toggle('historical', earlier);
    }
    if (!previous || !samePaths(previous, matches)) {
      const line = routeLine(matches);
      if (previous) heading.lastElementChild?.replaceWith(line);
      else heading.append(line);
    }
    const transports = earlier
      ? []
      : ['tcp', 'udp'].filter((protocol) =>
          matches.some((m) => m.transport.toLowerCase() === protocol),
        );
    const key = transports.join();
    if (badges !== key) {
      badges = key;
      protocols.replaceChildren(
        ...transports.map((protocol) =>
          node('span', protocol.toUpperCase(), 'protocol-badge ' + protocol),
        ),
      );
    }
    previous = matches;
    showDetails();
  }
  return { row, update };
}

/** @param {HTMLDetailsElement} row @param {Element|null} before */
function placeRow(row, before) {
  if (!row.isConnected) {
    domains.insertBefore(row, before);
    return;
  }
  if (typeof domains.moveBefore === 'function') return domains.moveBefore(row, before);

  // Older engines detach the row on reorder. Restore focus before selection.
  const focused = document.activeElement;
  const selection = document.getSelection();
  const { anchorNode, anchorOffset = 0, focusNode, focusOffset = 0 } = selection ?? {};
  domains.insertBefore(row, before);
  if (focused instanceof HTMLElement && row.contains(focused))
    focused.focus({ preventScroll: true });
  if (selection && anchorNode && focusNode && row.contains(anchorNode) && row.contains(focusNode))
    selection.setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset);
}

/** @type {Map<string, ReturnType<typeof domainRow>>} */
const visible = new Map();
function render() {
  const rows = recentDomains().sort((a, b) => b.count - a.count || a.host.localeCompare(b.host));
  // Remove expired hosts first so their surviving neighbours stay attached.
  const active = new Set(rows.map(({ host }) => host));
  for (const [host, { row }] of visible) {
    if (active.has(host)) continue;
    row.remove();
    visible.delete(host);
  }

  let cursor = domains.firstElementChild;
  for (const domain of rows) {
    let view = visible.get(domain.host);
    if (!view) {
      view = domainRow(domain);
      visible.set(domain.host, view);
    }
    view.update(domain);
    const { row } = view;
    if (row !== cursor) placeRow(row, cursor);
    cursor = row.nextElementSibling;
  }
  element('empty').hidden = rows.length > 0;
  element('empty').textContent =
    'No recent requests for this page. Reload it to capture its domains.';
}

async function refresh() {
  if (busy || closed) return;
  clearTimeout(timer);
  busy = true;
  try {
    const tab = (await api.tabs.query({ active: true, currentWindow: true })).at(0);
    if (isClosed()) return;
    if (!hostname(tab?.url ?? '') || tab?.id == null || tab.incognito) {
      page = null;
      routes = null;
      render();
      element('empty').textContent =
        'Open a regular webpage to inspect its domains. Browser pages and private tabs are unavailable.';
      showConnection('idle', 'No webpage selected');
      element('connection-error').hidden = true;
      element('capture-warning').hidden = true;
      client.close();
      return;
    }
    // A repaired package must still be able to reload when its old worker could
    // not start. Capture and the native bridge are independent observations.
    const snapshot = await readSnapshot(tab.id);
    if (isClosed()) return;
    page = snapshot?.page ?? null;
    const key = `${tab.id}/${page?.startedAt ?? 0}`;
    if (key !== pageKey) {
      domains.replaceChildren();
      visible.clear();
      pageKey = key;
      routes = null;
    }
    render();
    const warnings = [
      snapshot
        ? snapshot.storageError
        : 'Request capture is unavailable. Reload the extension to resume.',
      page?.dropped
        ? `Domain limit reached (128). ${page.dropped} further requests were omitted.`
        : '',
    ].filter(Boolean);
    element('capture-warning').hidden = !warnings.length;
    element('capture-warning').textContent = warnings.join(' ');
    try {
      const rows = recentDomains();
      const next = await client.routes(
        rows.map((row) => row.host),
        rows.map(({ ports, firstSeen, lastSeen }) => ({ ports: ports ?? [], firstSeen, lastSeen })),
      );
      if (isClosed()) return;
      if ((await tryReloadBundle(next.extensionVersion)) || isClosed()) return;
      serviceStartedAtMs = serviceCutoff(next.serviceStartedAtMs ?? 0);
      routes = indexRoutes(next);
      element('connection-error').hidden = true;
      showConnection(
        'connected',
        routes.state === 'collecting'
          ? 'Wayrill connected'
          : routes.state === 'stopped'
            ? 'Wayrill connected. Routing is stopped.'
            : 'Wayrill connected. Route observations are unavailable.',
      );
    } catch (error) {
      if (isClosed()) return;
      if (
        error instanceof BridgeError &&
        ((await tryReloadBundle(error.extensionVersion)) || isClosed())
      )
        return;
      showConnection('disconnected', 'Wayrill disconnected');
      element('connection-error').hidden = false;
      element('connection-error').textContent =
        error instanceof Error ? error.message : 'Cannot connect to Wayrill.';
    }
    render();
  } catch {
    if (isClosed()) return;
    showConnection('disconnected', 'Capture unavailable');
    element('connection-error').hidden = false;
    element('connection-error').textContent = 'Reload the extension and page to restart capture.';
    render();
  } finally {
    busy = false;
    if (!isClosed())
      timer = setTimeout(() => {
        void refresh();
      }, 2000);
  }
}
domains.addEventListener('click', (event) => {
  const button =
    event.target instanceof Element ? event.target.closest('button[data-domain]') : null;
  const host = button instanceof HTMLButtonElement ? button.dataset.domain : undefined;
  if (!host || editClient || closed) return;
  const filterIds = [
    ...new Set(
      (routes?.hosts.get(host)?.matches ?? [])
        .filter((match) => !historical(match))
        .flatMap((match) =>
          match.path.filter((hop) => hop.ruleId === null).map((hop) => hop.filterId),
        )
        .filter((id) => typeof id === 'string'),
    ),
  ].slice(0, 8);
  const editing = new NativeClient();
  editClient = editing;
  render();
  const status = element('edit-status');
  status.hidden = true;
  void editing
    .editDomain(host, /** @type {string[]} */ (filterIds))
    .then(
      () => {
        status.textContent = 'Choose the filter and rule in Wayrill.';
      },
      (error) => {
        status.textContent = error instanceof Error ? error.message : 'Cannot open Wayrill.';
      },
    )
    .finally(() => {
      editing.close();
      editClient = null;
      if (!closed) {
        status.hidden = false;
        render();
      }
    });
});
const panels = [...document.querySelectorAll('header button[aria-controls]')].map((button) => ({
  button,
  panel: element(button.getAttribute('aria-controls') ?? ''),
}));
for (const { button, panel } of panels) {
  button.addEventListener('click', () => {
    const open = panel.hidden;
    for (const item of panels) {
      const expanded = open && item.button === button;
      item.panel.hidden = !expanded;
      item.button.setAttribute('aria-expanded', String(expanded));
    }
  });
}
element('extension-id').textContent = api.runtime.id;
window.addEventListener('pagehide', () => {
  closed = true;
  clearTimeout(timer);
  client.close();
  editClient?.close();
});
void refresh();
