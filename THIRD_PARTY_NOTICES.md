# Third-party components and licenses

Wayrill is a collection of separately licensed components, not a claim that all
included code/data is covered by the root MIT license.

| Component | License / corresponding source |
| --- | --- |
| Wayrill Aquifer | [MIT](aquifer/LICENSE); [Aquifer dependency notices](aquifer/THIRD_PARTY_NOTICES.md). WinSCP is an external user-installed prerequisite, not bundled |
| Wayrill desktop/coordinator | [MIT](LICENSE); frontend and Rust application/service source in this repository |
| Contained attribution worker | [GPL-3.0-only](service/capture/LICENSE); [source/provenance](service/capture/README.md) and `service/capture/provenance.json` |
| Modified Xray executables | MPL-2.0; [upstream](https://github.com/XTLS/Xray-core), `service/xray-patches`, `service/core-init`, `service/core-control`, `service/tun-core` and [inventory](docs/development/xray-customizations.md) |
| Wintun | License/notices supplied with the pinned Xray vendor archive |
| libavoid-js/libavoid | [LGPL-2.1-or-later](public/licenses/libavoid-LGPL-2.1.txt); [notice and source](public/licenses/libavoid-NOTICE.txt) |
| node-semver | [ISC](public/licenses/node-semver-ISC.txt) |
| RE2JS, used to match user accounts in chained routing filters | [MIT](public/licenses/re2js-MIT.txt) |
| NSIS template from Tauri | [Original MIT notice](docs/licenses/tauri-installer.md); [template provenance](src-tauri/installer/README.md) |
| gRPC/protobuf dependencies | [Notices/full licenses](docs/licenses/grpc.md) and language lockfiles |
| GeoSite/GeoIP resources | Bundled XTLS hashes in the service package manifest. Sources and licenses in `service/dependencies.json` and GPL notices in `service/routing-assets`. |

React, React Flow, Tauri, Lucide and other dependencies retain their package
licenses. npm/Cargo/Go lockfiles identify resolved versions. The service's
[detailed notices](service/THIRD-PARTY-NOTICES.md) include embedded subscription
engine licenses; the attribution source archive retains vendored notices.

Resource DATs, downloaded SDKs and built executables are not Git source files.
Release packaging must retain vendor licenses and complete corresponding
modified core/worker source archives. Do not substitute a source URL for an
archive that the release actually needs to include. Packaging checks verify
integrity; they do not constitute a third-party legal audit.

## Rebuilding or replacing the schematic router

`tools/Prepare-ThirdPartySources.ps1` prepares the locked libavoid-js 0.5.0 npm
package, wrapper source at commit `463f313458eecc7da6ba6cb703049832573edda8` and
Adaptagrams v1.0.9 source at commit `4e6a54e11b9c5b8c6dc0226b404e29bb21eb20f7`.
The script verifies the SHA-256 of each archive and checks the npm archive
against the lockfile's SHA-512 integrity.

The wrapper documents `python3 tools/generate.py` and `npm run build` using
Python, Git and Docker with Emscripten 7.0.0. Replace the runtime and its matching
WASM together, retain the 0.5 binding API, rebuild the apps and run the geometry
and browser regressions. The shared router integration is in
`packages/ui/src/schematic`. Preserve the original vendor licenses and notices
when redistributing the dependency.
