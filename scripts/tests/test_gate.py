#!/usr/bin/env python3
"""Fixture suite for `scripts/gate.py`, the gate record.

Offline and fast by construction: `gate.subprocess` is replaced with the
harness's stub, so nothing the tool would launch for real can run, and every
command goes through a `FakeRunner` instead. The fake scripts cargo, rustc and
the game binary (their output, failures, cut-offs and planted differences);
git is REAL, on throwaway repositories, because the property under test is
git's own: two commits with one tree share one record.

Run directly, or via `cargo test --test script_fixture_suites`:

    python3 scripts/tests/test_gate.py
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _harness import (  # noqa: E402
    ScriptTestCase,
    assert_runs_on_min_python,
    install_no_subprocess,
    run_main,
)

import gate  # noqa: E402

GIT_ENV = None


def git_env(tmp):
    """git with no user or system config: no signing, no hooks, fixed author."""
    global GIT_ENV
    if GIT_ENV is None:
        empty = os.path.join(tmp, "gitconfig")
        with open(empty, "w") as f:
            f.write("")
        env = dict(os.environ)
        env.update({
            "GIT_CONFIG_GLOBAL": empty, "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
            "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
        })
        GIT_ENV = env
    return GIT_ENV


def sh_git(repo, *args):
    p = subprocess.run(["git", "-C", repo] + list(args), env=GIT_ENV,
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if p.returncode != 0:
        raise AssertionError("git %s: %s" % (args, p.stderr.decode()))
    return p.stdout.decode().strip()


class World:
    """What the scripted cargo, rustc and arenasim do."""

    def __init__(self):
        self.toolchain = "rustc 1.98.1 (fixture)"
        self.targets = ["alpha", "beta", "gamma"]
        self.fail_steps = {}  # fixed step name -> lines it prints
        self.fail_tests = {}  # integration target -> failing test names
        self.cut = set()  # fixed steps or targets that run out of time
        self.durations = {}  # step or target -> seconds it reports taking
        self.plant = {}  # "csv" -> row, "log" -> pick, "trace" -> pick
        self.no_crits = False
        self.rewrite_lock = False
        self.calls = []  # every streamed command: (cmd, cwd)
        self.captured = []  # every non-git captured command
        self.stream_envs = []  # CARGO_TARGET_DIR each streamed command ran under

    def streamed(self, pred=lambda c: True):
        return [c for c, cwd in self.calls if pred(c)]

    def cargo_steps(self):
        return [gate_step(c) for c in self.streamed(lambda c: c[0] == "cargo")]


def gate_step(cmd):
    if cmd[1] == "fmt":
        return "fmt"
    if cmd[1] == "clippy":
        return "clippy"
    if cmd[1] == "build":
        return "build"
    if "--no-run" in cmd:
        return "test-build"
    if "--lib" in cmd:
        return "test:lib+bins"
    if "--doc" in cmd:
        return "test:doc"
    return "tests:" + ",".join(cmd[i + 1] for i, a in enumerate(cmd) if a == "--test")


class FakeRunner(gate.Runner):
    def __init__(self, world):
        self.w = world

    def capture(self, cmd, cwd, env=None):
        if cmd[0] == "git":
            p = subprocess.run(cmd, cwd=cwd, env=GIT_ENV, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            return p.returncode, p.stdout.decode(), p.stderr.decode()
        self.w.captured.append(cmd)
        if cmd[:2] == ["rustc", "-V"]:
            return 0, self.w.toolchain + "\n", ""
        if cmd[:2] == ["cargo", "metadata"]:
            meta = {
                "workspace_root": cwd,
                "target_directory": os.path.join(cwd, "target"),
                "packages": [{"targets": [
                    {"name": "fixture", "kind": ["lib"], "src_path": os.path.join(cwd, "src/lib.rs")},
                ] + [
                    {"name": n, "kind": ["test"], "src_path": os.path.join(cwd, "tests", n + ".rs"),
                     "test": True}
                    for n in self.w.targets
                ]}],
            }
            return 0, json.dumps(meta), ""
        raise AssertionError("unexpected capture %r" % (cmd,))

    def stream(self, cmd, cwd, log_path, timeout=None, env=None):
        self.w.calls.append((cmd, cwd))
        self.w.stream_envs.append((env or {}).get("CARGO_TARGET_DIR"))
        if cmd[0] == "cargo":
            out = self._cargo(cmd, cwd, env or {})
        elif os.path.basename(cmd[0]) == "arenasim":
            out = self._binary(cmd)
        else:
            raise AssertionError("unexpected stream %r" % (cmd,))
        with open(log_path, "a") as f:
            for _, ln in out.lines:
                f.write(ln + "\n")
        return out

    def _cargo(self, cmd, cwd, env):
        w = self.w
        step = gate_step(cmd)
        if not step.startswith("tests:"):
            secs = w.durations.get(step, 1.0)
            if step in w.cut:
                return gate.Outcome(-9, True, [(secs, "Compiling fixture")], secs)
            if step in w.fail_steps:
                lines = [(secs, ln) for ln in w.fail_steps[step]]
                return gate.Outcome(101, False, lines, secs)
            if step == "build":
                target = env.get("CARGO_TARGET_DIR") or os.path.join(cwd, "target")
                os.makedirs(os.path.join(target, "release"), exist_ok=True)
                with open(os.path.join(target, "release", "arenasim"), "w") as f:
                    f.write("fixture binary\n")
                if w.rewrite_lock and "base-tree" not in cwd:
                    with open(os.path.join(cwd, "Cargo.lock"), "a") as f:
                        f.write("# rewritten\n")
            return gate.Outcome(0, False, [(secs, "Finished")], secs)
        lines, t, rc = [], 0.0, 0
        for n in step[len("tests:"):].split(","):
            lines.append((t, "     Running tests/%s.rs (target/debug/deps/%s-0)" % (n, n)))
            t += w.durations.get(n, 1.0)
            if n in w.cut:
                return gate.Outcome(-9, True, lines, t)
            if n in w.fail_tests:
                for name in w.fail_tests[n]:
                    lines.append((t, "test %s ... FAILED" % name))
                lines.append((t, "test result: FAILED. 0 passed"))
                lines.append((t, "error: test failed, to rerun pass `--test %s`" % n))
                rc = 101
            else:
                lines.append((t, "test result: ok. 1 passed"))
        return gate.Outcome(rc, False, lines, t)

    def _binary(self, cmd):
        w = self.w
        if not os.path.exists(cmd[0]):
            return gate.Outcome(127, False, [(0.0, "no such binary %s" % cmd[0])], 0.0)
        side = "base" if "base-bin" in cmd[0] else "tree"
        if "--batch" in cmd:
            src = cmd[cmd.index("--batch") + 1]
            dst = cmd[cmd.index("--out") + 1]
            rows = ["label,team1,team2,seed,winner,end_reason,duration_secs"]
            with open(src) as f:
                for i, line in enumerate(f):
                    c = json.loads(line)
                    s = c["random_seed"]
                    winner = ["team1", "team2", "draw"][s % 3]
                    dur = 30 + (s % 17) + (5 if side == "tree" and w.plant.get("csv") == i else 0)
                    rows.append("%s,%s,%s,%d,%s,%s,%.2f" % (
                        c["label"], "+".join(c["team1"]), "+".join(c["team2"]), s, winner,
                        "elimination" if winner != "draw" else "timeout", dur))
            with open(dst, "w") as f:
                f.write("\n".join(rows) + "\n")
            return gate.Outcome(0, False, [(0.0, "Batch complete")], 0.1)
        out = cmd[cmd.index("--output") + 1]
        pick = int(os.path.basename(out)[:3])
        with open(cmd[cmd.index("--headless") + 1]) as f:
            c = json.load(f)
        log = ["ARENA MATCH REPORT", "Seed: %d" % c["random_seed"],
               "[  3.00s] [DMG] Warrior's Mortal Strike %s Mage for 80" % ("hits" if w.no_crits else "CRITS"),
               "[ 20.00s] [DEATH] Mage has died"]
        if side == "tree" and w.plant.get("log") == pick:
            log[2] = log[2].replace("80", "81")
        pad = "x" * 400  # a real trace line is kilobytes long
        trace = ['{"kind":"ability_decision","pad":"%s","seed":%d}' % (pad, c["random_seed"])]
        if side == "tree" and w.plant.get("trace") == pick:
            trace.append('{"kind":"extra"}')
        if side == "tree" and w.plant.get("trace_late") == pick:
            trace[0] = trace[0].replace('"seed"', '"SEED"')
        with open(out, "w") as f:
            f.write("\n".join(log) + "\n")
        with open(out[: -len(".txt")] + "_trace.jsonl", "w") as f:
            f.write("\n".join(trace) + "\n")
        return gate.Outcome(0, False, [], 0.1)


class GateCase(ScriptTestCase):
    def setUp(self):
        install_no_subprocess(gate)
        self.saved_env = os.environ.pop("GATE_RECORDS_DIR", None)
        self.tmp = self.temp_dir("gate-fixture-")
        git_env(self.tmp)
        self.repo = os.path.join(self.tmp, "main")
        os.makedirs(self.repo)
        sh_git(self.repo, "init", "-q", "-b", "main")
        self.write("README", "fixture\n")
        self.write(".gitignore", "target/\n.gate-records/\n")
        self.write("Cargo.lock", "# lock v1\n")
        self.write("assets/config/abilities.ron", "()\n")
        self.commit("init")
        self.world = World()

    def tearDown(self):
        if self.saved_env is not None:
            os.environ["GATE_RECORDS_DIR"] = self.saved_env

    def write(self, rel, text, repo=None):
        p = os.path.join(repo or self.repo, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(text)

    def commit(self, msg, repo=None, allow_empty=False):
        repo = repo or self.repo
        sh_git(repo, "add", "-A")
        sh_git(repo, "commit", "-q", "-m", msg, *(["--allow-empty"] if allow_empty else []))
        return sh_git(repo, "rev-parse", "HEAD")

    def gate(self, *argv, repo=None):
        runner = FakeRunner(self.world)
        return run_main(lambda a: gate.main(a, runner=runner), ["-C", repo or self.repo] + list(argv))

    def run_green(self, *extra, repo=None):
        r = self.gate("run", "--budget", "0", *extra, repo=repo)
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "GREEN tree")
        return r

    def store(self, repo=None):
        return os.path.join(repo or self.repo, ".gate-records")

    def record(self, repo=None):
        tree = sh_git(repo or self.repo, "rev-parse", "HEAD^{tree}")
        with open(os.path.join(self.store(), tree + ".json")) as f:
            return json.load(f)

    def records(self):
        d = self.store()
        return sorted(n for n in os.listdir(d) if n.endswith(".json")) if os.path.isdir(d) else []


class Interpreter(unittest.TestCase):
    def test_gate_runs_on_the_minimum_python(self):
        assert_runs_on_min_python(self, gate)


class TreeKeying(GateCase):
    def test_the_record_is_named_by_the_tree_and_covers_every_step(self):
        self.run_green()
        tree = sh_git(self.repo, "rev-parse", "HEAD^{tree}")
        self.assertEqual(self.records(), [tree + ".json"])
        rec = self.record()
        self.assertEqual(rec["tree"], tree)
        self.assertEqual(rec["test_targets"], ["alpha", "beta", "gamma"])
        self.assertEqual(
            set(rec["steps"]),
            {"fmt", "build", "clippy", "test-build", "test:lib+bins", "test:doc",
             "test:alpha", "test:beta", "test:gamma"},
        )
        st = rec["steps"]["clippy"]
        self.assertEqual(st["command"], "cargo clippy --all-targets -- -D warnings")
        self.assertEqual(st["toolchain"], "rustc 1.98.1 (fixture)")
        self.assertTrue(os.path.exists(st["log"]))

    def test_a_new_commit_with_the_same_tree_reuses_the_record(self):
        self.run_green()
        self.commit("empty", allow_empty=True)
        self.world.calls.clear()
        r = self.run_green()
        self.assertEqual(self.world.cargo_steps(), [])
        self.assertHas(r, "skip  9 steps already green")
        self.assertEqual(len(self.record()["commits"]), 2)

    def test_a_merge_whose_tree_was_gated_verifies_without_running_anything(self):
        sh_git(self.repo, "checkout", "-q", "-b", "card/x")
        self.write("src/lib.rs", "// change\n")
        self.commit("card change")
        self.run_green()
        sh_git(self.repo, "checkout", "-q", "main")
        sh_git(self.repo, "merge", "-q", "--no-ff", "-m", "merge card", "card/x")
        self.assertNotEqual(sh_git(self.repo, "rev-parse", "HEAD"),
                            sh_git(self.repo, "rev-parse", "card/x"))
        self.world.calls.clear()
        r = self.gate("verify")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "GREEN tree")
        self.assertEqual(self.world.cargo_steps(), [])

    def test_verify_merged_with_finds_the_merge_tree(self):
        sh_git(self.repo, "checkout", "-q", "-b", "card/x")
        self.write("src/lib.rs", "// change\n")
        self.commit("card change")
        self.run_green()
        # main has not moved, so the merge's tree is the card's own.
        r = self.gate("verify", "--merged-with", "main")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "HEAD merged with main")
        # main moves: the merge is a tree nobody has gated.
        sh_git(self.repo, "checkout", "-q", "main")
        self.write("other.txt", "elsewhere\n")
        self.commit("main moves")
        sh_git(self.repo, "checkout", "-q", "card/x")
        r = self.gate("verify", "--merged-with", "main")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "no gate record")

    def test_a_changed_tree_has_no_record(self):
        self.run_green()
        self.write("src/lib.rs", "// different\n")
        self.commit("change")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "no gate record")

    def test_every_worktree_resolves_the_main_checkouts_store(self):
        wt = os.path.join(self.tmp, "wt")
        sh_git(self.repo, "worktree", "add", "-q", "-b", "card/y", wt)
        self.run_green(repo=wt)
        tree = sh_git(wt, "rev-parse", "HEAD^{tree}")
        self.assertTrue(os.path.exists(os.path.join(self.store(), tree + ".json")))
        self.assertFalse(os.path.exists(os.path.join(wt, ".gate-records")))
        r = self.gate("verify")  # from the main checkout: same tree, same store
        self.assertEqual(r.code, 0, r)

    def test_show_prints_the_record(self):
        self.run_green()
        r = self.gate("show")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "tests 3 targets: 3 pass, 0 fail, 0 not run")
        self.assertHas(r, "record: ")
        r = self.gate("show", "--json")
        self.assertEqual(json.loads(r.out)["test_targets"], ["alpha", "beta", "gamma"])


class DirtyTree(GateCase):
    def test_a_modified_tracked_file_is_refused_and_nothing_recorded(self):
        self.write("README", "edited\n")
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "dirty working tree")
        self.assertEqual(self.records(), [])
        self.assertEqual(self.world.calls, [])

    def test_an_untracked_file_is_refused(self):
        self.write("tests/new_target.rs", "#[test] fn t() {}\n")
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 2, r)
        self.assertEqual(self.records(), [])

    def test_an_ignored_file_is_not_dirt(self):
        self.write("target/debug/junk", "x\n")
        self.run_green()

    def test_verify_on_a_dirty_tree_is_red(self):
        self.run_green()
        self.write("README", "edited\n")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "dirty")

    def test_a_step_that_changes_the_tree_is_discarded(self):
        self.world.rewrite_lock = True
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "the tree changed during the run")
        self.assertNotIn("build", self.record()["steps"])


class Resume(GateCase):
    def test_a_cut_step_resumes_where_it_stopped(self):
        self.world.cut = {"clippy"}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 3, r)
        self.assertHas(r, "INCOMPLETE")
        self.assertEqual(self.world.cargo_steps(), ["fmt", "build", "clippy"])
        self.world.cut = set()
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cargo_steps(),
                         ["clippy", "test-build", "test:lib+bins", "test:doc",
                          "tests:alpha,beta,gamma"])
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cargo_steps(), [])

    def test_a_cut_chunk_keeps_the_targets_it_finished(self):
        self.world.cut = {"beta"}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 3, r)
        steps = self.record()["steps"]
        self.assertEqual(steps["test:alpha"]["status"], "pass")
        self.assertNotIn("test:beta", steps)
        self.world.cut = set()
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cargo_steps(), ["tests:beta,gamma"])

    def test_a_step_expected_to_overrun_the_budget_is_not_started(self):
        self.world.durations = {"clippy": 400.0}
        self.run_green()  # records clippy at 400s
        self.write("src/lib.rs", "// next tree\n")
        self.commit("next")
        self.world.calls.clear()
        r = self.gate("run", "--budget", "100")
        self.assertEqual(r.code, 3, r)
        self.assertEqual(self.world.cargo_steps(), ["fmt", "build"])

    def test_force_reruns_green_steps(self):
        self.run_green()
        self.world.calls.clear()
        self.run_green("--force")
        self.assertIn("fmt", self.world.cargo_steps())

    def test_a_new_toolchain_reruns_the_steps(self):
        self.run_green()
        self.world.toolchain = "rustc 1.99.0 (fixture)"
        self.world.calls.clear()
        self.run_green()
        self.assertIn("fmt", self.world.cargo_steps())

    def test_a_failed_step_is_run_again(self):
        self.world.fail_steps = {"fmt": ["Diff in src/lib.rs at line 1:"]}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.world.fail_steps = {}
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cargo_steps(), ["fmt"])


class Verify(GateCase):
    def test_green_record_verifies(self):
        self.run_green()
        r = self.gate("verify")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "8 steps green")

    def test_a_toolchain_mismatch_is_red(self):
        self.run_green()
        self.world.toolchain = "rustc 1.99.0 (fixture)"
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "toolchain mismatch")

    def test_a_lock_mismatch_is_red(self):
        # A record whose steps ran under another Cargo.lock than the tree's.
        self.run_green()
        tree = sh_git(self.repo, "rev-parse", "HEAD^{tree}")
        path = os.path.join(self.store(), tree + ".json")
        with open(path) as f:
            rec = json.load(f)
        rec["steps"]["clippy"]["lock"] = "0" * 64
        with open(path, "w") as f:
            json.dump(rec, f)
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "Cargo.lock mismatch")

    def test_a_missing_target_is_red(self):
        self.world.cut = {"gamma"}
        self.gate("run", "--budget", "0")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "not run: test:gamma")

    def test_a_failed_target_is_red(self):
        self.world.fail_tests = {"beta": ["beta_case"]}
        self.gate("run", "--budget", "0")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "failed: test:beta")

    def test_require_byte_identity_without_one_is_red(self):
        self.run_green()
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "no byte-identity result")


class CompactOutput(GateCase):
    def test_a_failing_target_prints_capped_names_and_the_log(self):
        names = ["case_%02d" % i for i in range(30)]
        self.world.fail_tests = {"beta": names}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "1 failed: beta")
        self.assertHas(r, "beta: case_00")
        self.assertHas(r, "(+20 more)")
        self.assertLacks(r, "case_29")
        self.assertLessEqual(len(r.out.splitlines()), 16, r)
        log = self.record()["steps"]["test:beta"]["log"]
        with open(log) as f:
            self.assertIn("case_29", f.read())
        self.assertEqual(self.record()["steps"]["test:alpha"]["status"], "pass")
        self.assertEqual(self.record()["steps"]["test:gamma"]["status"], "pass")

    def test_a_compile_failure_prints_only_its_errors(self):
        noise = ["   Compiling dep v%d" % i for i in range(200)]
        errs = ["error[E0308]: mismatched types %d" % i for i in range(40)]
        # cargo keeps compiling other crates after the first error.
        self.world.fail_steps = {"build": noise[:100] + errs + noise[100:]}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "FAIL  build")
        self.assertHas(r, "error[E0308]: mismatched types 0")
        self.assertLacks(r, "mismatched types 39")
        self.assertLacks(r, "Compiling dep")
        self.assertLessEqual(len(r.out.splitlines()), 30, r)
        self.assertHas(r, "log: ")


class ByteIdentity(GateCase):
    def setUp(self):
        super().setUp()
        self.base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", self.base)
        sh_git(self.repo, "checkout", "-q", "-b", "card/z")
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")

    def bi(self, *extra):
        return self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1", *extra)

    def test_identical_arms_pass_with_their_counts(self):
        r = self.bi()
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "PASS  byte-identity")
        self.assertHas(r, "vs %s (origin/main)" % self.base[:8])
        self.assertHas(r, "24 matches + 6 logs identical")
        self.assertHas(r, "6 deaths")
        self.assertHas(r, "6 crit lines")
        (entry,) = self.record()["byte_identity"].values()
        self.assertEqual(entry["base"], self.base)
        self.assertEqual(entry["files_compared"], 13)
        self.assertEqual(entry["counts"]["matches"], 24)
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "byte-identity vs %s" % self.base[:8])

    def test_the_preset_fields_every_class_on_every_map_under_both_profiles(self):
        cells = {}
        for c in gate.default_preset(1):
            cells.setdefault((c["map"], c["ai_profile"]), set()).update(c["team1"] + c["team2"])
        self.assertEqual(set(cells), {(m, p) for m in gate.PRESET_MAPS for p in gate.PRESET_PROFILES})
        classes = {"Warrior", "Mage", "Rogue", "Priest", "Warlock", "Paladin", "Hunter", "Shaman", "Druid"}
        for cell, fielded in cells.items():
            self.assertEqual(fielded, classes, cell)

    def test_a_planted_csv_difference_fails(self):
        self.world.plant = {"csv": 5}
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "results.csv line 7")
        self.assertHas(r, "1 of 13 files DIFFER")

    def test_a_planted_log_difference_fails(self):
        self.world.plant = {"log": 0}
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "000.txt line 3")

    def test_a_planted_trace_difference_fails(self):
        self.world.plant = {"trace": 20}
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "020_trace.jsonl line 2")
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "byte-identity not green")

    def test_a_difference_deep_in_a_long_line_is_shown_where_it_is(self):
        self.world.plant = {"trace_late": 0}
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "000_trace.jsonl line 1 col 438")
        self.assertHas(r, '"SEED":9001')
        self.assertHas(r, '"seed":9001')

    def test_no_crit_lines_is_vacuous(self):
        self.world.no_crits = True
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "vacuous: no crit_lines in the logs")

    def test_a_custom_count_is_reported_and_zero_is_vacuous(self):
        r = self.bi("--count", "strikes=Mortal Strike")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "6 strikes")
        r = self.bi("--count", "polys=Polymorph")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "vacuous: no polys in the logs")

    def test_an_unseeded_batch_line_is_refused(self):
        path = os.path.join(self.tmp, "extra.jsonl")
        with open(path, "w") as f:
            f.write('{"team1":["Warrior"],"team2":["Mage"]}\n')
        r = self.bi("--batch", path)
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "no integer random_seed")

    def test_a_caller_batch_is_added_to_the_preset(self):
        path = os.path.join(self.tmp, "extra.jsonl")
        with open(path, "w") as f:
            f.write('{"team1":["Warrior"],"team2":["Mage"],"random_seed":4}\n')
        r = self.bi("--batch", path)
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "25 matches")

    def test_a_base_with_this_tree_is_refused(self):
        r = self.bi("--base", "HEAD")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "vacuous")

    def test_the_base_binary_is_built_once_and_outside_the_callers_tree(self):
        self.bi()
        self.bi("--seeds", "2")
        base_builds = [cwd for c, cwd in self.world.calls
                       if c[:2] == ["cargo", "build"] and "base-tree" in cwd]
        self.assertEqual(len(base_builds), 1)
        self.assertTrue(base_builds[0].startswith(self.store()))
        self.assertTrue(os.path.isfile(os.path.join(
            self.store(), "base-bin", self.base, "assets", "config", "abilities.ron")))

    def test_a_green_byte_identity_is_skipped_on_resume(self):
        self.bi()
        self.world.calls.clear()
        r = self.bi()
        self.assertEqual(r.code, 0, r)
        self.assertEqual(self.world.streamed(), [])


class MaterialisedTree(GateCase):
    """`run --tree` / `--merged-with`: gate a tree nobody has checked out."""

    def setUp(self):
        super().setUp()
        sh_git(self.repo, "checkout", "-q", "-b", "card/m")
        self.write("src/lib.rs", "// the card\n")
        self.card = self.commit("card")
        sh_git(self.repo, "checkout", "-q", "main")
        self.write("other.txt", "main moved\n")
        self.main = self.commit("main moves")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", self.main)
        sh_git(self.repo, "checkout", "-q", "card/m")
        self.merge_tree = sh_git(self.repo, "merge-tree", "--write-tree", "main", "HEAD")
        self.gate_tree = os.path.join(self.store(), "gate-tree")

    def test_the_merge_is_gated_in_a_store_worktree_never_the_callers(self):
        r = self.run_green("--merged-with", "main")
        self.assertHas(r, "gate: tree %s" % self.merge_tree[:12])
        self.assertHas(r, "materialised from HEAD %s merged with main" % self.card[:8])
        with open(os.path.join(self.store(), self.merge_tree + ".json")) as f:
            rec = json.load(f)
        self.assertEqual(rec["tree"], self.merge_tree)
        cargo = [(c, cwd) for c, cwd in self.world.calls if c[0] == "cargo"]
        self.assertTrue(cargo)
        self.assertEqual({cwd for _, cwd in cargo}, {self.gate_tree})
        self.assertEqual(set(self.world.stream_envs), {os.path.join(self.gate_tree, "target")})
        self.assertFalse(os.path.exists(os.path.join(self.repo, "target")))
        self.assertEqual(sh_git(self.repo, "rev-parse", "HEAD"), self.card)
        self.assertEqual(sh_git(self.repo, "status", "--porcelain"), "")
        r = self.gate("verify", "--merged-with", "main")
        self.assertEqual(r.code, 0, r)
        self.world.calls.clear()
        self.run_green("--merged-with", "main")
        self.assertEqual(self.world.cargo_steps(), [])

    def test_a_tree_hash_is_gated_and_verifies_by_hash(self):
        tree = sh_git(self.repo, "rev-parse", "main^{tree}")
        r = self.run_green("--tree", tree)
        self.assertHas(r, "gate: tree %s" % tree[:12])
        r = self.gate("verify", "--tree", tree)
        self.assertEqual(r.code, 0, r)
        r = self.gate("verify")  # HEAD's own tree was never gated
        self.assertEqual(r.code, 1, r)

    def test_the_cached_worktree_is_cleaned_but_keeps_its_target(self):
        self.run_green("--merged-with", "main")
        self.write("stray.rs", "leftover\n", repo=self.gate_tree)
        self.write("target/release/kept", "build output\n", repo=self.gate_tree)
        r = self.run_green("--tree", "main")
        self.assertHas(r, "materialised from --tree main")
        self.assertFalse(os.path.exists(os.path.join(self.gate_tree, "stray.rs")))
        self.assertTrue(os.path.exists(os.path.join(self.gate_tree, "target/release/kept")))

    def test_a_conflicting_merge_is_refused(self):
        sh_git(self.repo, "checkout", "-q", "main")
        self.write("src/lib.rs", "// main's own\n")
        self.commit("conflict")
        sh_git(self.repo, "checkout", "-q", "card/m")
        r = self.gate("run", "--budget", "0", "--merged-with", "main")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "does not merge cleanly")

    def test_byte_identity_of_the_merge_defaults_to_origin_main(self):
        r = self.gate("run", "--budget", "0", "--merged-with", "origin/main",
                      "--byte-identity", "--seeds", "1")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "vs %s (origin/main)" % self.main[:8])


class ShowStep(GateCase):
    def test_a_named_step_is_printed_and_its_status_is_the_exit(self):
        self.world.fail_tests = {"beta": ["beta_case"]}
        self.gate("run", "--budget", "0")
        r = self.gate("show", "--step", "test:alpha")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "PASS  test:alpha")
        self.assertEqual(len(r.out.splitlines()), 1)
        r = self.gate("show", "--step", "test:alpha", "--step", "test:beta")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "FAIL  test:beta")
        r = self.gate("show", "--step", "test:registration_audit")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "not in the record")


if __name__ == "__main__":
    unittest.main()
