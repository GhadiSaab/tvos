#!/usr/bin/env python3
"""Boot the QEMU image headless and drive it like a remote.

Checks, in order:
  1. tvos-init starts and the shell puts its first frame on screen; netd
     gets an address over DHCP (QEMU user networking: 10.0.2.15),
  2. Settings > Display: Resolution and Refresh rate switch the output
     (720p and 640x480 tried and not kept, 50 Hz kept, a change left
     unanswered goes back by itself), Match content frame rate set to Off,
  3. Wi-Fi: the test access point (services.d/wifi-testbed.toml) is joined
     through the UI, the password typed on the keyboard and never logged,
  4. Settings > System and Diagnostics, Quick settings,
  5. any USB keyboard and mouse hot-plugged over QMP is accepted (no
     allowlist): the keyboard drives the shell, the mouse is ignored,
  6. audio: the analog output, a USB audio device with its own setting
     (Stereo) and a name typed for it, Quick settings' audio output list,
     back to analog when
     unplugged,
  7. Bluetooth: the virtual speaker (services.d/bt-testbed.toml) found,
     paired and connected through the UI, and used as the audio output;
     the Bluetooth switch turns the adapter off and on, and the speaker
     comes back; with its Auto connect off it doesn't, until Connect;
     disconnected, choosing it in Quick settings connects it. A Bluetooth-style
     evdev remote opens Keyboard layout with KEY_OK, a gamepad picks French
     AZERTY with its hat and face button, and a keyboard types the speaker's name,
  8. a USB stick hot-plugged over QMP has its partitions mounted read-only
     and Files lists them, while the system disks (root, data) are never
     offered; a video on it plays to the end (frames on screen, sound on
     the Bluetooth speaker, the information panel), a broken file is
     refused; the VPN configuration on it is added in Settings and connects
     to the test server (services.d/vpn-testbed.toml), its key never
     logged; unplugging unmounts it,
  9. the notification history is cleared and the power-off button shuts
     the box down cleanly; settings, the audio device's setting and the
     Wi-Fi network are on the data partition, and the next boot starts at
     50 Hz, rejoins the network and connects the VPN by itself.
With JELLYFIN="address user password [search]" in the environment (a server whose
first film lasts 6 to 8 minutes, so that Jellyfin keeps a position 25 s in
and hasn't marked it watched; 10.0.2.2 is the host), Jellyfin is first
installed from the App Store (its latest release, so the VM needs the
internet), then set up through the UI, its first film played, stopped
and resumed.
`search` (a word in lower case) must find exactly one title, a film other
than the first: it is searched for and played from the results.
With ENCORE=path/to/tvos-encore-*.tar.gz (its tools/package.sh, built for
the box's glibc), Encore is put in /data/apps before the boot and checked:
it starts and shows its setup page's QR code, the page answers from the
host (a QEMU port forward), a key is sent from it (ENCORE_KEY, else a
made-up one), Soloist is downloaded from Spotify's CDN (the VM needs the
internet) and starts with Encore's libpulse.so.0. ENCORE_ONLY=1 stops
there (no other check). ENCORE_WAIT=seconds then leaves the box running
that long, driven by commands written to <out-dir>/ctl, for signing in by
hand. ENCORE_KEY="" waits for a key pasted on the setup page instead.
ENCORE_LAN=<this PC's IPv4 address on the home network> forwards Soloist's
Spotify Connect port and advertises it through Python's zeroconf package.
Open the forwarded setup URL from this PC, then pick the TV in Spotify
on a phone on that network. ENCORE_PLAYED=1 checks that the shell opened
an audio stream during the manual playback test.
The box boots on a fresh data disk in the output directory (the image's
own data.ext4, which `just run-qemu` uses, is left alone). Screenshots of
each step go to the output directory.

usage: tools/qemu-smoke.py <images-dir> <out-dir>
"""

from contextlib import contextmanager
import json
import os
import re
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.parse
import urllib.request

IMAGES, OUT = sys.argv[1], sys.argv[2]
os.makedirs(OUT, exist_ok=True)
QMP_DIR = tempfile.TemporaryDirectory(prefix="tvos-qmp-", dir=os.environ.get("XDG_RUNTIME_DIR"))
QMP = os.path.join(QMP_DIR.name, "qmp.sock")
SERIAL = os.path.join(OUT, "serial.log")
# The test VPN's private key, as tools/make-test-drive.sh writes it.
VPN_KEY = "uBhqbiTG+uLb7qVXQXj6ICzir+DYsyYSh/QiPQjNXmI="
failures = []


def check(cond, what):
    print(("PASS " if cond else "FAIL ") + what, flush=True)
    if not cond:
        failures.append(what)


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
        json.loads(self.f.readline())  # greeting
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
            self.chord(n)

    def chord(self, *names):
        self.cmd("send-key", keys=[{"type": "qcode", "data": n} for n in names], **{"hold-time": 60})
        time.sleep(0.45)

    def shot(self, name):
        ppm = os.path.join(OUT, name + ".ppm")
        self.cmd("screendump", filename=ppm)
        time.sleep(0.3)
        png = os.path.join(OUT, name + ".png")
        subprocess.run(["ffmpeg", "-loglevel", "error", "-y", "-i", ppm, png], check=False)
        os.remove(ppm)
        return png


def serial_text():
    with open(SERIAL, errors="replace") as f:
        return f.read()


def mark():
    """The serial log's length now: pass it as `since` to wait only for
    lines logged after this point (a line seen earlier doesn't count)."""
    return len(serial_text())


def wait_for(text, timeout, since=0):
    end = time.monotonic() + timeout
    while True:
        if text in serial_text()[since:]:
            return True
        if time.monotonic() >= end:
            return False
        time.sleep(0.2)


def wait_re(pattern, timeout, since=0):
    end = time.monotonic() + timeout
    while True:
        if re.search(pattern, serial_text()[since:]):
            return True
        if time.monotonic() >= end:
            return False
        time.sleep(0.2)


def install_jellyfin(q):
    """Install Jellyfin from the App Store: the official repository lists it,
    its latest release is found, downloaded, checked, unpacked, on Home."""
    at = mark()
    q.key("home", *["left"] * 4, "right", "right", "ret")  # Files, Settings, [App Store]
    check(wait_for("apps: tvos.store drew its first frame", 15, at), "App Store started as its own process and drew")
    check(wait_re(r"store: refreshing ", 10, at), "App Store: refreshing its repositories")
    time.sleep(3)
    q.shot("08d-store")
    q.key("ret")  # Jellyfin, the official repository's first app
    check(wait_re(r"store: tvos\.jellyfin: latest release \S+", 30, at), "App Store: Jellyfin's latest release found")
    time.sleep(0.5)
    q.shot("08d2-store-jellyfin")
    q.key("ret")  # Install
    check(wait_for("store: Install dev.dimmarr.jellyfin", 5, at), "App Store: installing Jellyfin")
    check(wait_for("store: Install dev.dimmarr.jellyfin: done", 180, at), "App Store: Jellyfin downloaded, checked and unpacked")
    check(wait_re(r"apps: \d+ \(.*tvos\.jellyfin", 10, at), "the shell read the apps again: Jellyfin is one")
    time.sleep(1)
    q.shot("08e-store-installed")
    q.key("esc", "esc")


def jellyfin(q, address, user, password, search=None):
    """Set Jellyfin up, play the first film, stop it, resume it; search."""
    def typed(text):
        for c in text:
            if c == ":":
                q.cmd("send-key", keys=[{"type": "qcode", "data": k} for k in ("shift", "semicolon")])
                time.sleep(0.45)
            else:
                q.key({".": "dot", "-": "minus"}.get(c, c))
        q.key("ret")

    at = mark()
    # Home's focus is where it was left: to the apps row's start first.
    q.key("home", *["left"] * 4, "right", "right", "right", "ret")  # Files, Settings, App Store, [Jellyfin]
    check(wait_for("apps: dev.dimmarr.jellyfin drew its first frame", 15, at), "Jellyfin started as its own process and drew")
    time.sleep(0.5)
    q.key("ret")
    typed(address)
    check(wait_for("jellyfin: server ", 30, at), "Jellyfin: the server answered")
    time.sleep(2)
    q.shot("08f-jellyfin-users")
    # "Type a user name and password" is the last row but two: the name is typed, so a server
    # that lists its users and one that hides them are tested alike.
    q.key(*["down"] * 12, "up", "up", "ret")
    typed(user)
    # The app asks for the password once it has the name.
    time.sleep(1.0)
    typed(password)
    check(wait_for("jellyfin: signed in", 20, at), "Jellyfin: signed in")
    check(password not in serial_text(), "Jellyfin: the password never appears in any log")
    time.sleep(4)
    q.shot("08g-jellyfin-films")
    q.key("right", "ret")
    time.sleep(2)
    q.shot("08h-jellyfin-film")
    at = mark()
    q.key("ret")
    check(wait_for("jellyfin: told Started", 30, at), "Jellyfin: the film plays")
    check(wait_for("player: the app gave an About", 5, at), "Jellyfin: the player got the film's About")
    time.sleep(25)
    q.shot("08i-jellyfin-playing")
    q.key("up", "ret")             # the first button: About
    time.sleep(1.5)
    q.shot("08i2-jellyfin-about")
    q.key("esc", "esc")            # the panel, the controls
    time.sleep(0.5)
    q.key("ret")                   # pause
    time.sleep(1)
    q.key("esc", "esc")            # hides the controls, still paused; stops
    check(wait_for("jellyfin: told Stopped", 15, at), "Jellyfin: told where it stopped")
    m = re.findall(r"told Stopped at (\d+) ms", serial_text()[at:])
    stopped = int(m[0]) if m else 0
    check(stopped > 10_000, f"Jellyfin: stopped at {stopped} ms")
    time.sleep(2)
    q.shot("08j-jellyfin-resume")
    at = mark()
    q.key("ret")                   # Resume from
    check(wait_for("jellyfin: told Started", 30, at), "Jellyfin: the film resumes")
    time.sleep(5)
    q.shot("08k-jellyfin-resumed")
    q.key("esc")
    if not wait_for("jellyfin: told Stopped", 3, at):
        q.key("esc")               # the first one hid the controls
    check(wait_for("jellyfin: told Stopped", 15, at), "Jellyfin: stopped again")
    m = re.findall(r"told Stopped at (\d+) ms", serial_text()[at:])
    check(bool(m) and int(m[0]) >= stopped, f"Jellyfin: resumed where it stopped {m}")
    if search:
        time.sleep(1.5)
        q.key("esc", "esc", "up", "ret")  # the film's page, the posters, Films, [Search]: the keyboard
        time.sleep(0.5)
        at = mark()
        typed(search + "zzz")
        check(wait_for("jellyfin: search: 0 found", 10, at), "Jellyfin: a search that finds nothing")
        time.sleep(0.6)
        q.shot("08l-jellyfin-search-none")
        q.key("ret")                   # the bar kept the focus: change what was typed
        time.sleep(0.5)
        at = mark()
        # Enter submits after a character typed (after the arrows or only
        # erasing, it presses the focused key): the last letter again.
        q.key(*["backspace"] * 4)
        typed(search[-1])
        check(wait_for("jellyfin: search: 1 found", 10, at), "Jellyfin: the search finds its title")
        time.sleep(2)
        q.shot("08m-jellyfin-search-results")
        at = mark()
        q.key("ret")                   # the focus went to the result
        time.sleep(2)
        q.shot("08n-jellyfin-search-film")
        q.key("ret")
        # From its start: the first film would resume.
        check(wait_for("jellyfin: told Started at 0 ms", 30, at), "Jellyfin: the film found plays")
        time.sleep(4)
        q.shot("08o-jellyfin-search-playing")
        at = mark()
        q.key("esc")
        if not wait_for("jellyfin: told Stopped", 3, at):
            q.key("esc")
        check(wait_for("jellyfin: told Stopped", 15, at), "Jellyfin: the film found was stopped")
        time.sleep(1.5)
        q.key("esc")
        time.sleep(1)
        q.shot("08p-jellyfin-search-back")
        check(search + "zzz" not in serial_text(), "Jellyfin: what is searched never appears in any log")
    check("Token=" not in serial_text(), "Jellyfin: the token never appears in any log")


ENCORE_ID = "dev.ghadisaab.encore"


def make_data(package):
    with open(DATA, "wb", opener=lambda path, flags: os.open(path, flags, 0o600)) as f:
        # Allow room for Soloist's binary and its playback cache.
        f.truncate((512 if package else 64) * 1024 * 1024)
    with tempfile.TemporaryDirectory(prefix="tvos-smoke-data-") as root:
        populate = []
        if package:
            app = os.path.join(root, "apps", ENCORE_ID)
            os.makedirs(app)
            with tarfile.open(package) as archive:
                archive.extractall(app, filter="data")
            populate = ["-d", root]
        subprocess.run([os.path.join(HOST, "mkfs.ext4"), "-F", "-q", "-L", "data",
                        "-E", "root_owner=0:0", *populate, DATA], check=True)


def debugfs_cat(path):
    r = subprocess.run([os.path.join(HOST, "debugfs"), "-R", f"cat {path}", DATA],
                       capture_output=True, text=True, errors="replace")
    return r.stdout


def dns_name(msg, i):
    """A DNS name at `i` (compression followed); the name, where it ends."""
    labels, end = [], None
    for _ in range(64):
        n = msg[i]
        if n & 0xC0 == 0xC0:
            end = end or i + 2
            i = ((n & 0x3F) << 8) | msg[i + 1]
            continue
        if n == 0:
            return ".".join(labels), end or i + 1
        labels.append(msg[i + 1:i + 1 + n].decode(errors="replace"))
        i += 1 + n
    raise ValueError("a DNS name that never ends")


def connect_service(pcap):
    """Soloist's Spotify Connect service, from the VM's mDNS packets in a
    QEMU filter-dump: {instance, port, txt}, or None."""
    try:
        data = open(pcap, "rb").read()
    except OSError:
        return None
    found, i = {}, 24
    while i + 16 <= len(data):
        caplen = int.from_bytes(data[i + 8:i + 12], "little")
        frame, i = data[i + 16:i + 16 + caplen], i + 16 + caplen
        if len(frame) < 42 or frame[12:14] != b"\x08\x00" or frame[23] != 17:
            continue
        ip = 14 + (frame[14] & 0x0F) * 4
        if int.from_bytes(frame[ip:ip + 2], "big") != 5353:
            continue
        msg = frame[ip + 8:]
        try:
            counts = [int.from_bytes(msg[4 + 2 * k:6 + 2 * k], "big") for k in range(4)]
            j = 12
            for _ in range(counts[0]):
                j = dns_name(msg, j)[1] + 4
            for _ in range(sum(counts[1:])):
                name, j = dns_name(msg, j)
                rtype, rdlen = int.from_bytes(msg[j:j + 2], "big"), int.from_bytes(msg[j + 8:j + 10], "big")
                rdata, j = msg[j + 10:j + 10 + rdlen], j + 10 + rdlen
                if "_spotify-connect._tcp" not in name:
                    continue
                if rtype == 33:  # SRV
                    found["instance"], found["port"] = name, int.from_bytes(rdata[4:6], "big")
                elif rtype == 16:  # TXT
                    txt, k = {}, 0
                    while k < len(rdata):
                        n = rdata[k]
                        kv = rdata[k + 1:k + 1 + n].decode(errors="replace")
                        k += 1 + n
                        if "=" in kv:
                            a, b = kv.split("=", 1)
                            txt[a] = b
                    found["txt"] = txt
        except (IndexError, ValueError):
            continue
    return found if "port" in found else None


def forward(q, bind, host_port, guest_port):
    r = q.cmd("human-monitor-command", **{"command-line": f"hostfwd_add net0 tcp:{bind}:{host_port}-:{guest_port}"})
    return "error" not in r and not r.get("return")


def free_port(bind):
    with socket.socket() as s:
        s.bind((bind, 0))
        return s.getsockname()[1]


@contextmanager
def spotify_advertisement(q, lan, service):
    from zeroconf import IPVersion, ServiceInfo, Zeroconf

    host_port = free_port(lan)
    check(forward(q, lan, host_port, service["port"]),
          f"Connect port forwarded from {lan}:{host_port} to guest port {service['port']}")
    info = ServiceInfo("_spotify-connect._tcp.local.", service["instance"] + ".",
                       addresses=[socket.inet_aton(lan)], port=host_port,
                       properties=service["txt"], server="encore-qemu.local.")
    with Zeroconf(interfaces=[lan], ip_version=IPVersion.V4Only) as mdns:
        mdns.register_service(info)
        print(f"     Spotify Connect advertised on Wi-Fi at {lan}:{host_port}", flush=True)
        yield


def control(q, seconds):
    """Leave the box up `seconds`, taking commands from OUT/ctl (a FIFO):
    `key <qcode>...`, `shot <name>`, `stop`."""
    fifo = os.path.join(OUT, "ctl")
    if os.path.exists(fifo):
        os.remove(fifo)
    os.mkfifo(fifo)
    print(f"     the box stays up {seconds} s; commands to {fifo} (key <qcode>..., shot <name>, stop)", flush=True)
    fd = os.open(fifo, os.O_RDONLY | os.O_NONBLOCK)
    keep = os.open(fifo, os.O_WRONLY)  # never EOF while nobody writes
    until, buf = time.time() + seconds, b""
    try:
        while time.time() < until:
            try:
                chunk = os.read(fd, 4096)
            except BlockingIOError:
                chunk = b""
            buf += chunk
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                words = line.decode().split()
                if not words:
                    continue
                if words[0] == "key":
                    q.key(*words[1:])
                elif words[0] == "shot" and len(words) > 1:
                    print(f"     shot {q.shot(words[1])}", flush=True)
                elif words[0] == "stop":
                    return
            if not chunk:
                time.sleep(0.1)
    finally:
        os.close(fd)
        os.close(keep)
        os.remove(fifo)


def encore(q, key):
    """Open Encore and submit a test key or wait for a key from the user."""
    bind = "127.0.0.1"
    at = mark()
    q.key("home", *["left"] * 5, *["right"] * 4, "ret")  # Files, Discs, Settings, App Store, [Encore]
    check(wait_for(f"apps: {ENCORE_ID} drew its first frame", 15, at), "Encore started as its own process and drew")
    url = None
    for _ in range(20):
        time.sleep(1)
        png = q.shot("20-encore-setup")
        r = subprocess.run(["zbarimg", "-q", "--raw", png], capture_output=True, text=True)
        url = r.stdout.strip() or None
        if url:
            break
    m = re.fullmatch(r"http://(10\.0\.2\.15):(\d+)/([0-9a-f]{24})", url or "")
    check(m is not None, f"Encore: its QR code holds the setup page's address on the LAN ({url})")
    if not m:
        return None
    port, token = int(m.group(2)), m.group(3)
    host_port = free_port(bind)
    check(forward(q, bind, host_port, port), f"port forward {bind}:{host_port} -> setup page")
    page = f"http://{bind}:{host_port}/{token}"
    print(f"     Encore's setup page: {page}", flush=True)
    try:
        body = urllib.request.urlopen(page, timeout=10).read().decode()
        check('name="key"' in body or "name=key" in body, "Encore: the setup page answers with its form")
    except OSError as e:
        check(False, f"Encore: the setup page answers ({e})")
    at = mark()
    if key is not None:
        data = urllib.parse.urlencode({"key": key}).encode()
        try:
            body = urllib.request.urlopen(page, data=data, timeout=10).read().decode()
            check("look like a key" not in body, "Encore: the key sent from the page is taken")
        except OSError as e:
            check(False, f"Encore: the key sent from the page ({e})")
    else:
        with open(os.path.join(OUT, "setup-url"), "w") as f:
            f.write(page + "\n")
        print(f"     waiting up to 30 min for a key pasted on {page}", flush=True)
    saved = wait_for("encore: a new key was saved", 10 if key is not None else 1800, at)
    check(saved, "Encore: the key saved")
    if key is not None:
        check(key not in serial_text(), "Encore: the key never appears in any log")
    q.cmd("human-monitor-command", **{"command-line": f"hostfwd_remove net0 tcp:{bind}:{host_port}"})
    return at if saved else None


def encore_start(q, at, lan):
    if not lan:
        encore_download(q, at)
        return None

    # Capture only after the setup POST has finished. Remove the capture
    # before advertising the device for a phone to connect.
    with tempfile.TemporaryDirectory(prefix="tvos-encore-mdns-") as temp:
        pcap = os.path.join(temp, "net.pcap")
        r = q.cmd("object-add", **{"qom-type": "filter-dump", "id": "encore-mdns", "netdev": "net0", "file": pcap})
        check("error" not in r, "QEMU started capturing the guest's mDNS packets")
        if "error" in r:
            return None
        service = None
        try:
            encore_download(q, at)
            end = time.monotonic() + 30
            while time.monotonic() < end:
                service = connect_service(pcap)
                if service:
                    break
                time.sleep(0.5)
        finally:
            q.cmd("object-del", id="encore-mdns")
    check(service is not None, f"Soloist announces Spotify Connect over mDNS ({service})")
    return service


def encore_download(q, at):
    time.sleep(2)
    q.shot("21-encore-downloading")
    check(wait_re(r"encore: a new Soloist is in place|encore: Soloist is up to date", 180, at),
          "Encore: Soloist downloaded from Spotify's CDN")
    time.sleep(5)
    q.shot("22-encore-after-key")


HOST = os.path.join(IMAGES, "..", "host", "sbin")
# Factory settings every run, on a data disk of our own: the image's
# data.ext4 is the one `just run-qemu` uses.
DATA = os.path.join(OUT, "data.ext4")
ENCORE = os.environ.get("ENCORE")
make_data(ENCORE)

if os.path.exists(QMP):
    os.remove(QMP)
env = dict(os.environ, QMP_SOCKET=QMP, DATA_DISK=DATA)
start = time.time()
qemu = subprocess.Popen(
    [os.path.join(IMAGES, "run-qemu.sh"), "headless"],
    stdin=subprocess.PIPE,
    stdout=open(SERIAL, "w"),
    stderr=subprocess.STDOUT,
    env=env,
)
try:
    q = Qmp(QMP)
    check(wait_for("first frame on screen", 30), "shell drew its first frame")
    boot = time.time() - start
    print(f"     boot to first frame: {boot:.1f} s (wall clock, includes QEMU start)")
    q.shot("01-splash")
    time.sleep(1.5)
    check(wait_for("eth0: 10.0.2.15", 20), "netd configured eth0 over DHCP")
    time.sleep(1)
    q.shot("02-home")

    if ENCORE:
        key = os.environ.get("ENCORE_KEY", "smoke-test-made-up-key-0123456789") or None
        lan = os.environ.get("ENCORE_LAN")
        at = encore(q, key)
        service = encore_start(q, at, lan) if at is not None else None
        if at is not None:
            check(wait_for("encore: GetState", 10, at), "Encore: talks to Soloist over its WebSocket")
        if os.environ.get("ENCORE_ONLY"):
            wait = int(os.environ.get("ENCORE_WAIT", "0"))
            if wait and service:
                with spotify_advertisement(q, lan, service):
                    control(q, wait)
            elif wait and not lan:
                control(q, wait)
            q.key("home")
            q.key("compose")
            q.key("down")
            q.shot("23-encore-quick-power-off")
            q.key("ret")
            try:
                qemu.wait(timeout=15)
            except subprocess.TimeoutExpired:
                qemu.kill()
                qemu.wait()
                check(False, "box powered off cleanly")
            log = debugfs_cat(f"/app-data/{ENCORE_ID}/soloist.log")
            with open(os.path.join(OUT, "soloist.log"), "w") as f:
                f.write(log)
            check(re.search(r"api: websocket server listening on 127\.0\.0\.1:\d+", log) is not None,
                  "Soloist: started, its WebSocket on a free port of 127.0.0.1")
            if os.environ.get("ENCORE_PLAYED"):
                check("Encore PulseAudio: sample format:" in log, "Soloist: the PulseAudio bridge logs its PCM format")
                check(wait_re(r"audio: a stream for app run \d+, \d+ Hz, \d+ channels", 0), "the shell opened an audio stream for Encore")
                check(wait_re(r"player info: opened audio-\d+-\d+ .*audio Some\(\(\"pcm_s16le\"", 0),
                      "the player opened Encore's PCM stream")
            print(f"\n{len(failures)} failure(s); screenshots, serial.log and soloist.log in {OUT}")
            sys.exit(1 if failures else 0)

    q.key("right", "right")
    q.shot("03-home-apps-focus")
    launched = mark()
    q.key("up", "right", "ret")  # the top bar's Settings button
    check(wait_for("apps: tvos.settings drew its first frame", 15, launched), "Settings started as its own process and drew")
    time.sleep(0.6)
    q.shot("05-settings-display")
    # Resolution, on its own screen: every resolution the simulated TV
    # offers (1080p, 720p, 640x480). Try 720p: new scanout buffers, the
    # menus scaled to 2/3; then "Go back". Then 640x480 (4:3): the menus
    # centred with bars.
    q.key("ret")
    time.sleep(0.4)
    q.shot("05r-choice-resolution")
    at = mark()
    q.key("down", "down", "ret")  # Auto, 1080p, [720p]
    check(wait_for("display: trying 720p 60 Hz", 5, at) and wait_for("display: now 720p 60 Hz", 3, at),
          "output switched to 720p")
    time.sleep(1)
    q.shot("05s-keep-720p")
    at = mark()
    q.key("ret")  # "Go back" has the focus
    check(wait_for("display: back to 1080p 60 Hz (not kept)", 5, at), "720p not kept: back to 1080p")
    time.sleep(0.5)
    at = mark()
    q.key("ret", "down", "down", "down", "ret")  # Auto, 1080p, 720p, [640 x 480]
    check(wait_for("display: now 640 × 480 60 Hz", 5, at), "output switched to 640x480")
    time.sleep(1)
    q.shot("05t-keep-640x480")
    at = mark()
    q.key("ret")
    check(wait_for("display: back to 1080p 60 Hz (not kept)", 5, at), "640x480 not kept: back to 1080p")
    time.sleep(0.5)
    # Change a setting on its own screen: Match content frame rate -> Off.
    # virtio-gpu has no VRR, so "Seamless only" is listed greyed out with
    # the reason, and Down skips it.
    q.key("down", "down", "down", "down", "ret")  # Resolution, Refresh rate, HDR, Tone mapping, [Match]
    time.sleep(0.4)
    q.shot("05a-choice-frame-rate")
    q.key("down", "ret")
    q.shot("05b-setting-changed")
    # Refresh rate, on its own screen: the simulated TV offers 1080p at
    # 23.976 ... 120 Hz.
    q.key("up", "up", "up", "ret")
    time.sleep(0.4)
    q.shot("05c-choice-refresh-rate")
    at = mark()
    q.key(*["down"] * 6, "ret")  # fastest first: Auto, 120, 119.88, 100, 60, 59.94, [50]
    check(wait_for("display: trying 1080p 50 Hz", 5, at) and wait_for("display: now 1080p 50 Hz", 3, at),
          "output switched to 50 Hz")
    time.sleep(0.5)
    q.shot("05d-keep-50hz")
    q.key("up", "ret")  # Keep
    time.sleep(0.5)
    q.shot("05e-refresh-kept")
    # Try 24 Hz and leave the question unanswered: it must come back alone.
    at = mark()
    q.key("ret")
    q.key("down", "down", "down", "down", "ret")  # from 50 Hz down to 24 Hz
    check(wait_for("display: trying 1080p 24 Hz", 5, at), "output switched to 24 Hz")
    check(wait_for("display: back to 1080p 50 Hz (no answer)", 20, at), "unanswered change went back to 50 Hz")
    q.key("left", "up", "ret")
    time.sleep(0.5)
    q.shot("06-settings-network")

    # Wi-Fi: join the test access point (QEMU's second simulated radio)
    # through the UI, typing the password on the (emulated) keyboard.
    check(wait_for("wifi: in range: TVOS-Test", 30), "Wi-Fi scan found the test access point")
    time.sleep(1.0)
    q.key("down", "ret")           # the Wi-Fi switch, then the only network: TVOS-Test
    time.sleep(0.5)
    q.shot("06b-wifi-password")
    q.key(*list("tvostest1234"))   # typed like a real keyboard (evdev text keys)
    q.shot("06c-wifi-typed")
    q.key("ret")                   # Enter submits
    check(wait_for("wifi: connected to TVOS-Test", 20), "iwd joined TVOS-Test (WPA2) with the typed password")
    check(wait_for("wlan0: 192.168.77.10", 20), "netd got an address on wlan0 over DHCP")
    time.sleep(1.5)
    q.shot("06d-wifi-connected")  # Ethernet is connected too: "Ethernet is used first"
    check("tvostest1234" not in serial_text(), "the password never appears in any log")
    # The Wi-Fi switch (the first row): off powers the radio down, on brings
    # it back and iwd rejoins the saved network by itself.
    q.key(*["up"] * 12)          # up to the top (focus stops there)
    at = mark()
    q.key("ret")
    check(wait_for("wifi: wlan0 off", 5, at), "Wi-Fi switched off")
    time.sleep(1.5)
    q.shot("06e-wifi-off")
    at = mark()
    q.key("ret")
    check(wait_for("wifi: wlan0 on", 5, at), "Wi-Fi switched on")
    check(wait_for("wlan0: 192.168.77.10", 30, at), "back on, it rejoined TVOS-Test and got its address")
    time.sleep(1.0)
    q.key("left")
    for _ in range(5):  # Display, Sound, Remotes & devices, Accessibility, [System]
        q.key("down")
    q.key("ret")
    time.sleep(0.5)
    q.shot("07-settings-system")
    # Diagnostics: the simulated TV's EDID and the HD-Audio line out.
    q.key("left", "down", "right")
    time.sleep(0.5)
    q.shot("07b-diagnostics")
    q.key(*["down"] * 22)
    time.sleep(0.5)
    q.shot("07c-diagnostics-scrolled")
    q.key("esc", "esc")

    if os.environ.get("JELLYFIN"):
        install_jellyfin(q)
        jellyfin(q, *os.environ["JELLYFIN"].split())
    else:
        print("SKIP Jellyfin: set JELLYFIN=\"address user password [search]\"", flush=True)

    q.key("home")
    q.key("compose")
    q.shot("09-quick-settings")

    # Any USB keyboard or mouse: accepted without a list. The keyboard
    # becomes an input device of the shell; the mouse is connected but the
    # shell has no use for it.
    q.key("esc")
    r = q.cmd("device_add", driver="usb-kbd", id="kbd0")
    check("error" not in r, "USB keyboard attached")
    r = q.cmd("device_add", driver="usb-mouse", id="mouse0")
    check(wait_for("connected 0627:0001 (QEMU USB Keyboard", 10), "devd accepted the USB keyboard")
    check(wait_for("USB Keyboard, Keyboard)", 10), "the shell reads the USB keyboard")
    check(wait_for("connected 0627:0001 (QEMU USB Mouse", 10), "devd accepted the USB mouse")
    time.sleep(0.5)
    q.shot("09b-toast-keyboard-connected")
    q.cmd("device_del", id="kbd0")
    q.cmd("device_del", id="mouse0")

    # Analog output: QEMU's HD-Audio codec (no jack sensing) is found and
    # unmuted at boot.
    check(wait_for("analog playback at 70%", 5) and wait_for("output analog:", 5),
          "audiod found and unmuted the analog output")
    # Sound: a USB audio device (QEMU's usb-audio) gets its own settings.
    # Settings > Sound > the device > Surround sound > Stereo.
    r = q.cmd("device_add", driver="usb-audio", id="audio0", audiodev="snd0")
    check("error" not in r, "USB audio device attached")
    check(wait_for("audiod info: output usb:", 15), "audiod found the USB audio device")
    check(wait_for("QEMU USB Audio, hw:1,0) [active]", 5), "the USB audio device is in use (plugged in last)")
    time.sleep(2.5)  # the shell's next audiod poll
    launched = mark()
    q.key("home", "up", "right", "ret", "left", "down", "right")  # Settings > Sound
    check(wait_for("apps: tvos.settings drew its first frame", 15, launched), "Settings started as its own process and drew")
    time.sleep(0.6)
    q.shot("09c-settings-sound")
    q.key("down", "ret")  # the device's page (in use: first in the list)
    time.sleep(0.4)
    q.shot("09d-sound-device")
    # Its name: typed on the keyboard, saved with Enter; shown everywhere.
    q.key("down", "ret")  # Connection, [Name]: the keyboard screen
    time.sleep(0.4)
    # Halfway, the symbols and Back: the letters again, the text kept.
    q.key(*list("kitc"), "down", "down", "down", "ret")  # q, [?123]
    q.shot("09d1-keyboard-symbols")
    q.key("esc", *list("hen"), "ret")
    time.sleep(0.4)
    q.shot("09d2-sound-device-renamed")
    q.key("down", "ret", "down", "down", "ret")  # Name, [Surround sound]: Auto, PCM, [Stereo]
    time.sleep(0.4)
    q.shot("09e-sound-device-stereo")
    q.key("compose", "right", "ret")  # Quick settings > Audio output: the device list
    time.sleep(0.5)
    q.shot("09f-quick-audio-output")
    q.key("esc", "esc")
    q.cmd("device_del", id="audio0")
    n = serial_text().count("(Analog, Line out, hw:0,0) [active]")
    end = time.time() + 10
    while time.time() < end and serial_text().count("(Analog, Line out, hw:0,0) [active]") == n:
        time.sleep(0.2)
    check(serial_text().count("(Analog, Line out, hw:0,0) [active]") > n, "USB audio unplugged: sound back on the analog output")
    q.key("home")

    # Bluetooth: two virtual controllers (btvirt); the second one is "TVOS
    # Test Speaker" (services.d/bt-testbed.toml). Settings > Remotes &
    # devices > Pair a new device scans while open; OK on the speaker pairs
    # and connects it, and it becomes the active audio output.
    check(wait_for("bt: connected to bluetoothd", 5) and wait_for("bt: adapter /org/bluez/hci0", 10),
          "btd registered its agent and found the box's adapter")
    launched = mark()
    q.key("up", "right", "ret", "left", "down", "down")  # Settings > Remotes & devices
    check(wait_for("apps: tvos.settings drew its first frame", 15, launched), "Settings started as its own process and drew")
    time.sleep(1.0)
    q.key("right", "down", "ret")  # Pair a new device, under the Bluetooth switch
    check(wait_for("bt: found TVOS Test Speaker", 30), "the scan found the virtual speaker")
    time.sleep(1.5)
    q.shot("09g-bluetooth-found")
    q.key("ret")                   # its row, the first; OK pairs
    check(wait_for("bt: paired TVOS Test Speaker", 30), "paired with the speaker")
    check(wait_for("bt: connected TVOS Test Speaker", 30), "connected to the speaker")
    check(wait_for("(Bluetooth, TVOS Test Speaker, bluealsa:DEV=", 15) and
          re.search(r"TVOS Test Speaker, bluealsa:DEV=[0-9A-F:]+,PROFILE=a2dp\) \[active\]", serial_text()) is not None,
          "the speaker is an audio output, in use (connected last)")
    # The speaker's bluez-alsa has the box's codecs but no LDAC decoder:
    # Auto takes the next in bluetooth.toml's order (decision 0021).
    check(wait_re(r"TVOS Test Speaker, bluealsa:DEV=\S+\) \[active\]: .*codec aptX-HD of \[", 15),
          "Auto picked aptX HD, the best codec both sides take")
    q.key("left")                  # back to Remotes & devices, the speaker paired
    time.sleep(1.5)
    q.shot("09h-bluetooth-paired")
    # The Bluetooth switch (the first row): off powers the adapter down and
    # the speaker disconnects; on, btd asks it to come back.
    q.key(*["up"] * 6)             # up to the top (focus stops there)
    at = mark()
    q.key("ret")
    check(wait_for("bt: adapter off", 5, at), "Bluetooth switched off")
    check(wait_for(") not connected", 10, at), "the speaker disconnected")
    time.sleep(1.5)
    q.shot("09i-bluetooth-off")
    at = mark()
    q.key("ret")
    check(wait_for("bt: adapter on", 5, at), "Bluetooth switched on")
    check(wait_for("bt: reconnected TVOS Test Speaker", 30, at), "back on, the speaker reconnected")
    check(wait_for("PROFILE=a2dp) [active]", 15, at), "and it is the audio output again")
    time.sleep(1.0)
    # Auto connect, on the speaker's page: off, it stays connected, but
    # Bluetooth off and on doesn't bring it back; Connect does; on again.
    q.key("down", "ret")           # the speaker's row: its page
    time.sleep(0.5)
    at = mark()
    q.key("down", "ret")           # Status, [Auto connect]
    check(wait_for("bt: TVOS Test Speaker: auto connect off", 5, at), "auto connect off")
    time.sleep(2.0)
    check("disconnected" not in serial_text()[at:], "the speaker stays connected")
    q.shot("09j-bluetooth-device")
    # Its profiles (decision 0021): Remote control off disconnects AVRCP;
    # on again connects it.
    at = mark()
    q.key("down", "down", "down", "ret")  # Auto connect, Disconnect, Audio, [Remote control]
    check(wait_for("bt: TVOS Test Speaker: remote off", 10, at), "Remote control switched off on the speaker")
    at = mark()
    q.key("ret")
    check(wait_re(r"bt: TVOS Test Speaker: (remote on|can't connect remote)", 15, at), "and on again")
    time.sleep(1.0)
    q.key("left", "up")            # back to the list, the Bluetooth switch
    at = mark()
    q.key("ret")
    check(wait_for(") not connected", 10, at), "Bluetooth off: the speaker disconnected")
    q.key("ret")
    check(wait_for("bt: adapter on", 5, at), "Bluetooth on again")
    time.sleep(10)
    check("bt: reconnected TVOS Test Speaker" not in serial_text()[at:], "auto connect off: the speaker isn't brought back")
    q.key("down", "ret")           # the speaker's page
    time.sleep(0.5)
    at = mark()
    q.key("down", "down", "ret")   # Status, Auto connect, [Connect]
    check(wait_for(") connected", 30, at), "Connect brings it back")
    check("connected by itself" not in serial_text()[at:], "and btd lets that connection stand")
    q.key("up", "ret")             # [Auto connect] on again
    check(wait_for("bt: TVOS Test Speaker: auto connect on", 5, at), "auto connect on")
    check(wait_for("PROFILE=a2dp) [active]", 15, at), "the speaker is the audio output again")
    time.sleep(1.0)
    # Disconnected, it is still in Quick settings' audio output list, and
    # choosing it there connects it.
    at = mark()
    q.key("down", "ret")           # Status, Auto connect, [Disconnect]
    check(wait_for(") not connected", 10, at), "the speaker disconnected")
    time.sleep(2.5)                # the shell's next audiod poll
    q.key("home", "compose", "right", "ret")  # Quick settings > Audio output
    time.sleep(0.5)
    q.shot("09k-quick-audio-bluetooth")
    at = mark()
    # Auto, Line out, [TVOS Test Speaker] (focus skips the unplugged USB
    # device, which can't be chosen)
    q.key("down", "down", "ret")
    check(wait_for("bt: connecting TVOS Test Speaker", 5, at), "choosing the speaker asks btd to connect it")
    check(wait_for(") connected", 30, at), "the speaker connected")
    check(wait_for("PROFILE=a2dp) [active]", 15, at), "and sound goes to it")
    q.key("esc", "esc")
    time.sleep(1.0)
    q.key("home")

    # Open the layout choice with a remote which advertises KEY_OK but no
    # KEY_ENTER. Choose French through a gamepad hat and its South button.
    launched = mark()
    q.key("home", "up", "right", "ret", "left", "down", "down", "right")
    check(wait_for("apps: tvos.settings drew its first frame", 15, launched), "Settings started as its own process and drew")
    q.key(*["down"] * 30)  # Keyboard layout is always the last row
    input_bin = os.path.join(OUT, "input-fixture")
    subprocess.run([os.path.join(HOST, "..", "bin", "x86_64-linux-gcc"),
                    "-Wall", "-Wextra", "-Werror", "-Os", "-s",
                    os.path.join(os.path.dirname(__file__), "qemu-input.c"), "-o", input_bin], check=True)
    # Send the fixture as a raw, read-only USB disk. The guest console
    # only has to copy and run it.
    with open(input_bin, "r+b") as f:
        size = f.seek(0, os.SEEK_END)
        f.truncate((size + 511) // 512 * 512)
    q.cmd("blockdev-add", **{"driver": "raw", "node-name": "input-fixture",
                             "file": {"driver": "file", "filename": input_bin, "read-only": True}, "read-only": True})
    r = q.cmd("device_add", driver="usb-storage", id="input0", drive="input-fixture")
    check("error" not in r, "input fixture disk attached")
    at = mark()
    qemu.stdin.write(b"\nfor i in 1 2 3 4 5; do [ -b /dev/sda ] && break; sleep 1; done\n"
                     b"dd if=/dev/sda of=/run/input-fixture && chmod +x /run/input-fixture\n"
                     b"/run/input-fixture remote && /run/input-fixture gamepad && echo 'input fixture' 'done'\n")
    qemu.stdin.flush()
    check(wait_for("Smoke Bluetooth remote, Remote)", 10, at), "the shell opens a remote with KEY_OK and no Enter")
    check(wait_for("Smoke gamepad, Gamepad)", 10, at), "the shell opens a gamepad with a hat")
    check(wait_for("input fixture done", 10, at), "the guest sent remote and gamepad events through evdev")
    q.cmd("device_del", id="input0")
    at = mark()
    qemu.stdin.write(b"grep 'keyboard_layout' /data/settings.toml\n")
    qemu.stdin.flush()
    check(wait_for('keyboard_layout = "french"', 5, at), "remote OK and gamepad hat and OK selected French AZERTY")
    q.key("esc", "home")

    # The speaker is still the active output. Its Name field shows that
    # the physical position for Q now types A, and the number row types é.
    launched = mark()
    q.key("up", "right", "ret", "left", "down", "right")  # Settings > Sound
    check(wait_for("apps: tvos.settings drew its first frame", 15, launched), "Settings started as its own process and drew")
    q.key("down", "ret", "down", "ret")  # active output > Name
    q.key("c", "q", "f", "2", "caps_lock", "2", "caps_lock")
    q.chord("ctrl", "h")  # emits neither text nor the Home shortcut
    q.chord("ctrl", "alt", "0")  # AltGr+0 types @ in AZERTY
    q.key("ret")
    q.shot("09l-azerty-device-name")
    # Its Codec, under Name: AAC (16 bits, which the video below checks).
    at = mark()
    q.key("down", "ret")  # Codec: Auto, aptX-HD, aptX, [AAC], SBC, FastStream
    time.sleep(0.4)
    q.shot("09m-bluetooth-codec")
    q.key("down", "down", "down", "ret")
    check(wait_for("bluetooth: TVOS Test Speaker now AAC", 10, at), "the speaker's Codec setting switched it to AAC")
    check(wait_for("codec AAC of [", 10, at), "audiod reports AAC in use")
    q.key("home")

    # Files: hot-plug a USB stick (FAT32 "MOVIES" + exFAT "TRIP").
    stick = os.path.join(OUT, "stick.img")
    subprocess.run([os.path.join(os.path.dirname(__file__), "make-test-drive.sh"), stick], check=True)
    q.cmd("blockdev-add", **{"driver": "raw", "node-name": "stick",
                             "file": {"driver": "file", "filename": stick, "read-only": True}, "read-only": True})
    r = q.cmd("device_add", driver="usb-storage", id="stick0", drive="stick", removable=True)
    check("error" not in r, "USB stick attached")
    check(wait_for("storage: sda1: FAT32", 15) and wait_for("storage: sda2: exFAT", 5),
          "both partitions of the stick were found")
    log = serial_text()
    check("Mounted" in log, "stick mounted")
    check('system disks ["vda", "vdb"]' in log, "root and data disks are excluded")
    check('Some("TRIP")' in log, "exFAT label read")
    time.sleep(1)
    q.shot("11-toast-drive-connected")
    launched = mark()
    q.key("home", "left", "left", "ret")  # Files: the first app on Home
    check(wait_for("apps: tvos.files drew its first frame", 15, launched), "Files started as its own process and drew")
    time.sleep(0.8)
    q.shot("12-files-drives")
    q.key("right", "down", "down", "ret")  # TV Shows (folders: Movies, Photos, TV Shows)
    time.sleep(0.8)
    q.shot("13-files-folder")
    q.key("ret", "ret")  # Night Shift, Season 2
    time.sleep(0.8)
    q.shot("14-files-season")
    q.key("left", "down")
    time.sleep(0.8)
    q.shot("15-files-empty-exfat")
    # Play a video from the stick: MOVIES > Movies > Arrival at Dawn.mkv
    # (12 s at 23.976 fps, H.264, two AAC tracks, subtitles): frames under the UI, sound on the
    # analog output. It plays to the end and Files comes back.
    q.key("up", "right", "ret")  # MOVIES, its first folder (Movies)
    time.sleep(0.8)
    at = mark()
    q.key("down", "down", "ret")  # Copper Coast (folder), Arrival at Dawn.fr.srt, [Arrival at Dawn.mkv]
    check(wait_for("player info: opened Arrival at Dawn", 10, at), "the player opened the video file")
    check(wait_for("tracks: 2 audio, 2 subtitles (1 files)", 5, at), "the player found both audio tracks, the subtitles and the subtitle file")
    check(wait_for("shell info: video: showing frames", 10, at), "the shell shows the player's video frames")
    check(wait_for("player info: sound: bluealsa:DEV=", 5, at), "the player plays to the Bluetooth speaker")
    check(re.search(r"player info: sound: bluealsa:DEV=\S+ 48000 Hz, 2 channels, S16,", serial_text()) is not None, "at the rate and sample size of its A2DP stream (48 kHz, 16 bits)")
    time.sleep(1.5)
    q.shot("17-files-video-playing")
    # Files gives no About nor chapters: the buttons are Subtitles, Audio,
    # Info. Subtitles (Up, OK): English, drawn into the frames.
    check(wait_for("player: the app gave no About, 0 chapters", 5, at), "Files gave no About nor chapters")
    q.key("up", "ret")
    time.sleep(0.8)
    q.shot("17d-player-subtitles-panel")
    sub = mark()
    q.key("down", "ret")  # Off, [English], French file
    check(wait_for("tracks: Subtitle(Some(", 5, sub), "the subtitles were switched on")
    q.key("esc", "esc")  # the panel, then the controls
    time.sleep(1.0)
    q.shot("17e-player-subtitles")
    # Audio, then Info: what plays and how, from the player's reports.
    q.key("up", "right", "ret")
    time.sleep(0.8)
    q.shot("17f-player-audio-panel")
    q.key("right")  # the next button's panel
    time.sleep(1.2)
    q.shot("17b-player-info")
    q.key("down", "down")
    time.sleep(0.4)
    q.shot("17c-player-info-scrolled")
    q.key("esc", "esc")  # the panel, the controls
    q.key("down", "esc")  # the controls up, and hidden again: playback goes on
    check(wait_for("decoded to the end", 15, at), "the file decoded to its end")
    time.sleep(2.0)
    q.shot("18-files-after-video")
    # A file that isn't media: refused, Files stays.
    at = mark()
    q.key("up", "up", "ret", "down", "ret")  # Copper Coast > Copper Coast.mp4 (random bytes)
    check(wait_for("cannot open", 10, at), "a broken file is refused")
    time.sleep(1)
    q.shot("19-files-broken-file")
    # The VPN on the stick: Settings > Network & internet > VPN (the last
    # row) > Add a VPN > From a USB drive > Test VPN > Add and connect.
    at = mark()
    q.key("home", "up", "right", "ret")
    check(wait_for("apps: tvos.settings drew its first frame", 15, at), "Settings opened for the VPN")
    time.sleep(0.6)
    q.key("left", "up", "right", *["down"] * 25)
    time.sleep(0.5)
    q.shot("20-network-vpn-row")
    q.key("ret", "ret")
    time.sleep(0.5)
    q.shot("20a-vpn-add")
    q.key("ret")
    time.sleep(1)
    q.shot("20b-vpn-usb")
    q.key("ret")
    time.sleep(1)
    q.shot("20c-vpn-review")
    q.key("ret")
    check(wait_re(r"vpn: [0-9a-f]{8} saved", 5, at), "the VPN on the stick was added")
    check(wait_re(r"vpn: [0-9a-f]{8} connected", 20, at), "the VPN connected: its server answered")
    time.sleep(1)
    q.shot("20d-vpn-connected")
    # Edit it: its row (above Add a VPN), Edit, Name: an x more.
    at = mark()
    q.key("up", "ret", "down", "down", "down")  # Use this VPN, Connect at startup, Kill switch, [Edit]
    time.sleep(0.5)
    q.shot("20e-vpn-saved")
    q.key("ret", "ret")
    time.sleep(0.5)
    q.key("x", "ret")
    time.sleep(0.5)
    q.shot("20f-vpn-edit")
    q.key(*["down"] * 15, "ret")  # Save changes, the last row
    check(wait_re(r"vpn: [0-9a-f]{8} changed", 5, at), "the VPN's name was changed")
    time.sleep(1)
    q.shot("20g-vpn-edited")
    q.key("down", "ret")  # Statistics, under Edit
    time.sleep(5)
    q.shot("20i-vpn-statistics")
    check(VPN_KEY not in serial_text(), "the VPN's private key never appears in any log")
    q.key("home")
    time.sleep(1)
    q.shot("20h-home-vpn")  # the padlock in the top bar

    q.cmd("device_del", id="stick0")
    check(wait_for("storage: sda1 removed", 10), "unplugged stick was unmounted")
    time.sleep(1)
    q.shot("16-files-removed")
    q.key("home")

    log = serial_text()
    # The simulated TV declares HDMI VRR, but virtio-gpu can't drive it, so
    # "Seamless only" was unavailable and Off keeps video at the user's 50 Hz.
    check("staying at 1080p 50 Hz for 23.976 fps content (setting: Off)" in log,
          "Seamless only unavailable without GPU VRR; Off keeps the chosen refresh rate")
    shown = sum(int(m.group(1)) for m in re.finditer(r"video: (\d+) frames shown", log))
    late = sum(int(m.group(1)) for m in re.finditer(r"frames shown, (\d+) dropped", log))
    check(shown >= 100, f"video frames reached the screen ({shown} shown, {late} dropped late)")
    m = re.search(r"Arrival at Dawn.*?decoded to the end: (\d+) video frames", log, re.S)
    # At least every frame once (switching subtitles decodes a few again).
    check(m is not None and int(m.group(1)) >= 280, f"the whole clip was decoded ({m.group(1) if m else 0} frames, 288 in the clip)")
    check("panicked" not in log and "exited with status" not in log and "killed by signal" not in log,
          "no service crashed")

    # Every toast of this run is in the notification history; Home showed
    # the unread count. Clear it, then power off through the power off
    # button.
    q.key("compose")
    time.sleep(0.5)
    q.shot("10-quick-notifications")
    q.key("down")
    time.sleep(0.3)  # sent at once, OK could land on the tile still focused
    q.key("ret")  # Clear all (focus goes back to the tiles)
    q.key("down")
    q.shot("10b-quick-power-off")
    q.key("ret")
    try:
        qemu.wait(timeout=15)
        check(True, "box powered off cleanly")
    except subprocess.TimeoutExpired:
        check(False, "box powered off cleanly")
finally:
    if qemu.poll() is None:
        qemu.kill()
        qemu.wait()

# The setting must be on the data partition after a clean power off.
r = subprocess.run([os.path.join(HOST, "debugfs"), "-R", "cat /settings.toml", DATA],
                   capture_output=True, text=True)
check('match_frame_rate = "off"' in r.stdout, "setting persisted on the data partition")
check("ui_refresh_hz = 50.0" in r.stdout, "kept refresh rate persisted, the unanswered one not")
check('keyboard_layout = "french"' in r.stdout, "keyboard layout persisted on the data partition")
check(re.search(r'\[audio_devices\."usb:[0-9a-f]{4}:[0-9a-f]{4}:[^"]*"\]\nname = "[^"]*"\ndisplay_name = "kitchen"\nsurround = "stereo"', r.stdout) is not None,
      "the USB audio device's own setting and name persisted (Stereo, kitchen)")
check(re.search(r'\[audio_devices\."bt:[^"]*"\]\nname = "[^"]*"\ndisplay_name = "caféÉ@"', r.stdout) is not None,
      "the speaker's AZERTY name persisted with Caps Lock, Ctrl and AltGr (caféÉ@)")
r = subprocess.run([os.path.join(HOST, "debugfs"), "-R", "ls -l /iwd", DATA], capture_output=True, text=True)
check("TVOS-Test.psk" in r.stdout, "iwd saved the network on the data partition")
r = subprocess.run([os.path.join(HOST, "debugfs"), "-R", "ls -l /wireguard", DATA], capture_output=True, text=True)
check(re.search(r"100600 .*[0-9a-f]{8}\.conf", r.stdout) is not None, "the VPN is saved on the data partition, private to root")

# Second boot: the box must start at the kept refresh rate. The first
# boot's log is kept as serial-boot1.log.
os.replace(SERIAL, os.path.join(OUT, "serial-boot1.log"))
qemu = subprocess.Popen([os.path.join(IMAGES, "run-qemu.sh"), "headless"],
                        stdout=open(SERIAL, "a"), stderr=subprocess.STDOUT, env=env)
try:
    check(wait_for("display: Virtual-1 1080p 50 Hz", 30), "next boot starts at 50 Hz")
    check(wait_for("wlan0: 192.168.77.10", 40), "next boot rejoins the saved Wi-Fi network by itself")
    check(wait_re(r"vpn: [0-9a-f]{8} connected", 40), "next boot connects the VPN by itself")
finally:
    qemu.kill()
    qemu.wait()

print(f"\n{len(failures)} failure(s); screenshots and serial log in {OUT}")
sys.exit(1 if failures else 0)
