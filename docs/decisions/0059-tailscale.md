# 0059: Tailscale, downloaded when it is chosen

**Problem.** A viewer away from home wants their own devices: the Jellyfin
server in the living room, the NAS. Tailscale reaches them without opening
a port, by signing in. WireGuard (decision 0032) can't: it needs a server
the viewer runs and a file they write. Tailscale is not a kernel feature
but a program, `tailscaled`, of about 45 MB, that most viewers will never
use.

## Decision

- **A VPN like the others.** Tailscale is chosen in Settings > Network &
  internet > VPN > Add a VPN, where decision 0032 put its place, and is
  then one of the VPNs in that list. It uses the same status, the padlock,
  Quick settings' "· VPN" and *Connect at startup*. One VPN at a time
  (`vpn_active`), as for WireGuard. No app: an app's sandbox has no
  capability (decision 0037) and could not make the tunnel or its routes.
- **Not in the image.** The image carries only what drives it (netd's
  side, Settings' pages) and the kernel options. `tailscaled` is downloaded
  the first time Tailscale is added, so a box that never uses it pays
  nothing.
- **Tailscale's own build, the latest stable.** netd asks
  `pkgs.tailscale.com/stable/?mode=json` for the version and the file for
  the box's architecture (`amd64` or `arm64`), downloads it over HTTPS,
  checks it against the SHA-256 published next to it, and keeps only
  `tailscaled` (the `tailscale` command isn't needed: see below). The
  trust is HTTPS to Tailscale, as when any Linux installs it. It is
  exactly the program Tailscale supports. A build of our own, with only
  the features used, was measured smaller (19 MB, 34 MB of memory instead
  of 45 and 46) but would need building for every release: it waits until
  the rest is done.
- **Kept on the data partition**, in `/data/tailscale` (root's, `0755`, so
  that its user goes through it): the program, its version, and `state/`,
  its keys and settings, `0700` and owned by its user. Like `/data/apps`,
  the folder is mounted again without `noexec`, so the program can run.
  *Remove* in Settings logs out and empties the folder.
- **Updates**: Tailscale's page shows the version in use, and *Update*
  when a newer stable one is out (asked when the page opens). A client
  far behind gets warnings from Tailscale's servers; nothing updates by
  itself, as nothing else on the box does.
- **netd runs it, only while Tailscale is the VPN in use** and the box is
  connected. Not a service of init: it would run on every box. netd
  starts it, starts it again 30 s after it stopped by itself, and stops it
  (`SIGTERM`, which takes its routes away) when another VPN or none is
  chosen, or a new version is downloaded. It stops with netd too. It runs as its own user (uid 199998, below the apps' 200000 and
  appd's unpacker's 199999), with `no_new_privs` and only
  `CAP_NET_ADMIN` and `CAP_NET_RAW`, no other capability, an empty `PATH`
  (`/run/matte/tailscale` is its, for the socket), `/dev/net/tun` (the
  kernel makes it root's only, and there is no udev to open it to all:
  netd gives it to that user, as nothing else uses it), and the arguments
  `--statedir=/data/tailscale/state --socket=/run/matte/tailscale/tailscaled.sock --tun=tailscale0 --no-logs-no-support`
  (its logs are not sent to Tailscale). This was tried: it signs in and
  carries traffic so, and needs neither `ip` nor `iptables`.
- **Driven through its local API**, HTTP over that socket, by a small
  client (`src/lib/tailscale`): its settings (`/localapi/v0/start`), signing
  in and out, its state. Changes come as events (`watch-ipn-bus`), not by
  asking again and again (decision 0020). netd sets: `NetfilterMode` off
  (the box has no packet filter; the routes are enough), `CorpDNS` on
  (MagicDNS, below), no exit node and no other device's routes (not done
  yet), the box's name as its name on the tailnet.
- **Adding it** is *Add a VPN > Tailscale*: netd downloads it (the page
  shows how far), and it is used once it is there, and at startup unless
  another VPN is chosen, as WireGuard's *Add and connect*.
- **Signing in on the TV**: Tailscale's page shows a QR code of the address
  Tailscale gives (`AuthURL`) and the address itself; the viewer opens it
  on their phone, signs in and approves the box, and the page goes on to
  *Connected*. No key or password is typed on the TV.
- **Connected** is `tailscaled`'s `Running`. Signed out, the state is
  *Connecting* with the address to sign in at (`login_url`): netd asks for
  one (`login-interactive`) once a run. A box the tailnet's administrator
  must approve, or another account's, is *Failed* with that said. Tailscale's
  page shows the account, the tailnet, the box's address (100.x), the other
  devices and which are online, the version and *Update*, *Sign out* and
  *Remove Tailscale*.
- **Routes**: `tailscaled` makes them, for the tailnet's addresses only
  (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`), in a table of its own (52)
  chosen by rules: so the kernel needs `CONFIG_TUN`,
  `CONFIG_IP_ADVANCED_ROUTER`, `CONFIG_IP_MULTIPLE_TABLES` and
  `CONFIG_IPV6_MULTIPLE_TABLES` (common fragment). Everything else goes
  out as without a VPN, so IPv6 stays on, and there is no kill switch: no
  traffic is meant to go through it but the tailnet's.
- **DNS stays netd's** (decision 0051). `tailscaled` can't write
  `/etc/resolv.conf` (its user may not), and so doesn't. Its resolver,
  `100.100.100.100`, answers the tailnet's names; netd writes it into
  `/run/dns/resolv.conf`, before the links' servers, with the tailnet's
  domain as `search`, so `jellyfin` is found by that name, while Tailscale
  is connected and the tailnet has MagicDNS on. The links' servers answer
  the rest: glibc asks the next server when one fails.

## Not done

- **Exit nodes** (everything through another device), and with them the
  kill switch and IPv6 turned off, as for a WireGuard VPN that takes
  everything.
- **Other devices' routes** (subnet routers).
- **Another control server** (Headscale), and signing in with an auth
  key, typed or from a USB drive.
- **Tailscale and a WireGuard VPN at once.** Without an exit node they
  wouldn't clash, but one VPN at a time keeps one state to show.
- **Our own smaller build of `tailscaled`.**
- Never: Tailscale SSH, Taildrop, Serve and Funnel. The box offers nothing
  to the tailnet; it only reaches it.

## Tests

`src/lib/tailscale`: the local API's requests and answers, against a fake
socket; the download refused when its SHA-256 differs. netd's DNS tests:
MagicDNS before the links' servers, behind a WireGuard VPN's.
`tools/tailscale-test.sh`: netd's code and Tailscale's own `tailscaled`, as
on the box (uid 199998, two capabilities, `no_new_privs`, no `ip`, no
`iptables`), against a Headscale server, a second device and a DNS server,
each in a network namespace of its own, without root: signing in through
the address the QR code shows, the tailnet's devices, data to the other
device, its short name through MagicDNS and another name from the
network's server without delay, signing out, stopping when no VPN is
chosen, removing. `tools/tailscale-test.sh download`: the latest version
downloaded, checked and installed, for real.
