# DNS and FakeDNS

Follow a lookup and the resulting connection separately. For example, a laptop may ask a local resolver for an intranet address, send public lookups to a DNS server through a proxy, and connect to the resulting addresses using a different set of traffic rules. Choosing a DNS server alone does not select the route to the site.

## Follow the connections

| Connection | Meaning |
| --- | --- |
| Source DNS → DNS handler | Send captured DNS requests to Wayrill's DNS handling. |
| Handler Resolver → DNS filter or DNS server(s) | Choose how names are resolved. |
| DNS filter output → DNS server(s) | Use a resolver group for the selected domains or fallback. |
| DNS server(s) Query traffic → outbound or traffic filter | Choose the network route to a nonlocal resolver. |
| Source Data → traffic filter/outbound | Route the application's connection separately. |

The DNS handler can connect directly to DNS server(s) when no split DNS is needed.
A server group may contain one or several resolvers. Explicitly local resolver
transports use their local path instead of the graph's Query traffic connection.

## Set up split DNS

Start from **File → Load Example → DNS routing** to inspect a complete small
example, or extend an existing graph:

1. Connect the source's DNS output to a **DNS handler**.
2. Connect the handler's Resolver output to a **DNS routing filter**.
3. Add two **DNS server(s)** nodes, for example a local resolver group and a
   remote DoH group. Enter their actual server addresses.
4. In the DNS filter, create a named output for the domains needing the local
   group. Add a preference with those domains and choose that output.
5. Connect the preference output to the local group and **Fallback** to the
   remote group.
6. Connect each group's **Query traffic** to the outbound that can reach it.
   Check/Validate and Apply the graph.

For example, a domain preference can select a local resolver for a regional set,
while Fallback uses a public DoH resolver. The local resolver's queries can go
Direct and the DoH queries through a proxy. Application data still follows the
Traffic filter.

The handler also controls static hosts, **Use system hosts file**, address-family
strategy and policies for DNS requests/record types. Handler policies use their
first enabled match. Resolver preferences follow Xray's DNS selection semantics:
several preferred servers can be eligible, and order alone is not an exclusive
traffic-routing rule. Use the preference's stop/final-query controls deliberately.
Expected/rejected answer-IP checks can reject an otherwise successful answer.

## Keep DNS preferences in a file or URL

In **Edit DNS routing → Import**, open a routing file or enter a URL, review the
preferences and map their resolver outputs to this filter. Fallback retains its
existing connection. Choose **Keep source for manual updates** to attach the
file or URL; **Update from source** previews a refresh before you accept it.

Use **Export → Export file** to create a `wayrill.dns-rules` JSON source. It
contains preferences and output names, not resolver addresses or credentials.
The normal DNS fragment export remains available in **Xray DNS preview**.
Traffic-routing files and native Xray DNS fragments are different formats.

After attaching a source, edit preferences normally. Added/removed domain and
answer-IP entries, disabled preferences, output changes and local preferences
survive refreshes. Customized preferences omitted by the provider stay local;
unchanged omitted preferences are removed. Provider preference IDs must stay
stable across revisions so local edits follow the correct preference.

Refresh keeps your current fallback policy and resolver order. An invalid file
or failed download leaves the accepted preferences unchanged. Updates are manual
in this beta and take effect when you save the editor and Apply the graph.
**Detach source** retains the effective preferences as local settings.

Export normally preserves source information and local overrides separately.
Enable **Embed overrides** for an independent snapshot of the effective rules.
Graph and filter backups also preserve the editable source relationship.

## Choose fallback behavior

The collapsible **Fallback** section is below the preference list. The fixed
Fallback output remains on the node; its policy controls when it is used.

| Policy | Result |
| --- | --- |
| **After matching preferences fail** | Use matching preferred resolvers first; if they do not produce an acceptable answer, allow fallback. Unmatched names can also use fallback. |
| **Only when no preference matches** | A matching preference excludes fallback, even if its resolvers fail. Unmatched names can use fallback. |
| **Disabled** | Do not use fallback resolvers. Names need a suitable preferred resolver. |

The second choice is useful when falling back would expose a private name to the
wrong resolver. It can also explain why a name fails even though the fallback
resolver works. Keep a connected real fallback for an ordinary general-purpose
setup. Managed FakeDNS requires it for real-IP lookups.

## Compare DNS servers

Open **DNS server(s) → Statistics** on the running graph. Choose **Reset DNS
counters**, wait for the next sample, then reproduce the slowdown. The reset
affects only this group. Routing, the DNS cache and other statistics stay intact.
Counters start over when the core restarts.

- **Lookups** counts completed uncached lookups, including failures. Each
  server gets its own result, even when another server answers on fallback.
  The same entry used by several preferences has one combined row.
- **Avg. response** measures how long Xray waited for a valid reply. A reply
  saying the name does not exist (NXDOMAIN) counts as a response.
- **Failure rate** shows the share of lookups that timed out or returned a
  resolver error. Cancelled parallel requests are excluded.
- **Cache hits** appear separately. If only this number changes, try a new
  name that matches the same preference to exercise the server.

A dash means there are no qualifying samples. Check the DNS handler and
filter if a server you expected to see has no activity.

## Make sure DNS reaches the handler

Connecting a DNS node does not redirect every DNS request made by Windows.

- A Proxy inbound's DNS output handles DNS traffic that reaches that proxy.
  A browser using its own DoH, or resolving locally before connecting, may take
  another path.
- In TUN mode, the adapter DNS destination must lie within the captured route
  scope. The TUN starter supplies such a destination and a DNS path.
- A DNS service at `127.0.0.1`, such as DNSCrypt, is local. Loopback traffic stays
  local, so pointing the TUN adapter at it can bypass the connected handler.
  Use that intentionally when you want the separate resolver; use a captured
  DNS destination when you want Wayrill to answer.
- ICS gateway DNS does not automatically enter the host handler. See
  [Internet sharing](sharing.md).

Check warns when the TUN DNS setting bypasses its connected handler. If FakeDNS
never creates mappings, this is one of the first things to inspect.

## Avoid resolver loops

A resolver URL such as `https://dns.google/dns-query` needs an address for its
hostname before it can answer other names. In the DNS handler's **Static hosts /
bootstrap (JSON)**, a mapping such as this supplies that address without another
lookup:

```json
{
  "full:dns.google": ["8.8.8.8", "8.8.4.4"]
}
```

Use addresses appropriate to the actual resolver. Alternatively, choose a
supported IP-address endpoint or ensure a separate resolution path can bootstrap
the hostname. A Query traffic link controls transport routing; it does not by
itself solve hostname bootstrap. An external local resolver has its own upstream
configuration and reachability requirements.

## Use FakeDNS

FakeDNS answers a name with a synthetic IP and remembers the mapping. When an app
connects to that IP through capture, name recovery restores the original domain
for routing. The eventual proxy or Direct outbound obtains a real address when
it needs one. FakeDNS itself does not discover the destination's real IP.

The simplest starting point is **File → Load Example → FakeDNS with TUN**.
For an existing graph:

1. Route captured DNS through a handler and DNS filter as above.
2. Connect the DNS filter's dedicated **FakeDNS** output to a FakeDNS node.
3. Keep **Fallback** connected to real DNS server(s), with a working Query
   traffic path. The managed workflow sets the required fallback and name
   recovery configuration.
4. Make sure the TUN DNS destination is captured and the synthetic pools do not
   overlap adapter networks. The defaults separate host TUN, ICS TUN and FakeDNS.
5. Apply, then make a fresh DNS request through the captured path. Watch the
   mapping count on the FakeDNS card.

Existing DNS caches can delay new mappings. A name deliberately handled by a real
resolver need not allocate one. If mappings increase but connections fail, check
the data route and the real fallback path. Host and ICS capture now feed the same router. A shared mapping does not put both inputs through the same traffic filter. A device has to use a DNS path that actually reaches FakeDNS for a mapping to appear.

## Diagnose an empty FakeDNS counter

1. Check where Windows sends the question. A loopback DNS address such as `127.0.0.1` can reach a local service without entering TUN. Select a DNS destination captured by the adapter and connect the source’s DNS output to the handler.
2. Use a name that is new to the application. A browser with its own encrypted DNS can send ordinary data traffic instead of using the captured resolver. Check browser settings and Windows caches.
3. Watch the Resolver links and mapping count. A cached response or a reused mapping need not increase the count. A domain routed explicitly to a real resolver can also leave it unchanged.
4. If a mapping exists but the page fails, follow the returning connection into the **traffic** filter. A proxy that receives a domain can resolve it remotely. A path that needs a real IP still needs working real DNS. The synthetic address itself is never the website’s public address.
