#!/usr/bin/env python3
"""Tailscale on the QEMU image, with your own account (decision 0059).

The box boots on a fresh data disk, goes through setup, then, driven like
a remote over QMP, as a viewer would:
  1. Settings > Network & internet > VPN > Add a VPN > Tailscale: netd
     downloads Tailscale's latest build (the VM needs the internet) and
     uses it; its page shows the sign-in code,
  2. the code, read off the screen with zbarimg, is printed (and written to
     <out-dir>/sign-in): sign in with it on your phone; the test waits up
     to an hour,
  3. connected: the page shows the account, the box's address, your
     devices; on the serial shell, tailscaled runs as its user with
     CAP_NET_ADMIN and CAP_NET_RAW only, tailscale0 has the box's address,
     /run/dns/resolv.conf has MagicDNS and your tailnet's domain, another
     device (--ping NAME) answers by its short name, and a name outside the
     tailnet is still found,
  4. the box is restarted on the same data disk (--resume starts here, on
     the disk of a run that signed in): Tailscale connects again
     by itself (Connect at startup), without signing in again,
  5. Remove Tailscale, confirmed: signed out, /data/tailscale emptied.
Screenshots and the serial log go to the output directory.
usage: tools/qemu-tailscale.py <images-dir> <out-dir> [--ping NAME]
"""

import argparse
import json
import os
import re
import socket
import subprocess
import sys
import time

_ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
_ap.add_argument("images", help="the images directory (output/qemu/images)")
_ap.add_argument("out", help="where screenshots and logs go")
_ap.add_argument("--ping", metavar="NAME", help="a device of your tailnet that is online and answers ping, by its short name")
_ap.add_argument("--resume", action="store_true",
                 help="boot the data disk of a run that signed in, from step 4")
ARGS = _ap.parse_args()
IMAGES, OUT = ARGS.images, os.path.abspath(ARGS.out)
os.makedirs(OUT, exist_ok=True)
QMP = os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/tmp"), "matte-tailscale-qmp.sock")
failures = []


def check(cond, what):
    print(("PASS " if cond else "FAIL ") + what, flush=True)
    if not cond:
        failures.append(what)
    return cond


class Qmp:
    def __init__(self, path):
        for _ in range(100):
            try:
                self.s = socket.socket(socket.AF_UNIX)
                self.s.connect(path)
                break
            except OSError:
                self.s.close()
                time.sleep(0.1)
        else:
            raise RuntimeError(f"QEMU's QMP socket {path} never accepted a connection")
        self.f = self.s.makefile("rw")
        json.loads(self.f.readline())
        self.cmd("qmp_capabilities")

    def cmd(self, name, **args):
        self.f.write(json.dumps({"execute": name, "arguments": args}) + "\n")
        self.f.flush()
        while True:
            msg = json.loads(self.f.readline())
            if "return" in msg or "error" in msg:
                return msg

    def key(self, *names):
        for n in names:
            self.cmd("send-key", keys=[{"type": "qcode", "data": n}], **{"hold-time": 60})
            time.sleep(0.45)

    def shot(self, name):
        ppm = os.path.join(OUT, name + ".ppm")
        self.cmd("screendump", filename=ppm)
        time.sleep(0.3)
        png = os.path.join(OUT, name + ".png")
        subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", ppm, png], check=False)
        os.remove(ppm)
        return png


class Box:
    """The VM: its screen and keys (QMP), its serial log and shell."""

    def __init__(self, data, boot):
        self.serial = os.path.join(OUT, f"serial-{boot}.log")
        if os.path.exists(QMP):
            os.remove(QMP)
        self.qemu = subprocess.Popen(
            [os.path.join(IMAGES, "run-qemu.sh"), "headless", "--qmp", QMP, "--data", data, "--mem", "2G"],
            stdin=subprocess.PIPE, stdout=open(self.serial, "w"), stderr=subprocess.STDOUT)
        self.q = Qmp(QMP)

    def text(self):
        with open(self.serial, errors="replace") as f:
            return f.read()

    def mark(self):
        return len(self.text())

    def wait(self, pattern, timeout, since=0):
        end = time.time() + timeout
        while time.time() < end:
            m = re.search(pattern, self.text()[since:])
            if m:
                return m
            time.sleep(0.3)
        return None

    def sh(self, cmd, timeout=30):
        """A command on the serial shell; its output."""
        n = str(time.time_ns())
        at = self.mark()
        self.qemu.stdin.write(f"\necho @@{n}; {cmd}; echo @@end{n}\n".encode())
        self.qemu.stdin.flush()
        m = self.wait(rf"(?s)\n@@{n}\r?\n(.*?)@@end{n}", timeout, at)
        return m.group(1).replace("\r", "") if m else ""

    def stop(self):
        self.sh("sync")
        self.qemu.kill()
        self.qemu.wait()


def qr(png):
    """The address in the QR code on screen, if any."""
    r = subprocess.run(["zbarimg", "-q", "--raw", png], capture_output=True, text=True)
    return r.stdout.strip()


def setup(box):
    """A new box: setup (as tools/qemu-smoke.py goes through it), on
    Ethernet, no time zone chosen."""
    q = box.q
    check(box.wait(r"setup: starting", 60), "setup opens on a new box")
    check(box.wait(r"apps: matte.settings drew its first frame", 30), "setup drew")
    time.sleep(1)
    at = box.mark()
    q.key("home")  # Home does nothing during setup
    time.sleep(0.5)
    q.key("ret")  # Start
    time.sleep(0.5)
    if box.wait(r"setup: step Keyboard", 1, at):
        q.key("ret")  # Continue (US)
        time.sleep(0.5)
    check(box.wait(r"setup: step Network", 5, at), "setup asks for the network")
    q.key("ret")  # Continue: eth0 is up
    time.sleep(0.5)
    q.key("up", "up", "ret")  # time zone: from the regions up to Continue
    for _ in range(6):
        if "setup: done" in box.text()[at:]:
            break
        time.sleep(0.5)
        q.key("ret")
    check(box.wait(r"setup: done", 10, at), "setup went through to the end")
    time.sleep(1.5)


def open_vpn(box):
    """Settings > Network & internet > VPN, from Home."""
    q = box.q
    at = box.mark()
    q.key("up", "up", "right", "ret")  # the top bar's Settings button
    check(box.wait(r"apps: matte.settings drew its first frame", 20, at), "Settings opened")
    time.sleep(1)
    # The categories, Network & internet (the first), its page to the
    # bottom: VPN is its last row.
    q.key("left", *["up"] * 8, "right", *["down"] * 40)
    time.sleep(0.5)
    q.shot("10-network-vpn-row")
    q.key("ret")
    time.sleep(0.8)


def address(box):
    """tailscale0's IPv4 address, if it has one."""
    m = re.search(r"inet (100\.[0-9.]+)/", box.sh("ip -4 addr show dev tailscale0 2>&1", 10))
    return m.group(1) if m else None


def joined(box, secs):
    for _ in range(secs):
        if address(box):
            return True
        time.sleep(1)
    return False


def tailnet_checks(box, phase):
    st = box.sh("for p in /proc/[0-9]*; do grep -q -- --tun=tailscale0 $p/cmdline 2>/dev/null && grep -E '^(Uid|CapEff|NoNewPrivs)' $p/status; done")
    print(st, flush=True)
    check("199998" in st and "0000000000003000" in st and re.search(r"NoNewPrivs:\s+1", st) is not None,
          f"{phase}: tailscaled runs as its user, CAP_NET_ADMIN and CAP_NET_RAW only")
    addr = address(box)
    print(f"tailscale0: {addr}", flush=True)
    check(addr is not None, f"{phase}: tailscale0 has the box's tailnet address")
    resolv = box.sh("cat /run/dns/resolv.conf")
    print(resolv, flush=True)
    check(re.search(r"^search \S+\.ts\.net$", resolv, re.M) is not None and "nameserver 100.100.100.100" in resolv,
          f"{phase}: resolv.conf has MagicDNS and the tailnet's domain")
    out = box.sh("nslookup example.com 2>&1 | tail -3")
    check(re.search(r"Address:?\s+[0-9a-f]*[.:][0-9a-f.:]+", out) is not None, f"{phase}: a name outside the tailnet is still found")
    if ARGS.ping:
        out = box.sh(f"ping -c 3 -W 5 {ARGS.ping} 2>&1 | tail -3", 40)
        print(out, flush=True)
        check(" 0% packet loss" in out or re.search(r"[123] packets received", out) is not None,
              f"{phase}: {ARGS.ping} answers by its short name, through the tunnel")


DATA = os.path.join(OUT, "data.ext4")
if not ARGS.resume:
    with open(DATA, "wb") as f:
        f.truncate(512 * 1024 * 1024)
    subprocess.run([os.path.join(IMAGES, "..", "host", "sbin", "mkfs.ext4"), "-F", "-q", "-L", "data", "-b", "4096",
                    "-O", "verity,quota,project", DATA], check=True)

box = None
try:
    if not ARGS.resume:
        box = Box(DATA, 1)
        q = box.q
        check(box.wait(r"first frame on screen", 60), "the shell drew its first frame")
        check(box.wait(r"eth0: 10\.0\.2\.15", 30), "netd configured eth0 over DHCP")
        setup(box)

        # ---- 1. Add a VPN > Tailscale
        open_vpn(box)
        q.shot("11-vpn-list")
        q.key("ret")  # Add a VPN: the only row of an empty list
        time.sleep(0.8)
        q.key("down", "down")  # From a USB drive, Type it in, [Tailscale]
        q.shot("12-add-a-vpn")
        at = box.mark()
        q.key("ret")
        time.sleep(3)
        q.shot("13-downloading")
        m = box.wait(r"tailscale: (\S+) installed", 600, at)
        check(m is not None, "netd downloaded and installed Tailscale's latest version")
        check(box.wait(r"tailscale: \S+ started", 30, at), "Tailscale is used once it is on the box")

        # ---- 2. Signing in
        url = ""
        for i in range(60):
            time.sleep(1)
            url = qr(q.shot("14-sign-in"))
            if url:
                break
        if not check(url.startswith("https://login.tailscale.com/"), "the page shows a sign-in code a phone can read"):
            sys.exit(1)
        with open(os.path.join(OUT, "sign-in"), "w") as f:
            f.write(url + "\n")
        print(f"SIGN IN AT: {url}", flush=True)
        if not check(joined(box, 3600), "signed in: the box joined the tailnet"):
            sys.exit(1)
        time.sleep(4)

        # ---- 3. Connected
        q.shot("15-connected")
        q.key(*["down"] * 6)
        q.shot("16-connected-devices")
        q.key(*["down"] * 20)
        q.shot("17-connected-bottom")
        tailnet_checks(box, "connected")
        st = box.sh("cat /data/settings.toml")
        check('vpn_active = "tailscale"' in st and 'vpn_at_startup = "tailscale"' in st,
              "it is the VPN in use, and at startup")
        box.stop()

    # ---- 4. Restarted
    box = Box(DATA, 2)
    q = box.q
    check(box.wait(r"first frame on screen", 60), "restarted: the shell drew")
    check(joined(box, 90), "restarted: Tailscale connected again by itself, no sign-in")
    tailnet_checks(box, "restarted")

    # ---- 5. Remove Tailscale
    time.sleep(2)
    open_vpn(box)
    q.key("ret")  # Tailscale, the first saved
    time.sleep(1)
    q.shot("20-tailscale-page")
    q.key(*["down"] * 6)
    q.shot("20a-tailscale-devices")
    q.key(*["down"] * 34)  # its last row: Remove Tailscale
    q.shot("21-remove-row")
    q.key("ret")
    time.sleep(0.8)
    q.shot("22-remove-confirm")
    at = box.mark()
    q.key("down", "ret")  # Cancel, [Remove]
    check(box.wait(r"tailscale: removed", 60, at), "Remove Tailscale: netd removed it")
    time.sleep(1)
    q.shot("23-removed")
    check(box.sh("ls -A /data/tailscale 2>/dev/null | wc -l").strip() == "0", "/data/tailscale is empty")
    check("tailscale0:" not in box.sh("ip link show dev tailscale0 2>&1"), "tailscale0 is gone")
    st = box.sh("cat /data/settings.toml")
    check("tailscale" not in st, "the settings no longer name it")
    box.stop()
finally:
    if box and box.qemu.poll() is None:
        box.qemu.kill()

print(f"{len(failures)} failed" if failures else "all passed", flush=True)
sys.exit(1 if failures else 0)
