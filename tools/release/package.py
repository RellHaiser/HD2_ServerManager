"""Builds a release archive from a release build (docs/02-plan.md, step 6k).

    python tools/release/package.py --platform PLATFORM [--target-dir DIR] [--out dist] [--tag v0.1.0]
    python tools/release/package.py --notes-only [--out dist]
    python tools/release/package.py --check-tag v0.1.0

PLATFORM is one of:

| platform      | Rust target                 | archive  | programs              |
|---------------|-----------------------------|----------|-----------------------|
| `windows-x64` | `x86_64-pc-windows-msvc`    | `.zip`   | hd2sm.exe, hd2smw.exe |
| `linux-x64`   | `x86_64-unknown-linux-gnu`  | `.tar.gz`| hd2sm                 |
| `linux-arm64` | `aarch64-unknown-linux-gnu` | `.tar.gz`| hd2sm                 |
| `freebsd-x64` | `x86_64-unknown-freebsd`    | `.tar.gz`| hd2sm                 |

These are the platforms the port's 64-bit build (HD2_SabreSquadron's `devel64`) has packages for.

Run from the repository root after `cargo build --release --locked -p hd2sm --target <Rust target>` (off
Windows with `CARGO_PROFILE_RELEASE_STRIP=debuginfo` set, as package.yml does: the line tables otherwise
make the program four times the size). The programs are looked for in `--target-dir`, by default
`target/<Rust target>/release`, or `target/release` when the platform is this computer's own and it was
built without `--target`. Writes into `--out`:

- `hd2sm-<version>-<platform>.zip` (Windows) or `.tar.gz` (the others), holding one folder of the same
  name with the programs, hd2sm.example.toml, README.md, OPERATOR-GUIDE.md, LICENSE-MIT, LICENSE-APACHE,
  THIRD-PARTY-NOTICES.txt, the static maintenance page and SHA256SUMS (of the others);
- `hd2sm-<version>-<platform>.<ext>.sha256` (`sha256sum -c` checks it);
- `RELEASE-NOTES.md` for the GitHub release, listing every archive in `--out`.

`--notes-only` writes RELEASE-NOTES.md alone, from the `.sha256` files in `--out` (the release workflow
packages each platform on its own runner and writes the notes once all are together). `--check-tag` only
checks the tag against the version, before anything is built.

The version is the workspace's (`[workspace.package] version`); with `--tag` the tag must be `v<version>`.
THIRD-PARTY-NOTICES.txt lists every crate built into hd2sm for that platform (from `cargo metadata`), with
the licence and notice files each crate ships (a text seen before is referred to, not repeated), and the
web assets vendored into the admin site. Standard library only; runs on any of the platforms (packaging
for one platform on another works, given the programs).
"""

import argparse
import dataclasses
import hashlib
import io
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tarfile
import time
import tomllib
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[2]
LICENCE_FILE = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense|authors)", re.IGNORECASE)
VENDOR = ROOT / "crates" / "hd2sm-web" / "assets" / "vendor"
ARCHIVE_SUFFIXES = (".zip", ".tar.gz")


@dataclasses.dataclass(frozen=True)
class Platform:
    triple: str
    programs: tuple[str, ...]
    # How the release notes describe it.
    about: str

    @property
    def windows(self) -> bool:
        return "-windows-" in self.triple

    @property
    def suffix(self) -> str:
        return ".zip" if self.windows else ".tar.gz"


PLATFORMS = {
    "windows-x64": Platform(
        "x86_64-pc-windows-msvc",
        ("hd2sm.exe", "hd2smw.exe"),
        "64-bit Windows 10 (1809 or later) or Windows Server 2019 or later",
    ),
    "linux-x64": Platform(
        "x86_64-unknown-linux-gnu", ("hd2sm",), "Linux on x86-64 (built on Ubuntu 24.04: glibc 2.39 or later)"
    ),
    "linux-arm64": Platform(
        "aarch64-unknown-linux-gnu", ("hd2sm",), "Linux on 64-bit ARM (built on Ubuntu 24.04: glibc 2.39 or later)"
    ),
    "freebsd-x64": Platform("x86_64-unknown-freebsd", ("hd2sm",), "FreeBSD 14 on x86-64"),
}

# What hd2sm runs off Windows (docs/07-operator-guide.md, section 8): said in the release notes while any
# Linux or FreeBSD archive is in them. Change it when that changes.
UNIX_STATUS = (
    "On Linux and FreeBSD hd2sm runs as a system service and manages "
    "[OpenHD2](https://github.com/RellHaiser/OpenHD2_game)'s dedicated server (`OpenHD2DS`, not included), "
    "not the original Windows ones: see OPERATOR-GUIDE.md, section 8."
)


def workspace_version() -> str:
    with open(ROOT / "Cargo.toml", "rb") as f:
        return tomllib.load(f)["workspace"]["package"]["version"]


def check_tag(tag: str, version: str) -> bool:
    if tag == f"v{version}":
        return True
    print(f"tag {tag} does not match the workspace version {version} (expected v{version})")
    return False


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def host_triple() -> str | None:
    try:
        out = subprocess.run(["rustc", "-vV"], check=True, capture_output=True, text=True).stdout
    except (OSError, subprocess.CalledProcessError):
        return None
    return next((line.split(":", 1)[1].strip() for line in out.splitlines() if line.startswith("host:")), None)


def find_target_dir(platform: Platform) -> pathlib.Path | None:
    """Where the release build of `platform` is: built with `--target`, or natively without it."""
    candidates = [ROOT / "target" / platform.triple / "release"]
    if host_triple() == platform.triple:
        candidates.append(ROOT / "target" / "release")
    for candidate in candidates:
        if all((candidate / program).is_file() for program in platform.programs):
            return candidate
    print("no release build of hd2sm for", platform.triple, "in", " or ".join(str(c) for c in candidates))
    return None


def shipped_crates(triple: str) -> list[dict]:
    """The packages hd2sm is built from for `triple`: normal dependencies of the `hd2sm` package,
    transitively, without the workspace's own crates."""
    raw = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", triple],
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


def archive_platform(name: str) -> str | None:
    """The platform of an archive named `hd2sm-<version>-<platform>.<ext>`."""
    stem = next((name[: -len(s)] for s in ARCHIVE_SUFFIXES if name.endswith(s)), None)
    return next((p for p in PLATFORMS if stem and stem.endswith(f"-{p}")), None)


def release_notes(version: str, out: pathlib.Path) -> str:
    """The notes for every archive of this version in `out` (from their `.sha256` files), Windows first."""
    entries = []
    for sums in out.glob(f"hd2sm-{version}-*.sha256"):
        digest, name = sums.read_text(encoding="utf-8").split()
        platform = archive_platform(name)
        if platform is None or not (out / name).is_file():
            continue
        entries.append((list(PLATFORMS).index(platform), name, digest, platform))
    entries.sort()
    archives = "\n".join(
        f"- `{name}`: {PLATFORMS[platform].about}. SHA-256 `{digest}`" for _, name, digest, platform in entries
    )
    platforms = {platform for *_, platform in entries}
    notes = f"""hd2sm {version}: a manager for Hidden & Dangerous 2 dedicated servers.

Download the archive for your system, unpack it into a folder of its own and follow `OPERATOR-GUIDE.md`:

{archives}

Each SHA-256 is also in the archive's `.sha256` file (`sha256sum -c` checks it); the `SHA256SUMS` inside
covers the files in the archive.
"""
    if "windows-x64" in platforms:
        notes += """
The Windows programs are not code-signed: Windows SmartScreen warns on first start ("Windows protected
your PC"; More info, Run anyway). Check the SHA-256 above first.
"""
    if any(not PLATFORMS[p].windows for p in platforms):
        notes += f"\n{UNIX_STATUS}\n"
    return notes


def write_tar_gz(path: pathlib.Path, staging: pathlib.Path, root: str, names: list[str], programs: set[str]):
    """A gzipped tar of `names` (inside `staging`) under the folder `root`, with Unix permissions set here
    rather than taken from the files (Windows has none to give): programs and folders 755, the rest 644."""
    mtime = int(os.environ.get("SOURCE_DATE_EPOCH", time.time()))

    def info(name: str, mode: int, kind: bytes = tarfile.REGTYPE) -> tarfile.TarInfo:
        entry = tarfile.TarInfo(name)
        entry.type, entry.mode, entry.mtime = kind, mode, mtime
        entry.uid = entry.gid = 0
        entry.uname = entry.gname = "root"
        return entry

    folders = sorted({str(parent) for n in names for parent in pathlib.PurePosixPath(n).parents} - {"."})
    with tarfile.open(path, "w:gz", format=tarfile.PAX_FORMAT) as archive:
        archive.addfile(info(root, 0o755, tarfile.DIRTYPE))
        for folder in folders:
            archive.addfile(info(f"{root}/{folder}", 0o755, tarfile.DIRTYPE))
        for name in names:
            data = (staging / name).read_bytes()
            entry = info(f"{root}/{name}", 0o755 if name in programs else 0o644)
            entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))


def package(platform_name: str, target_dir: str | None, out: pathlib.Path, version: str) -> int:
    platform = PLATFORMS[platform_name]
    target = (ROOT / target_dir).resolve() if target_dir else find_target_dir(platform)
    if target is None:
        return 1
    name = f"hd2sm-{version}-{platform_name}"
    staging = out / name
    if staging.exists():
        shutil.rmtree(staging)
    staging.mkdir(parents=True)

    files = {program: target / program for program in platform.programs}
    files |= {
        "hd2sm.example.toml": ROOT / "hd2sm.example.toml",
        "README.md": ROOT / "README.md",
        "OPERATOR-GUIDE.md": ROOT / "docs" / "07-operator-guide.md",
        "LICENSE-MIT": ROOT / "LICENSE-MIT",
        "LICENSE-APACHE": ROOT / "LICENSE-APACHE",
        "static/maintenance/index.html": ROOT / "static" / "maintenance" / "index.html",
    }
    for dest, src in files.items():
        if not src.is_file():
            print(f"missing: {src}")
            return 1
        dest_path = staging / dest
        dest_path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dest_path)
    crates = shipped_crates(platform.triple)
    (staging / "THIRD-PARTY-NOTICES.txt").write_text(notices(crates), encoding="utf-8", newline="\n")

    names = sorted(p.relative_to(staging).as_posix() for p in staging.rglob("*") if p.is_file())
    sums = "".join(f"{sha256(staging / n)}  {n}\n" for n in names)
    (staging / "SHA256SUMS").write_text(sums, encoding="utf-8", newline="\n")
    names.append("SHA256SUMS")

    archive_path = out / f"{name}{platform.suffix}"
    for stale in (out / f"{name}{s}" for s in ARCHIVE_SUFFIXES):
        stale.unlink(missing_ok=True)
    if platform.windows:
        with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for entry in names:
                archive.write(staging / entry, f"{name}/{entry}")
    else:
        write_tar_gz(archive_path, staging, name, names, set(platform.programs))
    digest = sha256(archive_path)
    (out / f"{archive_path.name}.sha256").write_text(f"{digest}  {archive_path.name}\n", encoding="utf-8", newline="\n")
    print(f"{archive_path} ({archive_path.stat().st_size // 1024} KiB, {len(crates)} third-party crates)")
    print(f"SHA-256 {digest}")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Builds a release archive from a release build.")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--platform", choices=list(PLATFORMS), help="package this platform's release build")
    mode.add_argument("--notes-only", action="store_true", help="write RELEASE-NOTES.md for the archives in --out")
    mode.add_argument("--check-tag", metavar="TAG", help="check TAG against the workspace version, and stop")
    parser.add_argument("--target-dir", help="where the programs are (default: found under target/)")
    parser.add_argument("--out", default="dist")
    parser.add_argument("--tag", help="the git tag being released; must be v<workspace version>")
    args = parser.parse_args()

    version = workspace_version()
    if args.check_tag is not None:
        return 0 if check_tag(args.check_tag, version) else 1
    if args.tag is not None and not check_tag(args.tag, version):
        return 1
    out = (ROOT / args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    if args.platform is not None:
        status = package(args.platform, args.target_dir, out, version)
        if status:
            return status
    notes = release_notes(version, out)
    (out / "RELEASE-NOTES.md").write_text(notes, encoding="utf-8", newline="\n")
    if args.notes_only:
        print(notes)
    return 0


if __name__ == "__main__":
    sys.exit(main())
