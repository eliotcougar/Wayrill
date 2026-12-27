# Updating Wayrill

## Before you install

Use **File → Back up…** and save a full backup outside the installation folder. Protect it with a password if it contains credentials. If a remote session depends on Wayrill, arrange another way back to the PC. Applying a new networking service interrupts active connections.

Check the version you are running in **Help → About Wayrill**. [GitHub Releases](https://github.com/eliotcougar/Wayrill/releases) lists published installers, including pre-releases. A version described in the source documentation may be newer than the latest published download.

## Update from the app

1. Open **Help → Check for updates…**. Review the offered version. **View on GitHub** opens the release page.
2. Leave **Download updates directly** off to use Wayrill for both the release check and the installer download. If that route is unavailable, enable it to retry over the Windows connection. **Settings → General settings → Updates** remembers the same choice.
3. Save work in the editor, Aquifer and Pool. Choose **Install update**. Wayrill downloads and verifies the installer, then starts setup. Approve the Windows elevation prompt. The progress window closes when setup finishes. If verification fails, stop and check the release and the download path.
4. Setup attempts to restore the previous application state, including the tray. Verify routing separately. Check that the graph reports the expected status and try a new connection from an app you use.

## Install a downloaded build

Run the setup executable and choose **Install over existing version** to update in place. Existing resource selections are preserved. Fresh and clean installations offer resource selection. Clean installation can remove configuration, so save a backup first.

For a managed installation, `--unattended` shows progress without requiring page-by-page interaction. `--silent` hides setup. Neither option removes the Windows requirement for administrator rights. The installer can close and reopen running Wayrill applications. A closed editor can stay closed while the Windows service runs.

## Open a graph from an older version

Unsupported nodes and their connections are skipped when loading a graph. In particular, **WinDivert was removed in 0.41.0**. If it was your entry point, add a TUN adapter for host capture or a local proxy for selected programs. Reconnect each traffic and DNS path and review any application rules. The service cannot infer how an omitted input should be replaced.

Check the graph before applying, especially after moving a backup to a different PC. Confirm the adapter, upstream interface, proxy ports, app paths and required GeoSite and GeoIP lists. Keep the original backup until you have exercised both an expected proxy route and an expected Direct route.

## If routing does not resume

Read **Service → Status** and **Help → Application logs** before restarting. Save diagnostics while the failure is still visible. Check the installer's recovery message if one was written. A previous service may be unable to interpret newer configuration fields. Reinstall the matching version and [restore a compatible backup](backups.md) if necessary. Use [routing rebuild](troubleshooting.md#rebuild-after-a-failed-recovery) only after reviewing its effects on traffic protection.
