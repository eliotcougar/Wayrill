# Private port forwarding

Use a relay configured in Wayrill Aquifer to reach a TCP service on a PC behind NAT. Each host connects out to the relay. One viewer profile can open several services through the same relay, each at a different address on the viewer’s loopback interface.

## Configure the relay in Aquifer

1. Read the server and open **Server → Private port forwarding**. Choose a uniquely tagged VLESS inbound with sniffing disabled. Use a compatible Xray version with VLESS Reverse and a TLS or REALITY public endpoint. If the SSH address differs from the VLESS endpoint, enter the relay address or TLS server name under **Relay address overrides**.
2. Add one entry for each service to publish. For VNC, enter the port of the VNC server listening on the host’s `127.0.0.1`, typically `5900`.
3. Add a viewer and select every service it should be able to reach. Save the forwarding draft, then validate and apply the server configuration.
4. Copy the host profile for each service and the viewer profile for each authorized PC. Share each profile privately. A profile contains a credential.

## Start forwarding in Wayrill

On each host, open **Tools → Private port forwarding**, import its host profile, confirm the local TCP port, and click **Start**. On the viewer PC, import the viewer profile, choose distinct local ports, and click **Start**. Copy the listed `127.0.0.1:port` address into your VNC client. One viewer can connect to several listed addresses at once.

With a private TLS certificate authority, install its root in the Local Computer trust store on each participating PC.

Wayrill keeps started profiles running in its Windows service. Closing the editor or restarting graph routing leaves the profiles enabled. The forwarding window shows whether the core and local listeners are running. Check the VNC connection itself to confirm the remote host and service are up.

To change access, edit the viewer’s service grants in Aquifer and apply them on the relay. If the viewer needs an updated service list, copy the same viewer profile again, stop it in Wayrill, and reimport it. Wayrill remembers the local ports for services the profile still includes. Removing the viewer in Aquifer and applying the change revokes its access.

Forwarding is limited to TCP and uses loopback on both PCs. Other local programs on the viewer PC can connect to its loopback ports. Keep VNC authentication enabled and use end-to-end encryption if the relay operator should be unable to read the session.
