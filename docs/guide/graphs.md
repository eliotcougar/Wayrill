# Building and running a graph

A graph describes where traffic enters, which rules it meets and how it leaves.
The canvas is the configuration editor. The running configuration is the version
that you have successfully started or applied.

## Read a path from left to right

Follow an enabled input’s **Data** link to a filter or outbound. At a filter, look for the first matching rule and follow its named output. Check **Unmatched traffic** too. Then trace **DNS** separately. A successful resolver query does not prove application data took the intended path.

Give nodes recognizable names. Wayrill generates compact internal tags and lets you select references by name. If another configuration needs a specific identifier, use the tag control in **Advanced** where offered. **Reset to automatic** returns to a generated tag. Check any hand-written references after a change.

## Know the node library

| Group | Purpose |
| --- | --- |
| Inbounds | Accept connections from an app or another client, such as a SOCKS/HTTP proxy listener. |
| Local capture | Capture this PC's traffic with TUN or the shared connection with ICS TUN. |
| Rules & filters | Classify traffic, handle DNS requests and select resolvers. An Observatory probes outbounds and supplies health and delay information. |
| Outbounds | Send traffic Direct, Block it, or use a server, policy group or proxy chain. DNS server(s) and FakeDNS nodes also appear here. |

A node has Inputs and Outputs for links. Different connection types have
different roles: Data carries application traffic, DNS carries captured DNS
requests, resolver connections select how names are answered, and Observation
links provide monitoring. The editor allows compatible connections and Check
reports incomplete paths.

A Proxy node's DNS output classifies DNS traffic reaching that listener. It does
not, by itself, capture Windows DNS. See [DNS](dns.md).

## Edit the canvas

Use the node library on the left to add a node. Select it to see Properties on
the right, or double-click it to open its editor. The first toolbar button shows
or hides the library. View controls also show or hide the side panels.

Drag an Output to a compatible Input to connect nodes. The connection tool lets
you work on links explicitly; selecting a link exposes its editable endpoints.
Use **Graph → Edit selected connection…** to change an existing connection.

Right-click a node for editing, duplication, deletion and relevant actions.
Outbounds also have Replace and testing actions. Deleting a filter output removes
its attached link when the editor's changes are accepted. Drag-reordering outputs
changes their position on the card without changing which output the links use.

Use the Select and Pan tools, the zoom controls and **Fit graph** to navigate.
**F** fits the graph. **Help → Keyboard & canvas** lists the other shortcuts.
Undo/Redo includes graph edits and accepted node-editor changes.

Inbounds and Local capture nodes can be disabled without losing their settings
or links. Their cards are hatched and their links subdued. Check and execution
use enabled sources.

Toggle **Traffic glow** beside the zoom controls. Choose the **Glow mode** under **Settings → Appearance**.

| Mode | What lights a traffic path |
| --- | --- |
| **Combined** (default) | A new routing match briefly brightens the path. Sustained transfers keep it lit. |
| **Connections** | Recent routing matches. The glow fades even if a long download continues. |
| **Throughput** | The combined upload and download rate through that path. |

Hover over a traffic link to see its upload and download rates, even with glow off. The rates cover payload bytes and refresh about every two seconds. A dash means a measurement is unavailable. Hover before a junction to see one branch, or after it to see the combined rates of the links that have joined there. Crossing links stay separate.

Source connectors show inbound throughput in every mode. Purple Resolver paths show DNS lookup activity, including fallback attempts. A cached answer may need no upstream query. Observation links stay unlit.

Live readings require the graph to match the applied configuration. See [statistics](testing-statistics.md) for totals and the [Traffic log](traffic-rules.md#inspect-the-traffic-log) for individual decisions.

## Save an editor, then activate the graph

Accepting changes inside a node editor saves them into the graph. It is separate
from the main toolbar's Apply action, which changes running routing.

1. Click **Check** to find missing connections, invalid conditions and unsupported
   combinations. Use a result to locate the affected node or field.
2. Correct errors. Warnings do not prevent **Validate** from becoming available
   in the Check window.
3. Click **Validate** to ask the embedded core to check the generated
   configuration. This does not test Internet reachability.
4. Use **Start**, **Apply** or **Restart** on the main toolbar. Its label reflects
   whether routing is stopped and whether the draft differs from the applied
   configuration.
5. Inspect **Service → Status…** for the actual running state and applied
   revision. The graph's appearance alone does not establish that it is active.

During startup and shutdown, a progress overlay shows the current stage and
blocks canvas changes. Compatible rule changes can be applied live. Changed
outbounds use a guarded core restart; compatible adapters and sharing are reused
where possible. Failed activation attempts to restore the previous configuration.
Read the reported error and recovery state if it cannot finish.

## Drafts, Stash and immediate actions

Opening a graph or loading an example changes the draft. **Export graph…** writes
a readable graph file; [Back up…](backups.md) also offers encryption and other
scopes. Neither action starts routing.

Outbounds linked to [Stash](stash.md) share their connection definition. Editing
a linked graph node updates its Stash entry too. Its canvas position and graph
connections remain part of the graph.

**Replace** is an explicit switch: while routing is active, it updates that
applied outbound without applying unrelated draft edits. When routing is stopped,
the replacement remains in the draft until Start. Subscription maintenance can
also update active linked server settings through the service.

Windows proxy assignments made in **System traffic capture** are immediate
system actions. They do not wait for the main Apply button.

## Organize a larger graph

Use named outputs to describe a rule's intent, such as Local, Work or Streaming.
Keep a deliberate Unmatched traffic route on every traffic filter. A child
filter finishes its selected path, including its own default; traffic does not
return to the next rule in the parent. Wayrill flattens supported chains into
ordered Xray rules.

For large subscriptions, keep servers in Stash and use a policy group's candidate
filter instead of placing every server on the canvas. See
[traffic rules](traffic-rules.md), [Stash](stash.md) and the
[execution limits](../reference/limits.md).
