import { expect, it } from 'vitest';
import { makeNode } from './catalog';
import { factoryDefaults, resolveNodeData } from './defaults';
import { xrayOutboundConfig } from './xrayCompiler';
import { makeNode as remoteNode } from '../../aquifer/src/graph/catalog';
import {
  factoryDefaults as remoteDefaults,
  resolveNodeData as resolveRemote,
} from '../../aquifer/src/graph/defaults';
import { xrayOutboundConfig as remoteConfig } from '../../aquifer/src/graph/xrayCompiler';

it('keeps the two Mux compilers aligned without replacing explicit or inherited settings', () => {
  const a = makeNode('vless-outbound', { x: 0, y: 0 }).data;
  const b = remoteNode('vless-outbound', { x: 0, y: 0 }).data;
  const compile = () => [xrayOutboundConfig(a).mux, remoteConfig(b).mux];
  expect(compile()).toEqual([undefined, undefined]);
  for (const node of [a, b]) node.settings.muxEnabled = true;
  for (const mux of compile())
    expect(mux).toEqual({
      enabled: true,
      concurrency: 128,
      xudpConcurrency: 16,
      xudpProxyUDP443: 'reject',
    });
  for (const concurrency of [-1, 8, 128]) {
    for (const node of [a, b])
      Object.assign(node.settings, {
        muxConcurrency: concurrency,
        flow: concurrency === -1 ? 'xtls-rprx-vision' : '',
      });
    for (const mux of compile()) expect(mux).toMatchObject({ concurrency });
  }
  const local = factoryDefaults(),
    remote = remoteDefaults();
  const inherited = () => [
    xrayOutboundConfig(resolveNodeData({ ...a, overrides: ['muxEnabled'] }, local)).mux,
    remoteConfig(resolveRemote({ ...b, overrides: ['muxEnabled'] }, remote)).mux,
  ];
  for (const defaults of [local, remote]) defaults.settings.muxConcurrency = 8;
  for (const mux of inherited()) expect(mux).toMatchObject({ concurrency: 8 });
  for (const defaults of [local, remote]) delete defaults.settings.muxConcurrency;
  for (const mux of inherited()) expect(mux).not.toHaveProperty('concurrency');
});
