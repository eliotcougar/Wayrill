# NSIS template

Vendored from [Tauri installer.nsi](https://github.com/tauri-apps/tauri/blob/587ae48f1a52f5d3ab213d791f71d33a2dd19259/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi), under its MIT license.

When refreshing the template, preserve the difference between a fully silent
invocation and an unattended update with visible progress. Test both with
unsaved work in Pool and Aquifer. An older running app may have no close
handshake. An unattended upgrade must never assume the draft can be discarded.

Exercise an in-place upgrade with routing active and a separate uninstall.
The two paths differ in who retains protection, sharing and app state. Check
a missing WebView2 runtime and an unprivileged login on the target machine.
