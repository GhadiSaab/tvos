#!/bin/sh
# Escape probes, run inside an app's container (decision 0037, plan
# section 6). Every line must print "ok"; any "FAIL" is a hole. $1: "yes"
# when the app has the network permission; $2 the uid it runs as (1000 on
# the box; 0, with no capability, in tools/sandbox-smoke.sh's rootless run).
NET="${1:-no}"
UID_IN="${2:-1000}"
fails=0
ok() { echo "ok   $1"; }
bad() { echo "FAIL $1"; fails=$((fails + 1)); }
must() { if eval "$2" >/dev/null 2>&1; then ok "$1"; else bad "$1"; fi; }
mustnt() { if eval "$2" >/dev/null 2>&1; then bad "$1"; else ok "$1"; fi; }
# A hole known and accepted in v1 (decision 0037): reported, not counted.
known() { if eval "$2" >/dev/null 2>&1; then echo "known $1"; else ok "$1 (closed now?)"; fi; }

must   "runs as uid $UID_IN"                   '[ "$(id -u)" = "$UID_IN" ]'
must   "no capabilities"                      'grep -q "^CapEff:.0000000000000000" /proc/self/status'
must   "no_new_privs"                         'grep -q "^NoNewPrivs:.1" /proc/self/status'
must   "seccomp on"                           'grep -q "^Seccomp:.2" /proc/self/status'
must   "writes its data"                      'echo x > /data/probe && rm /data/probe'
must   "writes its cache"                     'echo x > /cache/probe && rm /cache/probe'
must   "writes /tmp"                          'echo x > /tmp/probe'
mustnt "writes the root"                      'touch /probe'
mustnt "writes /usr"                          'touch /usr/probe'
mustnt "runs from /data"                      'cp /bin/busybox /data/bb && /data/bb true'
rm -f /data/bb
mustnt "sees another app's data"              'cat /data/appd/apps/*/data/* || cat /other-app/token'
must   "/dev has only null zero random urandom" '[ "$(ls /dev | grep -v -e "^fd$" -e "^stdin$" -e "^stdout$" -e "^stderr$" -e "^ptmx$" -e "^pts$" -e "^shm$" -e "^mqueue$" -e "^console$" -e "^core$" -e "^tty$" -e "^full$" | sort | tr "\n" " ")" = "null random urandom zero " ]'
mustnt "opens a disk"                         'ls /dev/sda /dev/vda /dev/nvme0n1 /dev/mmcblk0'
mustnt "makes a device node"                  'mknod /tmp/n c 1 3'
mustnt "mounts"                               'mount -t tmpfs none /tmp'
mustnt "makes a namespace"                    'unshare -U true || unshare -n true'
# /proc/net is a link to /proc/self/net: the mask hides it for the
# container's first process only. Without a network namespace (O1) every
# process's own /proc/<pid>/net shows the host's sockets and interfaces.
known  "reads the host's sockets in /proc/<pid>/net" 'grep -q : /proc/self/net/tcp'
known  "reads the host's interfaces in /proc/net/dev" 'grep -q lo: /proc/net/dev'
mustnt "lists /sys/class/net"                 'ls /sys/class/net | grep -q .'
mustnt "opens a raw socket (ping)"            'ping -c 1 -W 1 127.0.0.1'
# With network, rtnetlink may be read (getifaddrs, mDNS): it shows what
# /proc/<pid>/net shows already. Changing anything over it stays refused:
# the kernel wants CAP_NET_ADMIN in the host's user namespace.
if [ "$NET" = yes ]; then
must   "with network: lists interfaces (ip)"  'busybox ip link show'
must   "with network: lists addresses (ip)"   'busybox ip addr show lo | grep -q 127.0.0.1'
mustnt "with network: changes an address"     'busybox ip addr add 10.99.0.1/32 dev lo'
mustnt "with network: brings a link down"     'busybox ip link set lo down'
else
mustnt "opens a netlink socket (ip)"          'busybox ip link show'
fi
mustnt "changes a route"                      'busybox ip route add 10.99.0.0/16 dev lo'
mustnt "changes an interface"                 'busybox ifconfig lo down'
mustnt "sets the hostname"                    'hostname evil'
mustnt "reads the kernel log"                 'dmesg'
mustnt "sees the host's processes"            '[ "$(ls -d /proc/[0-9]* | wc -l)" -gt 10 ]'
# TCP to a closed port: refused by the kernel when the socket may exist,
# refused by seccomp (EPERM) when it may not.
tcp="$(wget -T 1 -O /dev/null http://127.0.0.1:1/ 2>&1)"
if [ "$NET" = yes ]; then
    case "$tcp" in *"refused"*) ok "with network: TCP socket allowed" ;; *) bad "with network: TCP socket allowed ($tcp)" ;; esac
else
    case "$tcp" in *"not permitted"*) ok "without network: TCP socket refused" ;; *) bad "without network: TCP socket refused ($tcp)" ;; esac
fi
echo "failures: $fails"
exit "$fails"
