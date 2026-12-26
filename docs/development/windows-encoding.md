# Windows encoding boundaries

PowerShell 5 can decode UTF-8 stdout with the console code page. NSIS can
also reinterpret localized diagnostics. Preserve machine-readable values
across the boundary without changing the machine's code page. A successful
English-only test won't expose either problem.

When changing these paths, include a non-BMP character split across reads,
localized errors, and a stale installer result from a previous invocation.
Unknown WinHTTP output is a reason to stop, never a reason to infer ownership
from translated labels. See the [Windows fixtures](../../service/daemon/fixtures).
