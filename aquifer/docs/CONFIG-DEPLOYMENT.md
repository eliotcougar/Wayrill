# Deploying a configuration

Read the server, edit the graph and choose **Apply…**. Confirm the target file
and the Xray service that owns it. For a local draft Aquifer reads that target
first to establish what would be replaced.

**Validate on server** checks the candidate with the installed Xray under the
service's identity. This catches certificate and resource access errors that
testing as root can miss. Validation suppresses log destinations to avoid writing
to paths selected by the candidate. Check the actual log paths separately.

The validation plan expires after 15 minutes. Revalidate if the server, file
or draft changes. A layout-only save leaves Xray running. After a configuration
restart, try a **new client connection** through the intended route.

## Recovery and storage

If SSH drops, reconnect and check the existing job before starting another
deployment. The server job continues independently. File restoration and daemon
recovery can succeed separately.

Treat the native file and its companion as a pair. For example, `config.json`
can have `config.wayrill.json` beside its canonical path. An external edit to
either can stop automatic rollback. Preserve both current files and inspect
`/var/lib/wayrill-remote/JOB_ID/config.backup` and, if present, `wayrill.backup`.
Keep backups private. They can contain credentials and remain until an
administrator removes them.

Use root or existing noninteractive `sudo -n` access. The server needs Python 3,
systemd, systemd-run and setpriv. Mount isolation can also require nsenter.
For merged configurations, containers or paths that resolve differently inside
the service, establish the actual deployment layout before making changes.
