"""Download the PSPLIB single-mode J30 and J60 data and check pinned hashes.

The raw PSPLIB files are not part of this repository. This script downloads
them from PSPLIB (or copies them from a directory with `--from`), checks the
SHA-256 pins below, extracts the instances to `data/j30` and `data/j60` and
keeps the three solution tables in `data` for `benchmarks/psplib`.

- The two instance archives must match their pins. If PSPLIB repackages an
  archive, the script accepts it with a warning only when the 21 benchmark
  instances inside still match their own pins.
- The solution tables change when PSPLIB records new results (J60 bounds and
  best known makespans). A table that differs from its pin is accepted with
  a warning if it still gives the reference values in `psplib.CASES` for the
  21 cases; otherwise the script stops, because the published optima behind
  the benchmark have changed.

    python fetch.py                     # download from PSPLIB
    python fetch.py --from ~/Downloads  # use files downloaded by hand
"""
import argparse
import hashlib
import io
from pathlib import Path
import shutil
import sys
import urllib.request
import zipfile

from psplib import CASES, DATA

SITE = "https://www.om-db.wi.tum.de/psplib"
# name: (URL, SHA-256 of the file as downloaded on 30 November 2026)
FILES = {
    "j30.sm.zip": (f"{SITE}/download_dataset.php?set=j30&mode=sm&format=zip",
                   "acd65524b95108a7ba08c1e512ffc6d028e9ba86a2a898b4462f71953e0f8467"),
    "j60.sm.zip": (f"{SITE}/download_dataset.php?set=j60&mode=sm&format=zip",
                   "bdb4e04c7ea3991d95180dda9d8cb2d5498a5770f5b546515d65c9a932594eab"),
    "j30opt.sm": (f"{SITE}/download_solution.php?set=j30&mode=sm&type=opt",
                  "9036456d909d5d2102975c13dd6fe36fe503b3ed1df5b91fa652aa7dc9648ee3"),
    "j60hrs.sm": (f"{SITE}/download_solution.php?set=j60&mode=sm&type=hrs",
                  "20d9a9ef4525bf7c50d34895a4b9b4f89f2a4dcf5fec4b31fab03fa8a31b6d1e"),
    "j60lb.sm": (f"{SITE}/download_solution.php?set=j60&mode=sm&type=lb",
                 "a4107cb3cfc23ecc7880ab2324b94b060e28721f4d62b12f3de44b05c292c528"),
}
# SHA-256 of the 21 benchmark instances.
INSTANCES = {
    "j301_3": "1248cffa21e6d6a518d1cf382b9019b695bd9b80f4d7718874d21f4eaa5f8a34",
    "j306_3": "2891744f94f6997a1bbe59dffd9c9ad944724a6214020074cd6111e1879a1829",
    "j3011_3": "0418524e573b80e90709933dcc0756665dc6062e915637c895b1c726b6f6122d",
    "j3016_3": "b42ad94325ee8263d034d8ac9ec29daf028e0efe21bc37186221f6510031bb51",
    "j3017_3": "25c7172b1e5959face630aa2249613aad50bc171b2581b469c2ee68732b17e16",
    "j3022_3": "8047c8aba4f46260ba008cdccb21e6e390c3081c1232916f0f8f80bc2a71a54b",
    "j3027_3": "79b73061e97fa1f3b45bcd70b2cf0c3e7b16e0abef9a470441611ed7978955a8",
    "j3032_3": "1d07a4dcbdb2c95317440852769915b46e71224e3eab4d8d1d5f88d204de13bd",
    "j3033_3": "9e3998586676323412bfb2ce0840ddcef4eeb85e0a30af63e12d3f5a663049ef",
    "j3038_3": "8df64a0b561a5efb4dea43126f9bb286394483ad06735eadbdc60e57fd146173",
    "j3043_3": "6d4283a55903d4151c7e0d85e6d1531c59a9f05b13f3a495807fc64d5df9da50",
    "j3048_3": "c02762e81db5ac6c61ceafaa76b6e66047e9f9460251124e9470283326f241b9",
    "j601_3": "7a7b06b7a7ca2e5137bc6a18fc9ab05fca32426320ba8abb9c6da577dc5fb3fa",
    "j606_3": "e963587a289ada42c28cfa076111e7fbf36db5d979264acf88facb5314b68384",
    "j6011_3": "3722703f2dc7e77094fa6f1dd2c45a92e1c0a30ef003d2f9f5f4c62105976236",
    "j6016_3": "4740c01980e0b3da0c641190c35d96e2324adfb9ee8136242622a2cc3f9a52b7",
    "j6017_3": "d3a9bbe75363ff0fca1b8bce12ee3c77751d46589ab6de700914a683cc5e39f8",
    "j6022_3": "ac05246c5e07ef8e26c00901a6fde7da003aa605daf715ad4fa972a814c1b091",
    "j6027_3": "1aba14245a0203a465684e864474e4e30e517636ecb9caf02cc0ba53a38bd794",
    "j6032_3": "38f50d4b9e2c076dcc29c686ea7fb68ed29a3d3bd1070053e937621c460cbf52",
    "j6041_3": "a64f90d96ee7aeebe305b4004dbfe26c275ff145869238c83319251dc9f6939e",
}


def sha(data):
    return hashlib.sha256(data).hexdigest()


def warn(message):
    print(f"warning: {message}", file=sys.stderr)


def obtain(name, source):
    """The file's bytes, from `source` or from PSPLIB."""
    url, _ = FILES[name]
    if source is None:
        request = urllib.request.Request(url, headers={"User-Agent": "lp-ip-craft benchmarks"})
        with urllib.request.urlopen(request, timeout=120) as response:
            return response.read()
    # Browsers may save the tables with a .txt suffix.
    for candidate in (source / name, source / f"{name}.txt"):
        if candidate.exists():
            return candidate.read_bytes()
    raise SystemExit(f"{name} not found in {source}")


def table(data, column):
    """(parameter, instance) -> integer value of `column` in a PSPLIB table."""
    values = {}
    for line in data.decode("latin-1").splitlines():
        parts = line.split()
        if len(parts) > column and all(p.isdigit() for p in parts[:column + 1]):
            values[int(parts[0]), int(parts[1])] = int(parts[column])
    return values


def references(tables):
    """The reference value of every case: its optimum, or (lower, upper)
    when the J60 lower bound and best known makespan differ."""
    opt = table(tables["j30opt.sm"], 2)
    hrs, lb = table(tables["j60hrs.sm"], 2), table(tables["j60lb.sm"], 2)
    out = {}
    for name in CASES:
        size, rest = name[:3], name[3:]
        parameter, instance = map(int, rest.split("_"))
        if size == "j30":
            out[name] = opt.get((parameter, instance))
        else:
            # The lower-bound table has no entry for 70 instances: their
            # optimum is open, not proved by the best known makespan.
            upper = hrs.get((parameter, instance))
            lower = lb.get((parameter, instance))
            out[name] = upper if lower == upper else (lower, upper)
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--from", dest="source", type=Path,
                        help="directory with the five files, downloaded by hand")
    args = parser.parse_args()
    data = {name: obtain(name, args.source) for name in FILES}
    changed_tables = []
    for name, content in data.items():
        if sha(content) != FILES[name][1]:
            if name.endswith(".zip"):
                warn(f"{name} differs from its pin; checking the benchmark instances inside")
            else:
                changed_tables.append(name)
    if changed_tables:
        found = references(data)
        expected = {name: CASES[name][2] for name in CASES}
        moved = {k: (expected[k], v) for k, v in found.items()
                 if (tuple(v) if isinstance(v, tuple) else v)
                 != (tuple(expected[k]) if isinstance(expected[k], tuple) else expected[k])}
        if moved:
            raise SystemExit(f"reference values changed (expected, found): {moved}")
        verb = "differs from its pin" if len(changed_tables) == 1 else "differ from their pins"
        warn(f"{', '.join(changed_tables)} {verb}; the 21 reference values still match")
    for size in ("j30", "j60"):
        target = DATA / size
        if target.is_symlink():
            target.unlink()
        elif target.exists():
            shutil.rmtree(target)
        target.mkdir(parents=True)
        with zipfile.ZipFile(io.BytesIO(data[f"{size}.sm.zip"])) as archive:
            for member in archive.namelist():
                base = Path(member).name
                if base.endswith(".sm") and base.startswith(size):
                    (target / base).write_bytes(archive.read(member))
    # The solution tables serve benchmarks/psplib, which adjudicates all 960.
    for name in ("j30opt.sm", "j60hrs.sm", "j60lb.sm"):
        (DATA / name).write_bytes(data[name])
    bad = [case for case, digest in INSTANCES.items()
           if not (path := DATA / case[:3] / f"{case}.sm").exists()
           or sha(path.read_bytes()) != digest]
    if bad:
        raise SystemExit(f"benchmark instances differ from their pins: {bad}")
    count = sum(1 for _ in DATA.glob("j*/*.sm"))
    print(f"{count} instances in {DATA}; the 21 benchmark instances match their pins")


if __name__ == "__main__":
    main()
