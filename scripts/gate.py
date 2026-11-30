#!/usr/bin/env python3
"""Run the mechanical gates once per tree, and record the result.

The same commands on the same tree give the same answer, so a reviewer gains
nothing by re-running them. This tool runs them once, records the outcome
under the tree's hash, and lets anyone after that check the record instead:

    scripts/gate.py run                   # the gates, resumable
    scripts/gate.py run --byte-identity   # ... plus a headless byte-identity check
    scripts/gate.py run --merged-with origin/main  # gate the merge without checking it out
    scripts/gate.py verify [--require byte-identity]
    scripts/gate.py show [TREE] [--step test:registration_audit]

**The record is keyed by the TREE** (`git rev-parse HEAD^{tree}`), never the
commit: a merge, a rebase or an empty commit whose tree equals one already
gated reuses its record. It names each step's command, status, duration,
summary and full log; the toolchain (`rustc -V`) and the `Cargo.lock` hash each
step ran under; for byte-identity, the base SHA and the counts that make the
result non-vacuous; and when it was written. A record is never written from a
dirty working tree, and a step whose tree changed under it is discarded.

**Where records live.** `<main checkout>/.gate-records/<tree>.json`
(gitignored), found from any worktree by reading git's own files, as the
Dispatch board finds its database. `GATE_RECORDS_DIR` overrides it. Full
command output goes to `<store>/logs/<tree>/`; the terminal gets one line per
step, and a failure prints only its failing test names and a capped tail.

**The steps**, in order: `cargo fmt --check`; `cargo build --release
--locked`; `cargo clippy --all-targets -- -D warnings` (the two Lint commands,
exactly as `.github/workflows/lint.yaml` runs them); `cargo test --no-run`
(every test target compiled once); then the whole default `cargo test`, split
by target: the lib and bin unit tests, the doc tests, and every integration
target, in chunks sized from the durations earlier records measured. A target
passes only on positive evidence -- its own `test result: ok.`, or cargo
exiting 0 -- so one cargo was inside when it died is a fail, never a pass.

**A tree nobody has checked out** (`run --tree <hash>`, or `run
--merged-with <ref>` for the merge of HEAD with a ref) is materialised on an
unreferenced commit in ONE cached detached worktree under the store, with its
own `CARGO_TARGET_DIR`, never in the caller's tree. It is kept between runs so
cargo builds there incrementally, and is cleaned of everything but `target/`
before each one.

**Resumable.** A step already green for this tree, under this toolchain,
lock and build environment (`build_env`: the build-affecting variables and
every cargo config file cargo would read), is skipped unless `--force`. A run stops before a step it expects to
overrun its time budget (`--budget`, 540 s by default so one call fits a
600 s tool limit), kills one that does, and exits 3: run it again and it
carries on. Integration targets are recorded one by one, so a cut chunk keeps
the targets it finished. A cut returns only once cargo's whole process group
is gone, and then drops the incremental cache of every crate holding an
unfinished rustc session no rustc owns, which rustc's in-place ThinLTO keys
may have poisoned (`drop_abandoned_sessions`); the same check runs before
every run. A `cargo test` whose LINK fails, before any test binary runs, on
undefined Rust symbols met a poison already published: the workspace's dev
profile is cleaned and the step run again. One clean per tree and target
directory, remembered in the record across calls (`--force` does not re-arm
it); a stale link after it is RED.

**Byte-identity** (`--byte-identity`) builds the base (`--base`; by default
the `--merged-with` ref itself, else the merge-base of HEAD and `origin/main`;
recorded explicitly) in a cached
detached worktree under the store, never in the caller's tree, and caches its
binary by SHA with the base's `assets/` beside it. It runs the same batch
JSONL on both binaries and diffs the CSVs, then diffs `--logs N` full
`--headless` logs and traces. It reports what makes the claim non-vacuous
(decisive matches, distinct durations, deaths, crit lines, and any
`--count NAME=REGEX`), and fails when one of them is zero: CLAUDE.md, *What a
byte-identity result proves*. The default preset fields every class on three
maps under both AI profiles; `--batch FILE` adds a card's own configs, each
with a `random_seed`.

Exit status: 0 green; 1 red (a gate failed, or verify found no green
record); 2 refused (a dirty tree, bad arguments); 3 incomplete (run again).
"""

from __future__ import annotations

import argparse
import concurrent.futures
import csv
import fcntl
import hashlib
import json
import os
import queue
import re
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone

SCHEMA = 1

# The clock and the sleep every budget and lock wait reads. Module-level so a
# fixture can drive them with a fake clock instead of real seconds.
_clock = time.monotonic
_sleep = time.sleep
LOCK_POLL_SECS = 1.0
SCRIPT_REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

EXIT_GREEN = 0
EXIT_RED = 1
EXIT_REFUSED = 2
EXIT_INCOMPLETE = 3

DEFAULT_BUDGET = 540.0
CHUNK_SECS = 200.0  # what one integration chunk aims to take
CHUNK_MAX_TARGETS = 60
DEFAULT_TARGET_SECS = 3.0  # a target no record has timed yet
TAIL_LINES = 15
NAMES_CAP = 10
DIFFS_CAP = 8
BASE_BINS_KEPT = 4

# The fixed steps. Integration targets follow test:doc, one `test:<name>`
# record entry each.
FIXED_STEPS = [
    ("fmt", ["cargo", "fmt", "--check"]),
    ("build", ["cargo", "build", "--release", "--locked"]),
    ("clippy", ["cargo", "clippy", "--all-targets", "--", "-D", "warnings"]),
    ("test-build", ["cargo", "test", "--locked", "--no-run"]),
    ("test:lib+bins", ["cargo", "test", "--locked", "--no-fail-fast", "--lib", "--bins"]),
    ("test:doc", ["cargo", "test", "--locked", "--doc"]),
]
# test-build only compiles for the chunks after it; a tree is green on the rest.
REQUIRED_FIXED = ["fmt", "build", "clippy", "test:lib+bins", "test:doc"]

# What the default byte-identity preset fields: every class, on each map,
# under each profile.
PRESET_MAPS = ["BasicArena", "TwinPillars", "PillaredArena"]
PRESET_PROFILES = ["Legacy", "TeamPlan"]
PRESET_COMPS = [
    (["Warrior", "Priest"], ["Mage", "Rogue"]),
    (["Warlock", "Paladin"], ["Hunter", "Shaman"]),
    (["Druid", "Rogue"], ["Warrior", "Mage"]),
    (["Warrior", "Mage", "Priest"], ["Rogue", "Warlock", "Druid"]),
]
PRESET_SEED_BASE = 9001
PRESET_CLASSES = sorted({c for a, b in PRESET_COMPS for c in a + b})

# The log lines byte-identity counts by default (the match report's own words).
DEATH_RE = re.compile(r"\[DEATH\]")
CRIT_RE = re.compile(r"\bCRIT(?:S|ICALLY)\b")

RUNNING_RE = re.compile(r"^\s*Running (\S+)")
RERUN_RE = re.compile(r"to rerun pass `--test ([^`]+)`")
FAILED_TEST_RE = re.compile(r"^test (\S+) \.\.\. FAILED")
RESULT_OK_RE = re.compile(r"^test result: ok\.")
RESULT_FAILED_RE = re.compile(r"^test result: FAILED\.")
COMPILE_ERROR_RE = re.compile(r"^error(\[E\d+\])?:")
# CSI sequences (colours) and charset designators (rustfmt's sgr0 ends ESC ( B).
ANSI_RE = re.compile(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|[()][0-9A-Za-z])")


def clean(line):
    """A line without terminal colour codes (rustfmt colours its diff)."""
    return ANSI_RE.sub("", line)


# ---------------------------------------------------------------------------
# running commands (injected: the fixture suite replaces it)
# ---------------------------------------------------------------------------


class Outcome:
    """What one streamed command did."""

    def __init__(self, rc, timed_out, lines, duration):
        self.rc = rc
        self.timed_out = timed_out
        self.lines = lines  # [(seconds since start, line)]
        self.duration = duration
        # Why a link that met a stale incremental cache stayed failed
        # (`stream_cargo`), as the step's summary; "" for any other outcome.
        self.stale = ""

    @property
    def ok(self):
        return self.rc == 0 and not self.timed_out


# Process groups of the children running now, so a signal that ends gate.py
# ends them too (they run in their own session, so the caller's kill of
# gate.py's group would not reach them).
_LIVE_GROUPS = set()


def _end_children(signum, frame):
    for pgid in list(_LIVE_GROUPS):
        try:
            os.killpg(pgid, signal.SIGKILL)
        except OSError:
            pass
    raise SystemExit(128 + signum)


class Runner:
    """Every process the tool starts goes through here."""

    # When set, the process group of the streamed child is written here while
    # it runs, so a later run can reap it if gate.py was SIGKILLed.
    pidfile = None

    def __init__(self):
        # Made here, never on first use: byte-identity streams from several
        # threads at once, and two threads making the table each made their
        # own, so a child went missing from the pidfile.
        self._children = {}
        self._children_lock = threading.Lock()

    def capture(self, cmd, cwd, env=None):
        """Run to completion; return (rc, stdout, stderr) as text."""
        try:
            p = subprocess.run(
                cmd, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE
            )
        except OSError as exc:
            return 127, "", str(exc)
        return (
            p.returncode,
            p.stdout.decode("utf-8", "replace"),
            p.stderr.decode("utf-8", "replace"),
        )

    def stream(self, cmd, cwd, log_path, timeout=None, env=None):
        """Run with stdout+stderr appended to `log_path`, line-timed.

        On `timeout` the whole process group is killed (cargo and the test
        binaries under it), and the outcome says so.
        """
        start = time.monotonic()
        lines = []
        with open(log_path, "a", encoding="utf-8", errors="replace") as log:
            override = ""
            if env and env.get("CARGO_TARGET_DIR") != os.environ.get("CARGO_TARGET_DIR"):
                override = "CARGO_TARGET_DIR=%s " % shlex.quote(env.get("CARGO_TARGET_DIR", ""))
            log.write("$ (cd %s && %s%s)\n" % (cwd, override, " ".join(shlex.quote(c) for c in cmd)))
            log.flush()
            try:
                proc = subprocess.Popen(
                    cmd,
                    cwd=cwd,
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    start_new_session=True,
                )
            except OSError as exc:
                log.write("could not start: %s\n" % exc)
                return Outcome(127, False, [(0.0, str(exc))], 0.0)
            _LIVE_GROUPS.add(proc.pid)
            if self.pidfile:
                # The group AND its leader's start time: a later run reaps
                # only that exact process, never one that reused the pid.
                self._note_child(proc.pid, process_start(self, proc.pid))
            try:
                return self._pump(proc, log, start, lines, timeout)
            finally:
                _LIVE_GROUPS.discard(proc.pid)
                if self.pidfile:
                    self._note_child(proc.pid, None)

    def _note_child(self, pgid, started):
        """Add (`started`) or drop (None) one child in the pidfile.

        Byte-identity runs several children at once from threads, so the
        file lists every live one, one `pgid<TAB>start` line each, rewritten
        whole under a lock.
        """
        with self._children_lock:
            if started is None:
                self._children.pop(pgid, None)
            else:
                self._children[pgid] = started
            if not self._children:
                if os.path.exists(self.pidfile):
                    os.remove(self.pidfile)
                return
            tmp = "%s.tmp.%d" % (self.pidfile, os.getpid())
            with open(tmp, "w") as pf:
                for g, st in sorted(self._children.items()):
                    pf.write("%d\t%s\n" % (g, st))
            os.replace(tmp, self.pidfile)

    def _pump(self, proc, log, start, lines, timeout):
        q = queue.Queue()

        def pump():
            for raw in iter(proc.stdout.readline, b""):
                q.put(raw)
            q.put(None)

        reader = threading.Thread(target=pump, daemon=True)
        reader.start()
        deadline = None if timeout is None else start + timeout
        timed_out = False
        while True:
            wait = 1.0 if deadline is None else max(0.05, min(1.0, deadline - time.monotonic()))
            try:
                item = q.get(timeout=wait)
            except queue.Empty:
                if deadline is not None and time.monotonic() >= deadline:
                    timed_out = True
                    break
                continue
            if item is None:
                break
            line = item.decode("utf-8", "replace").rstrip("\n")
            lines.append((time.monotonic() - start, line))
            log.write(line + "\n")
        if timed_out:
            for sig in (signal.SIGTERM, signal.SIGKILL):
                try:
                    os.killpg(proc.pid, sig)
                except OSError:
                    break
                try:
                    proc.wait(timeout=10)
                    break
                except subprocess.TimeoutExpired:
                    continue
            # cargo is gone; its rustc may not be yet. Return only once the
            # whole group is, so what the cut left can be read as abandoned.
            group_gone(proc.pid)
            log.write("[gate] killed after %.0fs (time budget)\n" % (timeout or 0))
        rc = proc.wait()
        reader.join(timeout=5)
        return Outcome(rc, timed_out, lines, time.monotonic() - start)


def group_gone(pgid, wait=10.0):
    """Wait until process group `pgid` has no member, SIGKILLing what lingers.

    Returns whether it emptied within `wait` seconds.
    """
    deadline = time.monotonic() + wait
    while True:
        try:
            os.killpg(pgid, 0)
        except OSError:
            return True
        if time.monotonic() >= deadline:
            return False
        try:
            os.killpg(pgid, signal.SIGKILL)
        except OSError:
            return True
        time.sleep(0.05)


class GateError(Exception):
    """A refusal: printed as one line, exit 2."""


# ---------------------------------------------------------------------------
# git and the store
# ---------------------------------------------------------------------------


class Repo:
    def __init__(self, path, runner, env=None):
        self.path = os.path.abspath(path)
        self.runner = runner
        self.env = env  # what cargo runs under here (None: the caller's)

    def git(self, *args, check=True):
        rc, out, err = self.runner.capture(["git", "-C", self.path] + list(args), cwd=self.path)
        if check and rc != 0:
            raise GateError("git %s failed: %s" % (" ".join(args), (err or out).strip()))
        return out.strip() if rc == 0 else None

    def tree_of(self, rev="HEAD"):
        return self.git("rev-parse", "--verify", "%s^{tree}" % rev)

    def commit_of(self, rev):
        return self.git("rev-parse", "--verify", "%s^{commit}" % rev)

    def dirty_lines(self):
        # Untracked files count: a new tests/*.rs is compiled whether or not
        # git knows it. Ignored files (target/, match_logs/) do not.
        rc, out, err = self.runner.capture(
            ["git", "-C", self.path, "status", "--porcelain", "--untracked-files=normal"],
            cwd=self.path,
        )
        if rc != 0:
            raise GateError("git status failed: %s" % err.strip())
        return [ln for ln in out.splitlines() if ln.strip()]

    def state(self):
        """(HEAD commit, dirty lines) in ONE git call: the per-step check.

        HEAD's commit fixes its tree, so an unmoved HEAD on a clean tree is an
        unchanged tree.
        """
        rc, out, err = self.runner.capture(
            ["git", "-C", self.path, "status", "--porcelain=v2", "--branch",
             "--untracked-files=normal"],
            cwd=self.path,
        )
        if rc != 0:
            raise GateError("git status failed: %s" % err.strip())
        oid, dirty = None, []
        for ln in out.splitlines():
            if ln.startswith("# branch.oid "):
                oid = ln.split()[2]
            elif ln.strip() and not ln.startswith("#"):
                dirty.append(ln)
        return oid, dirty

    def branch(self):
        rc, out, _ = self.runner.capture(
            ["git", "-C", self.path, "symbolic-ref", "-q", "--short", "HEAD"], cwd=self.path
        )
        return out.strip() if rc == 0 and out.strip() else "detached"

    def blob_sha256(self, tree, path):
        rc, out, _ = self.runner.capture(
            ["git", "-C", self.path, "cat-file", "blob", "%s:%s" % (tree, path)], cwd=self.path
        )
        if rc != 0:
            return None
        return hashlib.sha256(out.encode("utf-8")).hexdigest()


def main_checkout(repo_path):
    """The main checkout's root from any worktree of it (git's own files)."""
    dot_git = os.path.join(repo_path, ".git")
    if not os.path.exists(dot_git) or os.path.isdir(dot_git):
        return repo_path
    with open(dot_git, encoding="utf-8") as f:
        m = re.search(r"^gitdir:\s*(.+)$", f.read(), re.M)
    if not m:
        return repo_path
    gitdir = os.path.normpath(os.path.join(repo_path, m.group(1).strip()))
    commondir = os.path.join(gitdir, "commondir")
    if os.path.exists(commondir):
        with open(commondir, encoding="utf-8") as f:
            common = os.path.normpath(os.path.join(gitdir, f.read().strip()))
    else:
        common = os.path.normpath(os.path.join(gitdir, "..", ".."))
    return os.path.dirname(common)


def store_dir(repo_path):
    env = os.environ.get("GATE_RECORDS_DIR")
    if env:
        return os.path.abspath(env)
    return os.path.join(main_checkout(repo_path), ".gate-records")


def ensure_store_ignored(runner, store_path):
    """Refuse a store inside a work tree that does not ignore it: its files
    would make that checkout dirty, and a run there would refuse itself."""
    probe = os.path.dirname(store_path)
    while probe and not os.path.isdir(probe):
        probe = os.path.dirname(probe)
    rc, top, _ = runner.capture(["git", "-C", probe, "rev-parse", "--show-toplevel"], cwd=probe)
    if rc != 0:
        return  # not inside a work tree
    top = top.strip()
    rc, _, _ = runner.capture(
        ["git", "-C", top, "check-ignore", "-q", os.path.join(store_path, "probe.json")], cwd=top)
    if rc != 0:
        raise GateError(
            "the record store %s is inside %s, which does not ignore it; add `.gate-records/` "
            "to its .gitignore (main has it once AS-516 merges) or set GATE_RECORDS_DIR"
            % (store_path, top))


def process_start(runner, pid):
    """A process's start time (`ps -o lstart`), or "" when it is gone."""
    rc, out, _ = runner.capture(["ps", "-o", "lstart=", "-p", str(pid)], cwd="/")
    return out.strip() if rc == 0 else ""


def reap_orphan(runner, pidfile, out):
    """Kill the children a SIGKILLed gate.py left running.

    `pidfile` holds one `pgid<TAB>start` line per child that was live. Called
    only while holding the lock that pidfile belongs to, so no live run owns
    those groups; and a group is killed only when a process with that id AND
    that start time is still there, so a pid reused since is never touched.
    """
    if not os.path.exists(pidfile):
        return
    try:
        with open(pidfile) as f:
            text = f.read()
    except OSError:
        text = ""
    os.remove(pidfile)
    for line in text.splitlines():
        pgid_s, _, started = line.partition("\t")
        try:
            pgid = int(pgid_s)
        except ValueError:
            continue
        if pgid <= 1 or not started:
            continue
        if process_start(runner, pgid) != started:
            continue  # gone, or the id now belongs to another process
        try:
            os.killpg(pgid, signal.SIGKILL)
            out("note  killed the process group %d an earlier, killed run left behind" % pgid)
        except OSError:
            pass


def now_iso():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def file_sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


class Store:
    def __init__(self, path, create=True):
        """`create=False` (verify, show) reads only: it never makes the store."""
        self.path = path
        if create:
            os.makedirs(os.path.join(path, "locks"), exist_ok=True)

    def names(self):
        return os.listdir(self.path) if os.path.isdir(self.path) else []

    def record_path(self, tree):
        return os.path.join(self.path, "%s.json" % tree)

    def log_dir(self, tree):
        d = os.path.join(self.path, "logs", tree)
        os.makedirs(d, exist_ok=True)
        return d

    def load(self, tree):
        p = self.record_path(tree)
        if not os.path.exists(p):
            return None
        with open(p, encoding="utf-8") as f:
            return json.load(f)

    def update(self, tree, mutate):
        """Read-modify-write the record under a per-tree lock, atomically.

        Re-reading under the lock means two runs on one tree merge their
        steps rather than the later one clobbering the earlier.
        """
        lock = os.path.join(self.path, "locks", "%s.lock" % tree)
        with open(lock, "a") as lf:
            fcntl.flock(lf, fcntl.LOCK_EX)
            try:
                rec = self.load(tree) or new_record(tree)
                mutate(rec)
                rec["updated"] = now_iso()
                tmp = self.record_path(tree) + ".tmp.%d" % os.getpid()
                with open(tmp, "w", encoding="utf-8") as f:
                    json.dump(rec, f, indent=1, sort_keys=True)
                    f.write("\n")
                os.replace(tmp, self.record_path(tree))
                return rec
            finally:
                fcntl.flock(lf, fcntl.LOCK_UN)

    def all_records(self):
        out = []
        for name in self.names():
            if name.endswith(".json") and len(name) > 10:
                try:
                    with open(os.path.join(self.path, name), encoding="utf-8") as f:
                        out.append(json.load(f))
                except (OSError, ValueError):
                    continue
        return out

    def resolve(self, spec, repo):
        """A full tree hash from a tree or commit hash, a rev, or a record prefix.

        git is asked first, so a pasted COMMIT sha resolves to its tree; a
        40-hex value git does not know is taken as a tree hash as it stands.
        """
        rc, out, _ = repo.runner.capture(
            ["git", "-C", repo.path, "rev-parse", "--verify", "-q", "%s^{tree}" % spec],
            cwd=repo.path,
        )
        if rc == 0 and out.strip():
            return out.strip()
        if re.fullmatch(r"[0-9a-f]{40}", spec or ""):
            return spec
        hits = [n[:-5] for n in self.names() if n.endswith(".json") and n.startswith(spec)]
        if len(hits) == 1:
            return hits[0]
        raise GateError("no unique tree for %r (%d records match)" % (spec, len(hits)))


def new_record(tree):
    return {
        "schema": SCHEMA,
        "tree": tree,
        "commits": [],
        "created": now_iso(),
        "steps": {},
        "test_targets": [],
        "byte_identity": {},
    }


def durations_history(store):
    """step name -> the most recent duration any record measured for it."""
    best = {}
    for rec in store.all_records():
        for name, st in rec.get("steps", {}).items():
            if st.get("status") in ("pass", "fail") and st.get("duration") is not None:
                when = st.get("finished", "")
                if name not in best or when > best[name][0]:
                    best[name] = (when, float(st["duration"]))
    return {k: v[1] for k, v in best.items()}


# ---------------------------------------------------------------------------
# the environment a step ran under
# ---------------------------------------------------------------------------


def toolchain(runner, cwd, env=None):
    rc, out, err = runner.capture(["rustc", "-V"], cwd=cwd, env=env)
    if rc != 0:
        raise GateError("rustc -V failed: %s" % (err or out).strip())
    return out.strip()


def lock_hash(repo_path):
    p = os.path.join(repo_path, "Cargo.lock")
    return file_sha256(p) if os.path.exists(p) else None


# Environment that changes what cargo builds or how clippy reads it. Paths
# only (CARGO_TARGET_DIR, CARGO_BUILD_TARGET_DIR) are not: a materialised run
# sets its own, and the output does not depend on where it is written.
BUILD_ENV_VARS = (
    "RUSTFLAGS", "RUSTDOCFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_ENCODED_RUSTDOCFLAGS",
    "RUSTC", "RUSTDOC", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTC_BOOTSTRAP",
)
BUILD_ENV_PREFIXES = ("CARGO_BUILD_", "CARGO_PROFILE_", "CARGO_TARGET_", "CARGO_UNSTABLE_")
NOT_BUILD_ENV = ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR")


def cargo_config_in(cargo_dir):
    """The one config cargo reads from a `.cargo/` directory, or None:
    `config` when both exist, as cargo does, else `config.toml`."""
    for name in ("config", "config.toml"):
        f = os.path.join(cargo_dir, name)
        if os.path.isfile(f):
            return {"path": os.path.realpath(f), "sha256": file_sha256(f)}
    return None


def build_env(location, env=None, own=None):
    """(fingerprint, detail) of the environment a build sees besides the tree.

    The detail is the build-affecting variables and every cargo config file
    cargo reads for a checkout at `location`: one per `.cargo/` directory --
    `config` when both exist, as cargo does, else `config.toml` -- in the
    checkout, then each parent, then `$CARGO_HOME`. EVERY copy counts, nearest
    first, because cargo concatenates arrays across them: two copies of a
    config are not the environment one copy is.

    `own` stands in for the checkout's own `.cargo/` (a list of {path,
    sha256}), read from the TREE when there is no checkout of it to read.
    Where a checkout sits therefore matters: a worktree under the main
    checkout also reads main's copy, and so does the gate worktree, which
    lives under the main checkout's `.gate-records/` for that reason; the
    main checkout itself reads one.
    """
    env = os.environ if env is None else env
    vars_ = {k: v for k, v in sorted(env.items())
             if (k in BUILD_ENV_VARS or k.startswith(BUILD_ENV_PREFIXES)) and k not in NOT_BUILD_ENV}

    one = cargo_config_in
    # cargo walks from its working directory, which is the PHYSICAL path:
    # a checkout reached through a symlink is walked where it really is.
    location = os.path.realpath(location)
    found = list(own) if own is not None else [c for c in [one(os.path.join(location, ".cargo"))] if c]
    d = location
    while os.path.dirname(d) != d:
        d = os.path.dirname(d)
        # Every `.cargo/` on the walk contributes its file, even one that is
        # a symlink to a file already read: cargo reads it again.
        c = one(os.path.join(d, ".cargo"))
        if c:
            found.append(c)
    # `$CARGO_HOME` is the one cargo does not read twice: skipped when it
    # resolves to a config the walk already read.
    c = one(env.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo"))
    if c and c["path"] not in {f["path"] for f in found}:
        found.append(c)
    detail = {"vars": vars_, "configs": found}
    key = json.dumps({"vars": vars_, "configs": [c["sha256"] for c in found]}, sort_keys=True)
    return hashlib.sha256(key.encode("utf-8")).hexdigest()[:16], detail


def tree_cargo_config(repo, tree):
    """The tree's own `.cargo/` config, as `build_env`'s `own`."""
    for name in ("config", "config.toml"):
        h = repo.blob_sha256(tree, ".cargo/" + name)
        if h:
            return [{"path": "<tree>/.cargo/" + name, "sha256": h}]
    return []


def env_difference(before, now):
    """What differs between two build_env details, in a few words."""
    if before is None:
        return "the record does not say what it was"
    parts = []
    for k in sorted(set(before["vars"]) | set(now["vars"])):
        a, b = before["vars"].get(k), now["vars"].get(k)
        if a != b:
            parts.append("%s %r -> %r" % (k, a, b))
    a = [(c["path"], c["sha256"][:8]) for c in before["configs"]]
    b = [(c["path"], c["sha256"][:8]) for c in now["configs"]]

    if [h for _, h in a] != [h for _, h in b]:
        parts.append("cargo config %s -> %s" % (
            ", ".join(p for p, _ in a) or "none", ", ".join(p for p, _ in b) or "none"))
    return "; ".join(parts) or "no difference"


def step_current(st, tc, lock, envs):
    """Is this recorded step green under the toolchain, lock and build
    environment in force now? `envs` is one fingerprint, or the set a
    verify accepts (the places a run of this tree would build)."""
    envs = {envs} if isinstance(envs, str) else envs
    return (
        st is not None
        and st.get("status") == "pass"
        and st.get("toolchain") == tc
        and st.get("lock") == lock
        and st.get("env") in envs
    )


def cargo_metadata(runner, repo_path, env=None):
    """(target directory, {test target: its source}, [workspace packages])."""
    rc, out, err = runner.capture(
        ["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"],
        cwd=repo_path,
        env=env,
    )
    if rc != 0:
        raise GateError("cargo metadata failed: %s" % (err or out).strip()[-400:])
    meta = json.loads(out)
    root = meta["workspace_root"]
    targets = {}
    for pkg in meta["packages"]:
        for t in pkg["targets"]:
            if t["kind"] != ["test"] or t.get("test") is False or t.get("required-features"):
                continue
            targets[t["name"]] = os.path.relpath(t["src_path"], root)
    packages = sorted(p["name"] for p in meta["packages"] if p.get("name"))
    return meta["target_directory"], targets, packages


# ---------------------------------------------------------------------------
# the incremental cache a cut can poison
# ---------------------------------------------------------------------------
#
# rustc opens an incremental session by hard-linking every file of the last
# finished session into a new `s-*-working` directory, then rewrites
# `thin-lto-past-keys.bin` IN PLACE -- through the link, so into the finished
# session as well. A rustc killed before it finishes (a budget cut, a signal)
# leaves that finished session holding the killed run's ThinLTO keys beside
# its own older objects. The next build starts from it, judges objects
# reusable that the keys no longer describe, and links codegen units of two
# different builds: undefined Rust symbols, or, where every symbol resolves, a
# binary that can carry another tree's code. rustc publishes a session before
# it links, so that build's failure is published too, and every build after it
# reuses the same mixed objects.
#
# The killed session stays on disk, `s-*-working` with its lock free, until the
# next rustc garbage-collects it; while it is there it names the crate whose
# cache may be poisoned. A rustc that stopped on a compile error leaves the
# same thing, harmlessly (it never reached codegen), and is not told apart: the
# drop costs that crate its cache, nothing more. So the whole incremental
# directory of every crate holding an unfinished session no rustc owns is
# dropped right after a cut and before every run (`drop_abandoned_sessions`),
# and a link that meets an already-published poison is healed once per tree
# and target directory (`stale_rust_symbols`, `RunContext.stream_cargo`).

CARGO_LOCK_WAIT_SECS = 10.0
# rustc's own report of a failed link, and what ends it.
LINK_FAILED_RE = re.compile(r"^error: linking with `[^`]+` failed")
LINK_REPORT_END_RE = re.compile(r"^(?:error|warning)(?:\[E\d+\])?: ")
# The line cargo prints as a test binary starts: everything after it is test
# output, which can print anything at all.
TESTS_START_RE = re.compile(r"^\s*(?:Running |Doc-tests )")
# The name the linker reports undefined, the whole line: ld64's and GNU ld's.
UNDEFINED_RE = re.compile(
    r"""^\s+"(?P<a>[^"]+)", referenced from:\s*$|undefined reference to `(?P<b>[^`']+)'\s*$""")
# Names rustc alone defines and references: no source can leave one undefined,
# only objects from two builds. A v0-mangled path, which always holds a crate
# root `Cs<disambiguator>_<len><name>` (ld64 adds an underscore; a `.llvm.<n>`
# promotion may follow); one of rustc's `anon.<hash>.<n>` constants, promoted;
# or a legacy-mangled path, ending in its `17h<hash>E`. A C or other native
# name (`_RC4`, `_RNG_init`), which a missing library or a bad `extern`
# leaves, is none of them.
RUST_SYMBOL_RE = re.compile(
    r"^_?_R[0-9A-Za-z_]*?Cs[0-9A-Za-z]+_\d"
    r"|^_?anon\.[0-9a-f]{32}\.\d+\.llvm\.\d+$"
    r"|^_?_ZN.*17h[0-9a-f]{16}E(?:\.llvm\.\d+)?$")


def stale_rust_symbols(lines):
    """The undefined Rust symbols rustc's own link failures name, once each.

    Read only from inside an `error: linking with ... failed` report, and only
    before the first test binary starts: a test that prints a linker's words
    is test output, never a link that failed.
    """
    found = []
    in_link = False
    for _, raw in lines:
        ln = clean(raw)
        if TESTS_START_RE.match(ln):
            break
        if LINK_FAILED_RE.match(ln):
            in_link = True
            continue
        if LINK_REPORT_END_RE.match(ln):
            in_link = False
            continue
        if not in_link:
            continue
        m = UNDEFINED_RE.search(ln)
        if m:
            sym = m.group("a") or m.group("b")
            if RUST_SYMBOL_RE.search(sym) and sym not in found:
                found.append(sym)
    return found


def short_symbol(sym, keep=60):
    """A mangled name's tail: the instantiating crate, and a `.llvm.<n>`."""
    return sym if len(sym) <= keep else "..." + sym[-keep:]


def stale_summary(symbols, cleaned_at=None):
    names = capped([short_symbol(s) for s in symbols], 2)
    if cleaned_at:
        return ("link failed on undefined Rust symbols after this target's dev profile was "
                "cleaned (%s): %s; a stale cache a clean did not cure, or a toolchain fault"
                % (cleaned_at, names))
    return ("link failed on undefined Rust symbols (%s): a stale incremental cache, "
            "which `cargo clean` failed to clear (see the log)" % names)


def session_abandoned(crate_dir, working):
    """Whether rustc's `s-*-working` session `working` has no live owner.

    rustc holds an fcntl lock on the session's `.lock` file while it runs; a
    lock that can be taken, or none at all, means its rustc is gone.
    """
    lock = os.path.join(crate_dir, working[: -len("-working")] + ".lock")
    try:
        fd = os.open(lock, os.O_RDWR)
    except OSError:
        return True
    try:
        fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except OSError:
        return False
    finally:
        os.close(fd)  # closing releases the probe's lock


def working_crates(inc):
    """[(crate directory name, [its `s-*-working` sessions])] under `inc`."""
    found = []
    try:
        crates = sorted(os.listdir(inc))
    except OSError:
        return found
    for crate in crates:
        try:
            sessions = sorted(s for s in os.listdir(os.path.join(inc, crate)) if s.endswith("-working"))
        except OSError:
            continue  # not a directory, or gone
        if sessions:
            found.append((crate, sessions))
    return found


def drop_abandoned_sessions(target_dir, out, wait=CARGO_LOCK_WAIT_SECS):
    """Drop the incremental cache of every crate holding an unfinished rustc
    session no rustc owns: a killed rustc's (whose keys may have poisoned the
    finished session), or one that stopped on a compile error (harmless; it is
    not told apart).

    Runs under cargo's own build lock for each profile directory, so no cargo
    is building there; a directory another cargo holds past `wait` seconds is
    left alone, and said so. Returns the crate directories dropped.
    """
    dropped = []
    try:
        profiles = sorted(os.listdir(target_dir))
    except OSError:
        return dropped
    for profile in profiles:
        pdir = os.path.join(target_dir, profile)
        inc = os.path.join(pdir, "incremental")
        if not working_crates(inc):
            continue
        lf = open(os.path.join(pdir, ".cargo-lock"), "a")
        try:
            deadline = time.monotonic() + wait
            while True:
                try:
                    fcntl.flock(lf, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except OSError:
                    if time.monotonic() >= deadline:
                        lf.close()
                        lf = None
                        out("note  %s is held by another cargo: its incremental cache was not "
                            "checked for abandoned rustc sessions" % pdir)
                        break
                    time.sleep(0.2)
            if lf is None:
                continue
            # Listed again under the lock: a rustc may have finished, or
            # cleared its garbage, since.
            for crate, sessions in working_crates(inc):
                cdir = os.path.join(inc, crate)
                if any(session_abandoned(cdir, s) for s in sessions):
                    shutil.rmtree(cdir, ignore_errors=True)
                    dropped.append(os.path.join(profile, "incremental", crate))
        finally:
            if lf is not None:
                lf.close()  # releases cargo's lock
    if dropped:
        out("note  dropped the incremental cache of %d crate%s holding an unfinished rustc "
            "session no rustc owns (a killed rustc's may have poisoned the last finished "
            "session's ThinLTO keys): %s"
            % (len(dropped), "" if len(dropped) == 1 else "s", capped(dropped, 5)))
    return dropped


# ---------------------------------------------------------------------------
# reading cargo's output
# ---------------------------------------------------------------------------


def failing_tests(lines):
    names = []
    for _, ln in lines:
        m = FAILED_TEST_RE.match(clean(ln))
        if m and m.group(1) not in names:
            names.append(m.group(1))
    return names


def capped(names, cap=NAMES_CAP):
    if len(names) <= cap:
        return ", ".join(names)
    return "%s (+%d more)" % (", ".join(names[:cap]), len(names) - cap)


def tail(lines, n=TAIL_LINES):
    """The last `n` lines; or, when it failed to compile, its first `n` errors."""
    text = [clean(ln) for _, ln in lines]
    errs = [ln for ln in text if COMPILE_ERROR_RE.match(ln)]
    if errs:
        chosen = errs[:n]
    else:
        chosen = [ln for ln in text if ln.strip()][-n:]
    return [ln[:200] for ln in chosen]


def parse_chunk(lines, rc, timed_out, src_to_name, chunk):
    """Per-target results of one `cargo test --test a --test b ...` run.

    A target PASSES only on positive evidence: cargo started it (its `Running`
    line) and either its own `test result: ok.` was printed or cargo exited 0.
    It FAILS on its `to rerun pass` line or its `test result: FAILED.`; and,
    when cargo exited non-zero without being cut by the budget (killed by
    hand, by the OOM killer, or it crashed), on NO evidence at all -- the
    target cargo was inside, and every one it never started. In a run the
    budget cut, a target without evidence is unknown and absent, for the next
    call to run.

    Returns {name: (status, seconds, failed test names, reason)}.
    """
    started, ended = {}, {}
    ok, bad, fails = set(), set(), {}
    current = None
    for t, raw in lines:
        ln = clean(raw)
        m = RUNNING_RE.match(ln)
        if m and m.group(1) in src_to_name:
            if current is not None:
                ended[current] = t
            current = src_to_name[m.group(1)]
            started[current] = t
            continue
        r = RERUN_RE.search(ln)
        if r:
            bad.add(r.group(1))
            continue
        if current is None:
            continue
        if RESULT_OK_RE.match(ln):
            ok.add(current)
        elif RESULT_FAILED_RE.match(ln):
            bad.add(current)
        f = FAILED_TEST_RE.match(ln)
        if f:
            fails.setdefault(current, []).append(f.group(1))
    last = lines[-1][0] if lines else 0.0
    results = {}
    for n in chunk:
        secs = max(0.0, ended.get(n, last) - started.get(n, last))
        if n in bad:
            results[n] = ("fail", secs, fails.get(n, []), "failed")
        elif n in started and (n in ok or (rc == 0 and not timed_out)):
            results[n] = ("pass", secs, [], "ok")
        elif timed_out:
            continue  # unknown: cut by the budget before it reported
        elif n in started:
            results[n] = ("fail", secs, fails.get(n, []),
                          "no result: cargo exited %d before it reported" % rc)
        else:
            results[n] = ("fail", 0.0, [], "not run: cargo exited %d before starting it" % rc)
    return results


# ---------------------------------------------------------------------------
# run
# ---------------------------------------------------------------------------


class Printer:
    def __init__(self):
        self.lines = 0

    def __call__(self, text=""):
        print(text)
        sys.stdout.flush()
        self.lines += 1


def step_line(status, name, secs=None, detail=""):
    s = "%-5s %-22s" % (status, name)
    if secs is not None:
        s += " %7.1fs" % secs
    if detail:
        s += "  " + detail
    return s.rstrip()


class RunContext:
    def __init__(self, repo, store, runner, args, out, started):
        self.repo = repo
        self.store = store
        self.runner = runner
        self.args = args
        self.out = out
        # The CALL's start: a lock wait before the run counts against the budget.
        self.started = started
        self.budget = args.budget if args.budget and args.budget > 0 else None
        self.history = durations_history(store)
        self.ran_any = False
        self.target_dir = None  # set once cargo metadata has named it
        self.packages = []

    def stream_cargo(self, cmd, log_path):
        """Run one cargo step on the rest of the budget.

        A cut drops the incremental cache the killed rustc may have poisoned
        (`drop_abandoned_sessions`). A `cargo test` whose link fails, before
        any test binary runs, on undefined Rust symbols met a poison already
        published: the workspace's dev profile is cleaned and the step run
        again. That clean happens ONCE per tree and target directory, across
        calls (`dev_clean` in the record): owed (the budget cut it), it runs
        at the next call's first `cargo test` step, before that step's build;
        done, a stale link after it is the step's RED, and `--force` does not
        re-arm it. Only the run that is returned counts; the cleaned one's
        lines are in the log.
        """
        heals = cmd[1] == "test"
        if heals and self._clean_state() == "owed":
            cleaned = self._clean(log_path)
            if not cleaned.timed_out and cleaned.rc != 0:
                cleaned.stale = "the owed clean of the dev profile failed (see the log)"
            if cleaned.timed_out or cleaned.rc != 0:
                return cleaned
        res = self._stream_once(cmd, log_path)
        stale = [] if not heals or res.timed_out or res.rc == 0 else stale_rust_symbols(res.lines)
        if not stale:
            return res
        done = self._clean_record().get("at")
        if self._clean_state() == "done":
            res.stale = stale_summary(stale, cleaned_at=done)
            return res
        self.out("note  the link failed on %d undefined Rust symbol%s (%s): a stale "
                 "incremental cache, not the code; cleaning the dev profile and running it again"
                 % (len(stale), "" if len(stale) == 1 else "s",
                    capped([short_symbol(s) for s in stale], 2)))
        self._set_clean("owed")
        cleaned = self._clean(log_path)
        if cleaned.timed_out:
            return cleaned
        if cleaned.rc != 0:
            res.stale = stale_summary(stale)
            return res
        again = self._stream_once(cmd, log_path)
        still = [] if again.timed_out or again.rc == 0 else stale_rust_symbols(again.lines)
        if still:
            again.stale = stale_summary(still, cleaned_at=self._clean_record().get("at"))
        return again

    def _clean(self, log_path):
        """`cargo clean --profile dev` for the workspace; marked done on success."""
        cmd = ["cargo", "clean", "--profile", "dev"]
        for p in self.packages:
            cmd += ["-p", p]
        res = self._stream_once(cmd, log_path)
        if not res.timed_out and res.rc == 0:
            self._set_clean("done")
        return res

    def _clean_key(self):
        return os.path.realpath(self.target_dir or "")

    def _clean_record(self):
        rec = self.store.load(self.tree) or {}
        return rec.get("dev_clean", {}).get(self._clean_key(), {})

    def _clean_state(self):
        return self._clean_record().get("state")

    def _set_clean(self, state):
        key = self._clean_key()

        def mutate(rec):
            rec.setdefault("dev_clean", {})[key] = {"state": state, "at": now_iso()}

        self.store.update(self.tree, mutate)

    def _stream_once(self, cmd, log_path):
        res = self.runner.stream(cmd, self.repo.path, log_path, timeout=self.remaining(),
                                 env=self.repo.env)
        self.ran_any = True
        if res.timed_out and self.target_dir:
            drop_abandoned_sessions(self.target_dir, self.out)
        return res

    def remaining(self):
        if self.budget is None:
            return None
        return self.budget - (_clock() - self.started)

    def fits(self, estimate):
        """Start a step only when its estimate fits what is left of the budget.

        The first step of a call always starts, so every call makes progress.
        """
        rem = self.remaining()
        if rem is None or not self.ran_any:
            return rem is None or rem > 0
        return estimate is None or estimate <= rem

    def check_tree(self):
        """The tree must still be the one being recorded, and clean."""
        now, dirty = self.repo.state()
        if now != self.head or dirty:
            raise GateError(
                "the tree changed during the run (HEAD now %s%s); nothing further recorded"
                % ((now or "?")[:12],
                   ", dirty: %s" % capped([d.split()[-1] for d in dirty], 3) if dirty else "")
            )

    def record_steps(self, entries):
        def mutate(rec):
            rec["steps"].update(entries)

        self.store.update(self.tree, mutate)


def cmd_run(args, runner):
    started = _clock()
    budget = args.budget if args.budget and args.budget > 0 else None
    deadline = None if budget is None else started + budget
    caller = Repo(args.repo, runner)
    if args.tree and args.merged_with:
        raise GateError("pass --tree or --merged-with, not both")
    store_path = store_dir(caller.path)
    ensure_store_ignored(runner, store_path)
    store = Store(store_path)
    locks = os.path.join(store.path, "locks")

    if not (args.tree or args.merged_with):
        # One run at a time per checkout: that is also what makes reaping its
        # orphaned cargo safe.
        name = "run-%s" % hashlib.sha1(os.path.realpath(caller.path).encode("utf-8")).hexdigest()[:12]
        lock = hold_lock(os.path.join(locks, name + ".lock"), deadline)
        if lock is None:
            print("INCOMPLETE another gate.py run holds this checkout (%s); run again" % caller.path)
            return EXIT_INCOMPLETE
        try:
            runner.pidfile = os.path.join(locks, name + ".child")
            reap_orphan(runner, runner.pidfile, Printer())
            return run_in(args, runner, caller, store, started, None)
        finally:
            runner.pidfile = None
            release_lock(lock)

    # Gate a tree nobody has checked out: materialise it in a store-owned
    # worktree, never the caller's, on an unreferenced commit made for it.
    head = caller.commit_of("HEAD")
    if args.merged_with:
        ref = caller.commit_of(args.merged_with)
        rc, out, err = runner.capture(
            ["git", "-C", caller.path, "merge-tree", "--write-tree", ref, head], cwd=caller.path)
        if rc != 0:
            raise GateError("HEAD does not merge cleanly with %s" % args.merged_with)
        tree, parents = out.split()[0], [ref, head]
        origin = "HEAD %s merged with %s" % (head[:8], args.merged_with)
        provenance = {"head": head, "merged_with": args.merged_with, "ref_sha": ref,
                      "base": (ref, "--merged-with %s" % args.merged_with)}
    else:
        tree, parents = caller.tree_of(args.tree), [head]
        origin = "--tree %s" % args.tree
        provenance = {"head": head, "tree_arg": args.tree}
    cmd = ["git", "-C", caller.path, "-c", "user.name=gate.py", "-c", "user.email=gate.py@localhost",
           "commit-tree", tree, "-m", "gate.py: tree %s (%s)" % (tree, origin)]
    for p in parents:
        cmd += ["-p", p]
    rc, out, err = runner.capture(cmd, cwd=caller.path)
    if rc != 0:
        raise GateError("git commit-tree failed: %s" % err.strip())
    commit = out.strip()
    lock = hold_lock(os.path.join(locks, "gate-tree.lock"), deadline)
    if lock is None:
        print("INCOMPLETE tree %s: another run holds the gate worktree; run again" % tree[:12])
        return EXIT_INCOMPLETE
    try:
        runner.pidfile = os.path.join(locks, "gate-tree.child")
        reap_orphan(runner, runner.pidfile, Printer())
        path = checkout_cached(caller, store, "gate-tree", commit)
        env = dict(os.environ)
        env["CARGO_TARGET_DIR"] = os.path.join(path, "target")
        provenance["materialised"] = "%s, in %s" % (origin, path)
        return run_in(args, runner, Repo(path, runner, env), store, started, provenance)
    finally:
        runner.pidfile = None
        release_lock(lock)


def hold_lock(path, deadline):
    """An exclusive lock on `path`, waited for until `deadline` (None: forever).

    Returns the open file holding it, or None when the deadline passed.
    """
    lf = open(path, "a")
    while True:
        try:
            fcntl.flock(lf, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return lf
        except OSError:
            if deadline is not None and _clock() >= deadline:
                lf.close()
                return None
            _sleep(LOCK_POLL_SECS)


def release_lock(lf):
    fcntl.flock(lf, fcntl.LOCK_UN)
    lf.close()


def checkout_cached(repo, store, name, commit):
    """A store-owned detached worktree at `commit`, holding nothing else.

    Created on first use and kept, so cargo builds there incrementally; on
    reuse it is checked out at `commit` and cleaned of everything untracked
    or ignored except its `target/`.
    """
    path = os.path.join(store.path, name)
    err = ""
    if os.path.exists(os.path.join(path, ".git")):
        _, _, err = repo.runner.capture(
            ["git", "-C", path, "checkout", "-q", "--detach", "--force", commit], cwd=path)
    else:
        shutil.rmtree(path, ignore_errors=True)
        repo.git("worktree", "prune")
        repo.git("worktree", "add", "-q", "--detach", path, commit)
    repo.runner.capture(["git", "-C", path, "clean", "-q", "-ffdx", "-e", "/target"], cwd=path)
    rc, out, _ = repo.runner.capture(["git", "-C", path, "rev-parse", "HEAD"], cwd=path)
    if out.strip() != commit:
        stale = worktree_index_lock(path)
        if stale:
            raise GateError(
                "a stale index.lock blocks the %s worktree: %s. This run holds that worktree's "
                "lock, so no gate.py is using it; delete the file and run again" % (name, stale))
        raise GateError("could not check the %s worktree out at %s: %s"
                        % (name, commit[:12], err.strip()[-300:]))
    return path


def worktree_index_lock(path):
    """The worktree's `index.lock`, if one is present (a git that died in it)."""
    dot_git = os.path.join(path, ".git")
    if not os.path.isfile(dot_git):
        return None
    with open(dot_git, encoding="utf-8") as f:
        m = re.search(r"^gitdir:\s*(.+)$", f.read(), re.M)
    if not m:
        return None
    lock = os.path.join(os.path.normpath(os.path.join(path, m.group(1).strip())), "index.lock")
    return lock if os.path.exists(lock) else None


def run_in(args, runner, repo, store, started, provenance):
    out = Printer()
    dirty = repo.dirty_lines()
    if dirty:
        raise GateError(
            "refusing to record from a dirty working tree (%d change%s: %s); commit or "
            "stash first" % (len(dirty), "" if len(dirty) == 1 else "s", capped([d.strip() for d in dirty], 5))
        )
    ctx = RunContext(repo, store, runner, args, out, started)
    ctx.default_base = (provenance or {}).get("base")
    ctx.tree = repo.tree_of()
    head = repo.commit_of("HEAD")
    ctx.head = head
    tc = toolchain(runner, repo.path, repo.env)
    lock = lock_hash(repo.path)
    envfp, envdetail = build_env(repo.path, repo.env)
    ctx.tc, ctx.lock, ctx.envfp = tc, lock, envfp
    target_dir, src_targets, packages = cargo_metadata(runner, repo.path, repo.env)
    ctx.target_dir, ctx.packages = target_dir, packages
    names = sorted(src_targets)
    src_to_name = {v: k for k, v in src_targets.items()}
    logs = store.log_dir(ctx.tree)

    def init(rec):
        if head not in rec["commits"]:
            rec["commits"].append(head)
        rec["test_targets"] = names
        rec.setdefault("build_envs", {})[envfp] = envdetail
        if provenance:
            src = {k: v for k, v in provenance.items() if k in ("head", "merged_with", "ref_sha", "tree_arg")}
            if src not in rec.setdefault("sources", []):
                rec["sources"].append(src)

    rec = store.update(ctx.tree, init)
    out(
        "gate: tree %s (%s @ %s), %s, %d test targets"
        % (ctx.tree[:12], repo.branch(), head[:8], tc, len(names))
    )
    if provenance:
        out("      materialised from %s" % provenance["materialised"])
    # Before any cargo: a cut that ended an earlier call, or a cargo killed
    # outside gate.py, may have left a poisoned cache (see drop_abandoned_sessions).
    drop_abandoned_sessions(target_dir, out)

    steps = rec["steps"]
    failed = []
    incomplete = False
    skipped = 0
    blocked = set()  # steps a failed prerequisite makes pointless

    def green(name):
        return not args.force and step_current(steps.get(name), tc, lock, envfp)

    # --- the fixed steps ---------------------------------------------------
    for name, cmd in FIXED_STEPS:
        if green(name):
            skipped += 1
            continue
        if name.startswith("test:") and "test-build" in blocked:
            failed.append(name)
            out(step_line("FAIL", name, detail="not run: test-build failed"))
            continue
        if not ctx.fits(ctx.history.get(name)):
            incomplete = True
            break
        log_path = os.path.join(logs, "%s.log" % name.replace(":", "_").replace("+", "_"))
        res = ctx.stream_cargo(cmd, log_path)
        ctx.check_tree()
        if res.timed_out:
            out(step_line("CUT", name, res.duration, "time budget ran out; run again to resume"))
            incomplete = True
            break
        status = "pass" if res.rc == 0 else "fail"
        names_failed = failing_tests(res.lines)
        summary = "ok" if status == "pass" else (
            "%d failed: %s" % (len(names_failed), capped(names_failed)) if names_failed
            else res.stale if res.stale
            else "exit %d" % res.rc
        )
        ctx.record_steps({name: {
            "command": " ".join(cmd), "status": status, "duration": round(res.duration, 2),
            "summary": summary, "log": log_path, "finished": now_iso(),
            "toolchain": tc, "lock": lock_hash(repo.path), "env": envfp, "head": head,
        }})
        if status == "pass":
            out(step_line("PASS", name, res.duration))
        else:
            failed.append(name)
            if name == "test-build":
                blocked.add("test-build")
            out(step_line("FAIL", name, res.duration, summary))
            for ln in tail(res.lines):
                out("      | " + ln)
            out("      log: %s" % log_path)

    # --- integration targets, chunked --------------------------------------
    if not incomplete:
        rec = store.load(ctx.tree)
        steps = rec["steps"]
        todo = [n for n in names if not green("test:" + n)]
        skipped += len(names) - len(todo)
        if todo and "test-build" in blocked:
            failed.extend("test:" + n for n in todo)
            out(step_line("FAIL", "tests", detail="%d targets not run: test-build failed" % len(todo)))
            todo = []
        chunk_no = 0
        while todo:
            chunk, est = [], 0.0
            for n in todo:
                e = ctx.history.get("test:" + n, DEFAULT_TARGET_SECS)
                if chunk and (est + e > CHUNK_SECS or len(chunk) >= CHUNK_MAX_TARGETS):
                    break
                chunk.append(n)
                est += e
            if not ctx.fits(est):
                incomplete = True
                break
            chunk_no += 1
            cmd = ["cargo", "test", "--locked", "--no-fail-fast"]
            for n in chunk:
                cmd += ["--test", n]
            log_path = os.path.join(logs, "tests_%s.log" % chunk[0])
            res = ctx.stream_cargo(cmd, log_path)
            ctx.check_tree()
            results = parse_chunk(res.lines, res.rc, res.timed_out, src_to_name, chunk)
            if res.stale:
                results = {n: (st, secs, tests, reason if st != "fail" or tests else res.stale)
                           for n, (st, secs, tests, reason) in results.items()}
            entries = {}
            for n, (status, secs, tests, reason) in results.items():
                entries["test:" + n] = {
                    "command": " ".join(cmd), "status": status, "duration": round(secs, 2),
                    "summary": "ok" if status == "pass" else (
                        "%d failed: %s" % (len(tests), capped(tests)) if tests else reason),
                    "log": log_path, "finished": now_iso(),
                    "toolchain": tc, "lock": lock_hash(repo.path), "env": envfp, "head": head,
                }
            if entries:
                ctx.record_steps(entries)
            bad = sorted(n for n, r in results.items() if r[0] == "fail")
            label = "tests %d targets" % len(chunk)
            if bad:
                failed.extend("test:" + n for n in bad)
                out(step_line("FAIL", label, res.duration, "%d failed: %s" % (len(bad), capped(bad))))
                for n in bad[:NAMES_CAP]:
                    t = results[n][2]
                    out("      %s: %s" % (n, capped(t) if t else results[n][3]))
                if not any(results[n][2] for n in bad):
                    for ln in tail(res.lines):
                        out("      | " + ln)
                out("      log: %s" % log_path)
            elif res.timed_out:
                out(step_line("CUT", label, res.duration,
                              "%d finished; time budget ran out, run again to resume" % len(results)))
            else:
                out(step_line("PASS", label, res.duration, "%s .. %s" % (chunk[0], chunk[-1])))
            # Every target with a result is recorded. Only a chunk the budget
            # cut leaves any without one; they stay to do for the next call.
            if res.timed_out:
                incomplete = True
                break
            # Not cut: this chunk is done with, whatever it reported, so a
            # target that somehow got no result cannot loop this call.
            todo = [n for n in todo if n not in chunk]

    # --- byte-identity -------------------------------------------------------
    bi_status = None
    if args.byte_identity and not incomplete:
        if "build" in failed:
            failed.append("byte-identity")
            out(step_line("FAIL", "byte-identity", detail="not run: the release build failed"))
        else:
            bi_status = run_byte_identity(ctx, target_dir, head)
            if bi_status == "incomplete":
                incomplete = True
            elif bi_status != "pass":
                failed.append("byte-identity")

    if skipped:
        out("skip  %d step%s already green for this tree" % (skipped, "" if skipped == 1 else "s"))
    rec_path = store.record_path(ctx.tree)
    if failed:
        out("RED   tree %s: %d failed (%s). Record: %s"
            % (ctx.tree[:12], len(failed), capped(failed, 5), rec_path))
        return EXIT_RED
    if incomplete:
        out("INCOMPLETE tree %s: time budget reached; run again to resume. Record: %s"
            % (ctx.tree[:12], rec_path))
        return EXIT_INCOMPLETE
    out("GREEN tree %s. Record: %s" % (ctx.tree[:12], rec_path))
    return EXIT_GREEN


# ---------------------------------------------------------------------------
# byte-identity
# ---------------------------------------------------------------------------


def default_preset(seeds):
    configs = []
    for profile in PRESET_PROFILES:
        for map_name in PRESET_MAPS:
            for ci, (t1, t2) in enumerate(PRESET_COMPS):
                for s in range(seeds):
                    seed = PRESET_SEED_BASE + 100 * ci + s
                    configs.append({
                        "team1": t1, "team2": t2, "map": map_name, "ai_profile": profile,
                        "random_seed": seed,
                        "label": "preset:%s:%s:%s-v-%s:%d" % (
                            profile, map_name, "+".join(t1), "+".join(t2), seed),
                    })
    return configs


def load_batch(path):
    configs = []
    with open(path, encoding="utf-8") as f:
        for i, line in enumerate(f, 1):
            if not line.strip():
                continue
            try:
                cfg = json.loads(line)
            except ValueError as exc:
                raise GateError("%s line %d is not JSON: %s" % (path, i, exc))
            if not isinstance(cfg.get("random_seed"), int):
                # An unseeded match differs between the arms by construction.
                raise GateError("%s line %d has no integer random_seed" % (path, i))
            cfg.setdefault("label", "%s:%d" % (os.path.basename(path), i))
            if re.search(r"[,\r\n\"]", str(cfg["label"])):
                # The batch runner writes the label into its CSV unquoted.
                raise GateError("%s line %d: a label may not hold a comma, quote or newline" % (path, i))
            configs.append(cfg)
    return configs


def parse_counts(specs):
    counts = {}
    for spec in specs or []:
        if "=" not in spec:
            raise GateError("--count wants NAME=REGEX, got %r" % spec)
        name, rx = spec.split("=", 1)
        try:
            counts[name] = re.compile(rx)
        except re.error as exc:
            raise GateError("--count %s: bad regex: %s" % (name, exc))
    return counts


def resolve_base(repo, base):
    if base:
        return repo.commit_of(base), "--base %s" % base
    try:
        main = repo.commit_of("origin/main")
    except GateError:
        raise GateError("no origin/main to take a base from; pass --base <sha>")
    mb = repo.git("merge-base", "HEAD", main)
    src = "origin/main" if mb == main else "merge-base of HEAD and origin/main"
    return mb, src


def ensure_base_binary(ctx, base, timeout):
    """The base's release binary, cached by SHA with its assets beside it.

    Built in ONE cached detached worktree under the store (incremental from
    whatever base it last built), never in the caller's tree. Returns the
    binary path, or None if the budget ran out (run again: cargo keeps its
    progress).
    """
    store, runner, repo = ctx.store, ctx.runner, ctx.repo
    bin_dir = os.path.join(store.path, "base-bin", base)
    binary = os.path.join(bin_dir, "arenasim")
    if os.path.exists(binary) and os.path.isfile(os.path.join(bin_dir, "assets", "config", "abilities.ron")):
        os.utime(bin_dir)
        return binary, False
    tree = checkout_cached(repo, store, "base-tree", base)
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = os.path.join(tree, "target")
    log_path = os.path.join(store.log_dir(ctx.tree), "base-build-%s.log" % base[:12])
    res = runner.stream(["cargo", "build", "--release", "--locked"], tree, log_path, timeout=timeout, env=env)
    if res.timed_out:
        drop_abandoned_sessions(env["CARGO_TARGET_DIR"], ctx.out)
        return None, True
    if res.rc != 0:
        raise GateError("the base build failed (%s): see %s" % (base[:12], log_path))
    built = os.path.join(tree, "target", "release", "arenasim")
    tmp = bin_dir + ".tmp.%d" % os.getpid()
    shutil.rmtree(tmp, ignore_errors=True)
    os.makedirs(tmp)
    shutil.copy2(built, os.path.join(tmp, "arenasim"))
    # Beside the executable is the first place the binary looks for assets.
    shutil.copytree(os.path.join(tree, "assets"), os.path.join(tmp, "assets"))
    shutil.rmtree(bin_dir, ignore_errors=True)
    os.replace(tmp, bin_dir)
    prune_base_bins(store, keep=base)
    return binary, True


def prune_base_bins(store, keep):
    root = os.path.join(store.path, "base-bin")
    dirs = [d for d in os.listdir(root) if re.fullmatch(r"[0-9a-f]{40}", d)]
    dirs.sort(key=lambda d: os.path.getmtime(os.path.join(root, d)), reverse=True)
    for d in dirs[BASE_BINS_KEPT:]:
        if d != keep:
            shutil.rmtree(os.path.join(root, d), ignore_errors=True)


def default_jobs():
    cores = os.cpu_count() or 4
    try:
        load = os.getloadavg()[0]
    except OSError:
        load = 0.0
    return max(1, min(8, int(cores - load)))


def read_lines(path):
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read().splitlines()


def diff_pairs(pairs):
    """Every (label, base path, tree path) pair compared line by line.

    A file missing on either side is a difference. Returns the differences,
    each {file, line, base, tree}.
    """
    diffs = []
    for label, a, b in pairs:
        la, lb = read_lines(a), read_lines(b)
        if la is None or lb is None:
            diffs.append({"file": label, "line": 0,
                          "base": "missing" if la is None else "present",
                          "tree": "missing" if lb is None else "present"})
            continue
        if la == lb:
            continue
        n = next((i for i, (x, y) in enumerate(zip(la, lb)) if x != y), min(len(la), len(lb)))
        a = la[n] if n < len(la) else "<end>"
        b = lb[n] if n < len(lb) else "<end>"
        col = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        diffs.append({"file": label, "line": n + 1, "column": col + 1,
                      "base": excerpt(a, col), "tree": excerpt(b, col)})
    return diffs


def excerpt(line, col, width=120):
    """The part of a long line around its first difference (a trace line is
    kilobytes long, and its first 160 characters are the same on both sides)."""
    start = max(0, col - 40)
    text = line[start:start + width]
    return ("..." if start else "") + text + ("..." if start + width < len(line) else "")


def pick_logs(configs, n_caller, n):
    """Which configs get a full log and trace diff: `n` of them.

    The caller's own configs first (the card's matches). Then the rest
    spread over CELLS -- (comp, map, profile) -- so that consecutive picks
    change the comp and also walk the maps and profiles, instead of a stride
    that lands on one comp in every cell.
    """
    if n <= 0:
        return []
    picks = list(range(min(n, n_caller)))
    rest = list(range(n_caller, len(configs)))
    if len(picks) >= n or not rest:
        return picks

    def key(i):
        c = configs[i]
        return ("+".join(c.get("team1", [])) + "/" + "+".join(c.get("team2", [])),
                c.get("map", ""), c.get("ai_profile", ""))

    comps, maps, profiles, first = [], [], [], {}
    for i in rest:
        comp, m, prof = key(i)
        for seen, v in ((comps, comp), (maps, m), (profiles, prof)):
            if v not in seen:
                seen.append(v)
        first.setdefault(key(i), i)
    order = []
    for k in range(len(maps) * len(profiles)):
        for ci, comp in enumerate(comps):
            j = k + ci
            cell = (comp, maps[j % len(maps)], profiles[j % len(profiles)])
            if cell in first and first[cell] not in order:
                order.append(first[cell])
    order += [i for i in rest if i not in order]
    picks += order[: n - len(picks)]
    return sorted(picks)


def csv_counts(path):
    if not os.path.exists(path):
        rows = []
    else:
        with open(path, newline="", encoding="utf-8") as f:
            rows = list(csv.DictReader(f))
    winners = [r.get("winner") for r in rows]
    return {
        "matches": len(rows),
        "decisive": sum(1 for w in winners if w in ("team1", "team2")),
        "draws": sum(1 for w in winners if w == "draw"),
        "errors": sum(1 for w in winners if w == "error"),
        "distinct_durations": len({r.get("duration_secs") for r in rows}),
    }


def log_counts(paths, extra):
    c = {"deaths": 0, "crit_lines": 0}
    for name in extra:
        c[name] = 0
    for p in paths:
        for ln in read_lines(p) or []:
            if DEATH_RE.search(ln):
                c["deaths"] += 1
            if CRIT_RE.search(ln):
                c["crit_lines"] += 1
            for name, rx in extra.items():
                if rx.search(ln):
                    c[name] += 1
    return c


def run_byte_identity(ctx, target_dir, head):
    args, runner, store, out = ctx.args, ctx.runner, ctx.store, ctx.out
    if not args.base and ctx.default_base:
        # `--merged-with REF`: the merge is judged against REF itself.
        base, base_src = ctx.default_base
    else:
        base, base_src = resolve_base(ctx.repo, args.base)
    base_tree = ctx.repo.tree_of(base)
    if base_tree == ctx.tree:
        raise GateError(
            "byte-identity against %s is vacuous: its tree is this tree; pass --base" % base[:12])
    extra = parse_counts(args.count)
    if extra and args.logs <= 0:
        raise GateError("--count is counted from the logs; pass --logs N > 0")
    # The caller's own configs come first: they are the card's matches, the
    # ones its logs and `--count` are for.
    configs = []
    batch_files = []
    for path in args.batch or []:
        cs = load_batch(path)
        batch_files.append({"path": os.path.abspath(path), "matches": len(cs)})
        configs.extend(cs)
    n_caller = len(configs)
    if not args.no_preset:
        configs.extend(default_preset(args.seeds))
    if not configs:
        raise GateError("no matches to compare (--no-preset and no --batch)")
    payload = "".join(json.dumps(c, sort_keys=True) + "\n" for c in configs)
    batch_sha = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    spec = {"base": base, "batch_sha256": batch_sha, "logs": args.logs,
            "counts": {k: v.pattern for k, v in sorted(extra.items())}}
    key = hashlib.sha256(json.dumps(spec, sort_keys=True).encode("utf-8")).hexdigest()[:16]
    rec = store.load(ctx.tree) or {}
    prior = rec.get("byte_identity", {}).get(key)
    if not args.force and step_current(prior, ctx.tc, ctx.lock, ctx.envfp):
        out(step_line("skip", "byte-identity", detail="green vs %s" % base[:8]))
        return "pass"

    started = time.monotonic()
    work = os.path.join(store.log_dir(ctx.tree), "byte-identity-%s" % key)
    shutil.rmtree(work, ignore_errors=True)
    for sub in ("base", "tree", "cfg"):
        os.makedirs(os.path.join(work, sub))
    batch_path = os.path.join(work, "batch.jsonl")
    with open(batch_path, "w", encoding="utf-8") as f:
        f.write(payload)
    log_path = os.path.join(work, "run.log")
    jobs = args.jobs or default_jobs()

    # The tree's binary: `build` is a no-op when it is current, and makes it
    # current when target/ was last built from some other tree.
    res = ctx.stream_cargo(["cargo", "build", "--release", "--locked"], log_path)
    ctx.check_tree()
    if res.timed_out:
        out(step_line("CUT", "byte-identity", res.duration, "building the tree; run again"))
        return "incomplete"
    if res.rc != 0:
        out(step_line("FAIL", "byte-identity", res.duration, "the tree's release build failed"))
        return "fail"
    # Copy the binary NOW: under a shared CARGO_TARGET_DIR another checkout's
    # build can replace target/release/arenasim while this run waits on the
    # base lock. The copy, with this tree's assets beside it, is what runs.
    tree_bin_dir = os.path.join(work, "tree-bin")
    os.makedirs(tree_bin_dir)
    tree_bin = os.path.join(tree_bin_dir, "arenasim")
    shutil.copy2(os.path.join(target_dir, "release", "arenasim"), tree_bin)
    shutil.copytree(os.path.join(ctx.repo.path, "assets"), os.path.join(tree_bin_dir, "assets"))
    tree_bin_sha = file_sha256(tree_bin)

    picks = pick_logs(configs, n_caller, args.logs)
    for i in picks:
        with open(os.path.join(work, "cfg", "%03d.json" % i), "w", encoding="utf-8") as f:
            json.dump(configs[i], f)

    def arm(binary, side):
        """Batch CSV plus the picked logs; returns an error string or None."""
        d = os.path.join(work, side)
        r = runner.stream([binary, "--batch", batch_path, "--out", os.path.join(d, "results.csv"),
                           "--jobs", str(jobs), "--trace-mode", "off"], d, log_path,
                          timeout=ctx.remaining())
        if r.timed_out:
            return "cut"
        if r.rc != 0:
            return "%s batch exited %d" % (side, r.rc)

        def one(i):
            rr = runner.stream([binary, "--headless", os.path.join(work, "cfg", "%03d.json" % i),
                                "--output", os.path.join(d, "%03d.txt" % i), "--trace-mode", "on"],
                               d, os.path.join(d, "%03d.run.log" % i), timeout=ctx.remaining())
            return None if rr.ok else ("cut" if rr.timed_out else "%s log %d exited %d" % (side, i, rr.rc))

        with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
            errs = [e for e in pool.map(one, picks) if e]
        return errs[0] if errs else None

    # One base worktree serves every caller: hold it while it is checked out
    # at OUR base, built, and run (an older base binary may read its assets
    # from the worktree it was compiled in).
    deadline = None if ctx.remaining() is None else _clock() + ctx.remaining()
    lf = hold_lock(os.path.join(store.path, "locks", "base-tree.lock"), deadline)
    if lf is None:
        out(step_line("CUT", "byte-identity", None, "waited for the base cache lock; run again"))
        return "incomplete"
    try:
        base_bin, built = ensure_base_binary(ctx, base, ctx.remaining())
        if base_bin is None:
            out(step_line("CUT", "byte-identity", time.monotonic() - started,
                          "building base %s; run again to resume" % base[:8]))
            return "incomplete"
        base_bin_sha = file_sha256(base_bin)
        err = arm(base_bin, "base")
    finally:
        release_lock(lf)
    if err is None:
        err = arm(tree_bin, "tree")
    if err == "cut":
        out(step_line("CUT", "byte-identity", time.monotonic() - started, "time budget ran out; run again"))
        return "incomplete"

    pairs = [("results.csv", os.path.join(work, "base", "results.csv"),
              os.path.join(work, "tree", "results.csv"))]
    for i in picks:
        for suffix in (".txt", "_trace.jsonl"):
            name = "%03d%s" % (i, suffix)
            pairs.append((name, os.path.join(work, "base", name), os.path.join(work, "tree", name)))
    diffs = [] if err else diff_pairs(pairs)
    counts = csv_counts(os.path.join(work, "base", "results.csv"))
    if picks:
        counts.update(log_counts([os.path.join(work, "base", "%03d.txt" % i) for i in picks], extra))
    vacuous = []
    if counts["matches"] != len(configs):
        vacuous.append("%d of %d matches reported" % (counts["matches"], len(configs)))
    if counts["errors"]:
        vacuous.append("%d matches errored" % counts["errors"])
    if counts["decisive"] == 0:
        vacuous.append("no decisive match")
    if picks:
        for name in ["deaths", "crit_lines"] + sorted(extra):
            if counts[name] == 0:
                vacuous.append("no %s in the logs" % name)
    if err:
        status = "fail"
    elif diffs:
        status = "fail"
    elif vacuous:
        status = "vacuous"
    else:
        status = "pass"
    duration = time.monotonic() - started
    entry = {
        "status": "pass" if status == "pass" else "fail",
        "verdict": status, "error": err,
        "base": base, "base_tree": base_tree, "base_source": base_src,
        "batch": {"preset": None if args.no_preset else {"seeds": args.seeds},
                  "files": batch_files, "matches": len(configs), "sha256": batch_sha},
        "logs": len(picks), "log_labels": [configs[i].get("label") for i in picks],
        "counts": counts,
        "binaries": {"base": base_bin_sha, "tree": tree_bin_sha},
        "count_patterns": spec["counts"], "files_compared": len(pairs),
        "diffs": diffs[:DIFFS_CAP], "diff_total": len(diffs),
        "jobs": jobs, "work": work, "duration": round(duration, 2), "finished": now_iso(),
        "toolchain": ctx.tc, "lock": ctx.lock, "env": ctx.envfp, "head": head, "base_built": built,
        "command": "gate.py run --byte-identity",
    }
    ctx.check_tree()

    def mutate(r):
        results = r.setdefault("byte_identity", {})
        # A sequence number orders results: two can finish in one second.
        entry["seq"] = 1 + max([e.get("seq", 0) for e in results.values()] + [0])
        results[key] = entry

    store.update(ctx.tree, mutate)
    summary = bi_summary(entry)
    if status == "pass":
        out(step_line("PASS", "byte-identity", duration, summary))
    else:
        out(step_line("FAIL", "byte-identity", duration, summary))
        if err:
            out("      %s; see %s" % (err, log_path))
        for d in diffs[:DIFFS_CAP]:
            out("      %s line %d col %d: base %r | tree %r"
                % (d["file"], d["line"], d.get("column", 1), d["base"], d["tree"]))
        if len(diffs) > DIFFS_CAP:
            out("      (+%d more differing files)" % (len(diffs) - DIFFS_CAP))
        for v in vacuous:
            out("      vacuous: %s" % v)
        out("      files: %s" % work)
    return status


def bi_summary(e):
    c = e["counts"]
    parts = ["vs %s (%s)" % (e["base"][:8], e["base_source"])]
    if e.get("error"):
        parts.append(e["error"])
    elif e["diff_total"]:
        parts.append("%d of %d files DIFFER" % (e["diff_total"], e["files_compared"]))
    else:
        parts.append("%d matches + %d logs identical" % (c["matches"], e["logs"]))
    facts = ["%d decisive" % c["decisive"], "%d durations" % c["distinct_durations"]]
    for k in sorted(c):
        if k not in ("matches", "decisive", "draws", "errors", "distinct_durations"):
            facts.append("%d %s" % (c[k], k.replace("_", " ")))
    parts.append(", ".join(facts))
    if e.get("verdict") == "vacuous":
        parts.append("VACUOUS")
    return "; ".join(parts)


# ---------------------------------------------------------------------------
# verify and show
# ---------------------------------------------------------------------------


def evaluate(rec, tc, lock, env, env_detail):
    """`env` is the set of build environments acceptable now."""
    """(problems, number of green required steps) for a record, now."""
    problems = []
    steps = rec.get("steps", {})
    required = REQUIRED_FIXED + ["test:" + n for n in rec.get("test_targets", [])]
    if not rec.get("test_targets"):
        problems.append("the record lists no test targets")
    missing, failed, stale_tc, stale_lock, stale_env = [], [], [], [], []
    for name in required:
        st = steps.get(name)
        if st is None:
            missing.append(name)
        elif st.get("status") != "pass":
            failed.append(name)
        elif st.get("toolchain") != tc:
            stale_tc.append(name)
        elif st.get("lock") != lock:
            stale_lock.append(name)
        elif st.get("env") not in env:
            stale_env.append(name)
    if failed:
        problems.append("failed: %s" % capped(failed, 5))
    if missing:
        problems.append("not run: %s" % capped(missing, 5))
    if stale_tc:
        recorded = steps[stale_tc[0]].get("toolchain")
        problems.append("toolchain mismatch: recorded %r, now %r (%d steps)" % (recorded, tc, len(stale_tc)))
    if stale_lock:
        problems.append("Cargo.lock mismatch: %d steps ran under a different lock" % len(stale_lock))
    if stale_env:
        was = rec.get("build_envs", {}).get(steps[stale_env[0]].get("env"))
        problems.append("build environment mismatch (%d steps): %s"
                        % (len(stale_env), env_difference(was, env_detail)))
    return problems, len(required)


def cmd_verify(args, runner):
    repo = Repo(args.repo, runner)
    store = Store(store_dir(repo.path), create=False)
    if args.tree and args.merged_with:
        raise GateError("pass --tree or --merged-with, not both")
    if args.tree:
        tree = store.resolve(args.tree, repo)
        what = "tree %s" % tree[:12]
    elif args.merged_with:
        rc, out, err = runner.capture(
            ["git", "-C", repo.path, "merge-tree", "--write-tree", args.merged_with, "HEAD"], cwd=repo.path)
        if rc != 0:
            print("RED   HEAD does not merge cleanly with %s" % args.merged_with)
            return EXIT_RED
        tree = out.split()[0]
        what = "tree %s (HEAD merged with %s)" % (tree[:12], args.merged_with)
    else:
        dirty = repo.dirty_lines()
        if dirty:
            print("RED   the working tree is dirty (%d changes); no record covers it" % len(dirty))
            return EXIT_RED
        tree = repo.tree_of()
        what = "tree %s" % tree[:12]
    tc = toolchain(runner, repo.path)
    lock = repo.blob_sha256(tree, "Cargo.lock")
    # A record is valid only for the build environment it was made in, so the
    # one environment accepted is the CALLER's: this checkout's config chain,
    # every copy counted, and the keyed variables. For HEAD's own tree that is
    # exactly what an in-place run reads, from the disk. For a tree named by
    # --tree / --merged-with, the checkout's own config is the TREE's; a
    # different config on this checkout's disk in that slot (an ignored file,
    # another commit's copy) is what cargo would read here instead, so verify
    # refuses outright rather than guess.
    if args.tree or args.merged_with:
        own = tree_cargo_config(repo, tree)
        disk = cargo_config_in(os.path.join(os.path.realpath(repo.path), ".cargo"))
        if disk and disk["sha256"] not in [c["sha256"] for c in own]:
            print("RED   %s: this checkout's own cargo config %s differs from the tree's; "
                  "verify from a checkout of the tree, or run the gate" % (what, disk["path"]))
            return EXIT_RED
        envfp, envdetail = build_env(repo.path, own=own)
    else:
        envfp, envdetail = build_env(repo.path)
    envs = {envfp}
    rec = store.load(tree)
    if rec is None:
        print("RED   %s: no gate record. Run scripts/gate.py run" % what)
        return EXIT_RED
    problems, n_required = evaluate(rec, tc, lock, envs, envdetail)
    bi = rec.get("byte_identity", {})
    chosen = None
    if args.require and "byte-identity" in args.require:
        # The base is part of the claim. It defaults to what the tree is
        # judged against: the ref it was merged with, else origin/main.
        # `--base any` is the explicit opt-out.
        if args.base == "any":
            want_base, base_note = None, "any base (--base any)"
        elif args.base:
            want_base = repo.commit_of(args.base)
            base_note = "%s (--base %s)" % (want_base[:8], args.base)
        else:
            ref = args.merged_with or "origin/main"
            try:
                want_base = repo.commit_of(ref)
            except GateError:
                raise GateError("no %s to require as the byte-identity base; pass --base" % ref)
            base_note = "%s (%s)" % (want_base[:8], ref)
        cands = [e for e in bi.values() if (want_base is None or e.get("base") == want_base)]
        if cands:
            # The latest result against the base decides; an older green one
            # does not mask a newer red one.
            last = max(cands, key=lambda e: e.get("seq", 0))
            if step_current(last, tc, lock, envs):
                chosen = last
            else:
                problems.append("byte-identity against %s not green: %s" % (base_note, bi_summary(last)))
        else:
            others = sorted({e.get("base", "?")[:8] for e in bi.values()})
            problems.append("no byte-identity result against %s%s" % (
                base_note, " (have: %s)" % ", ".join(others) if others else ""))
    if problems:
        print("RED   %s:" % what)
        for p in problems[:6]:
            print("      " + p)
        print("      record: %s" % store.record_path(tree))
        return EXIT_RED
    print("GREEN %s: %d steps green under %s, recorded %s"
          % (what, n_required, tc, rec.get("updated", "?")))
    if chosen is not None:
        print("      byte-identity %s; required base %s" % (bi_summary(chosen), base_note))
    return EXIT_GREEN


def cmd_show(args, runner):
    repo = Repo(args.repo, runner)
    store = Store(store_dir(repo.path), create=False)
    tree = store.resolve(args.tree, repo) if args.tree else repo.tree_of()
    rec = store.load(tree)
    if rec is None:
        print("no gate record for tree %s" % tree[:12])
        return EXIT_RED
    if args.json:
        print(json.dumps(rec, indent=1, sort_keys=True))
        return EXIT_GREEN
    if args.step:
        # Named steps only (`test:registration_audit`); 0 only if all passed.
        code = EXIT_GREEN
        for name in args.step:
            st = rec.get("steps", {}).get(name)
            if st is None:
                print(step_line("-", name, detail="not in the record for tree %s" % tree[:12]))
                code = EXIT_RED
                continue
            print(step_line(st["status"].upper(), name, st["duration"],
                            "%s  [%s]  log: %s" % (st["summary"], st["toolchain"], st["log"])))
            if st["status"] != "pass":
                code = EXIT_RED
        return code
    print("tree %s  commits %s  updated %s" % (tree, ", ".join(c[:8] for c in rec["commits"]),
                                               rec.get("updated")))
    steps = rec.get("steps", {})
    for name, _ in FIXED_STEPS:
        st = steps.get(name)
        if st is None:
            print(step_line("-", name, detail="not run"))
        else:
            print(step_line(st["status"].upper(), name, st["duration"],
                            "%s  [%s]" % (st["summary"], st["toolchain"])))
    targets = rec.get("test_targets", [])
    by = {"pass": [], "fail": [], "missing": []}
    for n in targets:
        st = steps.get("test:" + n)
        by["missing" if st is None else ("pass" if st["status"] == "pass" else "fail")].append(n)
    print("tests %d targets: %d pass, %d fail, %d not run"
          % (len(targets), len(by["pass"]), len(by["fail"]), len(by["missing"])))
    for n in by["fail"]:
        print("      FAIL %s: %s" % (n, steps["test:" + n]["summary"]))
    for key, e in sorted(rec.get("byte_identity", {}).items()):
        print(step_line(e["verdict"].upper(), "byte-identity", e["duration"], bi_summary(e)))
    print("record: %s" % store.record_path(tree))
    print("logs:   %s" % os.path.join(store.path, "logs", tree))
    return EXIT_GREEN


# ---------------------------------------------------------------------------
# entry point
# ---------------------------------------------------------------------------


def build_parser():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("-C", dest="repo", default=SCRIPT_REPO,
                    help="the checkout to gate (default: the one this script lives in)")
    sub = ap.add_subparsers(dest="cmd")
    sub.required = True

    r = sub.add_parser("run", help="run the gates and record them")
    r.add_argument("--force", action="store_true", help="re-run steps already green")
    r.add_argument("--tree", help="gate this tree (hash or rev) in a store-owned worktree")
    r.add_argument("--merged-with", metavar="REF",
                   help="gate the tree HEAD would have merged with REF, in a store-owned worktree")
    r.add_argument("--budget", type=float, default=DEFAULT_BUDGET,
                   help="seconds this call may spend (0: no limit). Default %(default)s")
    r.add_argument("--byte-identity", action="store_true", help="also diff headless output against a base")
    r.add_argument("--base", help="the base commit (default: merge-base of HEAD and origin/main)")
    r.add_argument("--batch", action="append", metavar="JSONL",
                   help="extra batch configs (each with random_seed); repeatable")
    r.add_argument("--no-preset", action="store_true", help="drop the default preset")
    r.add_argument("--seeds", type=int, default=2, help="seeds per preset cell (default %(default)s)")
    r.add_argument("--logs", type=int, default=6, help="full logs+traces to diff (default %(default)s)")
    r.add_argument("--count", action="append", metavar="NAME=REGEX",
                   help="count log lines matching REGEX; zero fails as vacuous; repeatable")
    r.add_argument("--jobs", type=int, help="batch workers (default: free cores, at most 8)")

    v = sub.add_parser("verify", help="is there a green record for this tree?")
    v.add_argument("--require", action="append", choices=["byte-identity"])
    v.add_argument("--base", help="with --require byte-identity: the base it must be against "
                   "(default: the --merged-with ref, else origin/main; 'any' opts out)")
    v.add_argument("--tree", help="a tree hash, rev or record prefix instead of HEAD's")
    v.add_argument("--merged-with", metavar="REF", help="the tree HEAD would have merged with REF")

    s = sub.add_parser("show", help="print a record")
    s.add_argument("tree", nargs="?", help="tree hash, rev or prefix (default: HEAD's tree)")
    s.add_argument("--json", action="store_true")
    s.add_argument("--step", action="append", metavar="NAME",
                   help="print only this step (e.g. test:registration_audit); exit 1 unless it passed")
    return ap


def main(argv=None, runner=None):
    args = build_parser().parse_args(argv)
    if runner is None:
        runner = Runner()
        for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            signal.signal(sig, _end_children)
    try:
        if args.cmd == "run":
            return cmd_run(args, runner)
        if args.cmd == "verify":
            return cmd_verify(args, runner)
        return cmd_show(args, runner)
    except GateError as exc:
        print("REFUSED %s" % exc)
        return EXIT_REFUSED


if __name__ == "__main__":
    sys.exit(main())
