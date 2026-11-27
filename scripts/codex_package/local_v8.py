"""Populate cargo-local's verified mirror, independently of package builds."""

import hashlib
import shutil
import tempfile
import time
from pathlib import Path
from urllib.request import urlopen

from .targets import REPO_ROOT, TargetSpec


def _checksums(path: Path) -> dict[str, str]:
    entries = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        digest, name = line.split()
        if name in entries:
            raise RuntimeError(f"Duplicate V8 checksum for {name} in {path}")
        entries[name] = digest
    return entries


def _sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _ensure(path: Path, digest: str, release: str) -> None:
    if not path.is_symlink() and path.is_file() and _sha256(path) == digest:
        return

    # Avoid cached redirects with expired signatures. Publish only verified bytes.
    url = f"{release}/{path.name}?cache_bust={time.time_ns()}"
    with tempfile.TemporaryDirectory(dir=path.parent) as staging:
        download = Path(staging) / path.name
        with urlopen(url, timeout=120) as response, download.open("wb") as output:
            shutil.copyfileobj(response, output)
        if _sha256(download) != digest:
            raise RuntimeError(f"V8 SHA-256 mismatch for {path.name}")
        download.replace(path)


def fetch_codex_v8_artifacts(
    spec: TargetSpec, *, cache_root: Path, profile: str = "ptrcomp_sandbox_release"
) -> None:
    import tomllib

    with (REPO_ROOT / "codex-rs/Cargo.lock").open("rb") as lock:
        packages = tomllib.load(lock)["package"]
    (version,) = {pkg["version"] for pkg in packages if pkg["name"] == "v8"}
    pin_file = f"rusty_v8_{version.replace('.', '_')}_release_manifests.sha256"
    pins = REPO_ROOT / "third_party/v8" / pin_file
    suffix = f"{profile}_{spec.target}"
    manifest = f"rusty_v8_{suffix}.sha256"
    digest = _checksums(pins).get(manifest)
    if not digest:
        raise RuntimeError(f"No trusted SHA-256 for {manifest} in {pins}")

    release = f"https://github.com/openai/codex/releases/download/rusty-v8-v{version}"
    cache = cache_root / f"rusty-v8-{version}-{spec.target}"
    cache.mkdir(parents=True, exist_ok=True)
    _ensure(cache / manifest, digest, release)
    checksums = _checksums(cache / manifest)
    archive = (
        f"rusty_v8_{suffix}.lib.gz" if spec.is_windows else f"librusty_v8_{suffix}.a.gz"
    )
    binding = f"src_binding_{suffix}.rs"
    if checksums.keys() != {archive, binding}:
        raise RuntimeError(
            f"Expected checksums for {archive} and {binding} in {manifest}"
        )
    for name in (archive, binding):
        _ensure(cache / name, checksums[name], release)
