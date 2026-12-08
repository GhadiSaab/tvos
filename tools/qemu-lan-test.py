#!/usr/bin/env python3
"""Check external/board/qemu/qemu-lan.py without a VM: play QEMU (its
network mirror and QMP), announce a Spotify Connect speaker as the guest
would, and look for it on the host's LAN. Needs Python's zeroconf.

    python3 tools/qemu-lan-test.py
"""

import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from zeroconf import (DNSOutgoing, DNSService, DNSText, IPVersion, ServiceBrowser,
                      ServiceListener, Zeroconf, const)

RELAY = Path(__file__).resolve().parent.parent / "external/board/qemu/qemu-lan.py"
TYPE = "_spotify-connect._tcp.local."
NAME = "Living Room TV." + TYPE


def guest_frame(ttl):
    """An Ethernet frame holding the guest's mDNS answer for NAME."""
    out = DNSOutgoing(const._FLAGS_QR_RESPONSE | const._FLAGS_AA)
    out.add_answer_at_time(DNSService(NAME, const._TYPE_SRV, const._CLASS_IN, ttl, 0, 0, 4070, "tvos.local."), 0)
    out.add_answer_at_time(DNSText(NAME, const._TYPE_TXT, const._CLASS_IN, ttl, b"".join(bytes([len(e)]) + e for e in [b"CPath=/zc/0", b"VERSION=1.0"])), 0)
    dns = out.packets()[0]
    udp = (5353).to_bytes(2, "big") * 2 + (8 + len(dns)).to_bytes(2, "big") + b"\0\0" + dns
    ip = bytes([0x45, 0, *(20 + len(udp)).to_bytes(2, "big"), 0, 0, 0, 0, 255, 17, 0, 0,
                10, 0, 2, 15, 224, 0, 0, 251]) + udp
    eth = bytes.fromhex("01005e0000fb525400123456") + b"\x08\x00" + ip
    return len(eth).to_bytes(4, "big") + eth


def fake_qmp(path, commands):
    server = socket.socket(socket.AF_UNIX)
    server.bind(path)
    server.listen(4)

    def serve():
        while True:
            try:
                conn, _ = server.accept()
            except OSError:
                return
            with conn, conn.makefile("rw") as wire:
                wire.write(json.dumps({"QMP": {}}) + "\n")
                wire.flush()
                for line in wire:
                    req = json.loads(line)
                    if req["execute"] == "human-monitor-command":
                        commands.append(req["arguments"]["command-line"])
                    wire.write(json.dumps({"return": "" if req["execute"] != "qmp_capabilities" else {}}) + "\n")
                    wire.flush()

    threading.Thread(target=serve, daemon=True).start()
    return server


class Seen(ServiceListener):
    def __init__(self):
        self.added, self.removed = threading.Event(), threading.Event()
        self.info = None

    def add_service(self, zc, type_, name):
        if name == NAME:
            self.info = zc.get_service_info(type_, name, timeout=3000)
            self.added.set()

    def remove_service(self, zc, type_, name):
        if name == NAME:
            self.removed.set()

    def update_service(self, zc, type_, name):
        pass


def until(check, seconds=5):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if check():
            return True
        time.sleep(0.1)
    return False


def main():
    with tempfile.TemporaryDirectory() as tmp:
        mirror, qmp = os.path.join(tmp, "mirror.sock"), os.path.join(tmp, "qmp.sock")
        commands = []
        server = fake_qmp(qmp, commands)
        relay = subprocess.Popen([sys.executable, str(RELAY), "--mirror", mirror, "--qmp", qmp])
        try:
            assert until(lambda: os.path.exists(mirror)), "the relay never listened"
            qemu = socket.socket(socket.AF_UNIX)
            qemu.connect(mirror)
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
                route.connect(("192.0.2.1", 9))
                lan = route.getsockname()[0]
            with Zeroconf(interfaces=[lan], ip_version=IPVersion.V4Only) as zc:
                seen = Seen()
                ServiceBrowser(zc, TYPE, seen)
                # Noise first: not mDNS, then a frame cut short.
                qemu.sendall((60).to_bytes(4, "big") + bytes(60))
                qemu.sendall(guest_frame(120))
                assert seen.added.wait(8), "the speaker wasn't advertised on the LAN"
                fwd = [c for c in commands if c.startswith("hostfwd_add net0 tcp:")]
                assert fwd and fwd[0].endswith("-:4070"), commands
                assert seen.info and socket.inet_ntoa(seen.info.addresses[0]) == lan
                assert seen.info.port == int(fwd[0].split(":")[2].split("-")[0])
                assert seen.info.properties.get(b"CPath") == b"/zc/0", seen.info.properties
                qemu.sendall(guest_frame(0))
                assert seen.removed.wait(8), "the goodbye didn't withdraw it"
                assert until(lambda: any(c.startswith("hostfwd_remove net0") for c in commands)), commands
            qemu.close()
            assert relay.wait(10) == 0, "the relay didn't stop with QEMU"
        finally:
            if relay.poll() is None:
                relay.kill()
            server.close()
    print("qemu-lan checks passed")


if __name__ == "__main__":
    main()
