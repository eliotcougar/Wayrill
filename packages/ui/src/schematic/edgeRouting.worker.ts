/// <reference lib="webworker" />
import { initializeEdgeRouter } from './libavoid';
import { EdgePathRouter } from './edgePaths';
import type { RoutingGeometry } from './edgeRoutingClient';

const router = new EdgePathRouter();

self.onmessage = async (event: MessageEvent<RoutingGeometry & { id: number }>) => {
  const { id, edges, nodes } = event.data;
  try {
    await initializeEdgeRouter();
    self.postMessage({ id, paths: [...router.route(edges, nodes)] });
  } catch {
    router.dispose();
    self.postMessage({ id, error: 'Connection layout failed. Move overlapping nodes or retry.' });
  }
};
