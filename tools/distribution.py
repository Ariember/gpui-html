"""Build a Windows release with project-drawn list markers.

Run with Python 3.11+ and fontTools 4.62.1 after fetching the locked crates.
The override and binaries live under target/distribution. The ordinary
workspace build, Cargo registry and lock file are left untouched.
"""

import argparse
from hashlib import sha256
from io import BytesIO
import json
import os
from pathlib import Path
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import tomllib

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.t2CharStringPen import T2CharStringPen


ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target" / "distribution"
VERSION = "0.2.4"
CRATE = f"blitz-dom-{VERSION}"
FONT = "assets/moz-bullet-font.otf"
PROGRAMS = ("html-gallery", "gpui-html-script-host", "html-bench")


def marker_font() -> bytes:
    """Draw the markers on a 1000-unit grid without loading any other font."""
    cmap = {
        0x20: "space",
        0x2022: "disc",
        0x25AA: "square",
        0x25B8: "right",
        0x25BE: "down",
        0x25C2: "left",
        0x25E6: "ring",
    }
    widths = {name: 640 for name in [".notdef", *cmap.values()]}
    widths["space"] = 300
    pens = {name: T2CharStringPen(width, None) for name, width in widths.items()}
    bearings = dict.fromkeys(widths, 0)

    def polygon(name, points):
        pen = pens[name]
        pen.moveTo(points[0])
        for point in points[1:]:
            pen.lineTo(point)
        pen.closePath()
        bearings[name] = min(x for x, _ in points)

    def circle(name, radius, winding=1):
        # Four cubic arcs around the marker centre. The ring's inner contour
        # winds backwards so non-zero winding also leaves the centre clear.
        pen = pens[name]
        x, y = 320, 280
        r, d = radius, round(0.55228475 * radius)
        pen.moveTo((x + r, y))
        pen.curveTo((x + r, y + d * winding),
                    (x + d, y + r * winding), (x, y + r * winding))
        pen.curveTo((x - d, y + r * winding),
                    (x - r, y + d * winding), (x - r, y))
        pen.curveTo((x - r, y - d * winding),
                    (x - d, y - r * winding), (x, y - r * winding))
        pen.curveTo((x + d, y - r * winding),
                    (x + r, y - d * winding), (x + r, y))
        pen.closePath()
        if winding == 1:
            bearings[name] = x - radius

    polygon("square", [(185, 145), (455, 145), (455, 415), (185, 415)])
    polygon("right", [(160, 60), (520, 280), (160, 500)])
    polygon("left", [(480, 500), (120, 280), (480, 60)])
    polygon("down", [(100, 450), (320, 90), (540, 450)])
    circle("disc", 152)
    circle("ring", 174)
    circle("ring", 108, -1)

    builder = FontBuilder(1000, isTTF=False)
    builder.setupGlyphOrder(list(widths))
    builder.setupCharacterMap(cmap)
    builder.setupHorizontalMetrics({k: (v, bearings[k]) for k, v in widths.items()})
    builder.setupHorizontalHeader(ascent=800, descent=-200)
    # Blitz selects this family explicitly for list markers.
    ps_name = "GPUIHTMLBullet-Regular"
    builder.setupNameTable({
        "familyName": "Bullet",
        "styleName": "Regular",
        "fullName": "GPUI HTML Bullet Regular",
        "psName": ps_name,
        "uniqueFontIdentifier": "GPUI HTML Bullet 1.0",
        "version": "Version 1.0",
    })
    builder.setupOS2(sTypoAscender=800, sTypoDescender=-200,
                     usWinAscent=800, usWinDescent=200, fsType=0)
    builder.setupPost()
    builder.setupCFF(ps_name, {"FamilyName": "Bullet", "Weight": "Regular"},
                     {k: pen.getCharString() for k, pen in pens.items()}, {})
    builder.font.recalcTimestamp = False
    builder.font["head"].created = builder.font["head"].modified = 3_800_000_000
    result = BytesIO()
    builder.save(result)
    return result.getvalue()


def locked_archive() -> bytes:
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    versions = [p for p in lock["package"] if p["name"] == "blitz-dom"]
    if len(versions) != 1 or versions[0]["version"] != VERSION:
        raise ValueError("Review marker requirements for the new blitz-dom version")
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    archives = cargo_home / "registry" / "cache"
    for path in archives.glob(f"*/{CRATE}.crate"):
        data = path.read_bytes()
        if sha256(data).hexdigest() == versions[0]["checksum"]:
            return data
    raise ValueError(f"No matching {CRATE} archive in Cargo cache. Run cargo fetch --locked")


def prepare(target: Path, archive: bytes, replacement: bytes) -> tuple[Path, bytes]:
    """Materialize only the locked manifest, code, CSS and replacement font."""
    with tarfile.open(fileobj=BytesIO(archive), mode="r:gz") as package:
        original = package.extractfile(f"{CRATE}/{FONT}").read()
        if replacement == original:
            raise ValueError("Replacement must differ from upstream asset")
        files = {FONT: replacement}
        for member in package:
            name = member.name.removeprefix(f"{CRATE}/")
            if name in ("Cargo.toml", "assets/default.css") or name.startswith("src/"):
                if not member.isfile() or ".." in Path(name).parts:
                    raise ValueError(f"Unexpected archive member {name}")
                files[name] = package.extractfile(member).read()

    digest = sha256(archive + replacement).hexdigest()[:20]
    folder = target / "overrides" / f"{CRATE}-{digest}"
    if not folder.exists():
        folder.parent.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(dir=folder.parent) as staging:
            tree = Path(staging) / CRATE
            for name, data in files.items():
                dest = tree / name
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(data)
            tree.rename(folder)
    for name, data in files.items():
        if (folder / name).read_bytes() != data:
            raise ValueError(f"Modified override file: {folder / name}")
    return folder, original


def check_binary(path: Path, original: bytes, replacement: bytes, uses_engine: bool):
    binary = path.read_bytes()
    if original in binary:
        raise ValueError(f"{path.name} still contains the upstream marker font")
    if uses_engine and replacement not in binary:
        raise ValueError(f"{path.name} does not contain the replacement marker font")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["prepare", "build", "verify"])
    parser.add_argument("--jobs", type=int, default=2)
    options = parser.parse_args()
    if options.jobs < 1:
        parser.error("--jobs must be positive")
    replacement = marker_font()
    override, original = prepare(TARGET, locked_archive(), replacement)
    print(f"Generated Bullet OTF sha256={sha256(replacement).hexdigest()}")
    config = "paths=" + json.dumps([override.as_posix()], ensure_ascii=False)
    cargo = ["cargo", "--config", config]
    flags = ["--locked", "--offline"]
    env = {**os.environ, "CARGO_TARGET_DIR": str(TARGET)}
    if options.command != "verify":
        raw = subprocess.check_output(
            [*cargo, "metadata", *flags, "--format-version", "1", "--all-features",
             "--filter-platform", "x86_64-pc-windows-msvc"], cwd=ROOT, env=env)
        manifests = [Path(p["manifest_path"]).resolve() for p in json.loads(raw)["packages"]
                     if p["name"] == "blitz-dom"]
        if manifests != [(override / "Cargo.toml").resolve()]:
            raise ValueError("Cargo did not apply the isolated blitz-dom override")
        print(f"Verified Cargo override at {override}")
    if options.command == "prepare":
        return
    if options.command == "build":
        packages = [part for name in PROGRAMS for part in ("-p", name)]
        subprocess.run([*cargo, "build", *flags, "--release", "--jobs", str(options.jobs),
                        "--target-dir", str(TARGET), *packages,
                        "--features", "html-gallery/script-client"], cwd=ROOT, env=env, check=True)
    for program in PROGRAMS:
        path = TARGET / "release" / f"{program}.exe"
        check_binary(path, original, replacement, program != "html-bench")
        print(f"Verified {path}")


if __name__ == "__main__":
    main()
