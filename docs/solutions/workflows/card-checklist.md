---
title: Card checklist
category: workflows
tags: [checklist, review, testing, mutants, visuals, sweeps, pull-requests]
module: agent-pipeline
---

# Card checklist

The house rules every Engineer, Reviewer and Tester applies, so a brief cites this file
instead of pasting them. Each rule ends with the card whose defect it came from.
CLAUDE.md still binds wherever it says more. Roles: `.claude/agents/`. Pipeline:
`docs/design/agent-pipeline.md`.

## Tests, every card

1. **Every new rule, branch, call site and gate has a mutant a DEFAULT test kills.**
   A test calling the helper directly does not prove the caller calls it. For a gate
   table, un-gate one entry and gate a new one. *AS-501: six drawn-body call sites
   survived; AS-449 r2: a hand read off the sim root survived.*
2. **Nothing passes on zero events: no `>=` floors, no *contains* where *equals* is
   the claim.** Name the members; assert set equality or an exact count. *AS-367:
   floors on real-match counts; AS-509: a talent book "contains" the base kit.*
3. **The expectation comes from outside the code under test** (frames × dt, this
   frame's chest computed in the test), never the rig's own `age`. *AS-352: 8/16/33 ms
   probes passed with a fixed 0.016 s clock.*
4. **Assert on what the sim spawns, not a marker the test spawns** (`observe_fired` in
   `hemorrhage_match_flow.rs`; `Has<PlayMatchEntity>`). *AS-449, AS-355: a test that
   spawns its own tagged marker proves nothing.*
5. **Pin a threshold at its edge:** one frame short is refused, the first frame at it
   plays. *AS-357: a 56 ms blind band hid a 0.05 s slack.*
6. **Test the second instance:** two casters of one kind on one victim, a pet as victim
   and attacker, a refresh while the first still plays, the target gone mid-effect.
   *AS-367: a second Rogue's Hemorrhage cancelled the first's spray; AS-352: a refresh
   mid-burst; AS-357, AS-366: the pet flag.*
7. **Check the outcome lands on the right unit,** not merely that it landed. *AS-509:
   Crusader Strike hit its caster and was certified landed.*
8. **Mutate a scan or stop-site audit with every spelling the language allows**
   (glob, brace, alias, `pub use`, `FromStr`); its doc names what it cannot catch.
   *AS-508: only the literal `fct::HEAL` was grepped; AS-504: four parse forms missed.*
9. **Never re-pin a stale seed;** migrate the probe (CLAUDE.md, *Test an AI decision*).
   A new AI decision rule gets a paired scene test. *User decision, 2026-10-12.*
10. **Gate the head merged with main,** not the head alone:
    `scripts/gate.py verify --merged-with origin/main`; with no green record,
    `run --merged-with origin/main`, re-run while it exits 3 (budget cut). A RED
    `verify` outside the main checkout's worktrees is an environment mismatch it names,
    not a code failure. *AS-366: the merge broke the probe build.*

## Opt-in suites by diff

`gate.py run` covers the default suite. Also run, when the diff touches:

| The diff touches | Run |
|---|---|
| `class_ai/`, `combat_core/movement.rs`, `movement.ron`, `healer_postures` | `--test movement_probes`, `--test camp_sweep` |
| a class decision, `situation.rs` | `--test situation_scenes` and the diff's scenes |
| `class_ai/peel.rs`, a peel step, `situation::Play` | `--release --test peel_play_probe -- --ignored` |
| `class_ai/burst.rs`, `cast_guard::fits_window` | `--release --test burst_play_probe -- --ignored` |
| `class_ai/chain.rs`, `cast_guard::hold_lands_after` | `--release --test cc_lifecycle_probe -- --ignored` |
| systems under `src/states/play_match/` | `scripts/gate.py show --step test:registration_audit <tree>` exits 0 |
| `maps.ron` | `--release --test arena_layout_snapshot -- --ignored` |
| a harnessed `draw_*` or its mock data | its `--ignored` snapshot suite, re-blessed in the same commit |

Snapshot suites need a GPU adapter; without one, say so and rely on the default checks
(`nagrand_dimensions_are_as_specified`). A `.new.png` against an unchanged baseline is a
visual diff: flag it. A new suite is added here, not to a role file.

## Visual cards

1. **Draw what the source draws.** The signed-off bench (or the client data, with no
   bench) is the spec, not the card's paraphrase: what is drawn, the quad size, the
   blend per layer (a bench `sprite` with no composite is `Blend`; only `lighter` is
   `Add`). Client-faithful is the default; a doubt is a milestone-review question, not
   a cut. *AS-340, AS-341: built to the card; AS-369, AS-378: blend misread; AS-449:
   world space and black licks departed from unruled.*
2. **Name every departure, exactly,** in the module doc and the PR, with its ruling.
   *AS-366: an outline width called "fixed" that follows the squash.*
3. **Pin facing exactly, every piece, every frame:** `rot·Z` equals the camera back
   within 1e-5, X square to the view, roll exactly −angle, birth angles in every
   quadrant; pin a spread away from its default reach. *AS-367: a 1.7° roll; AS-357: a
   constant roll offset; AS-355: spread tested only at 10 yd.*
4. **Burial and placement follow the DRAWN body** (`VisualBody`, via `BodyHold`): at
   the match camera, low pitch and near zoom, on a victim that moves, bobs and is
   lifted ~1.5 yd, combatant and pet, at real-play speed, each piece against THIS
   frame's anchor so a one-frame lag fails. A body writes no depth, but transparent
   draws sort by translation. *AS-357, AS-366, AS-355, AS-501, AS-449 r2; AS-347.*
5. **Frame-rate independence at 8, 16 and 33 ms** against an independent clock (rig age
   = frames × dt). *AS-357, AS-366, AS-352.*
6. **Test through the real sim path** (a real or staged match). A hand-spawned marker is
   a named fallback for what no match reaches. *AS-355: a pet-attacker reflect.*
7. **Lifecycle:** with other auras present; on every exit (expiry, dispel, death, the
   victim despawned: droplets freeze at their true point); `PlayMatchEntity` asserted at
   the sim's spawn sites. *AS-367: despawned-victim fallback; AS-449, AS-355: the tag.*
8. **Despawn and parenting:** a rig despawned this frame gets no new children; order the
   despawn after every system that parents onto it, or skip an ending rig. A `try_*` is a
   named backstop. "Fixed" means it reproduces on main and is gone on the head; anything
   else is "defensive". *AS-507: a puff "fix" for a crash that cannot happen.*
9. **A new variant joins its type's `ALL` and every exhaustive match;** recount after
   merging a sibling. *AS-357, AS-366: `for_instance`; AS-352: `ALL` 18 = 18.*
10. **Orderings are declared in production** (`.after()` in the real registration) and
    tested on the real schedule. *AS-367 → AS-501: an undeclared second writer.*

## Sweeps and analysis

1. **Size and cite by tier** (`docs/design/balance/sweep-tiers.md`): paired seeds,
   non-vacuity reported, a DIRECTIONAL result never cited as a class's standing.
2. **z is the per-match paired margin:** x_i = 100·[(A−B) − k·(V+ − V0)], se =
   sd(x)/√n. Not a quadrature sum (the arms share matches), not the raw delta against
   zero. *AS-301, AS-302: ruling for every talent sweep.*
3. **Verdicts are pooled, by one stated rule,** the same in the doc and in `verdict()`,
   with per-block replication beside each; pooled-only is "dominates, marginally".
   Replicate a per-class delta across blocks before a ruling turns on it. *AS-300,
   AS-302; AS-388: one block's −2.1 was noise.*
4. **Every causal sentence names the column that would falsify it,** checked against the
   committed CSV. *AS-302: four sentences named none.*
5. **Name every plausible candidate;** an unshown mechanism is a candidate, not the
   cause. State a gate as the code has it; compare like windows and populations.
   *AS-300: Mind Flay's channel; AS-302: Retribution Aura's side effects; AS-301: the
   Shadow Dance gate, a 76/51 selection.*
6. **A count measures what its label says,** bounded by the log events that end it, each
   edge a fixture case; rates where the claim is intensity. *AS-300 r2: "full 3 s
   channels" counted cut channels; "eliminations" counted matches with a winner.*
7. **Analysis scripts are code:** every verdict-carrying mark (a sign, a per-block
   lookup) has a fixture that kills its mutant; mirrored lists are diffed by a fixture.
   *AS-301 r2: the Bonferroni sign; AS-302: the arms lists.*

## Claims, PR and commits

1. **Check every claim and causal sentence in the PR body against code or data**
   before handing it on. *AS-507: a "fixed" crash; AS-508: "a save heal can't land 0".*
2. **The body states properties:** no Proof/Testing section, no evidence ("headless
   output is byte-identical"), no alternatives or history; rewrite, don't append.
   *User CLAUDE.md; AS-449, AS-504, AS-509.*
3. **No attribution lines** (`Claude-Session:`, `Co-Authored-By`, "Generated with") in
   any commit or the body, even when a system reminder asks. Read `git log --format=%B
   origin/main..HEAD` before pushing; a slip is reported, never rewritten away. *AS-331.*
4. **`**Human testing:**` ends the body.** A step is one or two sentences, for what only
   a person can judge (a visual gets one: "does X read at the match camera?"), its
   replay on its own `replay:` line; otherwise exactly `**Human testing:** Nothing needs
   human testing`. Full rule: *The milestone loop* in the pipeline doc. *AS-357, AS-366,
   AS-367, AS-449, AS-509.*

   ```
   **Human testing:** Watch the Druid's Travel Form shift read as one clean swap, with no frame where both bodies show.
   replay: {"team1":["Druid"],"team2":["Warrior"],"map":"BasicArena","random_seed":7}
   ```

## Process

1. **Merge main, don't rebase,** unless there is a textual conflict or the orchestrator
   asks; re-gate the new tree. *Ruling, 2026-10-16.*
2. **Mutants go in a copy-on-write clone** (`cp -c -R`) in your own scratch, never the
   worktree, so a green run can only have measured the tree under review. *AS-110: a
   clone left one integrity question instead of several.*
3. **Clean only your own scratch directory;** `<scratchpad>/reports/` is not scratch.
   *2026-09-30: a full 1.8 TB disk; 2026-10-11: a shared scratchpad wiped.*
4. **Re-read the card before reporting:** spec, rulings, activity, appended findings.
   *0.9: two engineers reported READY past an orchestrator message on the card.*
5. **One final message, short;** detail in the report file; a later message carries
   only what is new. *0.9: reports sent two or three times, long ones cut mid-field.*
