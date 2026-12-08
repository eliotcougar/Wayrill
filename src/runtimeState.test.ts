import { expect, it } from 'vitest';
import { matchesApplied, matchesCapture } from './runtimeState';
it('compares effective JSON independently of service log normalization and object key order', () => {
  const a = {
    log: { loglevel: 'warning', dnsLog: false, maskAddress: 'full' },
    outbounds: [{ tag: 'direct', protocol: 'freedom' }],
  };
  const b = {
    outbounds: [{ protocol: 'freedom', tag: 'direct' }],
    log: { error: '', access: 'none', maskAddress: 'full', loglevel: 'warning' },
  };
  expect(matchesApplied(a, b)).toBe(true);
});
it('compares TUN attribution plans independently of key order and detects identity changes', () => {
  const a = {
    version: 2,
    inputs: [{ source: 'tun', tag: 'host', masks: ['0'] }],
  };
  expect(
    matchesCapture(a, {
      inputs: [{ masks: ['0'], tag: 'host', source: 'tun' }],
      version: 2,
    }),
  ).toBe(true);
  expect(matchesCapture(a, { ...a, inputs: [{ ...a.inputs[0], ambiguousMask: '1' }] })).toBe(false);
  expect(matchesCapture(undefined, null)).toBe(true);
});
it('detects credential and rule-order edits and distinguishes a missing applied configuration', () => {
  const a = {
    routing: { rules: [{ port: 80 }, { port: 443 }] },
    outbounds: [{ settings: { id: 'first' } }],
  };
  expect(matchesApplied(a, { ...a, outbounds: [{ settings: { id: 'second' } }] })).toBe(false);
  expect(matchesApplied(a, { ...a, routing: { rules: [{ port: 443 }, { port: 80 }] } })).toBe(
    false,
  );
  expect(matchesApplied(a, null)).toBe(false);
});
it('ignores saved resolver telemetry in generated graphs and still detects DNS changes', () => {
  const first = { address: '192.0.2.1', domains: ['domain:private.example'] };
  const last = { address: '192.0.2.1' };
  const draft = { dns: { tag: 'wdg-global', servers: [first, last] } };
  const previous = {
    dns: {
      ...draft.dns,
      servers: [
        { ...first, id: 'wra-AAAAAAAAAAAAAAAAAAAAAA' },
        { ...last, id: 'wra-BBBBBBBBBBBBBBBBBBBBBB' },
      ],
    },
  };
  expect(matchesApplied(draft, previous, true)).toBe(true);
  expect(matchesApplied(draft, previous)).toBe(false);
  expect(
    matchesApplied(
      draft,
      { dns: { ...previous.dns, servers: [...previous.dns.servers].reverse() } },
      true,
    ),
  ).toBe(false);
});
