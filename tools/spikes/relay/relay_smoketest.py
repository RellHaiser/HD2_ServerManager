#!/usr/bin/env python3
"""Offline smoke test of lan_relay.py: fake echo server on P/P+1, relay in
front, a client pokes relay 31567/31568 and checks the echo comes back."""
import socket, subprocess, sys, threading, time, os

HERE = os.path.dirname(os.path.abspath(__file__))
P = 11901                     # fake server base port
STOP = threading.Event()

def echo(port):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", port))
    s.settimeout(0.2)
    while not STOP.is_set():
        try:
            data, addr = s.recvfrom(65535)
        except socket.timeout:
            continue
        s.sendto(b"ECHO:" + data, addr)   # reply from port -> upstream sock
    s.close()

def main():
    for p in (P, P + 1):
        threading.Thread(target=echo, args=(p,), daemon=True).start()
    relay = subprocess.Popen(
        [sys.executable, "-I", os.path.join(HERE, "lan_relay.py"), "127.0.0.1", str(P), "127.0.0.1"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    time.sleep(1.0)
    ok = True
    for relay_port, label in ((0x7B4F, "game 31567"), (0x7B50, "link 31568")):
        c = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        c.settimeout(1.5)
        payload = f"hello-{label}".encode()
        c.sendto(payload, ("127.0.0.1", relay_port))
        try:
            reply, _ = c.recvfrom(65535)
        except socket.timeout:
            reply = b""
        got = reply == b"ECHO:" + payload
        ok &= got
        print(f"  {label:12} roundtrip: {'PASS' if got else 'FAIL'} ({reply!r})")
        c.close()
    STOP.set()
    relay.terminate()
    out, _ = relay.communicate(timeout=5)
    print("--- relay log ---")
    print(out.strip())
    print("RESULT:", "PASS" if ok else "FAIL")
    return 0 if ok else 1

if __name__ == "__main__":
    sys.exit(main())
