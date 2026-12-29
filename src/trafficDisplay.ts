import { useSyncExternalStore } from 'react';
import { jsonRecord, parseJson } from './graph/xrayJson';
export type RateUnit = 'bits' | 'bytes' | 'binary';
export type AmountUnit = 'bytes' | 'binary';
export type GlowMode = 'connections' | 'throughput' | 'combined';
export const validGlowMode = (value: unknown): value is GlowMode =>
  value === 'connections' || value === 'throughput' || value === 'combined';
export type GraphStyle = 'bars' | 'sawtooth' | 'smooth';
interface TrafficDisplay {
  rate: RateUnit;
  amount: AmountUnit;
  graphStyle: GraphStyle;
  glowMode: GlowMode;
}
// Keep the original key so existing unit preferences and backups still work.
export const TRAFFIC_DISPLAY_KEY = 'wayrill.traffic.units';
const defaults: TrafficDisplay = {
  rate: 'binary',
  amount: 'binary',
  graphStyle: 'bars',
  glowMode: 'combined',
};
const validRate = (v: unknown): v is RateUnit =>
  typeof v === 'string' && ['bits', 'bytes', 'binary'].includes(v);
const validAmount = (v: unknown): v is AmountUnit =>
  typeof v === 'string' && ['bytes', 'binary'].includes(v);
const validStyle = (v: unknown): v is GraphStyle =>
  v === 'bars' || v === 'sawtooth' || v === 'smooth';

export function validTrafficDisplay(value: Record<string, unknown>) {
  return (
    validRate(value.rate) &&
    validAmount(value.amount) &&
    (value.glowMode === undefined || validGlowMode(value.glowMode)) &&
    (value.graphStyle === undefined || validStyle(value.graphStyle))
  );
}

function displayWith(value: Record<string, unknown>, fallback: TrafficDisplay): TrafficDisplay {
  return {
    rate: validRate(value.rate) ? value.rate : fallback.rate,
    amount: validAmount(value.amount) ? value.amount : fallback.amount,
    glowMode: validGlowMode(value.glowMode) ? value.glowMode : fallback.glowMode,
    graphStyle: validStyle(value.graphStyle) ? value.graphStyle : fallback.graphStyle,
  };
}

export function createTrafficDisplayController(target: Window) {
  const parse = (text: string | null): TrafficDisplay => {
    try {
      const parsed: unknown = parseJson(text ?? '{}');
      return jsonRecord(parsed) ? displayWith(parsed, defaults) : defaults;
    } catch {
      return defaults;
    }
  };
  let display = defaults,
    error = '';
  try {
    display = parse(target.localStorage.getItem(TRAFFIC_DISPLAY_KEY));
  } catch {
    error = 'Saved traffic display settings could not be read.';
  }
  let snapshot = { ...display, error };
  const listeners = new Set<() => void>();
  const publish = () => {
    snapshot = { ...display, error };
    listeners.forEach((f) => f());
  };
  const stored = (e: StorageEvent) => {
    if (e.key !== null && e.key !== TRAFFIC_DISPLAY_KEY) return;
    display = parse(e.key === null ? null : e.newValue);
    error = '';
    publish();
  };
  target.addEventListener('storage', stored);
  return {
    getSnapshot: () => snapshot,
    subscribe: (f: () => void) => {
      listeners.add(f);
      return () => {
        listeners.delete(f);
      };
    },
    set: (next: Partial<TrafficDisplay>) => {
      display = displayWith(next, display);
      try {
        target.localStorage.setItem(TRAFFIC_DISPLAY_KEY, JSON.stringify(display));
        error = '';
      } catch {
        error = 'Traffic display settings changed for this session, but could not be saved.';
      }
      publish();
    },
    dispose: () => {
      target.removeEventListener('storage', stored);
      listeners.clear();
    },
  };
}
let controller: ReturnType<typeof createTrafficDisplayController> | undefined;
export function useTrafficDisplay() {
  controller ??= createTrafficDisplayController(window);
  const snapshot = useSyncExternalStore(controller.subscribe, controller.getSnapshot);
  return { ...snapshot, set: controller.set };
}
export function rateScale(value: number, unit: RateUnit) {
  const base = unit === 'binary' ? 1024 : 1000;
  const labels =
    unit === 'binary'
      ? ['KiB/s', 'MiB/s', 'GiB/s', 'TiB/s', 'PiB/s', 'EiB/s', 'ZiB/s', 'YiB/s']
      : unit === 'bits'
        ? ['kbit/s', 'Mbit/s', 'Gbit/s', 'Tbit/s', 'Pbit/s', 'Ebit/s', 'Zbit/s', 'Ybit/s']
        : ['kB/s', 'MB/s', 'GB/s', 'TB/s', 'PB/s', 'EB/s', 'ZB/s', 'YB/s'];
  let divisor = base / (unit === 'bits' ? 8 : 1),
    index = 0;
  while (value >= divisor * base && index < labels.length - 1) {
    divisor *= base;
    index++;
  }
  return { divisor, unit: labels[index] };
}

export function unitDecimals(value: number): number {
  return value > 0 && value < 0.1 ? Math.min(6, Math.max(3, 1 - Math.floor(Math.log10(value)))) : 1;
}
