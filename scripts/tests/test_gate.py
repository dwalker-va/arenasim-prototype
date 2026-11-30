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
import shutil
import signal
import subprocess
import sys
import time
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
        self.cut_cwd = None  # ...only when cargo runs in this directory
        self.durations = {}  # step or target -> seconds it reports taking
        self.plant = {}  # "csv" -> row, "log" -> pick, "trace" -> pick
        self.no_crits = False
        self.rewrite_lock = False
        self.kill_in = None  # target cargo is SIGKILLed inside (rc -9, NOT our cut)
        self.orphan_ok = False  # ...after which its orphaned binary still prints `ok`
        self.all_draws = False  # every batch match a draw (no decisive match)
        self.drop_last_row = False  # both arms lose the last batch row
        self.error_row = False  # both arms report the first match errored
        self.tree_batch_rc = 0  # the tree arm's batch exits this, files still written
        self.no_trace = False  # neither arm writes a trace
        self.dirty_on_tree_arm = False  # the tree arm's batch leaves dirt in the repo
        self.swap_on_base_build = None  # a tree target dir another build overwrites
        self.silent = set()  # targets the fake cargo runs without printing them
        self.ok_then_fail = set()  # targets whose binary prints `ok`, then exits non-zero
        self.metadata_targets = []  # target_directory each `cargo metadata` reported
        # The environment a cargo started with env=None would inherit. A
        # fixture, never os.environ: the suite must not read the caller's.
        self.inherited_env = {}
        # rustc's incremental cache, modelled in the target dir (AS-518): a
        # cut leaves a finished session holding the killed run's ThinLTO keys
        # beside its own objects, and every later link of it fails.
        self.rustc = False
        self.published_poison = None  # the step that finds a poisoned session already published
        self.poison_survives_clean = False
        self.clean_fails = False
        self.cut_prints_stale = False  # a cut step's output carries a link report
        self.test_prints_link = set()  # targets whose test output carries one
        self.cut_after_clean = False  # a cargo test straight after a clean is cut
        self.undefined = None  # a symbol every link reports missing (the code's fault)
        self.calls = []  # every streamed command: (cmd, cwd)
        self.cleans = []  # every `cargo clean` streamed
        self.captured = []  # every non-git captured command
        self.stream_envs = []  # CARGO_TARGET_DIR each streamed command ran under

    def streamed(self, pred=lambda c: True):
        return [c for c, cwd in self.calls if pred(c)]

    def cargo_steps(self):
        return [gate_step(c) for c in self.streamed(lambda c: c[0] == "cargo")]


LINK_REPORT = [
    "error: linking with `cc` failed: exit status: 1",
    "  = note: Undefined symbols for architecture arm64:",
    '            "__RNvCsfix_7fixture6helper.llvm.3474023440946879996", referenced from:',
    "                __RNvCsfix_7fixture4main in alpha-0123.b3ocz.rcgu.o",
    "          ld: symbol(s) not found for architecture arm64",
]


def gate_step(cmd):
    if cmd[1] == "clean":
        return "clean"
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
        super().__init__()
        self.w = world

    def capture(self, cmd, cwd, env=None):
        if cmd[0] in ("git", "ps"):
            p = subprocess.run(cmd, cwd=cwd, env=GIT_ENV, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            return p.returncode, p.stdout.decode(), p.stderr.decode()
        self.w.captured.append(cmd)
        # Never os.environ: what gate passed, else what this fake cargo was
        # told it inherited (World.inherited_env), else cwd.
        target_dir = (env if env is not None else self.w.inherited_env).get("CARGO_TARGET_DIR")
        if cmd[:2] == ["rustc", "-V"]:
            return 0, self.w.toolchain + "\n", ""
        if cmd[:2] == ["cargo", "metadata"]:
            meta = {
                "workspace_root": cwd,
                "target_directory": target_dir or os.path.join(cwd, "target"),
                "packages": [{"name": "fixture", "targets": [
                    {"name": "fixture", "kind": ["lib"], "src_path": os.path.join(cwd, "src/lib.rs")},
                ] + [
                    {"name": n, "kind": ["test"], "src_path": os.path.join(cwd, "tests", n + ".rs"),
                     "test": True}
                    for n in self.w.targets
                ]}],
            }
            self.w.metadata_targets.append(meta["target_directory"])
            return 0, json.dumps(meta), ""
        raise AssertionError("unexpected capture %r" % (cmd,))

    def stream(self, cmd, cwd, log_path, timeout=None, env=None):
        self.w.calls.append((cmd, cwd))
        self.w.stream_envs.append((env if env is not None else self.w.inherited_env).get("CARGO_TARGET_DIR"))
        if cmd[0] == "cargo":
            out = self._cargo(cmd, cwd, env if env is not None else dict(self.w.inherited_env))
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
        target = env.get("CARGO_TARGET_DIR") or os.path.join(cwd, "target")
        after_clean = w.calls[-2:-1] and w.calls[-2][0][:2] == ["cargo", "clean"]
        if step == "clean":
            return self._clean(cmd, target)
        if w.cut_after_clean and after_clean and cmd[1] == "test":
            return gate.Outcome(-9, True, [(1.0, "Compiling fixture")], 1.0)
        cut_here = step in w.cut and (w.cut_cwd is None or cwd == w.cut_cwd)
        if w.rustc and (cmd[1] == "test" or cut_here):
            profile = "release" if "--release" in cmd else "debug"
            linked = self._rustc(step, os.path.join(target, profile), cut_here)
            if linked is not None:
                return linked
        if not step.startswith("tests:"):
            secs = w.durations.get(step, 1.0)
            if cut_here:
                said = LINK_REPORT if w.cut_prints_stale else []
                return gate.Outcome(-9, True, [(secs, ln) for ln in ["Compiling fixture"] + said], secs)
            if step in w.fail_steps:
                lines = [(secs, ln) for ln in w.fail_steps[step]]
                return gate.Outcome(101, False, lines, secs)
            if step == "build" and w.swap_on_base_build and "base-tree" in cwd:
                # Another checkout sharing CARGO_TARGET_DIR builds meanwhile.
                with open(w.swap_on_base_build, "w") as f:
                    f.write("another tree's binary\n")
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
            if n in w.silent:
                lines.pop()
                continue
            if n == w.kill_in:
                # cargo is killed while this target runs: no rerun line, no
                # result -- unless the orphaned test binary still prints one.
                if w.orphan_ok:
                    lines.append((t, "test result: ok. 1 passed"))
                return gate.Outcome(-9, False, lines, t)
            if n in w.test_prints_link:
                # A test whose own output reads like a failed link.
                lines.extend((t, ln) for ln in LINK_REPORT)
                lines.append((t, "test prints_a_linker_report ... FAILED"))
                lines.append((t, "test result: FAILED. 0 passed"))
                lines.append((t, "error: test failed, to rerun pass `--test %s`" % n))
                rc = 101
                continue
            if n in w.fail_tests:
                for name in w.fail_tests[n]:
                    lines.append((t, "test %s ... FAILED" % name))
                lines.append((t, "test result: FAILED. 0 passed"))
                lines.append((t, "error: test failed, to rerun pass `--test %s`" % n))
                rc = 101
            else:
                lines.append((t, "test result: ok. 1 passed"))
                if n in w.ok_then_fail:
                    # e.g. a crash in a destructor after the harness reported
                    lines.append((t, "error: test failed, to rerun pass `--test %s`" % n))
                    rc = 101
        return gate.Outcome(rc, False, lines, t)

    # -- the rustc model ------------------------------------------------------

    def _crate_dir(self, profile_dir):
        return os.path.join(profile_dir, "incremental", "fixture-0abc")

    def _publish(self, cdir, keys, objects):
        """A finished session: its ThinLTO keys and the build its objects are from."""
        sess = os.path.join(cdir, "s-1-svh")
        os.makedirs(sess, exist_ok=True)
        with open(os.path.join(cdir, "s-1.lock"), "w"):
            pass
        for name, text in (("thin-lto-past-keys.bin", keys), ("objects", objects)):
            with open(os.path.join(sess, name), "w") as f:
                f.write(text)

    def _rustc(self, step, profile_dir, cut):
        """What rustc does to the cache; a link outcome, or None to go on."""
        w = self.w
        cdir = self._crate_dir(profile_dir)
        sess = os.path.join(cdir, "s-1-svh")
        if w.published_poison and step.startswith(w.published_poison):
            w.published_poison = None
            self._publish(cdir, keys="build 2", objects="build 1")
        if cut:
            # Killed mid-session: the new session hard-links the finished
            # one's files, rewrites the keys in place (so through the link),
            # and never finishes.
            if not os.path.isdir(sess):
                self._publish(cdir, keys="build 1", objects="build 1")
            work = os.path.join(cdir, "s-2-working")
            os.makedirs(work, exist_ok=True)
            with open(os.path.join(cdir, "s-2.lock"), "w"):
                pass
            keys = os.path.join(work, "thin-lto-past-keys.bin")
            if not os.path.exists(keys):
                os.link(os.path.join(sess, "thin-lto-past-keys.bin"), keys)
            with open(keys, "r+") as f:
                f.write("build 2")
            return None  # the step's own cut outcome follows
        # A rustc that runs clears the sessions it finds abandoned...
        if os.path.isdir(cdir):
            for n in os.listdir(cdir):
                if n.endswith("-working"):
                    shutil.rmtree(os.path.join(cdir, n))
        # ...and starts from the last finished one, which it trusts.
        if not os.path.isdir(sess):
            self._publish(cdir, keys="build 3", objects="build 3")
        with open(os.path.join(sess, "thin-lto-past-keys.bin")) as f:
            keys = f.read()
        with open(os.path.join(sess, "objects")) as f:
            objects = f.read()
        missing = None
        if keys != objects:
            missing = "__RNvCsfix_7fixture6helper.llvm.3474023440946879996"
        elif w.undefined:
            missing = w.undefined
        if missing is None:
            return None
        lines = [(0.0, "   Compiling fixture v0.1.0"),
                 (0.5, "error: linking with `cc` failed: exit status: 1"),
                 (0.5, "  = note: Undefined symbols for architecture arm64:"),
                 (0.5, '            "%s", referenced from:' % missing),
                 (0.5, "                __RNvCsfix_7fixture4main in alpha-0123.b3ocz.rcgu.o"),
                 (0.5, "          ld: symbol(s) not found for architecture arm64"),
                 (0.5, 'error: could not compile `fixture` (test "alpha") due to 1 previous error')]
        return gate.Outcome(101, False, lines, 0.5)

    def _clean(self, cmd, target):
        self.w.cleans.append(cmd)
        if "clean" in self.w.cut:
            return gate.Outcome(-9, True, [(0.1, "     Removing")], 0.1)
        if self.w.clean_fails:
            return gate.Outcome(101, False, [(0.1, "error: failed to remove file")], 0.1)
        if not self.w.poison_survives_clean:
            shutil.rmtree(os.path.join(target, "debug", "incremental"), ignore_errors=True)
        return gate.Outcome(0, False, [(0.1, "     Removed 12 files")], 0.1)

    def _binary(self, cmd):
        w = self.w
        if not os.path.exists(cmd[0]):
            return gate.Outcome(127, False, [(0.0, "no such binary %s" % cmd[0])], 0.0)
        side = "base" if "base-bin" in cmd[0] else "tree"
        with open(cmd[0]) as f:
            foreign = "another" in f.read()
        if "--batch" in cmd:
            src = cmd[cmd.index("--batch") + 1]
            dst = cmd[cmd.index("--out") + 1]
            rows = ["label,team1,team2,seed,winner,end_reason,duration_secs"]
            with open(src) as f:
                for i, line in enumerate(f):
                    c = json.loads(line)
                    s = c["random_seed"]
                    winner = "draw" if w.all_draws else ["team1", "team2", "draw"][s % 3]
                    if w.error_row and i == 0:
                        winner = "error"
                    dur = 30 + (s % 17) + (5 if side == "tree" and w.plant.get("csv") == i else 0)
                    if foreign:
                        dur += 1
                    rows.append("%s,%s,%s,%d,%s,%s,%.2f" % (
                        c["label"], "+".join(c["team1"]), "+".join(c["team2"]), s, winner,
                        "elimination" if winner != "draw" else "timeout", dur))
            if w.drop_last_row:
                rows = rows[:-1]
            with open(dst, "w") as f:
                f.write("\n".join(rows) + "\n")
            if side == "tree" and w.dirty_on_tree_arm:
                with open(os.path.join(w.repo, "stray.txt"), "w") as f:
                    f.write("written during the replay\n")
            rc = w.tree_batch_rc if side == "tree" else 0
            return gate.Outcome(rc, False, [(0.0, "Batch complete")], 0.1)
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
        if not w.no_trace:
            with open(out[: -len(".txt")] + "_trace.jsonl", "w") as f:
                f.write("\n".join(trace) + "\n")
        return gate.Outcome(0, False, [], 0.1)


def _killpg_quietly(pgid):
    try:
        os.killpg(pgid, signal.SIGKILL)
    except OSError:
        pass


def wait_for_lines(path, n, secs=30, unless=None):
    """A shell loop that waits (at most `secs`) until `path` holds `n` lines,
    or until the file `unless` exists."""
    also = " && [ ! -e %s ]" % unless if unless else ""
    return ("i=0; while [ \"$(cat %s 2>/dev/null | grep -c .)\" -lt %d ]%s && [ $i -lt %d ]; "
            "do sleep 0.02; i=$((i+1)); done" % (path, n, also, int(secs / 0.02)))


def _kill_quietly(pid):
    try:
        os.kill(pid, signal.SIGKILL)
    except OSError:
        pass


def live_process(case):
    """A real sleeping process in its own session, killed when `case` ends."""
    p = subprocess.Popen(["/bin/sleep", "60"], start_new_session=True)
    case.addCleanup(lambda: p.poll() is None and os.killpg(p.pid, signal.SIGKILL))
    return p


def start_time(pid):
    return subprocess.run(["ps", "-o", "lstart=", "-p", str(pid)], stdout=subprocess.PIPE,
                          check=True).stdout.decode().strip()


def write_pidfile(path, pgid, started):
    with open(path, "w") as f:
        f.write("%d\t%s\n" % (pgid, started))


def scrub_cargo_environment(case):
    """Take the caller's cargo and rust variables out of os.environ for one
    test, and put them back after. cargo hands a test its own environment
    (a materialised gate sets CARGO_TARGET_DIR), and this suite must neither
    read it nor write into a target dir it names."""
    saved = {k: v for k, v in os.environ.items()
             if k.startswith(("CARGO_", "RUST")) or k in ("GATE_RECORDS_DIR",)}
    for k in saved:
        del os.environ[k]

    def restore():
        for k in [k for k in os.environ if k.startswith(("CARGO_", "RUST")) or k == "GATE_RECORDS_DIR"]:
            del os.environ[k]
        os.environ.update(saved)

    case.addCleanup(restore)


class GateCase(ScriptTestCase):
    def setUp(self):
        install_no_subprocess(gate)
        scrub_cargo_environment(self)
        self.saved_env = None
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
        self.world.repo = self.repo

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
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", "HEAD")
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
        last = gate.pick_logs(gate.default_preset(1), 0, 6)[-1]
        self.world.plant = {"trace": last}
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "%03d_trace.jsonl line 2" % last)
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "(origin/main) not green")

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

    def test_byte_identity_of_the_merge_is_judged_against_the_merged_ref(self):
        # origin/main is stale (the first commit); the ref merged with is main.
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", "main~1")
        r = self.gate("run", "--budget", "0", "--merged-with", "main",
                      "--byte-identity", "--seeds", "1")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "vs %s (--merged-with main)" % self.main[:8])
        with open(os.path.join(self.store(), self.merge_tree + ".json")) as f:
            rec = json.load(f)
        (entry,) = rec["byte_identity"].values()
        self.assertEqual(entry["base"], self.main)
        self.assertEqual(rec["sources"], [{"head": self.card, "merged_with": "main", "ref_sha": self.main}])
        r = self.gate("verify", "--merged-with", "main", "--require", "byte-identity")
        self.assertEqual(r.code, 0, r)

    def hold(self, name, seconds=None):
        """Take one of the store's locks from here, as another run would."""
        import fcntl
        import threading
        os.makedirs(os.path.join(self.store(), "locks"), exist_ok=True)
        lf = open(os.path.join(self.store(), "locks", name), "a")
        fcntl.flock(lf, fcntl.LOCK_EX)
        if seconds is None:
            self.addCleanup(lf.close)
        else:
            threading.Timer(seconds, lf.close).start()
        return lf

    def test_a_held_gate_worktree_is_waited_for_not_shared(self):
        self.hold("gate-tree.lock")
        r = self.gate("run", "--budget", "1", "--tree", "main")
        self.assertEqual(r.code, 3, r)
        self.assertHas(r, "another run holds the gate worktree")
        self.assertEqual(self.world.cargo_steps(), [])

    def test_the_lock_wait_is_charged_to_the_budget(self):
        self.world.durations = {n: 1.5 for n in ("fmt", "build", "clippy", "test-build",
                                                 "test:lib+bins", "test:doc")}
        self.run_green()  # in place: records every step at 1.5 s
        self.world.calls.clear()
        # A fake clock that moves only when gate sleeps on the lock; the
        # holder lets go at 2.0 fake seconds. No real time is involved.
        lf = self.hold("gate-tree.lock")
        now = [1000.0]

        def fake_sleep(secs):
            now[0] += secs
            if now[0] >= 1002.0 and not lf.closed:
                lf.close()

        for name, value in (("_clock", lambda: now[0]), ("_sleep", fake_sleep), ("LOCK_POLL_SECS", 0.25)):
            self.addCleanup(setattr, gate, name, getattr(gate, name))
            setattr(gate, name, value)
        r = self.gate("run", "--budget", "3", "--tree", "main")
        self.assertEqual(r.code, 3, r)
        # 2 s of the 3 went on the wait: the first step always starts, the
        # second (1.5 s by the record) no longer fits.
        self.assertEqual(self.world.cargo_steps(), ["fmt"])

    def test_a_failed_checkout_is_refused_and_names_a_stale_index_lock(self):
        self.run_green("--tree", "main")
        gitdir = sh_git(self.gate_tree, "rev-parse", "--git-dir")
        with open(os.path.join(gitdir, "index.lock"), "w") as f:
            f.write("")
        r = self.gate("run", "--budget", "0", "--merged-with", "main")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "a stale index.lock blocks the gate-tree worktree")
        self.assertHas(r, "index.lock")
        self.assertFalse(os.path.exists(os.path.join(self.store(), self.merge_tree + ".json")))

    def test_a_callers_cargo_target_dir_never_reaches_the_gate_worktree(self):
        shared = os.path.join(self.tmp, "shared-target")
        saved = os.environ.get("CARGO_TARGET_DIR")
        os.environ["CARGO_TARGET_DIR"] = shared  # what gate reads to build the gate env
        self.world.inherited_env = {"CARGO_TARGET_DIR": shared}  # what a cargo would inherit
        self.addCleanup(lambda: os.environ.pop("CARGO_TARGET_DIR", None) if saved is None
                        else os.environ.__setitem__("CARGO_TARGET_DIR", saved))
        r = self.gate("run", "--budget", "0", "--merged-with", "main",
                      "--byte-identity", "--seeds", "1")
        self.assertEqual(r.code, 0, r)
        own = os.path.join(self.gate_tree, "target")
        self.assertEqual(set(self.world.metadata_targets), {own})
        cargo_envs = [e for (c, _), e in zip(self.world.calls, self.world.stream_envs)
                      if c[0] == "cargo" and "base-tree" not in _]
        self.assertTrue(cargo_envs)
        self.assertEqual(set(cargo_envs), {own})
        self.assertFalse(os.path.exists(shared))

    def test_an_orphan_from_a_killed_run_is_reaped_only_if_it_is_the_same_process(self):
        orphan = live_process(self)
        bystander = live_process(self)
        stale = live_process(self)
        pidfile = os.path.join(self.store(), "locks", "gate-tree.child")
        os.makedirs(os.path.dirname(pidfile), exist_ok=True)
        with open(pidfile, "w") as f:  # two children were live: one ours, one a reused pid
            f.write("%d\tThu Jan  1 00:00:00 1970\n%d\t%s\n"
                    % (bystander.pid, orphan.pid, start_time(orphan.pid)))
        r = self.run_green("--tree", "main")
        self.assertHas(r, "killed the process group %d" % orphan.pid)
        self.assertEqual(orphan.wait(timeout=10), -signal.SIGKILL)
        self.assertIsNone(bystander.poll())
        # The id with ANOTHER start time is a reused pid: never killed.
        write_pidfile(pidfile, bystander.pid, "Thu Jan  1 00:00:00 1970")
        self.run_green("--tree", "main~1")
        self.assertIsNone(bystander.poll())
        # A pidfile with no start time names nothing it can prove is its own.
        write_pidfile(pidfile, stale.pid, "")
        self.run_green("--tree", "main", "--force")
        self.assertIsNone(stale.poll())


class StoreMustBeIgnored(GateCase):
    def test_a_store_inside_a_checkout_that_does_not_ignore_it_is_refused(self):
        self.write(".gitignore", "target/\n")
        self.commit("forget the store")
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "does not ignore it")
        self.assertFalse(os.path.exists(self.store()))

    def test_an_in_place_run_holds_its_checkout(self):
        os.makedirs(os.path.join(self.store(), "locks"))
        import fcntl
        import hashlib
        name = "run-%s.lock" % hashlib.sha1(os.path.realpath(self.repo).encode()).hexdigest()[:12]
        lf = open(os.path.join(self.store(), "locks", name), "a")
        self.addCleanup(lf.close)
        fcntl.flock(lf, fcntl.LOCK_EX)
        r = self.gate("run", "--budget", "1")
        self.assertEqual(r.code, 3, r)
        self.assertHas(r, "another gate.py run holds this checkout")
        self.assertEqual(self.world.cargo_steps(), [])


class InPlaceReap(GateCase):
    def test_an_in_place_runs_orphan_is_reaped(self):
        import hashlib
        orphan = live_process(self)
        name = "run-%s.child" % hashlib.sha1(os.path.realpath(self.repo).encode()).hexdigest()[:12]
        os.makedirs(os.path.join(self.store(), "locks"))
        write_pidfile(os.path.join(self.store(), "locks", name), orphan.pid, start_time(orphan.pid))
        r = self.run_green()
        self.assertHas(r, "killed the process group %d" % orphan.pid)
        self.assertEqual(orphan.wait(timeout=10), -signal.SIGKILL)


class CallerCargoEnvironment(GateCase):
    """The suite never reads the caller's cargo environment, nor writes into
    a target dir it names (a materialised gate runs this suite under its own
    CARGO_TARGET_DIR)."""

    def test_a_callers_target_dir_is_neither_read_nor_written(self):
        sentinel = os.path.join(self.tmp, "sentinel-target")
        os.environ["CARGO_TARGET_DIR"] = sentinel  # after setUp's scrub; restored by it
        base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", base)
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")
        r = self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1")
        self.assertEqual(r.code, 0, r)
        r = self.gate("run", "--budget", "0", "--tree", "HEAD", "--force")
        self.assertEqual(r.code, 0, r)
        self.assertFalse(os.path.exists(sentinel))

    def test_the_suite_passes_under_a_callers_target_dir(self):
        # The way cargo runs it: a fresh interpreter whose environment names a
        # target dir. The cases that build and copy a binary are the ones it
        # broke.
        sentinel = os.path.join(self.temp_dir("gate-sentinel-"), "target")
        env = dict(os.environ, CARGO_TARGET_DIR=sentinel)
        names = ["VacuityAndArms.test_the_tree_arm_runs_a_copy_made_right_after_its_build",
                 "ByteIdentity.test_identical_arms_pass_with_their_counts",
                 "MaterialisedTree.test_the_merge_is_gated_in_a_store_worktree_never_the_callers"]
        p = subprocess.run([sys.executable, os.path.abspath(__file__)] + names, env=env,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.assertEqual(p.returncode, 0, p.stdout.decode()[-3000:])
        self.assertIn("Ran 3 tests", p.stdout.decode())
        self.assertFalse(os.path.exists(sentinel))


class ByteIdentityUnderAnotherToolchain(GateCase):
    def test_a_byte_identity_result_from_another_toolchain_is_neither_reused_nor_verified(self):
        base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", base)
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")
        self.assertEqual(self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1").code, 0)
        self.world.toolchain = "rustc 1.99.0 (fixture)"
        self.assertEqual(self.gate("run", "--budget", "0").code, 0)  # steps re-run, no byte-identity
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "not green")
        self.world.calls.clear()
        self.assertEqual(self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1").code, 0)
        self.assertTrue([c for c in self.world.streamed() if os.path.basename(c[0]) == "arenasim"])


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


class NoEvidenceIsNoPass(GateCase):
    """A target passes only on positive evidence (Tester r1, finding 1)."""

    def test_cargo_killed_inside_the_last_target_fails_it(self):
        self.world.kill_in = "gamma"
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "RED")
        steps = self.record()["steps"]
        self.assertEqual(steps["test:alpha"]["status"], "pass")
        self.assertEqual(steps["test:beta"]["status"], "pass")
        self.assertEqual(steps["test:gamma"]["status"], "fail")
        self.assertIn("no result: cargo exited -9", steps["test:gamma"]["summary"])
        self.assertEqual(self.gate("verify").code, 1)
        self.assertEqual(self.gate("show", "--step", "test:gamma").code, 1)

    def test_cargo_killed_mid_chunk_fails_the_open_target_and_the_unstarted(self):
        self.world.kill_in = "beta"
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        steps = self.record()["steps"]
        self.assertEqual(steps["test:alpha"]["status"], "pass")
        self.assertEqual(steps["test:beta"]["status"], "fail")
        self.assertEqual(steps["test:gamma"]["status"], "fail")
        self.assertIn("not run: cargo exited -9", steps["test:gamma"]["summary"])
        # The next call re-runs both; it does not skip the killed one.
        self.world.kill_in = None
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cargo_steps(), ["tests:beta,gamma"])

    def test_an_ok_target_whose_binary_then_fails_is_a_fail(self):
        self.world.ok_then_fail = {"beta"}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(self.record()["steps"]["test:beta"]["status"], "fail")
        self.assertEqual(self.record()["steps"]["test:gamma"]["status"], "pass")

    def test_a_killed_target_that_printed_its_own_ok_passes(self):
        self.world.kill_in = "gamma"
        self.world.orphan_ok = True
        self.gate("run", "--budget", "0")
        self.assertEqual(self.record()["steps"]["test:gamma"]["status"], "pass")

    def test_a_target_cargo_never_named_does_not_pass_on_exit_0(self):
        self.world.silent = {"gamma"}  # cargo exits 0 but never shows it running
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(self.record()["steps"]["test:gamma"]["status"], "fail")
        self.assertEqual(self.record()["steps"]["test:beta"]["status"], "pass")


class CutPoisonsTheIncrementalCache(GateCase):
    """AS-518: a cut cargo leaves a crate's incremental cache mixing two builds.

    The fake models rustc (FakeRunner._rustc): a session killed mid-way has
    rewritten the last finished session's ThinLTO keys through a hard link,
    and leaves itself behind as `s-*-working`; the next rustc clears it,
    starts from the poisoned session and fails every link after.
    """

    def setUp(self):
        super().setUp()
        self.world.rustc = True
        self.incremental = os.path.join(self.repo, "target", "debug", "incremental")

    def cut_the_test_build(self):
        self.world.cut = {"test-build"}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 3, r)
        self.world.cut = set()
        return r

    def test_the_run_after_a_cut_test_build_links_without_a_clean(self):
        r = self.cut_the_test_build()
        # Dropped at the cut, in the same call: a cargo run before the next
        # gate.py would otherwise clear the evidence and publish the poison.
        self.assertEqual(os.listdir(self.incremental), [])
        self.assertHas(r, "dropped the incremental cache of 1 crate")
        self.assertHas(r, "debug/incremental/fixture-0abc")
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cleans, [])
        self.assertEqual(self.world.cargo_steps().count("test-build"), 1)

    def test_a_session_a_killed_cargo_left_is_dropped_before_the_run(self):
        # Killed outside gate.py (a tool timeout on the caller's own cargo):
        # nothing has run since, so the session is still there.
        self.world.cut = {"test-build"}
        FakeRunner(self.world)._rustc("test-build", os.path.join(self.repo, "target", "debug"), True)
        self.world.cut = set()
        self.assertEqual(sorted(os.listdir(os.path.join(self.incremental, "fixture-0abc"))),
                         ["s-1-svh", "s-1.lock", "s-2-working", "s-2.lock"])
        r = self.run_green()
        self.assertHas(r, "dropped the incremental cache of 1 crate")
        self.assertEqual(self.world.cleans, [])

    def test_a_published_poison_is_cleaned_and_the_step_run_again(self):
        self.world.published_poison = "test-build"
        r = self.run_green()
        self.assertHas(r, "undefined Rust symbol")
        self.assertHas(r, "a stale incremental cache, not the code")
        self.assertEqual(self.world.cleans, [["cargo", "clean", "--profile", "dev", "-p", "fixture"]])
        self.assertEqual(self.world.cargo_steps().count("test-build"), 2)
        self.assertEqual(self.record()["steps"]["test-build"]["status"], "pass")

    def test_a_poison_met_by_a_test_chunk_is_cleaned_there(self):
        self.world.published_poison = "tests:"
        r = self.run_green()
        self.assertEqual(self.world.cargo_steps()[-3:],
                         ["tests:alpha,beta,gamma", "clean", "tests:alpha,beta,gamma"])
        self.assertEqual(len(self.world.cleans), 1)
        self.assertHas(r, "a stale incremental cache, not the code")

    def test_a_poison_a_clean_does_not_cure_is_red_and_named(self):
        # Every cargo test step after the lib+bins one meets it: one clean per
        # call, never one a step.
        self.world.published_poison = "test:lib"
        self.world.poison_survives_clean = True
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(len(self.world.cleans), 1)
        steps = self.record()["steps"]
        self.assertEqual(steps["test-build"]["status"], "pass")
        for name in ("test:lib+bins", "test:doc", "test:alpha"):
            self.assertEqual(steps[name]["status"], "fail")
            self.assertIn("after this target's dev profile was cleaned", steps[name]["summary"])
            self.assertIn("helper.llvm.3474023440946879996", steps[name]["summary"])

    def test_a_clean_that_fails_is_not_retried_and_the_step_is_red_and_named(self):
        self.world.published_poison = "test-build"
        self.world.clean_fails = True
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(self.world.cargo_steps(), ["fmt", "build", "clippy", "test-build", "clean"])
        self.assertIn("which `cargo clean` failed to clear", self.record()["steps"]["test-build"]["summary"])

    def test_a_clean_the_budget_cuts_is_owed_and_runs_first_in_the_next_call(self):
        self.world.published_poison = "test-build"
        self.world.cut = {"clean"}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 3, r)
        self.assertNotIn("test-build", self.record()["steps"])
        self.world.cut = set()
        self.world.calls.clear()
        self.run_green()
        self.assertEqual(self.world.cargo_steps()[:2], ["clean", "test-build"])
        self.assertEqual(len(self.world.cleans), 2)  # the cut one, then the owed one

    def test_a_stale_link_after_an_earlier_calls_clean_is_red(self):
        # Attempt, clean and retry overrun the budget in every call (the
        # retry is cut). The clean is remembered, so the next stale link is
        # RED -- never a clean in every call and an exit 3 for ever.
        self.world.published_poison = "test-build"
        self.world.poison_survives_clean = True
        self.world.cut_after_clean = True
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 3, r)
        codes = [self.gate("run", "--budget", "0").code for _ in range(3)]
        self.assertEqual(codes, [1, 1, 1])
        self.assertEqual(len(self.world.cleans), 1)
        self.assertIn("after this target's dev profile was cleaned",
                      self.record()["steps"]["test-build"]["summary"])

    def test_a_cut_run_that_printed_a_link_report_is_not_healed(self):
        self.world.cut = {"test-build"}
        self.world.cut_prints_stale = True
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 3, r)
        self.assertEqual(self.world.cleans, [])
        self.assertNotIn("stale incremental cache", r.out)

    def test_a_failing_test_that_prints_a_link_report_stays_red(self):
        self.world.test_prints_link = {"beta"}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(self.world.cleans, [])
        steps = self.record()["steps"]
        self.assertEqual(steps["test:beta"]["status"], "fail")
        self.assertEqual(steps["test:alpha"]["status"], "pass")
        self.assertEqual(steps["test:gamma"]["status"], "pass")
        self.assertNotIn("stale incremental cache", r.out)

    def test_a_chunk_poison_a_clean_does_not_cure_is_named_on_its_targets(self):
        self.world.published_poison = "tests:"
        self.world.poison_survives_clean = True
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        steps = self.record()["steps"]
        self.assertEqual(steps["test-build"]["status"], "pass")
        for n in ("alpha", "beta", "gamma"):
            self.assertEqual(steps["test:" + n]["status"], "fail")
            self.assertIn("after this target's dev profile was cleaned", steps["test:" + n]["summary"])

    def test_a_missing_symbol_of_the_codes_own_is_red_without_a_clean(self):
        self.world.undefined = "_a_c_function_nobody_defines"
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(self.world.cleans, [])
        self.assertNotIn("stale incremental cache", r.out)
        self.assertEqual(self.record()["steps"]["test-build"]["summary"], "exit 101")

    def test_a_release_link_failure_is_the_codes_even_on_rust_symbols(self):
        # A release build keeps no incremental cache: nothing to clean.
        self.world.fail_steps = {"build": [
            "error: linking with `cc` failed: exit status: 1",
            "  = note: Undefined symbols for architecture arm64:",
            '            "_helper.llvm.123", referenced from:',
            '            "__RNvCs1_7fixture4main", referenced from:',
            "error: could not compile `fixture` (bin \"fixture\") due to 1 previous error"]}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertEqual(self.world.cleans, [])
        self.assertEqual(self.record()["steps"]["build"]["summary"], "exit 101")

    def test_a_cut_base_build_drops_what_it_left(self):
        base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", base)
        sh_git(self.repo, "checkout", "-q", "-b", "card/z")
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")
        self.run_green()
        base_tree = os.path.join(self.store(), "base-tree")
        self.world.cut, self.world.cut_cwd = {"build"}, base_tree
        r = self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1")
        self.assertEqual(r.code, 3, r)
        self.assertEqual(os.listdir(os.path.join(base_tree, "target", "release", "incremental")), [])
        self.assertHas(r, "release/incremental/fixture-0abc")

    def test_a_cut_tree_build_for_byte_identity_drops_what_it_left(self):
        base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", base)
        sh_git(self.repo, "checkout", "-q", "-b", "card/z")
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")
        self.run_green()  # the fixed build is green: byte-identity's is the one cut
        self.world.cut, self.world.cut_cwd = {"build"}, self.repo
        r = self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1")
        self.assertEqual(r.code, 3, r)
        self.assertEqual(os.listdir(os.path.join(self.repo, "target", "release", "incremental")), [])
        self.assertHas(r, "release/incremental/fixture-0abc")

    def test_the_stale_symbol_reader_takes_rust_names_from_both_linkers_and_nothing_else(self):
        ld64 = '            "%s", referenced from:'
        gnu = "foo.rs:(.text+0x1): undefined reference to `%s'"
        rust = [
            ld64 % "__RNvCs1_3foo6helper.llvm.3474023440946879996",  # a promoted local
            ld64 % "_anon.ff99aff40411e9795013c0942f2a5939.94.llvm.8346493492448160468",
            ld64 % "__RINvNtCs8M_4core3ptr9drop_glueNtCs1_3foo3BarECs2_4test",  # v0, ld64
            gnu % "_RNvCs1_3foo3bar",  # v0, GNU ld
            gnu % "_RNvMs0_NtCs1_3foo3BarNtB4_3Baz3new",  # v0 with an impl disambiguator
            ld64 % "__ZN3foo3bar17h0123456789abcdefE",  # legacy
        ]
        native = [
            ld64 % "_a_c_function",
            gnu % "plain_symbol",
            ld64 % "_almost.llvm.",
            ld64 % "_Rand_seed",  # C names that start _R
            ld64 % "_RC4", ld64 % "__RC4_set_key", ld64 % "_RIPEMD160", ld64 % "_RNG_init",
            ld64 % "_RSA_2048_sign", gnu % "RAND_1", ld64 % "_RAND_1",  # _R<alnum>_<digit>
            ld64 % "_RIPEMD_160_init", gnu % "_RX_3dma",
            gnu % "RNvCs1_3foo3bar",  # no _R: not a mangled name
            ld64 % "__ZN3foo3barE",  # C++, no Rust hash
            ld64 % "_helper.llvm.123",  # a promoted local, but not one rustc named
            ld64 % "_str.llvm.42",
        ]
        malformed = [
            '            "__RNvCs1_3foo4mal1", referenced from: elsewhere',  # not the line's end
            '"__RNvCs1_3foo4mal2", referenced from:',  # not indented as ld64 prints it
            '            "__RNvCs1_3foo4mal3"',
            "undefined reference to `_RNvCs1_3foo4mal4' and more",
        ]
        quoted_outside = ld64 % "__RNvCs1_3foo7outside"
        link = "error: linking with `cc` failed: exit status: 1"
        end = 'error: could not compile `foo` (test "t") due to 1 previous error'
        lines = ([quoted_outside, link] + rust + [rust[0]] + native + malformed + [end, quoted_outside]
                 + ["warning: unused import", link, ld64 % "__RNvCs1_3foo6second", end]
                 + ["     Running tests/t.rs (target/debug/deps/t-0)", link,
                    ld64 % "__RNvCs1_3foo9aftertest", end])
        self.assertEqual(gate.stale_rust_symbols([(0, ln) for ln in lines]),
                         ["__RNvCs1_3foo6helper.llvm.3474023440946879996",
                          "_anon.ff99aff40411e9795013c0942f2a5939.94.llvm.8346493492448160468",
                          "__RINvNtCs8M_4core3ptr9drop_glueNtCs1_3foo3BarECs2_4test",
                          "_RNvCs1_3foo3bar", "_RNvMs0_NtCs1_3foo3BarNtB4_3Baz3new",
                          "__ZN3foo3bar17h0123456789abcdefE", "__RNvCs1_3foo6second"])
        # A doc test's output is test output too.
        doc = ["   Doc-tests arenasim", link, ld64 % "__RNvCs1_3foo3doc", end]
        self.assertEqual(gate.stale_rust_symbols([(0, ln) for ln in doc]), [])

    def test_a_live_rustcs_session_is_kept(self):
        cdir = os.path.join(self.incremental, "fixture-0abc")
        os.makedirs(os.path.join(cdir, "s-9-working"))
        holder = hold_rustc_lock(self, os.path.join(cdir, "s-9.lock"))
        self.assertEqual(gate.drop_abandoned_sessions(os.path.join(self.repo, "target"), lambda s: None), [])
        self.assertTrue(os.path.isdir(cdir))
        holder.kill()
        holder.wait()
        self.assertEqual(gate.drop_abandoned_sessions(os.path.join(self.repo, "target"), lambda s: None),
                         [os.path.join("debug", "incremental", "fixture-0abc")])
        self.assertFalse(os.path.exists(cdir))

    def test_a_target_dir_another_cargo_is_building_is_left_alone(self):
        cdir = os.path.join(self.incremental, "fixture-0abc")
        os.makedirs(os.path.join(cdir, "s-9-working"))
        lock = os.path.join(self.repo, "target", "debug", ".cargo-lock")
        holder = hold_cargo_lock(self, lock)
        said = []
        self.assertEqual(gate.drop_abandoned_sessions(os.path.join(self.repo, "target"), said.append, wait=0.3), [])
        self.assertTrue(os.path.isdir(cdir))
        self.assertIn("held by another cargo", said[0])
        holder.kill()
        holder.wait()
        self.assertEqual(len(gate.drop_abandoned_sessions(os.path.join(self.repo, "target"), said.append)), 1)

    def test_a_cargo_that_lets_go_within_the_wait_is_waited_for(self):
        cdir = os.path.join(self.incremental, "fixture-0abc")
        os.makedirs(os.path.join(cdir, "s-9-working"))
        hold_cargo_lock(self, os.path.join(self.repo, "target", "debug", ".cargo-lock"), secs=1.0)
        said = []
        self.assertEqual(gate.drop_abandoned_sessions(os.path.join(self.repo, "target"), said.append, wait=20),
                         [os.path.join("debug", "incremental", "fixture-0abc")])
        self.assertNotIn("held by another cargo", " ".join(said))


def _holder(case, path, how, secs=60):
    """A real process holding `path` locked as rustc (fcntl) or cargo (flock)
    does, for `secs` seconds."""
    code = ("import fcntl, os, sys, time\n"
            "fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT)\n"
            "fcntl.%s(fd, fcntl.LOCK_EX)\n"
            "print('held', flush=True)\n"
            "time.sleep(%r)\n" % (how, secs))
    p = subprocess.Popen([sys.executable, "-c", code, path], stdout=subprocess.PIPE)
    case.addCleanup(lambda: p.poll() is None and p.kill())
    case.addCleanup(p.stdout.close)
    case.assertEqual(p.stdout.readline().strip(), b"held")
    return p


def hold_rustc_lock(case, path):
    return _holder(case, path, "lockf")


def hold_cargo_lock(case, path, secs=60):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    return _holder(case, path, "flock", secs)


class ColourAndReadOnly(GateCase):
    def test_a_failure_tail_has_no_colour_codes(self):
        self.world.fail_steps = {"fmt": ["Diff in src/lib.rs at line 1:", "\x1b[31m-old\x1b(B\x1b[m",
                                         "\x1b[32m+new\x1b[0m"]}
        r = self.gate("run", "--budget", "0")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "| -old")
        self.assertLacks(r, "\x1b")

    def test_verify_and_show_never_create_the_store(self):
        self.assertEqual(self.gate("verify").code, 1)
        self.assertEqual(self.gate("show").code, 1)
        self.assertFalse(os.path.exists(self.store()))

    def test_a_commit_sha_resolves_to_its_tree(self):
        self.run_green()
        head = sh_git(self.repo, "rev-parse", "HEAD")
        r = self.gate("verify", "--tree", head)
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "tree %s" % sh_git(self.repo, "rev-parse", "HEAD^{tree}")[:12])


class VacuityAndArms(GateCase):
    """Every check that keeps a byte-identity record from lying (finding 3)."""

    def setUp(self):
        super().setUp()
        self.base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", self.base)
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")

    def bi(self, *extra):
        return self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1", *extra)

    def test_no_decisive_match_is_vacuous(self):
        self.world.all_draws = True
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "vacuous: no decisive match")

    def test_rows_missing_from_both_arms_is_vacuous(self):
        self.world.drop_last_row = True
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "vacuous: 23 of 24 matches reported")

    def test_an_errored_match_in_both_arms_is_vacuous(self):
        self.world.error_row = True
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "vacuous: 1 matches errored")

    def test_an_arm_that_exits_non_zero_fails_even_with_identical_files(self):
        self.world.tree_batch_rc = 3
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "tree batch exited 3")

    def test_a_file_missing_on_both_sides_fails(self):
        self.world.no_trace = True
        r = self.bi()
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "_trace.jsonl line 0")
        self.assertHas(r, "'missing'")

    def test_a_tree_changed_during_the_replay_is_not_recorded(self):
        self.world.dirty_on_tree_arm = True
        r = self.bi()
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "the tree changed during the run")
        self.assertEqual(self.record()["byte_identity"], {})

    def test_the_tree_arm_runs_a_copy_made_right_after_its_build(self):
        target_bin = os.path.join(self.repo, "target", "release", "arenasim")
        self.world.swap_on_base_build = target_bin
        r = self.bi()
        self.assertEqual(r.code, 0, r)
        tree_runs = [c[0] for c, _ in self.world.calls if os.path.basename(c[0]) == "arenasim"
                     and "base-bin" not in c[0]]
        self.assertTrue(tree_runs)
        self.assertEqual({os.path.basename(os.path.dirname(p)) for p in tree_runs}, {"tree-bin"})
        (entry,) = self.record()["byte_identity"].values()
        self.assertEqual(len(entry["binaries"]["tree"]), 64)

    def test_logs_cover_every_comp_map_and_profile_with_the_callers_first(self):
        path = os.path.join(self.tmp, "card.jsonl")
        with open(path, "w") as f:
            f.write('{"team1":["Hunter"],"team2":["Druid"],"random_seed":4,"label":"card-a"}\n')
            f.write('{"team1":["Shaman"],"team2":["Rogue"],"random_seed":5,"label":"card-b"}\n')
        r = self.bi("--batch", path, "--logs", "8", "--count", "strikes=Mortal Strike")
        self.assertEqual(r.code, 0, r)
        (entry,) = self.record()["byte_identity"].values()
        labels = entry["log_labels"]
        self.assertEqual(labels[:2], ["card-a", "card-b"])
        preset = [lb.split(":") for lb in labels[2:]]
        self.assertEqual({p[3] for p in preset}, {"+".join(a) + "-v-" + "+".join(b)
                                                  for a, b in gate.PRESET_COMPS})
        self.assertEqual({p[2] for p in preset}, set(gate.PRESET_MAPS))
        self.assertEqual({p[1] for p in preset}, set(gate.PRESET_PROFILES))

    def test_a_label_with_a_comma_is_refused(self):
        path = os.path.join(self.tmp, "card.jsonl")
        with open(path, "w") as f:
            f.write('{"team1":["Hunter"],"team2":["Druid"],"random_seed":4,"label":"a,b"}\n')
        r = self.bi("--batch", path)
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "label")


class VerifyBase(GateCase):
    """verify requires the byte-identity base it is judged against (finding 2)."""

    def setUp(self):
        super().setUp()
        self.first = sh_git(self.repo, "rev-parse", "HEAD")
        self.write("other.txt", "second\n")
        self.main = self.commit("main")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", self.main)
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")

    def bi(self, *extra):
        return self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1", *extra)

    def test_green_only_against_another_base_is_red(self):
        self.assertEqual(self.bi("--base", self.first).code, 0)
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "no byte-identity result against %s (origin/main)" % self.main[:8])
        r = self.gate("verify", "--require", "byte-identity", "--base", "any")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "required base any base")

    def test_red_against_main_is_not_masked_by_green_elsewhere(self):
        self.assertEqual(self.bi("--base", self.first).code, 0)
        self.world.plant = {"csv": 1}
        self.assertEqual(self.bi().code, 1)
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "byte-identity against %s (origin/main) not green" % self.main[:8])

    def test_a_newer_red_against_main_is_not_masked_by_an_older_green(self):
        self.assertEqual(self.bi().code, 0)
        self.world.plant = {"csv": 1}
        self.assertEqual(self.bi("--count", "strikes=Mortal Strike").code, 1)
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "not green")

    def test_green_against_main_verifies_and_names_the_base(self):
        self.assertEqual(self.bi().code, 0)
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 0, r)
        self.assertHas(r, "required base %s (origin/main)" % self.main[:8])

    def test_merged_with_requires_that_ref_as_the_base(self):
        self.assertEqual(self.bi().code, 0)  # against origin/main
        sh_git(self.repo, "branch", "-f", "elsewhere", self.first)
        r = self.gate("verify", "--require", "byte-identity", "--merged-with", "elsewhere")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "(elsewhere)")

    def test_no_origin_main_is_refused(self):
        self.assertEqual(self.bi().code, 0)
        sh_git(self.repo, "update-ref", "-d", "refs/remotes/origin/main")
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 2, r)
        self.assertHas(r, "pass --base")


class BuildEnvironment(GateCase):
    """The environment a build sees besides the tree is part of the record."""

    def setenv(self, key, value):
        saved = os.environ.get(key)
        os.environ[key] = value
        self.addCleanup(lambda: os.environ.pop(key, None) if saved is None
                        else os.environ.__setitem__(key, saved))

    def setUp(self):
        super().setUp()
        for k in list(os.environ):  # start from a clean build environment
            if k in gate.BUILD_ENV_VARS or k.startswith(gate.BUILD_ENV_PREFIXES):
                self.setenv(k, os.environ[k])
                del os.environ[k]
        self.setenv("CARGO_HOME", os.path.join(self.tmp, "cargo-home"))

    def test_rustflags_change_the_key(self):
        self.run_green()
        self.setenv("RUSTFLAGS", "-C target-cpu=native")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "build environment mismatch")
        self.assertHas(r, "RUSTFLAGS None -> '-C target-cpu=native'")
        self.world.calls.clear()
        self.run_green()
        self.assertIn("fmt", self.world.cargo_steps())
        self.assertEqual(self.gate("verify").code, 0)

    def test_a_cargo_config_in_a_parent_changes_the_key(self):
        self.run_green()
        self.write(".cargo/config.toml", "[build]\nrustflags = ['-Dwarnings']\n", repo=self.tmp)
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "cargo config none -> %s" % os.path.realpath(
            os.path.join(self.tmp, ".cargo", "config.toml")))

    def test_a_cargo_home_config_changes_the_key(self):
        self.run_green()
        self.write("config.toml", "[net]\noffline = true\n", repo=os.path.join(self.tmp, "cargo-home"))
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "cargo config")

    def test_a_target_dir_is_not_build_environment(self):
        self.run_green()
        self.setenv("CARGO_TARGET_DIR", os.path.join(self.tmp, "elsewhere"))
        self.setenv("CARGO_BUILD_TARGET_DIR", os.path.join(self.tmp, "elsewhere"))
        r = self.gate("verify")
        self.assertEqual(r.code, 0, r)

    def test_each_copy_of_a_config_counts(self):
        # cargo concatenates arrays across config files, so a second copy of
        # one config is a different environment from the copy alone.
        content = "[build]\nrustflags = ['-Cdebug-assertions']\n"
        main = os.path.join(self.tmp, "m")
        wt = os.path.join(main, "wt")
        self.write(".cargo/config.toml", content, repo=main)
        self.write(".cargo/config.toml", content, repo=wt)
        env = {"CARGO_HOME": os.path.join(self.tmp, "cargo-home")}
        fp_main, d_main = gate.build_env(main, env)
        fp_wt, d_wt = gate.build_env(wt, env)
        self.assertNotEqual(fp_main, fp_wt)
        self.assertEqual(len(d_main["configs"]), 1)
        self.assertEqual(len(d_wt["configs"]), 2)

    def test_one_config_per_directory_the_legacy_name_first(self):
        env = {"CARGO_HOME": os.path.join(self.tmp, "cargo-home")}
        where = os.path.join(self.tmp, "d")
        self.write(".cargo/config", "[build]\njobs = 1\n", repo=where)
        fp1, d1 = gate.build_env(where, env)
        self.assertEqual([os.path.basename(c["path"]) for c in d1["configs"]], ["config"])
        # cargo reads `config` when both exist, so `config.toml` beside it is inert.
        self.write(".cargo/config.toml", "[build]\njobs = 2\n", repo=where)
        self.assertEqual(gate.build_env(where, env)[0], fp1)

    def test_a_legacy_config_in_a_parent_changes_the_key(self):
        self.run_green()
        self.write(".cargo/config", "[build]\nrustflags = ['-Dwarnings']\n", repo=self.tmp)
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "cargo config none -> %s" % os.path.realpath(
            os.path.join(self.tmp, ".cargo", "config")))

    def test_rustc_bootstrap_changes_the_key(self):
        self.run_green()
        self.setenv("RUSTC_BOOTSTRAP", "1")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "RUSTC_BOOTSTRAP")

    def worktree_with_tracked_config(self):
        """The production layout: a tracked .cargo/config.toml, and a card
        worktree under the main checkout, which reads main's copy too."""
        self.write(".cargo/config.toml", "[target.wasm32-unknown-unknown]\nrustflags = ['--cfg=wasm_js']\n")
        self.write(".gitignore", "target/\n.gate-records/\n.claude/\n")
        self.commit("tracked cargo config")
        wt = os.path.join(self.repo, ".claude", "worktrees", "wt")
        sh_git(self.repo, "worktree", "add", "-q", "-b", "card/w", wt)
        return wt

    def test_in_place_and_materialised_under_main_read_the_same_copies(self):
        wt = self.worktree_with_tracked_config()
        self.run_green(repo=wt)
        self.world.calls.clear()
        r = self.run_green("--tree", "HEAD", repo=wt)  # the gate worktree: same copies, reuse
        self.assertEqual(self.world.cargo_steps(), [])
        r = self.gate("verify", "--merged-with", "main", repo=wt)
        self.assertEqual(r.code, 0, r)

    def test_a_record_from_a_gate_worktree_elsewhere_does_not_verify(self):
        # (B) A store outside the main checkout puts the gate worktree where
        # it reads ONE copy of the tracked config; the worktree reads two.
        # The record is for the gate worktree's environment only: RED.
        wt = self.worktree_with_tracked_config()
        self.setenv("GATE_RECORDS_DIR", os.path.join(self.tmp, "outside-store"))
        self.run_green("--tree", "HEAD", repo=wt)
        for argv in (["verify", "--tree", "HEAD"], ["verify", "--merged-with", "main"], ["verify"]):
            r = self.gate(*argv, repo=wt)
            self.assertEqual(r.code, 1, (argv, r))
            self.assertHas(r, "build environment mismatch")

    def test_a_parent_config_only_the_caller_reads_is_not_verified(self):
        # (A) The caller's worktree sits under a directory whose .cargo config
        # the gate worktree never reads (it lives under the main checkout).
        side = os.path.join(self.tmp, "side")
        self.write(".cargo/config.toml", "[build]\nrustflags = ['--cfg', 'gate_probe']\n", repo=side)
        wt = os.path.join(side, "wt")
        sh_git(self.repo, "worktree", "add", "-q", "-b", "card/side", wt)
        self.run_green("--tree", "HEAD", repo=wt)  # materialised under main: no parent config
        for argv in (["verify", "--tree", "HEAD"], ["verify", "--merged-with", "main"]):
            r = self.gate(*argv, repo=wt)
            self.assertEqual(r.code, 1, (argv, r))
            self.assertHas(r, "build environment mismatch")
            self.assertHas(r, os.path.realpath(os.path.join(side, ".cargo", "config.toml")))

    def test_a_reviewer_worktree_under_main_verifies_the_cards_merge(self):
        # The real reviewer path: the card worktree gates its merge; a second
        # worktree under the main checkout, on the card's head, verifies it.
        wt = self.worktree_with_tracked_config()
        self.write("src/lib.rs", "// the card\n", repo=wt)
        self.commit("card", repo=wt)
        self.run_green("--merged-with", "main", repo=wt)
        rv = os.path.join(self.repo, ".claude", "worktrees", "reviewer")
        sh_git(self.repo, "worktree", "add", "-q", "--detach", rv, "card/w")
        self.world.calls.clear()
        r = self.gate("verify", "--merged-with", "main", repo=rv)
        self.assertEqual(r.code, 0, r)
        self.assertEqual(self.world.cargo_steps(), [])

    def test_an_ignored_config_on_the_callers_disk_counts(self):
        # cargo reads `.cargo/config` from the disk even when git ignores it,
        # so the in-place environment is read from the disk, not the tree;
        # for a named tree, a different own config on the disk is refused.
        self.write(".gitignore", "target/\n.gate-records/\n.cargo/config\n")
        self.commit("ignore a local cargo config")
        self.run_green()
        self.write(".cargo/config", "[build]\nrustflags = ['-Dwarnings']\n")
        self.assertEqual(sh_git(self.repo, "status", "--porcelain"), "")  # not dirt
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "build environment mismatch")
        r = self.gate("verify", "--tree", "HEAD")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "own cargo config")
        self.assertHas(r, "differs from the tree's")

    def test_an_own_disk_config_cannot_line_up_with_a_parent_in_the_record(self):
        # Tester r5 S3: the disk's own-slot config has the same bytes as a
        # config the gate worktree read as a PARENT (one planted in the
        # store). Appending it would line the lists up; it is refused.
        wt = self.worktree_with_tracked_config()
        self.write(".gitignore", "target/\n.gate-records/\n.claude/\n.cargo/config\n", repo=wt)
        self.commit("ignore a local cargo config", repo=wt)
        planted = "[build]\nincremental = false\n"
        self.write(".cargo/config.toml", planted, repo=self.store())
        self.run_green("--merged-with", "main", repo=wt)
        self.write(".cargo/config", planted, repo=wt)
        self.assertEqual(sh_git(wt, "status", "--porcelain"), "")
        for argv in (["verify", "--merged-with", "main"], ["verify", "--tree", "HEAD"]):
            r = self.gate(*argv, repo=wt)
            self.assertEqual(r.code, 1, (argv, r))
            self.assertHas(r, "differs from the tree's")

    def test_an_own_disk_config_with_the_trees_bytes_is_the_same_slot(self):
        # cargo reads `config` before `config.toml`; the same bytes are the same
        # settings, so a named-tree verify stays GREEN.
        wt = self.worktree_with_tracked_config()
        self.write(".gitignore", "target/\n.gate-records/\n.claude/\n.cargo/config\n", repo=wt)
        self.commit("ignore a local cargo config", repo=wt)
        self.run_green("--merged-with", "main", repo=wt)
        with open(os.path.join(wt, ".cargo", "config.toml")) as f:
            tracked = f.read()
        self.write(".cargo/config", tracked, repo=wt)
        r = self.gate("verify", "--merged-with", "main", repo=wt)
        self.assertEqual(r.code, 0, r)

    def test_a_config_reached_through_a_symlink_counts_each_time(self):
        # Tester r5 S1: a parent's .cargo/config.toml is a symlink to a
        # grandparent's. cargo reads it in both places; the gate worktree
        # (under .gate-records) reaches it once. RED in every form.
        self.write(".gitignore", "target/\n.gate-records/\n.claude/\n")
        self.commit("ignore .claude")
        self.write(".cargo/config.toml", "[build]\nrustflags = ['--diagnostic-width=80']\n", repo=self.tmp)
        os.makedirs(os.path.join(self.repo, ".claude", ".cargo"))
        os.symlink(os.path.join(self.tmp, ".cargo", "config.toml"),
                   os.path.join(self.repo, ".claude", ".cargo", "config.toml"))
        wt = os.path.join(self.repo, ".claude", "worktrees", "card")
        sh_git(self.repo, "worktree", "add", "-q", "-b", "card/s1", wt)
        self.run_green("--merged-with", "main", repo=wt)
        _, detail = gate.build_env(wt)
        shas = [c["sha256"] for c in detail["configs"]]
        self.assertEqual(len(shas), len(set(shas)) + 1)  # the same file, read twice
        for argv in (["verify", "--merged-with", "main"], ["verify", "--tree", "HEAD"], ["verify"]):
            r = self.gate(*argv, repo=wt)
            self.assertEqual(r.code, 1, (argv, r))
            self.assertHas(r, "build environment mismatch")

    def test_a_symlinked_checkout_path_is_walked_where_it_really_is(self):
        # Tester r5 S2: the card is physically elsewhere, under a probe
        # config, and addressed through a symlink inside the main checkout.
        self.write(".gitignore", "target/\n.gate-records/\n.claude/\n")
        self.commit("ignore .claude")
        elsewhere = os.path.join(self.tmp, "elsewhere")
        self.write(".cargo/config.toml", "[build]\nrustflags = ['--cfg', 'gate_probe']\n", repo=elsewhere)
        physical = os.path.join(elsewhere, "card")
        sh_git(self.repo, "worktree", "add", "-q", "-b", "card/s2", physical)
        link = os.path.join(self.repo, ".claude", "worktrees", "card")
        os.makedirs(os.path.dirname(link))
        os.symlink(physical, link)
        self.run_green("--merged-with", "main", repo=link)
        for argv in (["verify", "--merged-with", "main"], ["verify", "--tree", "HEAD"], ["verify"]):
            r = self.gate(*argv, repo=link)
            self.assertEqual(r.code, 1, (argv, r))
            self.assertHas(r, os.path.realpath(os.path.join(elsewhere, ".cargo", "config.toml")))

    def test_a_cargo_home_that_is_an_ancestors_cargo_dir_is_read_once(self):
        where = os.path.join(self.tmp, "x", "y")
        self.write(".cargo/config.toml", "[build]\njobs = 1\n", repo=os.path.join(self.tmp, "x"))
        os.makedirs(where)
        env = {"CARGO_HOME": os.path.join(self.tmp, "x", ".cargo")}
        _, detail = gate.build_env(where, env)
        self.assertEqual(len(detail["configs"]), 1)

    def bi_world(self):
        base = sh_git(self.repo, "rev-parse", "HEAD")
        sh_git(self.repo, "update-ref", "refs/remotes/origin/main", base)
        self.write("src/lib.rs", "// the card\n")
        self.commit("card")

    def test_a_byte_identity_result_from_another_environment_is_neither_reused_nor_verified(self):
        self.bi_world()
        self.assertEqual(self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1").code, 0)
        self.setenv("RUSTFLAGS", "-C debuginfo=0")
        self.assertEqual(self.gate("run", "--budget", "0").code, 0)  # steps re-run, no byte-identity
        r = self.gate("verify", "--require", "byte-identity")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "not green")
        self.world.calls.clear()
        self.assertEqual(self.gate("run", "--budget", "0", "--byte-identity", "--seeds", "1").code, 0)
        self.assertTrue([c for c in self.world.streamed() if os.path.basename(c[0]) == "arenasim"])

    def test_a_profile_variable_changes_the_key(self):
        self.run_green()
        self.setenv("CARGO_PROFILE_RELEASE_LTO", "true")
        r = self.gate("verify")
        self.assertEqual(r.code, 1, r)
        self.assertHas(r, "CARGO_PROFILE_RELEASE_LTO")


class RealRunner(ScriptTestCase):
    """The one real `Runner`, on local processes only (`sh`, `sleep`): its
    kill on a budget cut, its pidfile, and the signal path that ends the
    children with gate.py. Still offline: nothing here reaches a network."""

    def setUp(self):
        gate.subprocess = subprocess  # this class alone runs real processes
        self.addCleanup(install_no_subprocess, gate)
        self.tmp = self.temp_dir("gate-runner-")

    def test_a_cut_kills_the_whole_process_group(self):
        marker = os.path.join(self.tmp, "grandchild.pid")
        cmd = ["/bin/sh", "-c", "sleep 60 & echo $! > %s; echo started; wait" % marker]
        res = gate.Runner().stream(cmd, self.tmp, os.path.join(self.tmp, "log"), timeout=1.0)
        self.assertTrue(res.timed_out)
        # Returned at the cut, not when the grandchild's 60 s ran out.
        self.assertLess(res.duration, 15)
        with open(marker) as f:
            grandchild = int(f.read())
        import time as _time
        for _ in range(50):
            try:
                os.kill(grandchild, 0)
            except OSError:
                break
            _time.sleep(0.1)
        else:
            self.fail("the grandchild sleep outlived the cut")
        self.assertIn("started", [ln for _, ln in res.lines])

    def test_a_runner_holds_its_child_table_from_construction(self):
        # Made lazily, two threads streaming at once each made their own and
        # one child vanished from the pidfile.
        r = gate.Runner()
        self.assertEqual(r.__dict__.get("_children"), {})
        self.assertIsNotNone(r.__dict__.get("_children_lock"))
        lock = r._children_lock
        r.pidfile = os.path.join(self.tmp, "child")
        r._note_child(41, "Mon")
        r._note_child(42, "Tue")
        self.assertIs(r._children_lock, lock)
        with open(r.pidfile) as f:
            self.assertEqual(f.read(), "41\tMon\n42\tTue\n")

    def test_a_cut_returns_only_once_the_whole_group_is_gone(self):
        # cargo dies on SIGTERM at once; a rustc under it may not. What the cut
        # left is read as abandoned only once nothing of the group can write.
        marker = os.path.join(self.tmp, "member.pid")
        cmd = ["/bin/sh", "-c",
               "(trap '' TERM; while :; do sleep 0.1; done) & echo $! > %s; echo started; "
               "trap 'exit 0' TERM; while :; do sleep 0.1; done" % marker]
        res = gate.Runner().stream(cmd, self.tmp, os.path.join(self.tmp, "log"), timeout=1.0)
        self.assertTrue(res.timed_out)
        with open(marker) as f:
            member = int(f.read())
        self.addCleanup(lambda: _killpg_quietly(member) or _kill_quietly(member))
        with self.assertRaises(OSError):
            os.kill(member, 0)

    def test_the_pidfile_names_the_running_group_and_is_removed_after(self):
        pidfile = os.path.join(self.tmp, "child")
        r = gate.Runner()
        r.pidfile = pidfile
        # The file is written just after the child starts (its pid is not
        # known before), so the child waits for it rather than racing it.
        res = r.stream(["/bin/sh", "-c", "%s; cat %s; echo; echo $$" % (wait_for_lines(pidfile, 1), pidfile)],
                       self.tmp, os.path.join(self.tmp, "log"))
        self.assertEqual(res.rc, 0)
        printed = [ln.strip() for _, ln in res.lines if ln.strip()]
        pgid, started = printed[0].split("\t")
        self.assertEqual(pgid, printed[1])  # the file held the child's own group
        self.assertTrue(started)  # and its leader's start time
        self.assertFalse(os.path.exists(pidfile))

    def test_a_running_child_is_tracked_while_it_runs(self):
        seen = []
        r = gate.Runner()
        r.pidfile = os.path.join(self.tmp, "child")
        release = os.path.join(self.tmp, "release")
        import threading
        # The child runs until the test has looked: no timing to race.
        t = threading.Thread(target=lambda: seen.append(
            r.stream(["/bin/sh", "-c", "%s; echo done" % wait_for_lines(release, 1)], self.tmp,
                     os.path.join(self.tmp, "log"))))
        t.start()
        deadline = time.monotonic() + 30
        while not os.path.exists(r.pidfile) and time.monotonic() < deadline:
            time.sleep(0.02)
        with open(r.pidfile) as f:
            pgid = int(f.read().split("\t")[0])
        live = set(gate._LIVE_GROUPS)
        with open(release, "w") as f:
            f.write("go\n")
        t.join(60)
        self.assertIn(pgid, live)
        self.assertNotIn(pgid, gate._LIVE_GROUPS)
        self.assertEqual(seen[0].rc, 0)

    def test_sigterm_to_a_running_gate_ends_its_cargo(self):
        # A real gate.py, its cargo a fake that sleeps: SIGTERM gate.py, and
        # cargo's process group must be gone with it.
        repo = os.path.join(self.tmp, "repo")
        os.makedirs(repo)
        git_env(self.tmp)
        sh_git(repo, "init", "-q", "-b", "main")
        with open(os.path.join(repo, ".gitignore"), "w") as f:
            f.write("target/\n.gate-records/\n")
        with open(os.path.join(repo, "Cargo.lock"), "w") as f:
            f.write("# lock\n")
        sh_git(repo, "add", "-A")
        sh_git(repo, "commit", "-q", "-m", "init")
        fakebin = os.path.join(self.tmp, "fakebin")
        os.makedirs(fakebin)
        meta = json.dumps({"workspace_root": repo, "target_directory": os.path.join(repo, "target"),
                           "packages": [{"targets": [{"name": "t", "kind": ["test"],
                                                       "src_path": os.path.join(repo, "tests/t.rs")}]}]})
        with open(os.path.join(fakebin, "cargo"), "w") as f:
            f.write("#!/bin/sh\nif [ \"$1\" = metadata ]; then echo '%s'; exit 0; fi\n"
                    "exec /bin/sleep 60\n" % meta)
        with open(os.path.join(fakebin, "rustc"), "w") as f:
            f.write("#!/bin/sh\necho 'rustc 0.0.0 (fake)'\n")
        for n in ("cargo", "rustc"):
            os.chmod(os.path.join(fakebin, n), 0o755)
        env = dict(GIT_ENV, PATH=fakebin + os.pathsep + os.environ.get("PATH", ""))
        env.pop("GATE_RECORDS_DIR", None)
        gp = subprocess.Popen([sys.executable, gate.__file__, "-C", repo, "run", "--budget", "0"],
                              env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              start_new_session=True)
        self.addCleanup(lambda: gp.poll() is None and os.killpg(gp.pid, signal.SIGKILL))
        locks = os.path.join(repo, ".gate-records", "locks")
        deadline = time.monotonic() + 20
        pidfiles = []
        while time.monotonic() < deadline and not pidfiles:
            if os.path.isdir(locks):
                pidfiles = [n for n in os.listdir(locks) if n.endswith(".child")]
            time.sleep(0.05)
        self.assertTrue(pidfiles, "gate.py never started its cargo")
        with open(os.path.join(locks, pidfiles[0])) as f:
            pgid = int(f.read().split("\t")[0])
        self.addCleanup(lambda: _killpg_quietly(pgid))
        os.kill(gp.pid, signal.SIGTERM)
        self.assertEqual(gp.wait(timeout=20), 143)
        deadline = time.monotonic() + 5
        alive = True
        while alive and time.monotonic() < deadline:
            try:
                os.killpg(pgid, 0)
                time.sleep(0.05)
            except OSError:
                alive = False
        self.assertFalse(alive, "cargo's process group outlived a SIGTERM to gate.py")

    def test_concurrent_children_are_all_listed_in_the_pidfile(self):
        # Byte-identity streams its logs from a thread pool: every live child
        # must be in the pidfile at once, and the writes must not collide.
        import concurrent.futures
        r = gate.Runner()
        r.pidfile = os.path.join(self.tmp, "child")
        # Each waits until all four are listed, or until one has seen them
        # (a line goes when its child exits, so later ones may never see 4).
        seen = os.path.join(self.tmp, "seen")
        cmd = ["/bin/sh", "-c", "%s; cat %s; touch %s"
               % (wait_for_lines(r.pidfile, 4, unless=seen), r.pidfile, seen)]
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            outs = list(pool.map(lambda i: r.stream(cmd, self.tmp, os.path.join(self.tmp, "log%d" % i)),
                                 range(4)))
        self.assertEqual([o.rc for o in outs], [0, 0, 0, 0])
        listed = max(len([ln for _, ln in o.lines if "\t" in ln]) for o in outs)
        self.assertEqual(listed, 4)  # all four groups were in the file together
        self.assertFalse(os.path.exists(r.pidfile))

    def test_a_signal_to_gate_ends_its_children(self):
        child = subprocess.Popen(["/bin/sleep", "60"], start_new_session=True)
        self.addCleanup(lambda: child.poll() is None and child.kill())
        gate._LIVE_GROUPS.add(child.pid)
        self.addCleanup(gate._LIVE_GROUPS.discard, child.pid)
        with self.assertRaises(SystemExit) as cm:
            gate._end_children(15, None)
        self.assertEqual(cm.exception.code, 143)
        self.assertEqual(child.wait(timeout=10), -9)


if __name__ == "__main__":
    unittest.main()
