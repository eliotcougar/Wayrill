import { settingText } from '@wayrill/core/settings';
import { parseApplicationSelectors, type ApplicationSelector } from '@wayrill/core/applications';
import type { RuleNodeData } from './types';
import { parseJson } from './xrayJson';

export const priorityClasses = ['high', 'background'] as const;
type Class = (typeof priorityClasses)[number];
type Ports = [number, number][];
type Settings = RuleNodeData['settings'];
export type TrafficPriority = Partial<Record<Class, { predicate?: number; ports: Ports }>> & {
  sharing?: Class;
  uploadBytesPerSecond?: number;
  downloadBytesPerSecond?: number;
};

export const bandwidthFields = [
  { key: 'uploadLimitMbps', label: 'Upload', rate: 'uploadBytesPerSecond' },
  { key: 'downloadLimitMbps', label: 'Download', rate: 'downloadBytesPerSecond' },
] as const;

export function bandwidthLimits(...adapters: (Settings | undefined)[]): TrafficPriority {
  const limits: TrafficPriority = {};
  for (const { key, label, rate } of bandwidthFields) {
    for (const settings of adapters) {
      if (!settings) continue;
      const text = settingText(settings, key).trim().replace(',', '.');
      if (!text) continue;
      const mbps = Number(text);
      if (!/^(?:\d+|\d*\.\d{1,3})$/.test(text) || mbps < 0.1 || mbps > 100000)
        throw new Error(
          label + ' limit must be 0.1 to 100000 Mbit/s with up to three decimal places, or blank.',
        );
      limits[rate] = Math.min(limits[rate] ?? Infinity, Math.round(mbps * 125000));
    }
  }
  return limits;
}

export function priorityApps(settings: Settings, level: Class) {
  const raw = settings[level + 'PriorityApps'];
  return raw ? parseApplicationSelectors(parseJson(String(raw))) : [];
}

function priorityPorts(text: string): Ports {
  if (!text.trim()) return [];
  const ranges = text.split(',');
  if (ranges.length > 64) throw new Error('Use up to 64 destination ports or ranges per priority.');
  return ranges.map((range) => {
    const match = /^(\d{1,5})(?:\s*-\s*(\d{1,5}))?$/.exec(range.trim());
    const start = Number(match?.[1]),
      end = Number(match?.[2] ?? start);
    if (!match || start < 1 || start > end || end > 65535)
      throw new Error('Use destination ports from 1 to 65535, for example 443, 5000-5010.');
    return [start, end];
  });
}

export function trafficPriority(
  host: Settings | undefined,
  shared: Settings | undefined,
  index: (rows: ApplicationSelector[]) => number,
): TrafficPriority | undefined {
  const result = bandwidthLimits(host, shared);
  if (host) {
    for (const level of priorityClasses) {
      const apps = priorityApps(host, level).filter((row) => row.enabled);
      const ports = priorityPorts(settingText(host, level + 'PriorityPorts'));
      if (apps.length || ports.length)
        result[level] = apps.length ? { ports, predicate: index(apps) } : { ports };
    }
    if (
      result.high?.ports.some(([a, b]) =>
        result.background?.ports.some(([c, d]) => a <= d && b >= c),
      )
    )
      throw new Error('A destination port cannot have both high and background priority.');
  }
  const sharing = shared?.trafficPriority;
  if (sharing === 'high' || sharing === 'background') result.sharing = sharing;
  return Object.keys(result).length ? result : undefined;
}
