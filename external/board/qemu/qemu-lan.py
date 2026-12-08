#!/usr/bin/env python3
"""Show the VM's network services on the host's LAN, as a real box's are.

QEMU's user network hides the guest: a phone on the LAN never sees what it
advertises over mDNS (a Spotify Connect speaker, for one). run-qemu.sh
starts this before QEMU. QEMU mirrors the frames the guest sends into
`--mirror`; for each service of an allowed type the guest advertises, a
port of the host's LAN address is forwarded to the guest's (through QMP's
hostfwd_add) and the service is advertised there, with the guest's TXT
record. When the guest says goodbye, or its port stops answering, the
advertisement and the forward go. This exits when QEMU does.

Needs the Python zeroconf package. Only IPv4 and TCP services.
"""

import argparse
import ipaddress
import json
import os
import socket
import sys
import time

# Service types relayed unless LAN_SERVICES says otherwise.
DEFAULT_TYPES = "_spotify-connect._tcp"


def log(text):
    print(f"qemu-lan: {text}", file=sys.stderr, flush=True)


def dns_name(msg, offset):
    """The name at `offset` (compression followed), and where it ends."""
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
        labels.append(msg[offset + 1:offset + 1 + size].decode("utf-8", "replace"))
        offset += 1 + size
    raise ValueError("invalid DNS name")


def txt_props(data):
    props, pos = {}, 0
    while pos < len(data):
        end = pos + 1 + data[pos]
        if end > len(data):
            break
        key, sep, value = data[pos + 1:end].partition(b"=")
        if key:
            props[key] = value if sep else None
        pos = end
    return props


def records(frame, types):
    """(instance, type, ttl, field, value) for the SRV and TXT records of an
    allowed type in a guest's IPv4 mDNS response; nothing for other frames."""
    if len(frame) < 42 or frame[12:14] != b"\x08\x00" or frame[23] != 17:
        return
    ip = 14 + (frame[14] & 15) * 4
    if frame[ip:ip + 4] != b"\x14\xe9\x14\xe9":  # UDP 5353 to 5353
        return
    msg = frame[ip + 8:]
    if len(msg) < 12 or not msg[2] & 0x80:  # responses only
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
            kind_name = next((t for t in types if owner.lower().endswith("." + t)), None)
            if not kind_name:
                continue
            if kind == 33 and size >= 7:
                yield owner, kind_name, ttl, "port", int.from_bytes(data[4:6], "big")
            elif kind == 16:
                yield owner, kind_name, ttl, "txt", txt_props(data)
    except (IndexError, ValueError):
        return


def frames(stream):
    """filter-mirror's frames: each a 4-byte big-endian length, then it."""
    buffer = bytearray()
    while True:
        try:
            chunk = stream.recv(65536)
        except socket.timeout:
            yield None
            continue
        if not chunk:
            return
        buffer.extend(chunk)
        while len(buffer) >= 4:
            size = int.from_bytes(buffer[:4], "big")
            if not 14 <= size <= 65536:
                raise RuntimeError("an invalid frame from QEMU's network mirror")
            if len(buffer) < size + 4:
                break
            yield bytes(buffer[4:size + 4])
            del buffer[:size + 4]


def lan_address(configured):
    if not configured:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
            route.connect(("192.0.2.1", 9))  # no packet is sent
            configured = route.getsockname()[0]
    addr = ipaddress.IPv4Address(configured)
    if addr.is_loopback or addr.is_unspecified or addr.is_multicast or addr.is_link_local:
        raise ValueError(f"{addr} isn't a LAN address: set LAN_ADDRESS to the host's")
    return str(addr)


def free_port(addr):
    with socket.socket() as sock:
        sock.bind((addr, 0))
        return sock.getsockname()[1]


def qmp(path, command):
    """One human monitor command through QEMU's QMP socket."""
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


def answers(lan, port):
    """Whether the guest's end of a forward is up. The user network accepts
    on the host's side either way, then closes at once if the guest refuses:
    a guest that listens leaves the connection open, waiting for a request."""
    try:
        with socket.create_connection((lan, port), timeout=1) as conn:
            conn.settimeout(0.5)
            try:
                return conn.recv(1) != b""
            except socket.timeout:
                return True
    except OSError:
        return False


class Relay:
    def __init__(self, mdns, qmp_path, lan, netdev):
        self.mdns, self.qmp_path, self.lan, self.netdev = mdns, qmp_path, lan, netdev
        self.seen = {}  # instance -> {"type", "port", "txt"}
        self.live = {}  # instance -> (what was advertised, host port, ServiceInfo, failures)

    def take(self, instance, kind, ttl, field, value):
        if not ttl:
            self.seen.pop(instance, None)
            self.withdraw(instance, "the VM said goodbye")
            return
        record = self.seen.setdefault(instance, {"type": kind})
        record[field] = value
        if "port" not in record or "txt" not in record:  # DNS-SD services have both
            return
        if instance in self.live and self.live[instance][0] == record:
            return
        self.withdraw(instance, None)
        self.advertise(instance, dict(record))

    def advertise(self, instance, record):
        from zeroconf import ServiceInfo

        port = free_port(self.lan)
        try:
            qmp(self.qmp_path, f"hostfwd_add {self.netdev} tcp:{self.lan}:{port}-:{record['port']}")
        except (OSError, RuntimeError, ValueError) as error:
            log(f"couldn't forward {self.lan}:{port}: {error}")
            return
        info = ServiceInfo(
            record["type"],
            instance,
            addresses=[socket.inet_aton(self.lan)],
            port=port,
            properties=record.get("txt", {}),
            server=f"tvos-qemu-{port}.local.",
        )
        try:
            self.mdns.register_service(info, allow_name_change=True)
        except Exception as error:  # a name zeroconf refuses: skip that one
            log(f"couldn't advertise {instance}: {error!r}")
            qmp(self.qmp_path, f"hostfwd_remove {self.netdev} tcp:{self.lan}:{port}")
            return
        self.live[instance] = (record, port, info, 0)
        log(f"{instance.removesuffix('.' + record['type'])} is on the LAN at {self.lan}:{port}")

    def withdraw(self, instance, why):
        live = self.live.pop(instance, None)
        if not live:
            return
        _, port, info, _ = live
        self.mdns.unregister_service(info)
        try:
            qmp(self.qmp_path, f"hostfwd_remove {self.netdev} tcp:{self.lan}:{port}")
        except (OSError, RuntimeError, ValueError):
            pass  # QEMU may be gone already
        if why:
            log(f"withdrew {self.lan}:{port}: {why}")

    def check(self):
        for instance, (record, port, info, failures) in list(self.live.items()):
            failures = 0 if answers(self.lan, port) else failures + 1
            if failures >= 2:
                # Its next announcement brings it back.
                self.seen.pop(instance, None)
                self.withdraw(instance, "the VM stopped answering")
            else:
                self.live[instance] = (record, port, info, failures)

    def close(self):
        for instance in list(self.live):
            self.withdraw(instance, None)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--mirror", required=True, help="the Unix socket QEMU's filter-mirror connects to")
    parser.add_argument("--qmp", required=True, help="QEMU's QMP socket")
    parser.add_argument("--netdev", default="net0")
    args = parser.parse_args()
    types = [t.strip().lower().removesuffix(".").removesuffix(".local") + ".local."
             for t in os.environ.get("LAN_SERVICES", DEFAULT_TYPES).split(",") if t.strip()]

    from zeroconf import IPVersion, Zeroconf

    try:
        lan = lan_address(os.environ.get("LAN_ADDRESS"))
    except (OSError, ValueError) as error:
        log(f"not relaying: {error}")
        return 1
    listener = socket.socket(socket.AF_UNIX)
    try:
        listener.bind(args.mirror)
        listener.listen(1)
        listener.settimeout(30)
        try:
            stream, _ = listener.accept()
        except socket.timeout:
            log("QEMU never connected")
            return 1
    finally:
        listener.close()
        try:
            os.unlink(args.mirror)
        except OSError:
            pass
    log(f"relaying {', '.join(t.removesuffix('.local.') for t in types)} to {lan}")
    with stream, Zeroconf(interfaces=[lan], ip_version=IPVersion.V4Only) as mdns:
        stream.settimeout(1)
        relay = Relay(mdns, args.qmp, lan, args.netdev)
        checked = time.monotonic()
        try:
            for frame in frames(stream):
                for record in records(frame, types) if frame else ():
                    relay.take(*record)
                if time.monotonic() - checked >= 3:
                    checked = time.monotonic()
                    relay.check()
        except (OSError, RuntimeError) as error:
            log(str(error))
        finally:
            relay.close()
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
