# NSIS template

Vendored from [Tauri installer.nsi](https://github.com/tauri-apps/tauri/blob/587ae48f1a52f5d3ab213d791f71d33a2dd19259/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi), under its MIT license.

Wayrill changes the maintenance page to default to installation over existing files for upgrades and same-version reinstalls. The second option is Clean install, invoking the existing uninstaller first. Saved data is kept unless explicitly removed in the uninstaller. Passive/update runs preserve the existing installation. The upstream downgrade restriction is retained. Keep these changes focused when updating the template alongside the Tauri bundler.

The final service section updates the page heading before registering/starting the coordinator and waiting for routing resumption. Failures still abort with the Unicode diagnostic log; the finish page is reached only after service health is verified. Upgrades remove unchanged obsolete package files and preserve a legacy driver file when a shared Windows registration may still use it.

When WebView2 is missing, setup stages its installer under Program Files in a directory owned by Administrators and accessible only to Administrators and SYSTEM. The download mode fetches the bootstrapper over HTTPS using Windows PowerShell. Every mode rejects reparse points, checks the Microsoft Authenticode signature before launch, and removes the staging files afterward.

The Resource files page offers Original, Russian, Iranian and Chinese GeoIP/GeoSite sets. The successful bitmask is remembered in the machine registry; /RESOURCES=N can choose it for unattended installs. Existing unselected DATs remain. Missing unselected DATs are accepted only by in-place installation; external bundles retain complete hash validation. Russian full files use ru- names and older russian- files are migrated before service resumption.

Setup asks the installed Aquifer and Pool in the owner's session to close before replacing their executables. They accept the installer request when there is no unfinished edit or active operation to protect. Setup waits for the old processes to exit and reopens the tools it closed as the interactive owner after installation succeeds. On an upgrade from a version without the close handshake, interactive setup asks the user to finish and save their work before sending a normal close request. Unattended setup requires those older tools to be closed first. Standalone uninstall still checks the installed executable locks.

The Aquifer and Pool Start-menu shortcuts follow the selected folder and `/NS` preference. The finish-page Run option and unattended `/R` option apply only to main Wayrill. Saved tool settings and accepted Aquifer server jobs are independent of the installer handoff.

The in-app updater uses `--unattended` to show a single progress page and close
it automatically on success. Pass `--silent` for fully quiet setup. Both modes
record whether Wayrill is closed, in the tray, or has a normal, maximized, or
taskbar-minimized window. After the service starts, setup restores that
presentation for the interactive owner. If the desktop apps were closed, setup
starts only the service. Elevation requirements still apply. Legacy `/S` and
`/R` remain available.
