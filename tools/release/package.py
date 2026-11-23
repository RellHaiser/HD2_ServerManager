"""Builds the release zip from a release build (docs/02-plan.md, step 6k).

    python tools/release/package.py [--arch x64|x86] [--target-dir DIR] --out dist [--tag v0.1.0]

Run from the repository root after `cargo build --release --locked -p hd2sm` (for `--arch x86`, with
`--target i686-pc-windows-msvc`; its programs are in `target/i686-pc-windows-msvc/release`, the default
`--target-dir` for that arch). Writes into `--out`:

- `hd2sm-<version>-windows-<arch>.zip` with hd2sm.exe, hd2smw.exe, hd2sm.example.toml, README.md,
  OPERATOR-GUIDE.md, LICENSE-MIT, LICENSE-APACHE, THIRD-PARTY-NOTICES.txt, the static maintenance page and
  SHA256SUMS (of the others);
- `hd2sm-<version>-windows-<arch>.zip.sha256`;
- `RELEASE-NOTES.md` for the GitHub release, listing every zip in `--out`.

`x86` is the 32-bit build, for 32-bit WINE prefixes (docs/02-plan.md, Phase 7).

The version is the workspace's (`[workspace.package] version`); with `--tag` the tag must be `v<version>`.
THIRD-PARTY-NOTICES.txt lists every crate built into hd2sm.exe for Windows (from `cargo metadata`), with
the licence and notice files each crate ships (a text seen before is referred to, not repeated), and the
web assets vendored into the admin site. Standard library only.
"""

import argparse
import hashlib
import json
import pathlib
import re
import shutil
import subprocess
import sys
import tomllib
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
TARGETS = {"x64": "x86_64-pc-windows-msvc", "x86": "i686-pc-windows-msvc"}
LICENCE_FILE = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense|authors)", re.IGNORECASE)
VENDOR = ROOT / "crates" / "hd2sm-web" / "assets" / "vendor"


def workspace_version() -> str:
    with open(ROOT / "Cargo.toml", "rb") as f:
        return tomllib.load(f)["workspace"]["package"]["version"]


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def shipped_crates(target: str) -> list[dict]:
    """The packages hd2sm.exe is built from on Windows: normal dependencies of the `hd2sm` package,
    transitively, without the workspace's own crates."""
    raw = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target],
        cwd=ROOT,
        check=True,
        capture_output=True,
    ).stdout
    meta = json.loads(raw)
    packages = {p["id"]: p for p in meta["packages"]}
    members = set(meta["workspace_members"])
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    start = next(p["id"] for p in meta["packages"] if p["name"] == "hd2sm" and p["id"] in members)
    seen, pending = set(), [start]
    while pending:
        node = nodes[pending.pop()]
        for dep in node["deps"]:
            if not any(kind["kind"] is None for kind in dep["dep_kinds"]):
                continue  # dev- and build-dependencies are not in the program
            if dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                pending.append(dep["pkg"])
    crates = [packages[i] for i in seen if i not in members]
    return sorted(crates, key=lambda p: (p["name"].lower(), p["version"]))


def source_notice(folder: pathlib.Path) -> str | None:
    """The comment block at the top of `src/lib.rs`, when it is a copyright or licence notice (some
    crates carry their notice there instead of in a file of its own)."""
    lib = folder / "src" / "lib.rs"
    if not lib.is_file():
        return None
    lines = []
    for line in lib.read_text(encoding="utf-8", errors="replace").splitlines():
        stripped = line.strip()
        if stripped.startswith(("//", "/*", "*")) or (not stripped and lines):
            lines.append(line)
        elif stripped:
            break
    text = "\n".join(lines).strip()
    return text if ("Copyright" in text or "Permission is hereby granted" in text) else None


def notices(crates: list[dict]) -> str:
    out = [
        "Third-party software in hd2sm",
        "=============================",
        "",
        "hd2sm itself is licensed MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE). It contains the",
        "software below, under the licences given. Where a crate ships the same licence text as one",
        "listed earlier, it is referred to instead of repeated.",
        "",
        "Web assets served by the admin site",
        "-----------------------------------",
        "",
    ]
    for name, licence in [("htmx 2.0.11", "htmx-LICENSE.txt"), ("uPlot 1.6.32", "uPlot-LICENSE.txt")]:
        out += [f"== {name} ==", "", (VENDOR / licence).read_text(encoding="utf-8").strip(), ""]
    out += ["Rust crates", "-----------", ""]
    first_seen: dict[str, str] = {}
    for crate in crates:
        title = f"{crate['name']} {crate['version']}"
        out.append(f"== {title} ==")
        out.append(f"Licence: {crate.get('license') or crate.get('license_file') or 'not stated'}")
        if crate.get("repository"):
            out.append(f"Source: {crate['repository']}")
        if any("proc-macro" in target["kind"] for target in crate["targets"]):
            out.append("(a compile-time macro crate: used to build hd2sm, not part of the program)")
        folder = pathlib.Path(crate["manifest_path"]).parent
        files = sorted(
            (f for f in folder.iterdir() if f.is_file() and LICENCE_FILE.match(f.name)),
            key=lambda f: f.name.lower(),
        )
        if not files:
            notice = source_notice(folder)
            if notice:
                out += ["", "--- notice at the top of src/lib.rs ---", notice]
            else:
                out.append("(the crate ships no licence file; its licence is the one stated above)")
        for file in files:
            text = file.read_text(encoding="utf-8", errors="replace").strip()
            key = hashlib.sha256(re.sub(r"\s+", " ", text).encode()).hexdigest()
            if key in first_seen:
                out.append(f"{file.name}: the same text as {first_seen[key]}")
            else:
                first_seen[key] = f"{title} ({file.name})"
                out += ["", f"--- {file.name} ---", text]
        if crate["name"] == "libsqlite3-sys":
            out += ["", "This crate bundles SQLite, which is in the public domain (https://sqlite.org/copyright.html)."]
        out.append("")
    return "\n".join(out) + "\n"


def release_notes(version: str, out: pathlib.Path) -> str:
    """The notes for every zip packaged into `out` so far."""
    lines = []
    for sums in sorted(out.glob("*.zip.sha256")):
        digest, name = sums.read_text(encoding="utf-8").split()
        what = (
            "32-bit, for 32-bit WINE prefixes on Linux (WINE support is still being built)"
            if "-windows-x86." in name
            else "64-bit Windows: the one to use on Windows"
        )
        lines.append(f"- `{name}`: {what}. SHA-256 `{digest}`")
    zips = "\n".join(lines)
    return f"""hd2sm {version}: a manager for Hidden & Dangerous 2 dedicated servers on Windows.

Download a zip, unpack it into a folder of its own and follow `OPERATOR-GUIDE.md`:

{zips}

Each SHA-256 is also in the zip's `.sha256` file; the zip's `SHA256SUMS` covers the files inside.

The programs are not code-signed: Windows SmartScreen warns on first start ("Windows protected your PC";
More info, Run anyway). Check the SHA-256 above first.
"""


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--arch", choices=sorted(TARGETS), default="x64")
    parser.add_argument("--target-dir", help="default: target/release, or target/<target>/release for x86")
    parser.add_argument("--out", default="dist")
    parser.add_argument("--tag", help="the git tag being released; must be v<workspace version>")
    args = parser.parse_args()

    version = workspace_version()
    if args.tag is not None and args.tag != f"v{version}":
        print(f"tag {args.tag} does not match the workspace version {version} (expected v{version})")
        return 1
    target_dir = args.target_dir or (
        "target/release" if args.arch == "x64" else f"target/{TARGETS[args.arch]}/release"
    )
    target = (ROOT / target_dir).resolve()
    out = (ROOT / args.out).resolve()
    name = f"hd2sm-{version}-windows-{args.arch}"
    staging = out / name
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True)

    files = {
        "hd2sm.exe": target / "hd2sm.exe",
        "hd2smw.exe": target / "hd2smw.exe",
        "hd2sm.example.toml": ROOT / "hd2sm.example.toml",
        "README.md": ROOT / "README.md",
        "OPERATOR-GUIDE.md": ROOT / "docs" / "07-operator-guide.md",
        "LICENSE-MIT": ROOT / "LICENSE-MIT",
        "LICENSE-APACHE": ROOT / "LICENSE-APACHE",
        "static/maintenance/index.html": ROOT / "static" / "maintenance" / "index.html"
    }
    for dest, src in files.items():
        if not src.is_file():
            print(f"missing: {src}")
            return 1
        dest_path = staging / dest
        dest_path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, staging / dest)
    crates = shipped_crates(TARGETS[args.arch])
    (staging / "THIRD-PARTY-NOTICES.txt").write_text(notices(crates), encoding="utf-8", newline="\n")

    names = sorted(
        p.relative_to(staging).as_posix()
        for p in staging.rglob("*")
        if p.is_file()
    )
    sums = "".join(f"{sha256(staging / n)}  {n}\n" for n in names)
    (staging / "SHA256SUMS").write_text(sums, encoding="utf-8", newline="\n")

    zip_path = out / f"{name}.zip"
    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for entry in [*names, "SHA256SUMS"]:
            archive.write(staging / entry, f"{name}/{entry}")
    zip_hash = sha256(zip_path)
    (out / f"{name}.zip.sha256").write_text(f"{zip_hash}  {zip_path.name}\n", encoding="utf-8", newline="\n")
    (out / "RELEASE-NOTES.md").write_text(release_notes(version, out), encoding="utf-8", newline="\n")
    print(f"{zip_path} ({zip_path.stat().st_size // 1024} KiB, {len(crates)} third-party crates)")
    print(f"SHA-256 {zip_hash}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
