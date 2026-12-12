#!/bin/sh
# netd's Tailscale (decision 0059) with Tailscale's own tailscaled, against
# a Headscale server and a second device, each in a network namespace of
# its own: nothing on this PC's network changes and no root is needed.
#   tools/tailscale-test.sh            real_tailnet: sign in through the
#                                      address the QR code shows, its user
#                                      and capabilities, data to the other
#                                      device, its name through MagicDNS,
#                                      signing out, stopping, removing
#   tools/tailscale-test.sh download   real_download: netd downloads and
#                                      checks the latest version (internet)
#   tools/tailscale-test.sh account    real_account: Tailscale's own servers
#                                      and your account, the namespace on
#                                      the internet through pasta. Prints
#                                      the address to sign in at (also in
#                                      $TS_LOGIN_FILE), waits for you, looks
#                                      at your tailnet, signs out ($TS_KEEP:
#                                      stays signed in). Joins as matte-test.
# Needs headscale, dnsmasq, pasta (account), curl, ip, ping, dig, a kernel with TUN, and a range in
# /etc/subuid and /etc/subgid (tailscaled's uid, 199998, is mapped to it).
set -eu
# -h, --help: print the header above and exit.
help() { sed -n '2,/^[^#]/s/^# \{0,1\}//p' "$0"; exit 0; }
case "${1:-}" in -h|--help) help ;; esac
case "${1:-}" in inside|inside-account) ;; *)
    TOOLS="$(cd "$(dirname "$0")" && pwd)"
    cd "$TOOLS/../src"
    BIN=$(cargo test -p matte-netd --no-run 2>&1 | sed -n 's/.*(\(target[^)]*\)).*/\1/p')
    [ -x "$BIN" ] || { echo "matte-netd's tests didn't build"; exit 1; }
    if [ "${1:-}" = download ]; then
        D=$(mktemp -d); trap 'rm -rf "$D"' EXIT
        MATTE_DATA_DIR="$D" MATTE_RUN_DIR="$D/run" "$PWD/$BIN" --ignored --exact tailscale::tests::real_download --nocapture
        exit
    fi
    # Tailscale's own build, cached per version: the box downloads the same.
    V=$(curl -fsS 'https://pkgs.tailscale.com/stable/?mode=json' | sed -n 's/.*"Version": *"\([^"]*\)".*/\1/p')
    T="${XDG_CACHE_HOME:-$HOME/.cache}/matte/tailscale/$V"
    if [ ! -x "$T/tailscaled" ]; then
        echo "fetching Tailscale $V" >&2
        mkdir -p "$T"
        f="tailscale_${V}_amd64.tgz"
        curl -fsSL -o "$T/$f" "https://pkgs.tailscale.com/stable/$f"
        [ "$(sha256sum < "$T/$f" | cut -d' ' -f1)" = "$(curl -fsS "https://pkgs.tailscale.com/stable/$f.sha256")" ] ||
            { echo "SHA-256 differs"; rm -rf "$T"; exit 1; }
        tar -xzf "$T/$f" -C "$T" --strip-components=1 && rm "$T/$f"
    fi
    sub() { sed -n "s/^$(id -un):\([0-9]*\):.*/\1/p" "$1" | head -1; }
    U=$(sub /etc/subuid); G=$(sub /etc/subgid)
    [ -n "$U" ] && [ -n "$G" ] || { echo "no range of yours in /etc/subuid or /etc/subgid"; exit 1; }
    export TS="$T" TS_VERSION="$V"
    ns() {
        exec unshare -Unmu --map-users="0:$(id -u):1" --map-users="199998:$U:1" \
            --map-groups="0:$(id -g):1" --map-groups="199998:$G:1" \
            "$(command -v sh)" "$TOOLS/tailscale-test.sh" "$@" "$PWD/$BIN"
    }
    [ "${1:-}" = account ] || { ns inside; exit; }
    # This PC's network, for the namespace alone, through pasta.
    ns inside-account & P=$!
    sleep 0.5
    pasta --config-net --quiet "$P"
    wait "$P"; exit
esac

# Not the dev shell's TMPDIR: tailscaled's user must reach its program.
D=$(mktemp -d -p /tmp); chmod 755 "$D"; cd "$D"
trap 'kill $(jobs -p) ${SRV:-} 2>/dev/null || true; sleep 0.3; umount /run /etc 2>/dev/null; rm -rf "$D"' EXIT
# The box: netd's data and run folders, Tailscale already downloaded; its
# folder as it may be found (netd lets its user through).
the_box() {
    DATA="$D/data"
    mkdir -p "$DATA/tailscale" "$D/run/matte" "$D/etc"
    cp "$TS/tailscaled" "$DATA/tailscale/"; echo "$TS_VERSION" > "$DATA/tailscale/version"
    chmod 755 "$DATA"; chmod 700 "$DATA/tailscale"
    # netd writes /run/dns/resolv.conf; names are asked where it says, as
    # on the box. (NixOS has its programs under /run.)
    [ ! -e /run/current-system ] || ln -s "$(readlink -f /run/current-system)" "$D/run/current-system"
    ln -s /run/dns/resolv.conf "$D/etc/resolv.conf"
    echo "hosts: files dns" > "$D/etc/nsswitch.conf"
    echo "127.0.0.1 localhost" > "$D/etc/hosts"
    cp /etc/passwd /etc/group "$D/etc/" 2>/dev/null || true
    cp -rL /etc/ssl "$D/etc/" 2>/dev/null || true
    mount --bind "$D/etc" /etc
    mount --bind "$D/run" /run
}
mount -t sysfs sysfs /sys
ip link set lo up
if [ "$1" = inside-account ]; then
    hostname matte-test
    # pasta gives this namespace this PC's address, route and DNS.
    for i in $(seq 50); do ip route | grep -q default && break; sleep 0.1; done
    ip route | grep -q default || { echo "no network from pasta"; exit 1; }
    TS_LINK_DNS=$(sed -n 's/^nameserver \([0-9.]*\)$/\1/p' /etc/resolv.conf | head -1)
    export TS_LINK_DNS TS_LOGIN_FILE="${TS_LOGIN_FILE:-/tmp/tailscale-login}"
    the_box
    MATTE_DATA_DIR="$DATA" MATTE_RUN_DIR=/run/matte "$2" --ignored --exact tailscale::tests::real_account --nocapture
    exit
fi
hostname matte
unshare -n sleep 1200 & SRV=$!
sleep 0.3
srv() { nsenter -t "$SRV" -n "$@"; }
ip link add box0 type veth peer name srv0 netns "$SRV"
ip addr add 192.168.50.2/24 dev box0; ip link set box0 up
ip route add default via 192.168.50.1 metric 100
srv ip link set lo up
srv ip addr add 192.168.50.1/24 dev srv0; srv ip link set srv0 up

# ---- the network's DNS server: it knows example.com
srv dnsmasq --keep-in-foreground --no-resolv --no-hosts --user=root --pid-file= \
    --listen-address=192.168.50.1 --bind-interfaces --address=/example.com/192.0.2.80 2>/dev/null &

# ---- Headscale, with MagicDNS for spike.test, and its own relay
mkdir -p "$D/hs"
cat > "$D/hs/config.yaml" <<EOF
server_url: http://192.168.50.1:8080
listen_addr: 192.168.50.1:8080
metrics_listen_addr: 127.0.0.1:9090
grpc_listen_addr: 127.0.0.1:50443
noise:
  private_key_path: $D/hs/noise.key
prefixes:
  v4: 100.64.0.0/10
  v6: fd7a:115c:a1e0::/48
  allocation: sequential
derp:
  server:
    enabled: true
    region_id: 999
    region_code: test
    region_name: test
    stun_listen_addr: 192.168.50.1:3478
    private_key_path: $D/hs/derp.key
    verify_clients: false
    ipv4: 192.168.50.1
  urls: []
  paths: []
  auto_update_enabled: false
database:
  type: sqlite
  sqlite:
    path: $D/hs/db.sqlite
dns:
  magic_dns: true
  base_domain: spike.test
  override_local_dns: false
  nameservers:
    global: []
unix_socket: $D/hs/hs.sock
unix_socket_permission: "0770"
log:
  level: warn
policy:
  mode: database
EOF
HS="headscale -c $D/hs/config.yaml"
srv $HS serve > "$D/hs/log" 2>&1 &
for i in $(seq 50); do [ -S "$D/hs/hs.sock" ] && break; sleep 0.2; done
[ -S "$D/hs/hs.sock" ] || { echo "headscale failed"; cat "$D/hs/log"; exit 1; }
srv $HS users create spike >/dev/null 2>&1
USERID=$(srv $HS users list -o json | sed -n 's/.*"id": *\([0-9]*\).*/\1/p' | head -1)

# The relay is plain HTTP here (no certificate): both sides accept it.
export TS_DEBUG_USE_DERP_HTTP=1 TS_CONTROL_URL=http://192.168.50.1:8080

# ---- the other device, signed in with a key
mkdir -p "$D/peer"
srv unshare -m --propagation private sh -c 'mount -t sysfs sysfs /sys && exec "$@"' sh \
    env -i TS_DEBUG_USE_DERP_HTTP=1 "$TS/tailscaled" --statedir="$D/peer" \
    --socket="$D/peer/s.sock" --tun=ts-peer --port=41642 --no-logs-no-support > "$D/peer/log" 2>&1 &
sleep 2
KEY=$(srv $HS preauthkeys create --user "$USERID" --reusable -o json | sed -n 's/.*"key": *"\([^"]*\)".*/\1/p' | head -1)
srv "$TS/tailscale" --socket="$D/peer/s.sock" up --login-server="$TS_CONTROL_URL" \
    --authkey="$KEY" --hostname=peer --accept-dns=false --netfilter-mode=off --timeout=20s >/dev/null
PEER_IP=$(srv "$TS/tailscale" --socket="$D/peer/s.sock" ip -4)
echo "Tailscale $TS_VERSION, $(headscale version | head -1), the other device at $PEER_IP"
# What the viewer's phone does with the QR code: approve the box.
export PEER_IP TS_REGISTER="nsenter -t $SRV -n $HS auth register --user spike --auth-id"

the_box
MATTE_DATA_DIR="$DATA" MATTE_RUN_DIR=/run/matte "$2" --ignored --exact tailscale::tests::real_tailnet --nocapture
