"""scripts/release.sh and publish-release.sh against stub gh, git, sleep and release-notes.sh."""
import hashlib
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "kroniz-utab/crustcomp"
SHA = "a" * 40
NAME = "crustcomp-0.1.0-x86_64-unknown-linux-musl"
ASSETS = [NAME + ".tar.gz", NAME + ".tar.gz.sha256"]

# One program for every stub: it keeps the "GitHub" state in state.json and fails call FAIL_AT.
STUB = r'''#!/usr/bin/env -S python3 -I -S
import hashlib, json, os, shutil, subprocess, sys, time
from pathlib import Path
root = Path(os.environ["STUB_ROOT"])
name, args = Path(sys.argv[0]).name, sys.argv[1:]
if name == "sleep":
    time.sleep(0.02)
    sys.exit()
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
    if args[0] == "show":
        done(out='version = "0.1.0"')
    if args[0] == "ls-remote" and state["tag"]:
        done(out=state["tag"] + "\trefs/tags/v0.1.0^{}")
    if args[0] == "push":
        state["tag"] = "''' + SHA + r'''"
    done()
if name == "release-notes.sh":
    done(out="- note")
if args[0] == "api":
    path = next(a for a in args if a.startswith("repos/"))
    if path.endswith("/git/refs"):
        state["tag"] = args[-1].split("=")[1]
        done()
    if "/rulesets/" in path:
        rule = path.rsplit("/", 1)[1]
        if "PUT" in args:
            value = args[-1].split("=")[1]
            if value == "active" and rule == state["stuck"]:
                done(1)
            state["rulesets"][rule] = value
            done()
        done(out=state["rulesets"][rule])
    if path.endswith("/rulesets"):
        done(out="phase0-freeze-stable\t11\nphase0-freeze-release-tags\t22")
    if "releases?" in path:
        rows = ["%s\tv0.1.0\t%s" % (r["id"], str(r["draft"]).lower()) for r in state["releases"]]
        done(out="\n".join(rows))
    release = state["releases"][0]
    if "PATCH" in args:
        release["draft"] = False
        done()
    done(out="\n".join([str(release["draft"]).lower(), *sorted(release["assets"])]))
def ci_publishes():
    # What the release job leaves behind when the run is green.
    if state["ci"] == "completed success" or state["rerun_ci"] == "completed success":
        state["tag"] = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        state["releases"] = [{"id": 5, "draft": False, "assets": state["ci_assets"]}]
if args[:2] == ["pr", "view"]:
    field = args[args.index("--json") + 1]
    done(out={"state": state["pr"], "baseRefName": "stable", "headRefOid": "b" * 40,
              "mergeCommit": "''' + SHA + r'''"}[field])
if args[:2] == ["pr", "merge"]:
    state["pr"] = "MERGED"
    ci_publishes()
if args[:2] == ["run", "list"]:
    done(out="7")
if args[:2] == ["run", "view"]:
    if args[args.index("--json") + 1] == "jobs":
        done(out=state["green_jobs"])
    done(out="%s %s" % (state["attempt"], state["ci"]))
if args[:2] == ["run", "rerun"]:
    state["attempt"] += 1
    state["ci"] = state["rerun_ci"]
    ci_publishes()
    done()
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
        for stub in ("bin/gh", "bin/git", "bin/sleep", "repo/scripts/release-notes.sh"):
            (self.tmp / stub).write_text(STUB)
            (self.tmp / stub).chmod(0o755)
        url = f"https://github.com/{REPO}.git"
        state = {"calls": [], "fail_at": 0, "stuck": None, "fetch_url": url, "push_url": url,
                 "rulesets": {"11": "active", "22": "active"}, "pr": "OPEN", "tag": None,
                 "releases": [], "attempt": 1, "ci": "completed success",
                 "rerun_ci": "completed success", "green_jobs": "2", "ci_assets": ASSETS}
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
        return subprocess.Popen(["bash", f"scripts/{self.script}", *self.args], cwd=self.tmp / "repo",
                                env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def run_case(self, code=None, **changes):
        self.reset(**changes)
        process = self.start()
        out = process.communicate(timeout=60)[0]
        return self.check(process.returncode, out, code)

    def check(self, returncode, out, code):
        state = self.state()
        if code is not None:
            self.assertEqual(returncode, code, out)
        calls = state["calls"]
        self.assertFalse([c for c in calls if "delete" in c.lower()], calls)
        disabled = [i for i, c in enumerate(calls) if c.endswith("enforcement=disabled")]
        for rule in ("11", "22"):
            if disabled:
                restore = f"gh api -X PUT repos/{REPO}/rulesets/{rule} -f enforcement=active"
                self.assertIn(restore, calls[disabled[0]:], out)
            if f"ruleset {rule} is NOT RESTORED" in out:
                self.assertNotEqual(returncode, 0, out)
            else:
                self.assertEqual(state["rulesets"][rule], "active", out)
        return returncode, out, state

    def published(self, state):
        return [r for r in state["releases"] if not r["draft"]]

    def refused(self, code=1, **changes):
        _, out, state = self.run_case(code, **changes)
        self.assertFalse([c for c in state["calls"] if "-X " in c or " merge " in c or " rerun " in c
                          or "release create" in c], state["calls"])
        return out


class Maintainer(Stubbed):
    script = "release.sh"
    args = ["7", "0.1.0"]

    def test_success(self):
        _, _, state = self.run_case(0)
        self.assertTrue(self.published(state))

    def test_success_after_a_failed_run(self):
        _, _, state = self.run_case(0, pr="MERGED", ci="completed failure")
        self.assertTrue(any("run rerun" in c for c in state["calls"]))

    def test_every_call_fails_in_turn(self):
        for changes in ({}, {"pr": "MERGED", "ci": "completed failure"}):
            calls = self.run_case(0, **changes)[2]["calls"]
            stable_restore = [i for i, c in enumerate(calls, 1) if "-X PUT" in c][-2]
            for number, call in enumerate(calls, 1):
                with self.subTest(changes=changes, number=number, call=call):
                    # The stable ruleset is active again before the handler, so the handler's PUT
                    # for it may fail. The tag ruleset is only restored by the handler.
                    code, out, _ = self.run_case(0 if number == stable_restore else None,
                                                 fail_at=number, **changes)
                    if number != stable_restore:
                        self.assertNotEqual(code, 0, out)

    def test_sigterm_while_waiting_for_ci(self):
        self.reset(ci="in_progress ")
        process = self.start()
        deadline = time.time() + 30
        while not any("run view" in c for c in self.try_calls()) and time.time() < deadline:
            time.sleep(0.01)
        process.send_signal(signal.SIGTERM)
        out = process.communicate(timeout=30)[0]
        self.check(process.returncode, out, 143)

    def try_calls(self):
        try:
            return self.state()["calls"]
        except ValueError:  # read while a stub was writing
            return []

    def test_leftover_draft(self):
        out = self.refused(releases=[{"id": 3, "draft": True, "assets": []}])
        self.assertIn("Delete it by hand", out)

    def test_release_exists(self):
        self.assertIn("already published", self.refused(releases=[{"id": 3, "draft": False, "assets": []}]))

    def test_tag_exists(self):
        self.refused(tag="c" * 40)
        self.refused(tag="c" * 40, pr="MERGED", ci="completed failure")

    def test_origin_wrong(self):
        self.refused(fetch_url="https://github.com/someone/crustcomp")
        self.refused(push_url="https://github.com/someone/crustcomp")

    def test_ruleset_not_active_at_the_start(self):
        self.reset(rulesets={"11": "disabled", "22": "active"})
        process = self.start()
        out = process.communicate(timeout=60)[0]
        self.assertEqual(process.returncode, 1, out)
        self.assertFalse([c for c in self.state()["calls"] if "-X " in c])

    def test_rerun_needs_green_test_and_package_jobs(self):
        self.refused(pr="MERGED", ci="completed failure", green_jobs="1")

    def test_restore_of_the_first_ruleset_fails(self):
        _, out, state = self.run_case(1, stuck="11")
        self.assertIn("ruleset 11 is NOT RESTORED", out)
        self.assertEqual(state["rulesets"], {"11": "disabled", "22": "active"})

    def test_restore_of_the_second_ruleset_fails_after_publishing(self):
        _, out, state = self.run_case(1, stuck="22")
        self.assertIn("ruleset 22 is NOT RESTORED", out)
        self.assertTrue(self.published(state))

    def test_missing_asset(self):
        self.run_case(1, ci_assets=ASSETS[:1])

    def test_ci_published_nothing(self):
        self.run_case(1, ci="completed failure", rerun_ci="completed failure")


class CiJob(Stubbed):
    script = "publish-release.sh"
    args = []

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
        self.refused(0, tag=SHA, releases=[{"id": 3, "draft": False, "assets": ASSETS}])
        self.assertEqual(self.output(), "published=true\n")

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
