import { isRecord } from './api.js';
export const MAX_HOSTS = 128;
const MAX_TABS = 48;
const MAX_PENDING = 256;
const MAX_PORTS = 8;
const DOMAIN_IDLE_MS = 60 * 60 * 1000;

/** @typedef {{host:string, ports?:number[], count:number, errors:number, cached:number, types:string[], firstSeen:number, lastSeen:number}} Domain */
/** @typedef {{tabId:number, host:string, navigationId:string, documentId?:string, startedAt:number, updatedAt:number, domains:Domain[], pending:{id:string,host:string}[], dropped:number}} Page */
/** @typedef {{tabId:number, requestId:string, url:string, type:string, timeStamp:number, incognito?:boolean, fromCache?:boolean}} Request */
/** @typedef {{tabId:number, frameId:number, documentId:string, url:string, timeStamp:number}} Navigation */

/** @param {unknown} value @returns {value is Page} */
export function isSavedPage(value) {
  return (
    isRecord(value) &&
    Number.isSafeInteger(value.tabId) &&
    typeof value.host === 'string' &&
    typeof value.navigationId === 'string' &&
    (value.documentId === undefined || typeof value.documentId === 'string') &&
    Number.isFinite(value.startedAt) &&
    Number.isFinite(value.updatedAt) &&
    Number.isSafeInteger(value.dropped) &&
    Array.isArray(value.pending) &&
    value.pending.length <= MAX_PENDING &&
    value.pending.every(
      (item) => isRecord(item) && typeof item.id === 'string' && typeof item.host === 'string',
    ) &&
    Array.isArray(value.domains) &&
    value.domains.length <= MAX_HOSTS &&
    value.domains.every(
      (domain) =>
        isRecord(domain) &&
        typeof domain.host === 'string' &&
        (domain.ports === undefined ||
          (Array.isArray(domain.ports) &&
            domain.ports.length <= MAX_PORTS &&
            domain.ports.every(
              (/** @type {unknown} */ port) =>
                typeof port === 'number' && Number.isInteger(port) && port > 0 && port <= 65535,
            ))) &&
        Number.isSafeInteger(domain.count) &&
        Number.isSafeInteger(domain.errors) &&
        Number.isSafeInteger(domain.cached) &&
        Number.isFinite(domain.firstSeen) &&
        Number.isFinite(domain.lastSeen) &&
        Array.isArray(domain.types) &&
        domain.types.every((/** @type {unknown} */ type) => typeof type === 'string'),
    )
  );
}

/** An older service or a popup open across a clock correction can send a
 * future start time. Never use it to discard captured requests.
 * @param {number} startedAt @param {number} [now] */
export function serviceCutoff(startedAt, now = Date.now()) {
  return startedAt > 0 && startedAt <= now ? startedAt : 0;
}

/** @param {Page} page @param {number} cutoff */
function expireDomains(page, cutoff) {
  if (!page.domains.some((domain) => domain.lastSeen < cutoff)) return;
  page.domains = page.domains.filter((domain) => domain.lastSeen >= cutoff);
  const hosts = new Set(page.domains.map((domain) => domain.host));
  page.pending = page.pending.filter((request) => hosts.has(request.host));
  page.dropped = 0;
}

/** Keep only the endpoint, never a URL, path, query, headers, or page content.
 * @param {string} url */
function endpoint(url) {
  try {
    const parsed = new URL(url);
    if (!['http:', 'https:', 'ws:', 'wss:'].includes(parsed.protocol)) return null;
    const host = parsed.hostname
      .toLowerCase()
      .replace(/^\[|\]$/g, '')
      .replace(/\.$/, '');
    const port = parsed.port
      ? Number(parsed.port)
      : parsed.protocol === 'https:' || parsed.protocol === 'wss:'
        ? 443
        : 80;
    return host && port ? { host, port } : null;
  } catch {
    return null;
  }
}

/** @param {string} url */
export function hostname(url) {
  return endpoint(url)?.host ?? null;
}

export class Capture {
  /** @param {Page[]} [saved] */
  constructor(saved = []) {
    /** @type {Map<number, Page>} */
    this.pages = new Map(saved.slice(-MAX_TABS).map((page) => [page.tabId, page]));
  }
  /** @param {number} tabId @param {number} timeStamp @param {string} [navigationId] */
  start(tabId, timeStamp, navigationId = '') {
    /** @type {Page} */
    const page = {
      tabId,
      host: '',
      navigationId,
      startedAt: timeStamp,
      updatedAt: timeStamp,
      domains: [],
      pending: [],
      dropped: 0,
    };
    this.pages.set(tabId, page);
    if (this.pages.size > MAX_TABS) {
      const oldest = [...this.pages.values()].sort((a, b) => a.updatedAt - b.updatedAt)[0];
      this.pages.delete(oldest.tabId);
    }
    return page;
  }
  /** Restoring a cached document does not emit a main-frame webRequest.
   * @param {Navigation} navigation */
  committed(navigation) {
    if (navigation.frameId !== 0 || navigation.tabId < 0) return false;
    const host = hostname(navigation.url);
    if (!host) return this.pages.delete(navigation.tabId);
    let page = this.pages.get(navigation.tabId);
    if (page && page.documentId === navigation.documentId && page.host === host) return false;
    if (
      !page ||
      (page.documentId
        ? page.documentId !== navigation.documentId
        : page.host && page.host !== host)
    )
      page = this.start(navigation.tabId, Date.now());
    page.documentId = navigation.documentId;
    page.host = host;
    return true;
  }
  /** @param {Request} request */
  before(request) {
    if (request.tabId < 0 || request.incognito) return null;
    const target = endpoint(request.url);
    if (!target) return null;
    const { host, port } = target;
    // Chromium's webRequest clock can differ from the extension's wall clock.
    // Record receipt on the clock we use for expiry and service comparisons.
    const now = Date.now();
    let page = this.pages.get(request.tabId);
    if (!page || (request.type === 'main_frame' && page.navigationId !== request.requestId)) {
      page = this.start(request.tabId, now, request.type === 'main_frame' ? request.requestId : '');
    }
    if (request.type === 'main_frame') page.host = host;
    page.updatedAt = now;
    expireDomains(page, now - DOMAIN_IDLE_MS);
    let domain = page.domains.find((row) => row.host === host);
    if (!domain) {
      if (page.domains.length >= MAX_HOSTS) {
        page.dropped++;
        return page;
      }
      domain = {
        host,
        count: 0,
        errors: 0,
        cached: 0,
        types: [],
        firstSeen: now,
        lastSeen: now,
      };
      page.domains.push(domain);
    }
    const ports = (domain.ports ??= []);
    if (ports.at(-1) !== port) {
      const previous = ports.indexOf(port);
      if (previous >= 0) ports.splice(previous, 1);
      if (ports.length === MAX_PORTS) ports.shift();
      ports.push(port);
    }
    domain.count++;
    domain.lastSeen = now;
    if (!domain.types.includes(request.type)) domain.types.push(request.type);
    page.pending = page.pending.filter((row) => row.id !== request.requestId);
    page.pending.push({ id: request.requestId, host });
    if (page.pending.length > MAX_PENDING) page.pending.shift();
    return page;
  }
  /** @param {Request} request @param {boolean} failed */
  finish(request, failed) {
    const page = this.pages.get(request.tabId);
    const pending = page?.pending.find((row) => row.id === request.requestId);
    if (!page || !pending) return null;
    const domain = page.domains.find((row) => row.host === pending.host);
    if (domain) {
      if (failed) domain.errors++;
      if (request.fromCache) domain.cached++;
    }
    page.pending = page.pending.filter((row) => row.id !== request.requestId);
    return page;
  }
  /** @param {number} tabId @param {number} [serviceStartedAtMs] @param {number} [now] */
  snapshot(tabId, serviceStartedAtMs = 0, now = Date.now()) {
    const page = this.pages.get(tabId);
    if (!page) return null;
    expireDomains(page, Math.max(now - DOMAIN_IDLE_MS, serviceCutoff(serviceStartedAtMs, now)));
    const { pending: _pending, ...snapshot } = page;
    void _pending;
    return snapshot;
  }
}
