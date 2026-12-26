# Graph connections

Visual geometry must never determine routing. Hiding an impossible path and
reporting the collision is safer than drawing a plausible connection through
a node. Crossing strokes imply no junction. A shared approach is meaningful
only if both links finish at the same input.

For a geometry change, exercise an unconnected obstacle, a crowded common
target and a dragged node while the worker is behind. Release and immediately
move it again. Look for stale paths, false junctions and labels that jump on
selection. Repeat with both editors' production builds to exercise worker
and WASM loading.

See [shared geometry](../../packages/ui/src/schematic),
[worker recovery](../../src/graph/edgeRoutingClient.test.ts) and
[drag previews](../../src/graph/edgeRoutePreview.test.ts).
