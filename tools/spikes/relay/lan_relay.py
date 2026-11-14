#!/usr/bin/env python3
"""
HD2 LAN relay — throwaway prototype (diagnostic only).

Makes an internet-mode HD2 dedicated server appear in the game's *LAN* browser
for clients on this relay's network. A LAN-mode client always talks to the
found host on UDP 31567 (game) and 31568 (second channel), ignoring the port
the server advertised (confirmed in the source port, net_session.cpp:419-434).
So this is just a symmetric UDP forwarder:

    relay :31567  <->  server :P
    relay :31568  <->  server :P+1

The client lists the relay by the address its enumeration reply came from, then
connects to the relay, which NATs the traffic to the real server.

Run (on the LAN machine the clients can reach; NOT on a box hosting a LAN
server, which would already own 31567):

    python -I lan_relay.py <server_ip> <server_port> [listen_ip]

e.g.  python -I lan_relay.py 127.0.0.1 11101 0.0.0.0

It logs every packet (port, direction, size, first bytes). Ctrl-C to stop.
"""
import selectors
import socket
import sys
import time

GAME_OFFSET = 0       # relay 31567 -> server P
LINK_OFFSET = 1       # relay 31568 -> server P+1
RELAY_GAME = 0x7B4F   # 31567, the fixed LAN port the client uses
RELAY_LINK = 0x7B50   # 31568

def log(tag, msg):
    print(f"{time.strftime('%H:%M:%S')} {tag:14} {msg}", flush=True)

def preview(data):
    return data[:12].hex(" ")

class Leg:
    """One relay port bridged to one server port, NATing many clients."""
    def __init__(self, sel, listen_ip, relay_port, server_ip, server_port):
        self.sel = sel
        self.server = (server_ip, server_port)
        self.relay_port = relay_port
        self.tag = f":{relay_port}->:{server_port}"
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        except OSError:
            pass
        self.sock.bind((listen_ip, relay_port))
        self.sock.setblocking(False)
        self.upstreams = {}   # client_addr -> upstream socket (to server)
        sel.register(self.sock, selectors.EVENT_READ, (self, None))
        log("listen", f"{self.tag}  bound {listen_ip}:{relay_port}")

    def upstream_for(self, client):
        up = self.upstreams.get(client)
        if up is None:
            up = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            up.connect(self.server)         # so recv() only sees the server
            up.setblocking(False)
            self.upstreams[client] = up
            self.sel.register(up, selectors.EVENT_READ, (self, client))
            log("new-client", f"{self.tag}  {client[0]}:{client[1]} -> up :{up.getsockname()[1]}")
        return up

    def on_from_client(self):
        try:
            data, client = self.sock.recvfrom(65535)
        except OSError:
            return
        log("client->srv", f"{self.tag}  {client[0]}:{client[1]} {len(data)}B  {preview(data)}")
        try:
            self.upstream_for(client).send(data)
        except OSError as e:
            log("err", f"{self.tag}  send to server failed: {e}")

    def on_from_server(self, client):
        up = self.upstreams.get(client)
        if up is None:
            return
        try:
            data = up.recv(65535)
        except OSError:
            return
        log("srv->client", f"{self.tag}  -> {client[0]}:{client[1]} {len(data)}B  {preview(data)}")
        try:
            self.sock.sendto(data, client)
        except OSError as e:
            log("err", f"{self.tag}  send to client failed: {e}")

def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    server_ip = sys.argv[1]
    server_port = int(sys.argv[2])
    listen_ip = sys.argv[3] if len(sys.argv) > 3 else "0.0.0.0"

    sel = selectors.DefaultSelector()
    Leg(sel, listen_ip, RELAY_GAME, server_ip, server_port + GAME_OFFSET)
    Leg(sel, listen_ip, RELAY_LINK, server_ip, server_port + LINK_OFFSET)
    log("ready", f"relaying LAN :{RELAY_GAME}/:{RELAY_LINK} -> {server_ip}:{server_port}/{server_port+1}")
    log("ready", "join from the LAN server browser; Ctrl-C to stop")
    try:
        while True:
            for key, _ in sel.select(timeout=1.0):
                leg, client = key.data
                if client is None:
                    leg.on_from_client()
                else:
                    leg.on_from_server(client)
    except KeyboardInterrupt:
        log("stop", "bye")
    return 0

if __name__ == "__main__":
    sys.exit(main())
