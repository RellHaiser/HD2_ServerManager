"""Summarize what one process did in a Process Monitor CSV export (spike S2, docs/05-spikes.md).

Streams the CSV (it can be hundreds of MB) and keeps the rows of one process name (and optionally one PID).
Prints: files and folders it wrote, created, renamed or deleted; folders it read from, grouped; registry keys
it wrote and the software keys it read; network peers.

usage: summarize_trace.py <trace.csv> <process name> [--pid N] [--instance <folder>]
"""
import argparse
import collections
import csv
import re

WRITE_OPS = {
    "WriteFile",
    "SetEndOfFileInformationFile",
    "SetAllocationInformationFile",
    "SetBasicInformationFile",
    "SetRenameInformationFile",
    "SetDispositionInformationFile",
    "SetDispositionInformationEx",
}
REG_WRITE_OPS = {"RegSetValue", "RegCreateKey", "RegDeleteValue", "RegDeleteKey", "RegSetInfoKey"}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("csv")
    parser.add_argument("process")
    parser.add_argument("--pid")
    parser.add_argument("--instance", help="the server's game folder (reads inside it are not listed)")
    args = parser.parse_args()

    written = collections.Counter()
    created = collections.Counter()
    read_dirs = collections.Counter()
    reg_written = collections.Counter()
    reg_read = collections.Counter()
    network = collections.Counter()
    failures = collections.Counter()
    rows = 0
    instance = (args.instance or "").lower().rstrip("\\")
    with open(args.csv, encoding="utf-8-sig", newline="") as f:
        for row in csv.DictReader(f):
            if row["Process Name"].lower() != args.process.lower():
                continue
            if args.pid and row["PID"] != args.pid:
                continue
            rows += 1
            op, path, result, detail = row["Operation"], row["Path"], row["Result"], row["Detail"]
            if op in WRITE_OPS:
                written[(op, path)] += 1
            elif op == "CreateFile":
                disposition = re.search(r"Disposition: (\w+)", detail)
                access = re.search(r"Desired Access: ([^,]+(?:, [^:]+?)*?)(?:, \w+:|$)", detail)
                writes = disposition and disposition.group(1) in ("Create", "OverwriteIf", "Overwrite", "Supersede", "OpenIf")
                wants_write = access and re.search(r"Write|Generic Write|Append|Delete", access.group(1))
                if (writes or wants_write) and result == "SUCCESS":
                    created[(disposition.group(1) if disposition else "?", path)] += 1
                elif result == "SUCCESS":
                    folder = path.rsplit("\\", 1)[0]
                    if not (instance and folder.lower().startswith(instance)):
                        read_dirs[folder] += 1
                elif result not in ("SUCCESS",):
                    failures[(result, path)] += 1
            elif op in REG_WRITE_OPS:
                reg_written[(op, path, result)] += 1
            elif op.startswith("Reg") and re.search(r"\\Software\\(?!Microsoft|Classes|Policies|WOW6432Node\\Microsoft|Wow6432Node\\Microsoft)", path, re.I):
                reg_read[(op, path, result)] += 1
            elif op.startswith(("UDP", "TCP")):
                network[(op, path)] += 1

    print(f"{rows} events of {args.process}")
    print("\n== files written / changed / deleted (operation, path, count)")
    for (op, path), n in sorted(written.items(), key=lambda kv: kv[0][1]):
        print(f"  {op:32} {path}  x{n}")
    print("\n== files opened with write access or created (disposition, path)")
    for (disposition, path), n in sorted(created.items(), key=lambda kv: kv[0][1]):
        print(f"  {disposition:12} {path}  x{n}")
    print("\n== folders read from outside the instance (successful opens)")
    for folder, n in sorted(read_dirs.items()):
        print(f"  {n:6}  {folder}")
    print("\n== registry writes")
    for (op, path, result), n in sorted(reg_written.items(), key=lambda kv: kv[0][1]):
        print(f"  {op:16} {result:16} {path}  x{n}")
    print("\n== non-Microsoft software registry keys read")
    for (op, path, result), n in sorted(reg_read.items(), key=lambda kv: kv[0][1]):
        print(f"  {op:18} {result:22} {path}  x{n}")
    print("\n== network (operation, endpoints)")
    for (op, path), n in sorted(network.items(), key=lambda kv: kv[0][1]):
        print(f"  {op:14} {path}  x{n}")
    print("\n== failed opens outside the instance (first 25)")
    shown = 0
    for (result, path), n in sorted(failures.items(), key=lambda kv: kv[0][1]):
        if instance and path.lower().startswith(instance):
            continue
        print(f"  {result:22} {path}  x{n}")
        shown += 1
        if shown >= 25:
            break


if __name__ == "__main__":
    main()
