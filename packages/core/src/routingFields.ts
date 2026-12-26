import { jsonArray, jsonEqual, ownValue, parseJson, patchProjection } from './xrayJson';
import type { NativeProjection } from './nativeProjection';

/** The pinned core gives `domains` precedence, but `sourceIP` precedence over `source`. */
export function effectiveRoutingFields(raw: Record<string, unknown>): Record<string, unknown> {
  return {
    ...raw,
    ...(raw.domains != null ? { domain: raw.domains } : {}),
    ...(raw.sourceIP == null && raw.source != null ? { sourceIP: raw.source } : {}),
  };
}

/** Preserve untouched native JSON; a named edit replaces all spellings of that predicate. */
export function projectNativeRule(
  rule: { native?: NativeProjection },
  fields: Record<string, unknown>,
  inboundTagMap?: ReadonlyMap<string, string>,
): Record<string, unknown> {
  if (!rule.native) return fields;
  const result = patchProjection(rule.native.original, rule.native.projection, fields);
  for (const [key, alias] of [
    ['domain', 'domains'],
    ['sourceIP', 'source'],
  ])
    if (!jsonEqual(rule.native.projection[key], fields[key])) delete result[alias];
  // Follow renamed inputs only for untouched predicates. An edited list already
  // names the current inputs, including when two names have traded places.
  if (
    inboundTagMap?.size &&
    jsonArray(result.inboundTag) &&
    jsonEqual(fields.inboundTag, rule.native.projection.inboundTag)
  )
    result.inboundTag = result.inboundTag.map((tag) =>
      typeof tag === 'string' ? (inboundTagMap.get(tag) ?? tag) : tag,
    );
  return result;
}

// Scan inwards once. A trailing /,+$/ can rescan a long run of interior commas.
export function trimRuleCommas(line: string) {
  let start = 0,
    end = line.length;
  while (line[start] === ',') start++;
  while (end > start && line[end - 1] === ',') end--;
  return line.slice(start, end).trim();
}

export const listEntries = (value = '') =>
  value
    .split(/\r?\n/)
    .map((item) => item.trim())
    .filter(Boolean);
/** Comments are whole lines, so regexp anchors and literal # characters stay intact. */
export function routingListEntries(value = '', key: string) {
  if (!['domain', 'ip', 'sourceIP', 'localIP'].includes(key)) return listEntries(value);
  return value
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith('#'))
    .map((line) => {
      const entry = trimRuleCommas(line);
      if (key === 'domain' && /^(regexp|keyword)\s*:/.test(entry))
        return entry.replace(/^(regexp|keyword)\s*:\s*/, '$1:');
      return entry.replace(/\s+/g, '');
    })
    .filter(Boolean);
}

export const routingConditionFields = [
  {
    key: 'domain',
    label: 'Destination domains',
    hint: 'One per line: domain:example.net, full:example.net, keyword:example, regexp:…, geosite:…',
    list: true,
  },
  {
    key: 'ip',
    label: 'Destination IPs',
    hint: 'One per line: IP, CIDR, geoip:private, geoip:…, or !CIDR',
    list: true,
  },
  { key: 'port', label: 'Destination ports', hint: '443,80,1000-2000' },
  { key: 'network', label: 'Network', hint: 'TCP, UDP, or both' },
  {
    key: 'protocol',
    label: 'Detected protocols',
    hint: 'One per line: http, tls, quic, bittorrent. Requires traffic inspection.',
    list: true,
  },
  {
    key: 'sourceIP',
    label: 'Source IPs',
    hint: 'One IP, CIDR or GeoIP entry per line',
    list: true,
  },
  { key: 'sourcePort', label: 'Source ports', hint: '53,1000-2000' },
  { key: 'inboundTag', label: 'Source tags', hint: 'One tag per line', list: true },
  { key: 'user', label: 'User emails', hint: 'One account email per line', list: true },
  {
    key: 'process',
    label: 'Process names',
    hint: 'Executable names, absolute paths or folders. Child processes, Windows apps and services use TUN.',
    list: true,
  },
  { key: 'localIP', label: 'Local inbound IPs', hint: 'One IP or CIDR per line', list: true },
  { key: 'localPort', label: 'Local inbound ports', hint: '10808,10809' },
  { key: 'vlessRoute', label: 'VLESS route values', hint: 'Numeric values or ranges, 0–65535' },
  {
    key: 'localOS',
    label: 'Local operating systems',
    hint: 'One value per line. Requires core metadata.',
    list: true,
  },
  {
    key: 'attrs',
    label: 'HTTP attributes',
    hint: 'JSON object, e.g. {":method":"GET"}. Requires HTTP sniffing.',
  },
];

export function routingRuleFields(rule: {
  matchAll: boolean;
  conditions: Record<string, string>;
}): Record<string, unknown> {
  if (rule.matchAll) return { network: 'tcp,udp' };
  const fields: Record<string, unknown> = {};
  for (const field of routingConditionFields) {
    const value = ownValue(rule.conditions, field.key)?.trim();
    if (!value) continue;
    if (field.list) {
      const entries = routingListEntries(value, field.key);
      if (entries.length) fields[field.key] = entries;
    } else fields[field.key] = field.key === 'attrs' ? parseJson(value) : value;
  }
  return fields;
}
