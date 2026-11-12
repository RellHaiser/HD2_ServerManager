"""Capture a real GameSpy-style status reply as a test fixture (spike S8, docs/05-spikes.md).

Sends hd2sm's status request (FE FD 00, request id, FF FF FF) to a server's query port and writes the raw
reply to a file. Player names are personal data: with --mask, every player name in the reply is replaced
by a same-length placeholder ("Player1", padded or cut), so the bytes keep their structure.

usage: capture_reply.py <host> <query port> <out file> [--mask]
"""
import socket
import sys


def mask_players(data):
    """Replace the values in the player section's name column with placeholders of the same length."""
    at = data.find(b"player_\x00")
    if at < 0:
        return data
    head, tail = data[:at], bytes(data[at:])
    # After the column names ("player_", "score_", ... then an empty name) come the rows, one value per
    # column. Mask the first value of each row: walk the NUL-separated fields.
    fields: list[bytes] = tail.split(b"\x00")
    columns = []
    i = 0
    while fields[i]:
        columns.append(fields[i])
        i += 1
    i += 1  # the empty field ending the column list
    count = 0
    while i + len(columns) <= len(fields) and fields[i]:
        name = fields[i]
        count += 1
        replacement = (b"Player%d" % count).ljust(len(name), b"_")[: len(name)]
        fields[i] = replacement
        i += len(columns)
    return head + b"\x00".join(fields)


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__)
    host, port, out = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    request = bytes([0xFE, 0xFD, 0x00, 0x48, 0x44, 0x32, 0x53, 0xFF, 0xFF, 0xFF])
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(2)
    s.sendto(request, (host, port))
    data, _ = s.recvfrom(65535)
    if "--mask" in sys.argv:
        data = mask_players(data)
    open(out, "wb").write(data)
    print(f"{len(data)} bytes -> {out}")
    print(data[:200])


if __name__ == "__main__":
    main()
