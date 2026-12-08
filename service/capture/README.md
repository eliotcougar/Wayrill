# Windows attribution worker

This separate GPL-3.0-only Rust executable supplies process and Windows NAT
ownership for TUN and performs fixed Windows catalogue, AppContainer Loopback
permission and sharing operations. Wayrill's coordinator verifies its manifest
and starts it in a one-process, 512-MiB, kill-on-close job. Commands use
inherited pipes and the TUN attribution listener uses authenticated loopback.
The coordinator owns Windows setting journals and transition ordering.

## Rebuild the source archive

Use the Rust/Cargo version pinned in `rust-toolchain.toml`, an x64 MSVC compiler
and Windows SDK. From the extracted archive root in PowerShell:

```powershell
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo fmt --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --locked
cargo build --offline --locked --release --target x86_64-pc-windows-msvc --bin wayrill-attribution
```

The archive includes its lockfile and vendored dependencies. The leaf workspace
preserves optimization level 3 independently of the coordinator. Run native
traffic or Windows settings changes only in a disposable Windows VM.

`provenance.json` records the original adaptation. The archive retains dependency
licenses under `vendor/` and lists resolved dependencies in
`THIRD-PARTY-NOTICES.md`.
