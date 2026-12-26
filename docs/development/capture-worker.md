# Windows attribution worker

Keep the GPL worker a process boundary. The [source rebuild instructions](../../service/capture/README.md)
travel with the corresponding source. The [packager](../../tools/Build-Capture.ps1)
owns provenance and the source archive.

Two processes named `wayrill-attribution.exe` can be intentional. The host worker
shares process observation with timezone discovery. The ICS keeper needs a
separate lifetime so it can retain the sharing barrier when the host router
is replaced. A slow inventory scan must never delay a routing lookup.

For observation failures, see [Windows capture](windows-capture.md). For
uncertain cleanup, see [runtime lifecycle](lifecycle.md).
