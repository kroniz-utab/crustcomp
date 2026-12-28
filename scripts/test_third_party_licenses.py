"""Regression checks: the release license gate and the installer keeping its output."""
import hashlib
import json
import os
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
NOTICES = "THIRD-PARTY-LICENSES.txt"


class Gate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.packages = []
        self.deps = []
        self.members = {}  # further workspace members: name -> deps

    def add(self, name, license="MIT", files=("LICENSE",), kind=None, version="1.0.0", **extra):
        crate = self.tmp / name
        crate.mkdir()
        for file in files:
            (crate / file).parent.mkdir(exist_ok=True)
            (crate / file).write_text(f"text of {name}/{file}\n")
        self.packages.append({"id": name, "name": name, "version": version, "license": license,
                              "manifest_path": str(crate / "Cargo.toml"), "source": CRATES_IO,
                              "repository": None, **extra})
        self.deps.append({"pkg": name, "dep_kinds": [{"kind": kind}]})

    def run_gate(self, *extra):
        nodes = [{"id": "app", "deps": self.deps}]
        nodes += [{"id": p["id"], "deps": []} for p in self.packages]
        nodes += [{"id": name, "deps": deps} for name, deps in self.members.items()]
        members = [{"id": name, "name": name} for name in ("app", *self.members)]
        meta = self.tmp / "meta.json"
        meta.write_text(json.dumps({"packages": [*members, *self.packages],
                                    "workspace_members": [m["id"] for m in members],
                                    "resolve": {"nodes": nodes}}))
        self.out = self.tmp / NOTICES
        return subprocess.run([sys.executable, "-I", ROOT / "scripts/third-party-licenses.py",
                               meta, self.out, *extra], capture_output=True, text=True)

    def assert_rejected(self, message, *extra):
        result = self.run_gate(*extra)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr)
        self.assertFalse(self.out.exists())

    def test_bundles_texts_of_normal_dependencies_only(self):
        self.add("ring", "Apache-2.0 AND ISC", ("LICENSE", "third_party/LICENSE"))
        self.add("dev-only", kind="dev")
        self.add("build-only", kind="build")
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        text = self.out.read_text()
        self.assertIn("text of ring/LICENSE", text)
        self.assertIn("text of ring/third_party/LICENSE", text)
        self.assertNotIn("-only", text)
        self.assertNotIn(str(self.tmp), text)

    def test_reads_a_licenses_directory(self):
        self.add("reuse", files=("LICENSES/MIT.txt",))
        self.assertEqual(self.run_gate().returncode, 0)
        self.assertIn("text of reuse/LICENSES/MIT.txt", self.out.read_text())

    def test_zstd_uses_bsd_and_retains_other_copying_files(self):
        self.add("zstd-sys", "BSD-3-Clause AND BSD-2-Clause", ("zstd/LICENSE", "zstd/COPYING"))
        self.add("other", files=("COPYING",))
        self.assertEqual(self.run_gate().returncode, 0)
        text = self.out.read_text()
        self.assertIn("text of zstd-sys/zstd/LICENSE", text)
        self.assertNotIn("text of zstd-sys/zstd/COPYING", text)
        self.assertIn("text of other/COPYING", text)

    def test_rejects_unreviewed_license(self):
        self.add("copyleft", "GPL-3.0-only")
        self.assert_rejected("copyleft 1.0.0: license 'GPL-3.0-only'")

    def test_rejects_crate_without_license_text(self):
        self.add("bare", files=())
        self.assert_rejected("bare 1.0.0: no license file")

    def test_apache_and_mit_keeps_the_mit_text(self):
        self.add("crust-mseed", "Apache-2.0 AND MIT", ("LICENSE", "LICENSE-MIT"))
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("text of crust-mseed/LICENSE-MIT", self.out.read_text())

    def test_title_and_root_package_can_be_chosen(self):
        self.add("of-first")
        self.add("of-second")
        first, second = self.deps
        self.deps = [first]
        self.members = {"second": [second]}
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("in this crustcomp binary", self.out.read_text())
        self.assertIn("of-second", self.out.read_text())

        result = self.run_gate("--title", "Inside second", "--root", "second")
        self.assertEqual(result.returncode, 0, result.stderr)
        text = self.out.read_text()
        self.assertTrue(text.startswith("Inside second\n"), text)
        self.assertIn("of-second", text)
        self.assertNotIn("of-first", text)
        self.out.unlink()
        self.assert_rejected("no workspace package named 'third'", "--root", "third")

    def test_extra_file_is_appended_and_required(self):
        extra = self.tmp / "std.html"
        self.assert_rejected("std.html", extra)
        extra.write_text("rust std notices")
        self.assertEqual(self.run_gate(extra).returncode, 0)
        self.assertIn("rust std notices", self.out.read_text())


class Installer(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        curl = self.tmp / "stubs/curl"
        curl.parent.mkdir()
        curl.write_text('#!/bin/sh\nwhile [ "$1" != -o ]; do url="$1"; shift; done\n'
                        f'cp "{self.tmp}/releases/${{url##*/}}" "$2"\n')
        curl.chmod(0o755)

    def install(self, tag, with_notices):
        stage = self.tmp / f"stage-{tag}"
        stage.mkdir()
        (stage / "crustcomp").write_text("#!/bin/sh\n")
        (stage / "crustcomp").chmod(0o755)
        if with_notices:
            (stage / NOTICES).write_text(f"notices {tag}")
        releases = self.tmp / "releases"
        releases.mkdir(exist_ok=True)
        asset = releases / f"crustcomp-{tag}-x86_64-unknown-linux-musl.tar.gz"
        with tarfile.open(asset, "w:gz") as tar:
            tar.add(stage, "crustcomp-release")
        Path(f"{asset}.sha256").write_text(hashlib.sha256(asset.read_bytes()).hexdigest())
        env = {"HOME": str(self.tmp), "PATH": f"{self.tmp}/stubs:{os.environ['PATH']}"}
        subprocess.run(["bash", ROOT / "install.sh", "--version", tag, "--root", self.tmp / "root",
                        "--bin-dir", self.tmp / "bin", "--no-init", "--no-modify-path"],
                       env=env, check=True, capture_output=True, umask=0o077)

    def test_notices_follow_the_binary_and_legacy_archives_still_install(self):
        installed = [self.tmp / d / f"crustcomp.{NOTICES}" for d in ("bin", "root/bin")]
        self.install("1.0.0", with_notices=True)
        for file in installed:
            self.assertEqual(file.read_text(), "notices 1.0.0")
            self.assertEqual(stat.S_IMODE(file.stat().st_mode), 0o644)
        self.install("0.1.0", with_notices=False)
        for file in installed:
            self.assertTrue(file.with_name("crustcomp").exists())
            self.assertFalse(file.exists(), "notices of another build must not stay")


if __name__ == "__main__":
    unittest.main()
