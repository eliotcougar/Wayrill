import { describe, expect, it } from 'vitest';
import fixture from './fixtures/v2rayN-lab-routing.json';
import { parseTrafficRules, importTrafficRules } from './trafficRuleImport';
import { newPresetOutput } from './routingPresets';
import { routingRuleVariants, readRuleTable, tableSettings } from './rules';

const table = {
  outputs: [
    { id: 'proxy', name: 'Proxy' },
    { id: 'direct', name: 'Direct' },
    { id: 'block', name: 'Block' },
  ],
  rules: [
    {
      id: 'old',
      name: 'Old rule',
      enabled: true,
      matchAll: false,
      output: 'proxy',
      conditions: { domain: 'old.example' },
    },
  ],
  defaultOutput: 'proxy',
};
const bindings = {
  'outbound:proxy': 'proxy',
  'outbound:direct': 'direct',
  'outbound:block': 'block',
};
const parse = (value: unknown) => parseTrafficRules(JSON.stringify(value));
describe('v2rayN traffic import', () => {
  it('keeps a new output valid when the imported tag collides at the name limit', () => {
    const tag = 'x'.repeat(61) + '🚀!';
    const existing = { ...table, outputs: [...table.outputs, { id: 'old-port', name: tag }] };
    const source = parse([{ domain: ['example.org'], outboundTag: tag }]);
    const result = importTrafficRules(
      existing,
      source,
      { [source.roles[0].id]: newPresetOutput },
      'append',
    );
    const saved = readRuleTable(tableSettings(result));
    expect(saved.outputs.at(-1)?.name).toBe('x'.repeat(61) + ' 2');
    expect(saved.rules.at(-1)?.output).toBe(saved.outputs.at(-1)?.id);
  });
  it('preserves the supplied lab rules in order and moves their final catch-all to the default', () => {
    const imported = parse(fixture),
      original = structuredClone(table),
      next = importTrafficRules(table, imported, bindings, 'replace');
    expect(imported.sourceRules).toBe(12);
    expect(next.rules).toHaveLength(11);
    expect(next.defaultOutput).toBe('direct');
    expect(next.outputs).toEqual(table.outputs);
    expect(table).toEqual(original);
    for (const [index, raw] of fixture.slice(0, -1).entries()) {
      const { outboundTag, ...fields } = raw;
      const match = Object.fromEntries(Object.entries(fields).filter(([key]) => key !== 'type'));
      expect(routingRuleVariants(next.rules[index])).toEqual([match]);
      expect(next.rules[index].output).toBe(outboundTag);
    }
    expect(readRuleTable(tableSettings(next))).toEqual(next);
  });
  it('distinguishes v2rayN OR from native Xray AND', () => {
    const rule = { domain: ['a.example'], ip: ['192.0.2.1'], port: '443', outboundTag: 'proxy' };
    const legacy = importTrafficRules(table, parse([rule]), bindings, 'replace').rules[0];
    const native = importTrafficRules(
      table,
      parse({ routing: { domainStrategy: 'AsIs', rules: [rule] } }),
      bindings,
      'replace',
    ).rules[0];
    expect(routingRuleVariants(legacy)).toEqual([
      { domain: ['a.example'], port: '443' },
      { ip: ['192.0.2.1'], port: '443' },
    ]);
    expect(routingRuleVariants(native)).toEqual([
      { domain: ['a.example'], ip: ['192.0.2.1'], port: '443' },
    ]);
  });
  it('uses the profile version and maps FinalOutboundTag only when replacing the filter', () => {
    const rows = [
      {
        Domain: ['full:example.test'],
        Ip: ['192.0.2.0/24'],
        Process: ['app.exe'],
        Port: '443',
        OutboundTag: 'direct',
      },
    ];
    const modern = parse({
      RuleVersion: 1,
      RuleSet: JSON.stringify(rows),
      FinalOutboundTag: 'block',
      DomainStrategy: 'IPIfNonMatch',
    });
    const legacy = parse({ ruleVersion: 0, ruleSet: rows, finalOutboundTag: 'block' });
    const next = importTrafficRules(table, modern, bindings, 'replace');
    expect(modern.domainStrategy).toBe('IPIfNonMatch');
    expect(modern.unversioned).toBeUndefined();
    expect(next.defaultOutput).toBe('block');
    expect(routingRuleVariants(next.rules[0])).toEqual([
      {
        domain: ['full:example.test'],
        ip: ['192.0.2.0/24'],
        process: ['app.exe'],
        port: '443',
      },
    ]);
    expect(
      routingRuleVariants(importTrafficRules(table, legacy, bindings, 'replace').rules[0]),
    ).toEqual([
      { domain: ['full:example.test'], port: '443' },
      { ip: ['192.0.2.0/24'], port: '443' },
      { process: ['app.exe'], port: '443' },
    ]);
    expect(
      importTrafficRules(table, modern, { 'outbound:direct': 'direct' }, 'append').defaultOutput,
    ).toBe('proxy');
    expect(parse({ RuleVersion: 1, RuleSet: [], FinalOutboundTag: 'block' }).defaultOutput).toBe(
      'outbound:block',
    );
    expect(parse({ RuleVersion: 1, RuleSet: rows, FinalOutboundTag: '' }).defaultOutput).toBe(
      'outbound:proxy',
    );
    expect(() => parse({ RuleSet: '[]' })).toThrow('RuleSet');
    expect(() => parse({ RuleVersion: 2, RuleSet: rows })).toThrow('RuleVersion');
  });
  it('does not broaden empty or comment-only legacy destination rules', () => {
    const source = parse([
      { domain: ['# ignored'], port: '443', outboundTag: 'direct' },
      { outboundTag: 'proxy' },
    ]);
    expect(source.rules.every((r) => !r.enabled)).toBe(true);
    expect(source.defaultOutput).toBeUndefined();
  });
  it('accepts BOM and comments with duplicate-key protection', () => {
    expect(
      parseTrafficRules('\ufeff[ /* comment */ {"domain":["a.example"], "outboundTag":"proxy"}]')
        .rules,
    ).toHaveLength(1);
    expect(() => parseTrafficRules('[{"outboundTag":"direct","outboundTag":"proxy"}]')).toThrow(
      'Duplicate',
    );
  });
  it('refuses capacity overflow or missing output bindings without mutation', () => {
    const source = parse(fixture),
      original = structuredClone(table);
    expect(() => importTrafficRules(table, source, {}, 'replace')).toThrow('Choose an output');
    expect(() =>
      parse(Array.from({ length: 129 }, () => ({ domain: ['a.example'], outboundTag: 'proxy' }))),
    ).toThrow('128');
    expect(() =>
      importTrafficRules(
        {
          ...table,
          rules: Array.from({ length: 128 }, (_, i) => ({ ...table.rules[0], id: `r-${i}` })),
        },
        source,
        bindings,
        'append',
      ),
    ).toThrow('128');
    expect(table).toEqual(original);
  });
});
