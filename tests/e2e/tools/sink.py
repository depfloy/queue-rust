#!/usr/bin/env python3
"""Unix datagram receiver for the E2E (stands in for the Depfloy manager).

sink.py PATH OUT            bind PATH, append every datagram to OUT (one per line) until SIGTERM
sink.py PATH OUT --no-read  bind PATH, never read; on SIGTERM drain what the kernel queued into OUT
sink.py PATH OUT --stale    bind PATH and exit at once without unlinking (leaves a dead socket file)
"""
import os
import signal
import socket
import sys

path, out = sys.argv[1], sys.argv[2]
mode = sys.argv[3] if len(sys.argv) > 3 else ""

if os.path.exists(path):
    os.unlink(path)
sock = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
if mode == "--no-read":
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
sock.bind(path)
os.chmod(path, 0o660)

if mode == "--stale":
    os._exit(0)

stopping = False


def stop(*_):
    global stopping
    stopping = True


signal.signal(signal.SIGTERM, stop)
signal.signal(signal.SIGINT, stop)

with open(out, "ab", buffering=0) as handle:
    open(out + ".ready", "w").close()
    if mode == "--no-read":
        while not stopping:
            signal.pause()
        sock.setblocking(False)
        while True:
            try:
                data = sock.recv(65536)
            except BlockingIOError:
                break
            handle.write(data + b"\n")
    else:
        sock.settimeout(0.2)
        while not stopping:
            try:
                data = sock.recv(65536)
            except socket.timeout:
                continue
            except InterruptedError:
                continue
            handle.write(data + b"\n")

sock.close()
try:
    os.unlink(path)
except FileNotFoundError:
    pass
