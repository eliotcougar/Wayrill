# Building Wayrill

## Graph editor

Install Git and the Node version in [the project pin](../../.node-version).
Run these commands from a clean directory. No installed Wayrill or VM is
needed for browser development.

```powershell
git clone https://github.com/eliotcougar/Wayrill.git
cd Wayrill
npm ci
npm run dev
```

Use `npm run aquifer:dev` for the server editor. Both editors use the root
lockfile. Use the [verification matrix](testing.md) before submitting a change.

## Windows desktop and native components

Use Windows x64, PowerShell 7, rustup and the Visual Studio 2022 **Desktop
development with C++** workload with x86 and x64 libraries and a Windows SDK.
The [build environment](../../tools/Enter-BuildEnvironment.ps1) discovers MSVC.
If discovery fails, start in an x64 Developer PowerShell.

`npm run desktop:dev` uses a separate app identity without installer resources.
An absent service is expected. Test changes that affect Windows networking in
a disposable guest.

## Complete installer

For HTTPS use curl-mingw with OpenSSL or LibreSSL. If discovery fails, set
`WAYRILL_CURL` to the executable. Service tests use small local GeoIP and
GeoSite samples. Packaging fetches the XTLS pair once and verifies both files
against the same release. Wayrill and Aquifer integration tests use that
packaged pair. Regional files are downloaded only when selected at setup
or in the app.

```powershell
$env:WAYRILL_CURL = 'C:\path\to\curl-mingw\curl.exe'
pwsh -NoProfile -File tools/Build-Windows.ps1
```

Find the installer under `.tools/target/x86_64-pc-windows-msvc/release/bundle/nsis/`
and logs under `.tools/logs/`. For an independent build in a fork, choose
**Actions → Windows installer → Run workflow**. Retrieve the workflow artifacts.

### Repeating a local build

After testing, `-SkipTests` permits reuse of verified staged components.
Set `$env:WAYRILL_REBUILD = '1'` to bypass [component reuse](../../tools/ComponentCache.ps1)
when investigating stale output. Cargo and Go have independent caches.

## Core integration without rebuilding the desktop

```powershell
pwsh -NoProfile -File tools/Build-Networking-Service.ps1
npm run test:core
```

For core upgrades see [Xray integration](xray-integration.md) and
[defaults](core-defaults.md). For signed add-ons see [Firefox signing](firefox-signing.md).

## Wayrill Aquifer and shared packages

`tools/Build-Aquifer.ps1` produces a standalone package under
`.tools/installer-aquifer`. Use an empty output directory for a new build.
If payload verification fails, preserve the old directory for inspection.
See [shared code](../../packages/README.md) and [Aquifer](../../aquifer/README.md).
