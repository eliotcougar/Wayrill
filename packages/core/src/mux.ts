import type { SettingDefinition, SettingValue } from './settings';
import store from './xrayCoreDefaults.json';

const network = ['raw', 'ws', 'grpc', 'httpupgrade', 'kcp', 'hysteria', 'xdrive'];
const enabled = { network, muxEnabled: true };
export const muxLimits = { min: -1, max: 32767 };
export const udp443Options = ['reject', 'allow', 'skip'];

// New nodes follow the reviewed TCP baseline. The app recommends a separate
// XUDP pool, whereas omitting xudpConcurrency lets Xray reuse the TCP pool.
export const muxFields: SettingDefinition[] = [
  {
    section: 'mux',
    key: 'muxEnabled',
    label: 'Enable multiplexing',
    type: 'boolean',
    defaultValue: false,
    visibleWhen: { network },
  },
  {
    section: 'mux',
    key: 'muxConcurrency',
    label: 'TCP multiplex concurrency',
    type: 'number',
    defaultValue: store.globals.muxConcurrency.encoded,
    ...muxLimits,
    visibleWhen: enabled,
    help: 'Use -1 to disable TCP mux while retaining XUDP. Vision requires TCP mux disabled.',
  },
  {
    section: 'mux',
    key: 'xudpConcurrency',
    label: 'XUDP concurrency',
    type: 'number',
    defaultValue: 16,
    ...muxLimits,
    visibleWhen: enabled,
  },
  {
    section: 'mux',
    key: 'xudpProxyUDP443',
    label: 'XUDP handling of UDP 443',
    type: 'select',
    defaultValue: store.globals.xudpProxyUDP443.encoded,
    options: udp443Options,
    visibleWhen: enabled,
  },
];

export function muxConfig(settings: Record<string, SettingValue>) {
  if (!settings.muxEnabled || settings.network === 'xhttp') return {};
  return {
    mux: {
      enabled: true,
      concurrency: settings.muxConcurrency,
      xudpConcurrency: settings.xudpConcurrency,
      xudpProxyUDP443: settings.xudpProxyUDP443,
    },
  };
}
