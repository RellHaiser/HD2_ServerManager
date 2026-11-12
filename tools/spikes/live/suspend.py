"""Freeze or thaw a process, to simulate a hung dedicated server (spike S9, docs/05-spikes.md).

Uses NtSuspendProcess / NtResumeProcess: every thread stops, so the server answers no queries and its
window stops responding, like a deadlock. (A busy-loop hang would instead show high CPU.) Refuses any
process whose exe is not under the folder given with --only-under.

usage: suspend.py <pid> --only-under <folder> [--resume]
"""
import argparse
import ctypes
import ctypes.wintypes as wt
import os
import sys

PROCESS_SUSPEND_RESUME = 0x0800
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
ntdll = ctypes.WinDLL("ntdll")
kernel32.OpenProcess.restype = wt.HANDLE
kernel32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
kernel32.QueryFullProcessImageNameW.argtypes = [wt.HANDLE, wt.DWORD, wt.LPWSTR, ctypes.POINTER(wt.DWORD)]
ntdll.NtSuspendProcess.argtypes = [wt.HANDLE]
ntdll.NtResumeProcess.argtypes = [wt.HANDLE]


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("pid", type=int)
    parser.add_argument("--only-under", required=True)
    parser.add_argument("--resume", action="store_true")
    args = parser.parse_args()
    handle = kernel32.OpenProcess(PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION, False, args.pid)
    if not handle:
        sys.exit(f"cannot open process {args.pid}")
    size = wt.DWORD(1024)
    path = ctypes.create_unicode_buffer(size.value)
    kernel32.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size))
    folder = os.path.normcase(os.path.abspath(args.only_under))
    if not os.path.normcase(path.value).startswith(folder + os.sep):
        sys.exit(f"refusing: {path.value} is not under {args.only_under}")
    status = (ntdll.NtResumeProcess if args.resume else ntdll.NtSuspendProcess)(handle)
    print(f"{'resumed' if args.resume else 'suspended'} {args.pid} ({path.value}), status {status:#x}")


if __name__ == "__main__":
    main()
