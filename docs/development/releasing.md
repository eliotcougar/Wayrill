# Release review

1. Review a clean export of the intended commit. Inspect the actual tracked
   contents for secrets, private diagnostics or lab data. Ignore patterns
   cannot detect an ordinary-looking file containing credentials.
2. Run the [relevant checks](testing.md) and [complete Windows build](building.md#complete-installer).
   Test clean installation and in-place upgrade in a disposable guest, including
   saved data, activation, tray state, Stop and restoration.
3. Run `tools/Prepare-ThirdPartySources.ps1`. Include the supplemental sources,
   required notices and the verified installer. Check the contents of each
   source archive against what was built.
4. Review the README, current limitations, signing status and checksums against
   the actual artifacts. A digest cannot establish publisher identity. Obtain
   owner approval for the release before publication.
