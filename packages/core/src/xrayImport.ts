import { settingValue, type SettingValue } from './settings';
import { boundedText } from './text';
import { nativeValue as field } from './nativeProperties';
import { type NativeProjection, type XrayGraphMetadata } from './nativeProjection';
import { type Profile, type ProfileKind } from './profileImport';
import { isProtocolKind, type ProtocolKind, type ProtocolSpec } from './protocolCatalog';
import { hydrateProtocolCommon } from './protocolSettings';
import { Destinations, lines, type ImportedTable } from './nativeRouting';
import { stringArray, cloneJson, jsonRecord, jsonText, jsonArray } from './xrayJson';

type Raw = Record<string, unknown>;
type Settings = Record<string, SettingValue>;
type Endpoint = ProtocolKind | ProfileKind | 'proxy-inbound' | 'xray-inbound';
type Kind =
  | Endpoint
  | 'xray-options'
  | 'routing-filter'
  | 'observatory'
  | 'xray-dns'
  | 'xray-dns-servers'
  | 'fakedns';
interface Card {
  id: string;
  data: {
    kind: string;
    label: string;
    settings: Settings;
    overrides?: string[];
    native?: NativeProjection;
  };
}
type Position = { x: number; y: number };
interface Editor<N extends Card> {
  makeNode: (kind: Kind, position: Position, id: string) => N;
  overrideKeys: (kind: Endpoint) => string[];
  outputPorts: (node: N) => string[];
  specForProtocol: (value: unknown, direction: 'inbound' | 'outbound') => ProtocolSpec | undefined;
  nativeConfig: (data: N['data']) => Raw;
  protocolPreview: (data: N['data']) => Raw;
  importProxyInbound: (raw: Raw) => Settings;
  projectProxyInbound: (data: N['data']) => Raw;
  xrayOutbound: (raw: Raw) => Profile;
  outboundBundle: (data: N['data']) => Raw[];
  strategies: readonly string[];
  emptyPolicySources: () => { fallback?: { type: 'node'; nodeId: string } | { type: 'profile' } };
  projectBalancer: (data: N['data'], selectors: string[], fallback?: string) => Raw;
  projectObserver: (data: N['data'], subjects: string[]) => Raw;
  tableSettings: (table: ImportedTable) => Settings;
  isFakeDnsAddress: (address: unknown) => boolean;
  internalDestinations: (
    api: unknown,
    inputs: unknown[],
  ) => (tag: string, index: number) => N | undefined;
}

const rest = (o: Record<string, unknown>, keys: string[]) =>
  Object.fromEntries(
    Object.entries(o).filter(([k]) => !keys.some((key) => key.toLowerCase() === k.toLowerCase())),
  );

const text = (v: unknown) => (v === undefined ? '' : jsonText(v));
const extra = (v: Record<string, unknown>) => (Object.keys(v).length ? JSON.stringify(v) : '');
const list = (o: Record<string, unknown>, key: string, max: number) => {
  const value = o[key];
  if (value === undefined) return [];
  if (!jsonArray(value) || value.length > max)
    throw new Error(`Use at most ${max} ${key} entries.`);
  return value;
};
function attach(node: Card, original: Raw, projection: Raw) {
  node.data.native = {
    version: 1,
    original: cloneJson(original),
    projection: cloneJson(projection),
  };
}

function rawNode<N extends Card>(
  editor: Editor<N>,
  kind: 'xray-inbound' | 'xray-outbound',
  original: Raw,
  position: Position,
  id: string,
): N {
  const node = editor.makeNode(kind, position, id);
  node.data.settings = {
    tag: text(field(original, 'tag')),
    json: JSON.stringify(rest(original, ['tag']), null, 2),
  };
  node.data.label = boundedText(
    text(field(original, 'tag')) ||
      `${text(original.protocol) || 'Xray'} ${kind === 'xray-inbound' ? 'inbound' : 'outbound'}`,
    128,
  );
  attach(node, original, editor.nativeConfig(node.data));
  return node;
}
function protocolNode<N extends Card>(
  editor: Editor<N>,
  raw: Raw,
  direction: 'inbound' | 'outbound',
  position: Position,
  id: string,
): N | undefined {
  const spec = editor.specForProtocol(field(raw, 'protocol'), direction);
  if (!spec || !isProtocolKind(spec.kind)) return undefined;
  const node = editor.makeNode(spec.kind, position, id);
  node.data.settings = hydrateProtocolCommon(raw, node.data.settings, direction);
  node.data.settings.tag = text(field(raw, 'tag'));
  node.data.settings.json = JSON.stringify(rest(raw, ['tag']), null, 2);
  node.data.overrides = editor.overrideKeys(spec.kind);
  node.data.settings.commonBaseline = JSON.stringify(
    Object.fromEntries(node.data.overrides.map((k) => [k, node.data.settings[k]])),
  );
  node.data.label = boundedText(node.data.settings.tag || `${spec.title} ${direction}`, 128);
  attach(node, raw, editor.protocolPreview(node.data));
  node.data.native!.overrideKeys = [...node.data.overrides];
  return node;
}

type Limits = { maxOutbounds: number; maxRoutingRules: number };
const sectionsOnCanvas = [
  'inbounds',
  'outbounds',
  'routing',
  'dns',
  'observatory',
  'burstObservatory',
];
function sections(value: Raw, limits: Limits) {
  // Native root spelling is unambiguous. Reject section aliases rather than
  // accidentally splitting two spellings between nodes and preserved options.
  for (const key of sectionsOnCanvas) {
    const aliases = Object.keys(value).filter((k) => k.toLowerCase() === key.toLowerCase());
    if (aliases.length > 1 || (aliases.length === 1 && aliases[0] !== key))
      throw new Error(`Use the canonical root section name ${key}.`);
  }
  if (value.observatory !== undefined && value.burstObservatory !== undefined)
    throw new Error('Use one Xray observation provider.');
  const routing = value.routing === undefined ? {} : value.routing;
  if (!jsonRecord(routing)) throw new Error('routing must be an object.');
  const inputs = list(value, 'inbounds', 16),
    outputs = list(value, 'outbounds', limits.maxOutbounds),
    balancers = list(routing, 'balancers', 64),
    rules = list(routing, 'rules', limits.maxRoutingRules);

  const root = rest(value, sectionsOnCanvas);
  delete root.fakedns;
  if (value.routing !== undefined) root.routing = rest(routing, ['rules', 'balancers']);

  return { inputs, outputs, balancers, rules, routing, root };
}
function inboundNode<N extends Card>(editor: Editor<N>, raw: Raw, i: number): N {
  const position = { x: 20, y: i * 240 },
    id = `native-in-${i}`;
  const protocol = protocolNode(editor, raw, 'inbound', position, id);
  if (protocol) return protocol;
  try {
    const settings = editor.importProxyInbound(raw);
    const node = editor.makeNode('proxy-inbound', position, id);
    node.data.settings = settings;
    node.data.overrides = editor.overrideKeys('proxy-inbound');
    node.data.label = boundedText(text(raw.tag), 128);
    // Preserve the source users/accounts alias when it is changed later.
    node.data.native = {
      version: 1,
      original: cloneJson(raw),
      projection: {},
      overrideKeys: [...node.data.overrides],
    };
    node.data.native.projection = editor.projectProxyInbound(node.data);
    return node;
  } catch {
    return rawNode(editor, 'xray-inbound', raw, position, id);
  }
}

function outboundNode<N extends Card>(
  editor: Editor<N>,
  raw: Raw,
  position: Position,
  i: number,
): N {
  const id = `native-out-${i}`;
  const protocol = protocolNode(editor, raw, 'outbound', position, id);
  if (protocol) return protocol;
  // Keep legacy shapes and aliases in native JSON. A profile conversion
  // could otherwise silently replace fields that have no editor equivalent.
  if (
    typeof raw.tag !== 'string' ||
    !raw.tag ||
    (jsonRecord(raw.settings) &&
      ((raw.protocol === 'socks' && raw.settings.servers !== undefined) ||
        raw.settings.vnext !== undefined)) ||
    (jsonRecord(raw.streamSettings) &&
      ['tcp', 'splithttp'].includes(String(raw.streamSettings.network)))
  )
    return rawNode(editor, 'xray-outbound', raw, position, id);
  try {
    const profile = editor.xrayOutbound(raw);
    const node = editor.makeNode(profile.kind, position, id);
    node.data.settings = { ...node.data.settings, ...profile.settings, tag: text(raw.tag) };
    node.data.overrides = editor.overrideKeys(profile.kind);
    node.data.label = boundedText(
      text(raw.tag) || `${jsonText(raw.protocol)} outbound ${i + 1}`,
      128,
    );
    const bundle = editor.outboundBundle(node.data);
    if (bundle.length !== 1)
      throw new Error('Native fragment destinations are preserved independently.');
    const projection = { ...bundle[0] };
    if (!node.data.settings.tag) delete projection.tag;
    attach(node, raw, projection);
    node.data.native!.overrideKeys = [...node.data.overrides];
    return node;
  } catch {
    return rawNode(editor, 'xray-outbound', raw, position, id);
  }
}
function observerNode<N extends Card>(editor: Editor<N>, value: Raw) {
  const observerKey = value.burstObservatory !== undefined ? 'burstObservatory' : 'observatory';
  if (value[observerKey] === undefined) return;
  const raw = value[observerKey];
  if (!jsonRecord(raw)) throw new Error('Observation settings must be an object.');
  const subjects = field(raw, 'subjectSelector');
  if (
    subjects !== undefined &&
    (!jsonArray(subjects) ||
      subjects.some((p) => typeof p !== 'string' || p.trim() !== p || /[\r\n]/.test(p)))
  )
    throw new Error(
      'Observation prefixes must be single-line tags without surrounding whitespace.',
    );
  const observer = editor.makeNode('observatory', { x: 710, y: -270 }, 'native-observatory');
  const s = observer.data.settings;
  s.mode = observerKey === 'burstObservatory' ? 'burst' : 'standard';
  s.subjects = jsonArray(subjects) && subjects.includes('') ? 'all' : 'prefixes';
  s.selectorPrefixes = lines(field(raw, 'subjectSelector'));
  for (const key of ['probeURL', 'probeInterval', 'enableConcurrency'])
    if (field(raw, key) !== undefined) s[key] = settingValue(field(raw, key), key);
  const ping = field(raw, 'pingConfig');
  if (jsonRecord(ping)) {
    for (const key of [
      'destination',
      'connectivity',
      'interval',
      'sampling',
      'timeout',
      'httpMethod',
    ])
      if (field(ping, key) !== undefined) s[key] = settingValue(field(ping, key), key);
    s.healthExtra = extra(
      rest(ping, ['destination', 'connectivity', 'interval', 'sampling', 'timeout', 'httpMethod']),
    );
  }
  s.extra = extra(
    rest(raw, ['subjectSelector', 'probeURL', 'probeInterval', 'enableConcurrency', 'pingConfig']),
  );
  attach(observer, raw, editor.projectObserver(observer.data, []));
  return observer;
}
function balancerNode<N extends Card>(
  editor: Editor<N>,
  raw: unknown,
  i: number,
  observe: boolean,
  destinations: Destinations<N>,
) {
  if (
    !jsonRecord(raw) ||
    !stringArray(raw.selector) ||
    raw.selector.some((p) => !p || p.trim() !== p || /[\r\n]/.test(p))
  )
    throw new Error(
      'Balancer selectors must be nonempty single-line tag-prefix arrays without surrounding whitespace.',
    );
  const node = editor.makeNode('policy-group', { x: 720, y: i * 290 }, `native-balancer-${i}`),
    s = node.data.settings;
  const strategy = jsonRecord(raw.strategy) ? raw.strategy : {},
    settings = jsonRecord(strategy.settings) ? strategy.settings : {};
  const type = editor.strategies.find(
    (v) => v.toLowerCase() === jsonText(strategy.type ?? 'random').toLowerCase(),
  );
  if (!type) throw new Error('This balancer strategy has no supported policy-group editor.');
  s.tag = text(raw.tag);
  s.strategy = type;
  s.selection = 'prefixes';
  s.selectorPrefixes = lines(raw.selector);
  const sources = editor.emptyPolicySources();
  s.fallbackEnabled = !!raw.fallbackTag;
  s.observe = observe;
  for (const k of ['expected', 'maxRTT', 'tolerance'])
    if (settings[k] !== undefined)
      s[k] = k === 'tolerance' ? jsonText(settings[k]) : settingValue(settings[k], k);
  if (settings.baselines !== undefined) s.baselines = lines(settings.baselines);
  if (settings.costs !== undefined) s.costs = JSON.stringify(settings.costs);
  s.strategyExtra = extra(
    rest(settings, ['expected', 'maxRTT', 'tolerance', 'baselines', 'costs']),
  );
  s.extra = extra(rest(raw, ['tag', 'selector', 'strategy', 'fallbackTag']));
  node.data.label = boundedText(s.tag || `Policy group ${i + 1}`, 128);

  if (raw.fallbackTag) {
    sources.fallback = { type: 'node', nodeId: destinations.fallback(raw.fallbackTag) };
  }
  s.sources = JSON.stringify(sources);

  attach(
    node,
    raw,
    editor.projectBalancer(
      node.data,
      raw.selector,
      raw.fallbackTag === undefined ? undefined : jsonText(raw.fallbackTag),
    ),
  );
  return node;
}
function appendDns<N extends Card>(
  editor: Editor<N>,
  value: Raw,
  nodes: N[],
  connect: (source: N, port: string, target: N) => void,
  inputCount: number,
  visibleOutbounds: number,
) {
  const { makeNode, isFakeDnsAddress } = editor;
  let dnsNodeId: string | undefined;
  if (value.dns !== undefined) {
    if (!jsonRecord(value.dns)) throw new Error('dns must be an object.');
    const dns = makeNode(
      'xray-dns',
      { x: 20, y: Math.max(500, inputCount * 240 + 140) },
      'native-dns',
    );
    dnsNodeId = dns.id;
    dns.data.settings.json = JSON.stringify(rest(value.dns, ['servers']), null, 2);
    const servers = list(value.dns, 'servers', 128),
      ordered: { id: string; name: string }[] = [];
    for (const [i, server] of servers.entries()) {
      const node = makeNode(
        isFakeDnsAddress(jsonRecord(server) ? field(server, 'address') : server)
          ? 'fakedns'
          : 'xray-dns-servers',
        {
          x: 350 + Math.floor(i / 64) * 400,
          y: Math.max(600, Math.min(visibleOutbounds, 64) * 205) + (i % 64) * 230,
        },
        `native-resolver-${i}`,
      );
      node.data.label = `DNS server ${i + 1}`;
      if (node.data.kind === 'fakedns') {
        node.data.label = `FakeDNS ${i + 1}`;
        node.data.settings = {
          pools: value.fakedns === undefined ? '' : JSON.stringify(value.fakedns),
          servers: JSON.stringify([server]),
        };
      } else node.data.settings.json = JSON.stringify({ servers: [server] }, null, 2);
      nodes.push(node);
      const port = `resolver-${i}`;
      ordered.push({ id: port, name: `Server ${i + 1}` });
      connect(dns, port, node);
    }
    dns.data.settings.outputs = JSON.stringify(ordered);
    nodes.push(dns);
  }
  if (value.fakedns !== undefined && !nodes.some((n) => n.data.kind === 'fakedns')) {
    const pool = makeNode('fakedns', { x: 350, y: 900 }, 'native-fakedns');
    pool.data.settings = { pools: JSON.stringify(value.fakedns), servers: '[]' };
    nodes.push(pool);
  }

  return dnsNodeId;
}

// Each app owns its node catalog, defaults, field validation and final
// save/reload check. Import order and native Xray semantics are shared.
export function importNativeXray<N extends Card>(value: Raw, limits: Limits, editor: Editor<N>) {
  const { makeNode, tableSettings } = editor;
  const nodes: N[] = [];
  const edges: {
    id: string;
    source: string;
    sourceHandle: string;
    target: string;
    targetHandle: string;
  }[] = [];
  const destinations = new Destinations<N>();
  const { inputs, outputs, balancers, rules, routing, root } = sections(value, limits);
  const options = makeNode('xray-options', { x: 20, y: -250 }, 'native-options');
  options.data.settings.json = JSON.stringify(root, null, 2);
  nodes.push(options);

  const filter = makeNode('routing-filter', { x: 350, y: 70 }, 'native-routing');
  filter.data.label = 'Global routing rules';
  nodes.push(filter);
  const inboundOrder: string[] = [],
    outboundOrder: string[] = [],
    balancerOrder: string[] = [];
  const connect = (source: N, port: string, target: N) =>
    edges.push({
      id: crypto.randomUUID(),
      source: source.id,
      sourceHandle: port,
      target: target.id,
      targetHandle: 'in',
    });
  for (const [i, raw] of inputs.entries()) {
    if (!jsonRecord(raw)) throw new Error('Every inbound must be an object.');
    const node = inboundNode(editor, raw, i);
    nodes.push(node);
    inboundOrder.push(node.id);
    for (const port of editor.outputPorts(node)) connect(node, port, filter);
  }
  const outboundPool: { id: string; config: Record<string, unknown> }[] = [];
  const explicitTags = new Set([
    ...rules.flatMap((r) =>
      jsonRecord(r) && typeof r.outboundTag === 'string' ? [r.outboundTag] : [],
    ),
    ...balancers.flatMap((b) =>
      jsonRecord(b) && typeof b.fallbackTag === 'string' ? [b.fallbackTag] : [],
    ),
  ]);
  let visibleOutbounds = 0;
  for (const [i, raw] of outputs.entries()) {
    if (
      outputs.length > 256 &&
      i > 0 &&
      jsonRecord(raw) &&
      !explicitTags.has(String(field(raw, 'tag')))
    ) {
      const id = `native-out-${i}`;
      outboundPool.push({ id, config: cloneJson(raw) });
      outboundOrder.push(id);
      continue;
    }
    if (!jsonRecord(raw)) throw new Error('Every outbound must be an object.');
    // Pooled entries have no canvas card. Layout only materialized candidates,
    // and wrap long columns so every imported position remains reloadable.
    const position = {
      x: 1080 + Math.floor(visibleOutbounds / 64) * 400,
      y: (visibleOutbounds % 64) * 205,
    };
    visibleOutbounds++;
    const node = outboundNode(editor, raw, position, i);
    nodes.push(node);
    outboundOrder.push(node.id);
    destinations.add('outboundTag', node);
  }
  const observer = observerNode(editor, value);
  if (observer) nodes.push(observer);
  for (const [i, raw] of balancers.entries()) {
    const node = balancerNode(editor, raw, i, !!observer, destinations);
    nodes.push(node);
    balancerOrder.push(node.id);
    destinations.add('balancerTag', node);
    if (observer) connect(node, 'observation', observer);
  }
  const internal = editor.internalDestinations(value.api, inputs);
  const { table, connections } = destinations.routing(rules, (tag, index) => {
    const node = internal(tag, index);
    if (node) nodes.push(node);
    return node;
  });
  for (const [port, target] of connections) connect(filter, port, target);
  filter.data.settings = tableSettings(table);
  const dnsNodeId = appendDns(editor, value, nodes, connect, inputs.length, visibleOutbounds);
  const metadata: Omit<XrayGraphMetadata, 'defaultsProjection'> = {
    version: 1,
    optionsNodeId: options.id,
    routingNodeId: filter.id,
    dnsNodeId,
    inboundOrder,
    outboundOrder,
    ...(outboundPool.length ? { outboundPool } : {}),
    balancerOrder,
    inboundsPresent: Object.hasOwn(value, 'inbounds'),
    outboundsPresent: Object.hasOwn(value, 'outbounds'),
    routingPresent: Object.hasOwn(value, 'routing'),
    rulesPresent: Object.hasOwn(routing, 'rules'),
    balancersPresent: Object.hasOwn(routing, 'balancers'),
    dnsServersPresent: jsonRecord(value.dns) && Object.hasOwn(value.dns, 'servers'),
  };

  return { nodes, edges, metadata };
}
