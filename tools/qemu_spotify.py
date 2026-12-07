#!/usr/bin/env python3
"""Run the windowed QEMU image with a LAN Spotify Connect advertisement."""

import argparse
from contextlib import ExitStack, contextmanager
import ipaddress
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time

TYPE = "_spotify-connect._tcp.local."


def dns_name(msg, offset):
    labels, end = [], None
    for _ in range(64):
        size = msg[offset]
        if size & 0xC0 == 0xC0:
            end = end or offset + 2
            offset = ((size & 0x3F) << 8) | msg[offset + 1]
            continue
        if not size:
            return ".".join(labels) + ".", end or offset + 1
        if size > 63 or offset + 1 + size > len(msg):
            break
        labels.append(msg[offset + 1:offset + 1 + size].decode("utf-8"))
        offset += 1 + size
    raise ValueError("invalid DNS name")


def spotify_records(frame):
    """The service records from a guest IPv4 mDNS response. Drop other traffic."""
    if len(frame) < 54 or frame[12:14] != b"\x08\x00" or frame[23] != 17:
        return
    ip = 14 + (frame[14] & 15) * 4
    if frame[ip:ip + 4] != b"\x14\xe9\x14\xe9":  # UDP 5353 to 5353
        return
    msg = frame[ip + 8:]
    if len(msg) < 12 or not msg[2] & 0x80:
        return
    counts = [int.from_bytes(msg[i:i + 2], "big") for i in range(4, 12, 2)]
    offset = 12
    try:
        for _ in range(counts[0]):
            offset = dns_name(msg, offset)[1] + 4
        for _ in range(sum(counts[1:])):
            owner, offset = dns_name(msg, offset)
            kind = int.from_bytes(msg[offset:offset + 2], "big")
            ttl = int.from_bytes(msg[offset + 4:offset + 8], "big")
            size = int.from_bytes(msg[offset + 8:offset + 10], "big")
            end = offset + 10 + size
            if end > len(msg):
                return
            data, offset = msg[offset + 10:end], end
            if not owner.lower().endswith("." + TYPE):
                continue
            if kind == 33 and size >= 7:
                yield owner, ttl, "port", int.from_bytes(data[4:6], "big")
            elif kind == 16:
                props = {}
                pos = 0
                while pos < len(data):
                    size = data[pos]
                    end = pos + 1 + size
                    if end > len(data):
                        return
                    key, sep, value = data[pos + 1:end].partition(b"=")
                    props[key] = value if sep else None
                    pos = end
                yield owner, ttl, "txt", props
    except (IndexError, ValueError):
        return


def free_port(addr):
    with socket.socket() as sock:
        sock.bind((addr, 0))
        return sock.getsockname()[1]


def lan_address(configured):
    if not configured:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
            route.connect(("192.0.2.1", 9))
            configured = route.getsockname()[0]
    addr = ipaddress.IPv4Address(configured)
    if addr.is_loopback or addr.is_unspecified or addr.is_multicast or int(addr) == 0xffffffff:
        raise ValueError("ENCORE_LAN must be the host's LAN IPv4 address")
    return str(addr)


def monitor(path, command):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(3)
        sock.connect(path)
        with sock.makefile("rw") as wire:
            json.loads(wire.readline())
            for request in [
                {"execute": "qmp_capabilities"},
                {"execute": "human-monitor-command", "arguments": {"command-line": command}},
            ]:
                wire.write(json.dumps(request) + "\n")
                wire.flush()
                while True:
                    reply = json.loads(wire.readline())
                    if "error" in reply:
                        raise RuntimeError(reply["error"]["desc"])
                    if "return" in reply:
                        break
    if reply["return"]:
        raise RuntimeError(reply["return"].strip())


@contextmanager
def advertise(mdns, monitor_command, lan, instance, service):
    from zeroconf import ServiceInfo

    port = free_port(lan)
    monitor_command(f"hostfwd_add net0 tcp:{lan}:{port}-:{service['port']}")
    try:
        info = ServiceInfo(TYPE, instance, addresses=[socket.inet_aton(lan)], port=port,
                           properties=service["txt"], server=f"encore-qemu-{port}.local.")
        mdns.register_service(info)
        try:
            print(f"Spotify Connect is advertised on {lan}:{port}. Pick the TV in Spotify.", flush=True)
            yield port
        finally:
            mdns.unregister_service(info)
            print("Spotify Connect advertisement removed.", flush=True)
    finally:
        try:
            monitor_command(f"hostfwd_remove net0 tcp:{lan}:{port}")
        except (OSError, RuntimeError, ValueError):
            # The VM can already be down when its window is closed.
            pass


def read_packets(stream, vm):
    """QEMU filter-mirror delivers length-prefixed frames on the Unix socket."""
    buffer = bytearray()
    while vm.poll() is None:
        try:
            chunk = stream.recv(65536)
        except TimeoutError:
            yield None
            continue
        if not chunk:
            return
        buffer.extend(chunk)
        while len(buffer) >= 4:
            size = int.from_bytes(buffer[:4], "big")
            if not 14 <= size <= 65536:
                raise RuntimeError("invalid frame from QEMU's network mirror")
            if len(buffer) < size + 4:
                break
            yield bytes(buffer[4:size + 4])
            del buffer[:size + 4]


def relay(stream, vm, qmp, lan):
    from zeroconf import IPVersion, Zeroconf

    records = {}
    active = None
    last_probe = time.monotonic()
    probe_failures = 0
    with Zeroconf(interfaces=[lan], ip_version=IPVersion.V4Only) as mdns, ExitStack() as forwarding:
        for packet in read_packets(stream, vm):
            for name, ttl, field, value in spotify_records(packet) if packet is not None else ():
                if not ttl:
                    records.pop(name, None)
                    if active and active[0] == name:
                        forwarding.close()
                        active = None
                    continue
                record = records.setdefault(name, {})
                record[field] = value
                path = record.get("txt", {}).get(b"CPath")
                if not record.get("port") or not path or not path.startswith(b"/") or any(not 33 <= byte <= 126 for byte in path):
                    continue
                if active and active[:2] == (name, record):
                    continue
                forwarding.close()
                active = None
                host_port = forwarding.enter_context(advertise(mdns, lambda cmd: monitor(qmp, cmd), lan, name, record))
                active = (name, record.copy(), host_port)
                last_probe = time.monotonic()
                probe_failures = 0
            if active and time.monotonic() - last_probe >= 3:
                last_probe = time.monotonic()
                try:
                    with socket.create_connection((lan, active[2]), timeout=1) as conn:
                        # Verify the forward reaches Soloist, including when its guest port closes.
                        conn.sendall(b"GET " + active[1]["txt"][b"CPath"] + b"?action=getInfo HTTP/1.0\r\n\r\n")
                        with conn.makefile("rb") as response:
                            if not response.readline(256).startswith(b"HTTP/"):
                                raise OSError("no response from Soloist")
                    probe_failures = 0
                except OSError:
                    probe_failures += 1
                    if probe_failures >= 2:
                        print("Soloist stopped answering; waiting for its next advertisement.", flush=True)
                        records.pop(active[0], None)
                        forwarding.close()
                        active = None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("launcher")
    parser.add_argument("--headless", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    try:
        import zeroconf  # noqa: F401
    except ImportError:
        parser.exit(1, "Spotify discovery needs the Python zeroconf package.\n")
    try:
        lan = lan_address(os.environ.get("ENCORE_LAN"))
        port = int(os.environ.get("ENCORE_SETUP_PORT") or free_port(lan))
        if not 1 <= port <= 65535:
            raise ValueError("ENCORE_SETUP_PORT must be between 1 and 65535")
        with tempfile.TemporaryDirectory(prefix="tvos-connect-") as temp, socket.socket(socket.AF_UNIX) as listener:
            mirror = str(Path(temp) / "mirror.sock")
            qmp = os.environ.get("QMP_SOCKET", str(Path(temp) / "qmp.sock"))
            listener.bind(mirror)
            listener.listen(1)
            listener.settimeout(1)
            env = dict(os.environ, ENCORE_LAN=lan, ENCORE_SETUP_PORT=str(port), ENCORE_MDNS_SOCKET=mirror, QMP_SOCKET=qmp)
            print(f"Encore setup is forwarded to {lan}:{port}. Open Encore and scan its QR on the same LAN.", flush=True)
            print("Waiting for Soloist to start. Spotify discovery begins after Encore has a key.", flush=True)
            vm = subprocess.Popen([args.launcher] + (["headless"] if args.headless else []), env=env)
            try:
                started = time.monotonic()
                while vm.poll() is None:
                    try:
                        stream, _ = listener.accept()
                    except TimeoutError:
                        if time.monotonic() - started > 15:
                            raise RuntimeError("QEMU did not open the mDNS mirror; refresh the image launcher")
                    else:
                        with stream:
                            stream.settimeout(0.5)
                            relay(stream, vm, qmp, lan)
                        break
                return vm.wait(timeout=5)
            finally:
                if vm.poll() is None:
                    vm.terminate()
                    try:
                        vm.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        vm.kill()
                        vm.wait()
    except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"Spotify QEMU: {error}\n")


if __name__ == "__main__":
    def terminate(_signal, _frame):
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, terminate)
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        raise SystemExit(130)
