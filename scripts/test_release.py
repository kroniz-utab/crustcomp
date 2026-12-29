"""scripts/publish-release.sh against stub gh, git and release-notes.sh."""
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "kroniz-utab/crustcomp"
SHA = "a" * 40
NAME = "crustcomp-0.1.0-x86_64-unknown-linux-musl"
ASSETS = [NAME + ".tar.gz", NAME + ".tar.gz.sha256"]

# One program for every stub: it keeps the "GitHub" state in state.json and fails call FAIL_AT.
STUB = r'''#!/usr/bin/env -S python3 -I -S
import json, os, shutil, sys
from pathlib import Path
root = Path(os.environ["STUB_ROOT"])
name, args = Path(sys.argv[0]).name, sys.argv[1:]
state = json.loads((root / "state.json").read_text())
line = " ".join([name, *args])
state["calls"].append(line)
def done(code=0, out=None):
    (root / "state.json").write_text(json.dumps(state))
    if out is not None:
        print(out)
    sys.exit(code)
if len(state["calls"]) == state["fail_at"]:
    done(1)
if name == "git":
    if args[:2] == ["remote", "get-url"]:
        done(out=state["push_url" if "--push" in args else "fetch_url"])
    if args[0] == "ls-remote" and state["tag"]:
        done(out=state["tag"] + "\trefs/tags/v0.1.0^{}")
    done()
if name == "release-notes.sh":
    done(out="- note")
if args[0] == "api":
    path = next(a for a in args if a.startswith("repos/"))
    if path.endswith("/git/refs"):
        state["tag"] = args[-1].split("=")[1]
        done()
    if "releases?" in path:
        rows = ["%s\tv0.1.0\t%s" % (r["id"], str(r["draft"]).lower()) for r in state["releases"]]
        done(out="\n".join(rows))
    release = state["releases"][0]
    if "PATCH" in args:
        release["draft"] = False
        done()
    done(out="\n".join([str(release["draft"]).lower(), *sorted(release["assets"])]))
if args[:2] == ["release", "create"]:
    shutil.rmtree(root / "assets", ignore_errors=True)
    assets = root / "assets"
    assets.mkdir()
    for file in (a for a in args if a.startswith("dist/")):
        shutil.copy(file, assets)
    state["releases"].append({"id": 5, "draft": True, "assets": sorted(os.listdir(assets))})
if args[:2] == ["release", "download"]:
    for file in (root / "assets").iterdir():
        shutil.copy(file, args[args.index("--dir") + 1])
done()
'''


class Stubbed(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)

    def reset(self, **changes):
        shutil.rmtree(self.tmp, ignore_errors=True)
        (self.tmp / "bin").mkdir(parents=True)
        (self.tmp / "repo/scripts").mkdir(parents=True)
        shutil.copy(ROOT / "scripts" / self.script, self.tmp / "repo/scripts")
        for stub in ("bin/gh", "bin/git", "repo/scripts/release-notes.sh"):
            (self.tmp / stub).write_text(STUB)
            (self.tmp / stub).chmod(0o755)
        url = f"https://github.com/{REPO}.git"
        state = {"calls": [], "fail_at": 0, "fetch_url": url, "push_url": url, "tag": None,
                 "releases": []}
        state.update(changes)
        (self.tmp / "state.json").write_text(json.dumps(state))
        self.pack(state.get("binary_version", "0.1.0"))

    def pack(self, binary_version):
        pass

    def state(self):
        return json.loads((self.tmp / "state.json").read_text())

    def start(self):
        env = dict(os.environ, STUB_ROOT=str(self.tmp), PATH=f"{self.tmp}/bin:{os.environ['PATH']}",
                   TAG="v0.1.0", GITHUB_SHA=SHA, GITHUB_OUTPUT=str(self.tmp / "output"))
        return subprocess.Popen(["bash", f"scripts/{self.script}"], cwd=self.tmp / "repo",
                                env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def run_case(self, code=None, **changes):
        self.reset(**changes)
        process = self.start()
        out = process.communicate(timeout=60)[0]
        state = self.state()
        if code is not None:
            self.assertEqual(process.returncode, code, out)
        self.assertFalse([c for c in state["calls"] if "delete" in c.lower()], state["calls"])
        return process.returncode, out, state

    def published(self, state):
        return [r for r in state["releases"] if not r["draft"]]

    def refused(self, code=1, **changes):
        _, out, state = self.run_case(code, **changes)
        self.assertFalse([c for c in state["calls"] if "-X " in c or "release create" in c],
                         state["calls"])
        return out


class CiJob(Stubbed):
    script = "publish-release.sh"

    def pack(self, binary_version):
        directory = self.tmp / "repo/dist" / NAME
        directory.mkdir(parents=True)
        for file in ("LICENSE", "NOTICE", "THIRD-PARTY-LICENSES.txt"):
            (directory / file).write_text("text\n")
        (directory / "crustcomp").write_text(f"#!/bin/sh\necho crustcomp {binary_version}\n")
        (directory / "crustcomp").chmod(0o755)
        archive = directory.parent / (NAME + ".tar.gz")
        subprocess.run(["tar", "-czf", archive, "-C", directory.parent, NAME], check=True)
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (directory.parent / (NAME + ".tar.gz.sha256")).write_text(f"{digest}  {archive.name}\n")
        # What an earlier run uploaded; `release create` replaces it.
        (self.tmp / "assets").mkdir()
        for asset in ASSETS:
            shutil.copy(directory.parent / asset, self.tmp / "assets")

    def output(self):
        path = self.tmp / "output"
        return path.read_text() if path.exists() else ""

    def test_success(self):
        _, _, state = self.run_case(0)
        self.assertEqual(self.published(state)[0]["assets"], ASSETS)
        self.assertEqual(self.output(), "published=true\n")

    def test_every_call_fails_in_turn(self):
        calls = self.run_case(0)[2]["calls"]
        publish = next(i for i, c in enumerate(calls, 1) if "-X PATCH" in c)
        for number, call in enumerate(calls, 1):
            with self.subTest(number=number, call=call):
                code, out, state = self.run_case(fail_at=number)
                self.assertNotEqual(code, 0, out)
                self.assertEqual(self.output(), "")
                if number <= publish:
                    self.assertFalse(self.published(state), out)

    def test_leftover_draft(self):
        out = self.refused(releases=[{"id": 3, "draft": True, "assets": []}])
        self.assertIn("Delete it by hand", out)

    def test_release_exists(self):
        release = {"id": 3, "draft": False, "assets": ASSETS}
        self.refused(0, tag=SHA, releases=[release])
        calls = self.state()["calls"]
        self.assertEqual(self.output(), "published=true\n")
        for number in range(1, len(calls) + 1):
            with self.subTest(number=number):
                self.refused(tag=SHA, releases=[release], fail_at=number)
                self.assertEqual(self.output(), "")
        for bad in ({"binary_version": "0.0.9"}, {"releases": [dict(release, assets=ASSETS[:1])]}):
            self.refused(**{"tag": SHA, "releases": [release], **bad})
            self.assertEqual(self.output(), "")

    def test_tag_exists_elsewhere(self):
        self.refused(0, tag="c" * 40)
        self.assertEqual(self.output(), "")

    def test_tag_exists_on_the_commit(self):
        _, _, state = self.run_case(0, tag=SHA)
        self.assertFalse([c for c in state["calls"] if "git/refs" in c])

    def test_origin_wrong(self):
        self.refused(fetch_url="https://github.com/someone/crustcomp")
        self.refused(push_url="https://github.com/someone/crustcomp")

    def test_wrong_binary_stays_a_draft(self):
        _, _, state = self.run_case(1, binary_version="0.0.9")
        self.assertTrue(state["releases"][0]["draft"])


if __name__ == "__main__":
    unittest.main()
