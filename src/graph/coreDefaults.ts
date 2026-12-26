import {
  coreDefaultHint,
  defaultField,
  formatDefault,
  type DefaultHint,
} from '@wayrill/core/coreDefaults';
import type { GlobalDefaults } from './types';
export {
  coreDefaultHint,
  coreDefaultValue,
  embeddedCoreDefaults,
  formatDefault,
  valueAt,
  type DefaultHint,
} from '@wayrill/core/coreDefaults';

export const defaultSourceLabel = (hint: DefaultHint) =>
  hint.source === 'global'
    ? 'App default'
    : hint.source === 'native'
      ? 'Native value'
      : 'Xray default';
export function configuredDefaultHint(
  key: string,
  value: unknown,
  context: Parameters<typeof coreDefaultHint>[1] = {},
): string {
  if (
    value === 0 &&
    [
      'udpListenerReceiveKiB',
      'udpListenerSendKiB',
      'udpReceiveBufferKiB',
      'udpSendBufferKiB',
    ].includes(key)
  )
    return '0 → Windows default';
  const zeroSentinels = [
    'tcpKeepAliveIdle',
    'tcpKeepAliveInterval',
    'grpcIdleTimeout',
    'grpcHealthTimeout',
    'grpcInitialWindow',
    'hysteriaUdpTimeout',
  ];
  return value === 0 && zeroSentinels.includes(key)
    ? `0 → ${coreDefaultHint(coreDefaultField(key), context).text}`
    : formatDefault(value);
}
export const coreDefaultField = (key: string) =>
  defaultField(key) ??
  ([
    'udpListenerReceiveKiB',
    'udpListenerSendKiB',
    'udpReceiveBufferKiB',
    'udpSendBufferKiB',
  ].includes(key)
    ? 'Windows.socketBuffer'
    : undefined);

export function globalDefaultHint(
  key: string,
  defaults?: GlobalDefaults,
  context: Parameters<typeof coreDefaultHint>[1] = {},
): DefaultHint {
  const field = defaultField(key) ?? key,
    base = coreDefaultHint(field, context),
    value = defaults?.settings[key];
  if (value === undefined || value === '') return base;
  // Zero is an explicit app value. Explain the core's zero-sentinel behavior,
  // rather than claiming that an omitted setting literally runs at zero.
  const text = configuredDefaultHint(key, value, context);
  return { text, source: 'global', detail: 'Configured in this workspace’s global defaults.' };
}

export { omitCoreDefaults } from '@wayrill/core/omitCoreDefaults';
