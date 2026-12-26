# Generated Xray tags

Treat an exact reference and a prefix selector differently. Renaming a target
should preserve its exact references. A prefix describes a set, so rewriting
it to follow one member can silently change the other members. An imported
tagless configuration also needs to survive opening and cancelling an editor.

The [tag generator](../../src/graph/tags.ts), [reference walk](../../packages/core/src/outboundReferences.ts)
and [edit tests](../../src/graph/editing.test.ts) cover different parts of this
contract. When changing the encoding, include older applied profiles, telemetry
and Stash copies in the review. A display label is never a durable identifier.
