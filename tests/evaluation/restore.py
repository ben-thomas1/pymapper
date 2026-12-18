"""Restore one pinned evaluation pair from a local site-packages or CPython stdlib directory."""

import argparse
import hashlib
import shutil
import subprocess
import tomllib
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic

ROOT: Path = Path(__file__).resolve().parent
PROJECTS: dict[str, Path] = {p.parent.name: p.parent for p in ROOT.glob("*/*/source.toml")}


def snapshot(src: Path, dst: Path, package: str, notices: list[str]) -> str:
    """Hash sorted UTF-8 paths, a null byte and the 32-byte SHA-256 of each file."""
    files = [
        p.relative_to(src)
        for p in (src / package).rglob("*")
        if p.suffix in (".py", ".pyi") and not p.is_symlink()
        and "site-packages" not in p.relative_to(src).parts and not p.name.startswith("_sysconfigdata_")
    ]
    digest = hashlib.sha256()
    for path in sorted(files + [Path(name) for name in notices]):
        data = (src / path).read_bytes()
        digest.update(path.as_posix().encode() + b"\0" + hashlib.sha256(data).digest())
        (dst / path).parent.mkdir(parents=True, exist_ok=True)
        (dst / path).write_bytes(data)
    (dst / "pymapper.toml").write_text('mode = "library"\n', encoding="utf-8")
    return digest.hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name", choices=sorted(PROJECTS))
    parser.add_argument("directory", type=Path, help="site-packages for Requests or pandas, Lib for CPython")
    args = parser.parse_args()
    project = PROJECTS[args.name]
    spec = tomllib.loads((project / "source.toml").read_text(encoding="utf-8"))
    for name in ("pristine", "source"):
        if (project / name).exists():
            parser.error(f"move the existing {project / name} out of the way before restoring")
    start = monotonic()
    print(f"0/2 copying {args.name} {spec['version']}", flush=True)
    with TemporaryDirectory(dir=project) as stage:
        pristine = Path(stage) / "pristine"
        source = Path(stage) / "source"
        actual = snapshot(args.directory, pristine, spec["path"], spec["notices"])
        if actual != spec["sha256"]:
            parser.error(f"source hash mismatch, expected {spec['sha256']}, got {actual}")
        print(f"1/2 verified {args.name} in {monotonic() - start:.2f}s", flush=True)
        shutil.copytree(pristine, source)
        subprocess.run(["patch", "-s", "-f", "-p1", "-i", project / "bugs.patch"], cwd=source, check=True)
        pristine.rename(project / "pristine")
        source.rename(project / "source")
    print(f"2/2 restored {args.name} in {monotonic() - start:.2f}s", flush=True)


if __name__ == "__main__":
    main()
