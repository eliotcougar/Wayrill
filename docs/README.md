# Wayrill handbook

Start with a connection you can verify. Once you know which app entered the graph and which route it took, add capture, filters and automation one at a time.

## Set up a PC

| I want to… | Start here |
| --- | --- |
| Use a server link or subscription | [First connection](guide/getting-started.md) |
| Use an invitation someone sent me | [Join a Pool](guide/join-pool.md) |
| Try a working topology | [Examples](guide/examples.md) and [editing graphs](guide/graphs.md) |
| Capture one app, Windows traffic or connected devices | [Proxy and TUN](guide/capture.md) and [Internet Connection Sharing](guide/sharing.md) |
| Upgrade an existing installation | [Updates and migration](guide/upgrades.md) and [backups](guide/backups.md) |

## Decide where traffic goes

- [Stash, subscriptions, groups and chains](guide/stash.md) explains how to switch exits and keep credentials current.
- [Traffic filters](guide/traffic-rules.md) covers rule order, individual apps and child processes.
- [DNS routing](guide/dns.md) explains resolver selection, bootstrap and FakeDNS. [Resources and defaults](guide/resources-defaults.md) covers GeoSite, GeoIP and settings inherited by nodes.
- [Browser Companion](guide/browser-companion.md) shows the decisions associated with a page. [Per-app timezones](guide/timezones.md) also work without Companion.

## Verify and recover

- [Tests, traffic logs and statistics](guide/testing-statistics.md) distinguishes a rule match, a reachable server and a working transfer.
- [Troubleshooting](guide/troubleshooting.md) covers recovery and collecting evidence before restarting.
- [Current limitations](BETA.md) and [Companion privacy](guide/companion-privacy.md) explain where the observations and protection boundaries end.

## Manage other machines

- [Aquifer](guide/aquifer.md) manages Linux Xray servers and reads supported nginx routes. [Private forwarding](guide/private-forwarding.md) connects local services through a relay.
- [Publish a Pool](guide/pool.md) covers layers, users and testing an invitation. **Pool is a preview and is not ready for production use.**

## Reference

[Protocols](reference/protocols.md) · [Default values](reference/defaults-catalog.md) · [Importing Xray JSON](reference/xray-import.md) · [Size limits](reference/limits.md)

## Contribute

For source work, begin with [Contributing](https://github.com/eliotcougar/Wayrill/blob/main/CONTRIBUTING.md),
[Windows builds](development/building.md) and [Architecture](development/architecture.md).
The development references cover [tests](development/testing.md),
[releases](development/releasing.md), [service API](development/service-api.md),
[lifecycle](development/lifecycle.md), [reliability](development/reliability.md),
[graph compilation](development/graph-compiler.md) and
[connection layout](development/edge-routing.md). Frontend appearance follows the
[styling guide](development/styling.md).
Firefox add-on builds, validation and submission follow the
[signing guide](development/firefox-signing.md).

Core contributors should read the [integration guide](development/xray-integration.md),
[customization inventory](development/xray-customizations.md),
[control mechanisms](development/xray-control.md) and
[default maintenance](development/core-defaults.md). Windows-specific internals
are covered by [capture](development/windows-capture.md),
[the worker](development/capture-worker.md) and [encoding](development/windows-encoding.md).

See also [generated tags](development/generated-tags.md) and [timezone integration](development/companion-timezone-prototype.md).

See [Security](https://github.com/eliotcougar/Wayrill/blob/main/SECURITY.md) for private vulnerability reports and
[third-party notices](https://github.com/eliotcougar/Wayrill/blob/main/THIRD_PARTY_NOTICES.md) for component licenses.
