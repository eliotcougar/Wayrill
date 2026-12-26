# Server settings

Preserve the distinction between an omitted value and an explicit default.
For example, an absent logging block and an empty block can produce different
access logging behavior. A Linux daemon's environment can also change buffer
defaults. Avoid substituting Windows defaults when editing a server.

After changing a transport or disabling a feature, inspect the exported JSON
for unrelated changes. Dormant values and unknown fields may belong to a newer
core. Validate against the server that will run the configuration.
