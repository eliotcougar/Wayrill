import { AvoidLib } from 'libavoid-js';

let loading: Promise<void> | undefined;

export function initializeEdgeRouter(): Promise<void> {
  return (loading ??= AvoidLib.load().catch((error: unknown) => {
    loading = undefined;
    throw error;
  }));
}
