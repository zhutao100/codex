"""Exercise the mirror entry point imported by the shared cargo-local wrapper."""

import hashlib
import io
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from codex_package.targets import TARGET_SPECS
from codex_package.v8 import fetch_codex_v8_artifacts


def checksums(files: dict[str, bytes]) -> bytes:
    return b"".join(
        f"{hashlib.sha256(data).hexdigest()}  {name}\r\n".encode()
        for name, data in files.items()
    )


class LocalV8Test(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (self.root / "codex-rs").mkdir()
        (self.root / "codex-rs/Cargo.lock").write_text(
            '[[package]]\nname = "v8"\nversion = "1.2.3"\n'
        )
        pins = self.root / "third_party/v8/rusty_v8_1_2_3_release_manifests.sha256"
        pins.parent.mkdir(parents=True)
        self.spec = TARGET_SPECS["aarch64-apple-darwin"]
        self.cache = self.root / f"rusty-v8-1.2.3-{self.spec.target}"
        self.releases = {}
        manifests = {}
        for profile in ("release", "ptrcomp_sandbox_release"):
            suffix = f"{profile}_{self.spec.target}"
            pair = {
                f"librusty_v8_{suffix}.a.gz": f"{profile} archive".encode(),
                f"src_binding_{suffix}.rs": f"{profile} binding".encode(),
            }
            self.releases.update(pair)
            manifests[f"rusty_v8_{suffix}.sha256"] = checksums(pair)
        pins.write_bytes(checksums(manifests))
        self.releases.update(manifests)
        self.enterContext(patch("codex_package.local_v8.REPO_ROOT", self.root))
        self.download = self.enterContext(
            patch("codex_package.local_v8.urlopen", side_effect=self.open_release)
        )

    def open_release(self, url, *, timeout):
        return io.BytesIO(self.releases[Path(urlsplit(url).path).name])

    def test_profiles_share_cache_and_repair_only_corrupt_files(self):
        fetch_codex_v8_artifacts(self.spec, cache_root=self.root)
        fetch_codex_v8_artifacts(self.spec, cache_root=self.root, profile="release")
        self.assertEqual(
            {path.name: path.read_bytes() for path in self.cache.iterdir()},
            self.releases,
        )
        self.download.reset_mock()
        fetch_codex_v8_artifacts(self.spec, cache_root=self.root)
        self.download.assert_not_called()
        binding = self.cache / f"src_binding_release_{self.spec.target}.rs"
        binding.write_bytes(b"corrupt")
        fetch_codex_v8_artifacts(self.spec, cache_root=self.root, profile="release")
        self.download.assert_called_once()
        self.assertEqual(binding.read_bytes(), self.releases[binding.name])

    def test_untrusted_manifest_stops_before_artifact_download(self):
        self.releases[f"rusty_v8_release_{self.spec.target}.sha256"] = b"tampered"
        with self.assertRaisesRegex(RuntimeError, "SHA-256 mismatch"):
            fetch_codex_v8_artifacts(self.spec, cache_root=self.root, profile="release")
        self.download.assert_called_once()
        self.assertEqual(list(self.cache.iterdir()), [])

    def test_corrupt_download_is_not_published(self):
        archive = f"librusty_v8_ptrcomp_sandbox_release_{self.spec.target}.a.gz"
        self.releases[archive] = b"corrupt"
        with self.assertRaisesRegex(RuntimeError, "SHA-256 mismatch"):
            fetch_codex_v8_artifacts(self.spec, cache_root=self.root)
        self.assertFalse((self.cache / archive).exists())
