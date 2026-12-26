# Route a shared Internet connection

**ICS TUN** gives Windows Internet Connection Sharing its own path through the
graph. You can send streaming destinations through one proxy and leave other
shared traffic Direct, independently of the host's rules.

Windows continues to provide IPv4 DHCP, NAT, gateway DNS and its sharing firewall.
Wayrill manages the sharing transition through its service. This beta supports
one ICS TUN node per graph.

If Windows reloads IPv4 forwarding on the shared uplink after a reboot,
Wayrill can clear the active flag when it resumes the same protected sharing
pair and the PC's TUN also captures IPv4 there. Your saved Windows setting
stays intact. You do not need to turn sharing off and on to resume routing.

## Keep shared traffic independent

Host TUN and ICS TUN have distinct entry points in the same router. Follow each **Data** connection separately. If both connect to one filter, they share its destination decisions. To route a TV differently from a browser on the host, give ICS TUN its own filter. An application rule for a Windows browser cannot identify a TV app.

Applying a change can interrupt established sessions. During a managed restart Wayrill keeps the sharing boundary in place. If the replacement cannot start, shared clients may temporarily lose connectivity. Use **Stop** when you intend to restore native sharing. Test from a connected device after each change.

## Prepare native Windows sharing once

Begin with a working native ICS pair: an Internet-facing public adapter and a
private adapter connected to your TV, router or other clients. Verify that a
client receives an address and reaches the Internet before adding Wayrill.

The supported private IPv4 setup uses `192.168.137.1/24` on the Windows host.
Custom private DNS settings and enabled custom ICS service/port mappings are
outside the supported handoff. Disabled default entries in Windows' Sharing
Settings list are not active mappings.

Once Wayrill has accepted the pair, it remembers its identities. It can start
ICS TUN later without requiring native sharing to be active first.

## Add ICS TUN to the graph

1. Start from a working host graph or a [starter](examples.md).
2. Add **ICS TUN** from Local capture. If Wayrill offers to configure detected
   sharing, follow that setup and review the public/private adapter pair. Reuse
   an existing ICS TUN node, including a disabled one, instead of adding another.
3. Keep the provided **Direct — ICS upstream** path for an initial test. The
   default adapter name is **Wayrill-ICS**. Its internal `10.91.0.1/32` address is
   separate from the clients' DHCP subnet and the default FakeDNS pools.
4. Run **Check → Validate**, then Start/Apply. Allow the native sharing operation
   to complete; the progress window shows the current stage.
5. Check a new connection from a shared client. Then insert a Traffic filter on
   the ICS TUN Data path to split destinations between Direct and other outbounds.

Use a separate filter when host and shared traffic need different fallback routes.
For example, give the sharing filter a streaming-domain rule to a proxy group
and set its Unmatched traffic to Direct — ICS upstream. This routes those
destinations for all shared clients.

## Which rules work for shared traffic?

Use destination IPs, ports, TCP/UDP, detected protocols and domains available from
name inspection. Process names, child processes, Windows services and packages
identify applications on the host, not applications on the TV or router.

IPv4 reaches this capture after ICS NAT. The original client IP/MAC is not
available for per-client routing. A domain rule applies to eligible traffic from
every shared client. Connecting a router can also hide several clients behind
that router's own NAT.

ICS TUN has a **Data** output. Windows gateway DNS does not automatically enter
the host DNS handler. Traffic to external DNS servers can be classified by
destination rules, but connecting a host DNS graph does not by itself replace
the ICS gateway's resolver. FakeDNS mappings are shared between Wayrill's cores
when clients do receive synthetic addresses.

## Stop, disable and restart mean different things

| Action | Sharing result |
| --- | --- |
| Enable ICS TUN and Apply | Start Wayrill-managed sharing using the remembered pair. |
| Apply a compatible change or Restart | Keep compatible sharing/adapters rather than briefly returning to native ICS. |
| Repair Internet sharing | Reconnect Windows sharing to the same ICS TUN while keeping the forwarding guard in place. |
| Disable/remove ICS TUN and Apply | Turn sharing off and remember the pair for later. |
| Press Stop while ICS TUN is enabled | Restore the owned native IPv4 sharing pair. |
| Press Stop with ICS TUN disabled | Leave sharing off. |

Disabling the owned sharing adapter in Windows also signals an intention to turn
sharing off. Network disappearance during boot or an uplink outage is a different
condition and can be retried. Enabling ICS TUN again re-enables Wayrill sharing
and restores the ability to hand back to native ICS on a later explicit Stop.

If you change the native pair, addresses or mappings outside Wayrill, review any
conflict before continuing. The service preserves external changes instead of
blindly applying its older snapshot. A remembered pair is useful recovery state,
not a reason to ignore the current Windows configuration.

## Share IPv6

Shared IPv6 additionally needs a working dual-stack **host TUN**. The setup can
stage one when required. The private adapter must have link-local IPv6, an MTU
of at least 1280, and no conflicting non-link-local IPv6 network.

Shared IPv4 enters ICS TUN. Shared IPv6 enters the host TUN, where the
client prefix selects the shared device rules. The forwarding guard allows
each family to reach only its assigned tunnel.

Wayrill supplies an owned ULA `/64`, forwarding and router advertisements for
SLAAC. DNS remains available through IPv4 DHCP. This mode does not supply DHCPv6,
RDNSS, a delegated public prefix or NAT66. Clients must work with these
constraints. Direct IPv6 needs a usable IPv6 upstream; a compatible proxy may
carry IPv6 destinations through an IPv4 connection.

Returning to native ICS restores the IPv4 pair; Wayrill's IPv6 advertisements do
not continue after handback.

## If sharing fails

If the PC is online but a shared device is offline, open **Service → Status →
Internet sharing diagnostics** while ICS TUN is running. The same controls are
available in the ICS TUN editor. Check the LAN adapter, gateway, forwarding,
tunnel route and traffic protection. The DHCP and DNS indicators show whether
Windows sharing has the corresponding ports open. A listener alone cannot
confirm that a client received a reply. Use **Refresh checks** to read the
current state without interrupting the connection.

Choose **Check traffic** and open a site or app on the device during the next
ten seconds. Each adapter shows the unicast packets it received and sent
during the check. These totals cover all shared devices.
Discovery broadcasts such as a new DHCP request may be invisible here.
The ICS TUN counters cover IPv4. A device using only IPv6 can leave them idle.
If IPv4 LAN packets arrive but the tunnel stays idle, check the device's IP settings.
If the tunnel is active in both directions, check the device's DNS settings
and the traffic filter attached to ICS TUN.

If only the IPv4 tunnel route is missing, choose **Restore IPv4 route…**.
This keeps sharing connected. Wayrill checks again before making the change.
If another problem has appeared, choose **Recheck status** to see the new
diagnosis. A route repair never escalates to a full reconnect.

If clients cannot obtain an address or forwarding still appears stuck, choose
**Repair Internet sharing… → Repair now**. Shared devices briefly lose
connectivity. Wayrill blocks forwarding from the LAN while it reconnects the
same Windows sharing pair and restores a missing tunnel route. It keeps the
current graph and the running core. Wait for the gateway, DHCP and DNS checks
to finish. Collapsing the panel does not interrupt a repair.

If the checks pass, reconnect any device that still has no address, then
repeat the traffic check. If a check still fails, record the warning and
the packet counts before trying again. **Stop** can restore native sharing, so avoid using it to
troubleshoot a connection that must stay routed through Wayrill.

Read the current stage in **Service → Status**, then inspect **Help → Application logs** with all
sources and levels selected. Record which public/private adapters were intended
and whether the failure followed Apply, Stop, a reboot or an external Windows
change. Native ICS can take time; continuing progress is not proof of failure.

Do not repeatedly toggle Sharing or delete adapters while an operation is still
in progress. Use the reported recovery state and
[troubleshooting steps](troubleshooting.md) to collect evidence first.
