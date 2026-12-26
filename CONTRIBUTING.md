# Contributing to Wayrill

Start with the [build guide](docs/development/building.md) and choose the
[checks](docs/development/testing.md) that exercise your change. For a bug,
include a minimal synthetic reproduction. Describe what changed, which checks
ran and what remains unverified. Keep diagnostics private until sanitized.
Report vulnerabilities through [Security](SECURITY.md).

Submit a pull request against the current default branch. The owner may push
directly after local verification. Use the checked path for PRs, including
dependency updates. The [repository rules](.github/rulesets) take effect only
when applied in GitHub. Keep required check names aligned when changing workflows.

For [networking](docs/development/architecture.md), protect the working connection.
Use a disposable machine for installation and traffic tests. For frontend work,
see [visual review](docs/development/styling.md). For core changes, see
[Xray integration](docs/development/xray-integration.md). Before publishing,
follow the [release checklist](docs/development/releasing.md).
