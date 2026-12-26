# Testing

Start with `npm ci` from the [build guide](building.md). The [CI jobs](../../.github/workflows/checks.yml)
run the same entry points.

| Change | Local check |
| --- | --- |
| Main app, Pool or Companion | `npm run check`, `npm test`, `npm run build` |
| Aquifer or shared frontend | `npm run check:all`, `npm run test:all`, `npm run build:all` |
| Documentation or source boundaries | `npm run check:repo` |
| Windows components | `pwsh -NoProfile -File tools/Check-Native.ps1` or add `-Component service`, `desktop`, `pool`, `capture` or `aquifer` |
| Remote jobs | `python -m unittest discover -s aquifer/tests -v` |
| Compiler or core | [Build the service](building.md#core-integration-without-rebuilding-the-desktop), then `npm run test:core`. For Aquifer run `tools/Check-AquiferCore.ps1`. |

## What deserves a regression

Choose an independent observable result. A successful parse can still lose a
credential. A successful rollback can still overwrite an external change.
For shared code, cover the edge case once and exercise each adapter where
it translates the input or commits the result. Keep ordinary tests reproducible
with synthetic data on a clean clone.

## Core integration

`TestRoute` can establish which rule wins, but a selected exit can still be
unreachable. Keep executable-backed cases in the explicit core suite.
For assembled Go regressions without packaging, use the build in
[CodeQL](../../.github/workflows/codeql.yml).

## Testing actual Windows networking

In an isolated guest record the initial routes and service state. Exercise
activation, replacement, interruption, explicit Stop and restoration as relevant.
Send allowed and deliberately blocked traffic to independently observed endpoints.
Check both the expected exit and the physical uplink. Include reboots or upgrades
when persisted state changes. Report simulated, installed and physical-device
evidence separately. For throughput comparisons keep the topology, load, packet
sizes and hardware comparable.
