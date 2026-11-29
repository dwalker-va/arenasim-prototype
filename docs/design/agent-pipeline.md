# Agent Pipeline — ArenaSim Dispatch

Status: **v1 shipped 2026-09-05** (board + orchestrator protocol + Engineer role);
**Tester stage shipped** (card AS-1); **Release Manager stage shipped** (card AS-2);
**board moved off the claude.ai artifact onto a local MCP daemon** (card AS-153);
**milestone flow from v0.7** (card AS-174): cards land on `main`, the orchestrator
merges each approved PR, and the user reviews once per milestone, on a
review page the board builds, instead of card by card; **risk-tiered review**
(card AS-517): one gate record per tree (`scripts/gate.py`, AS-516), and a
Reviewer, a Tester or the orchestrator by the kind of round (*Review tiers*).

A lightweight kanban board drives autonomous agent sessions on the dev machine.
The board is the **source of truth for workflow state**; PRs are the source of
truth for code. GitHub issues are not used.

## The board

- **ArenaSim Dispatch** is a local service, `tools/dispatch-board/` (setup in
  its README and in CLAUDE.md, *Dispatch board MCP*). **One daemon** owns the
  board database and serves, on `127.0.0.1:7453`:
  - `/mcp` — MCP over Streamable HTTP, registered in `.mcp.json` as the
    `dispatch-board` `http` server. Every session — orchestrator, PM — talks to
    the same process through the `mcp__dispatch-board__*` tools.
  - `/` — the web UI: the six columns plus the archived toggle, drag between
    columns, the card drawer, answering a question, the attach-PR dialog, a
    milestone filter and a New milestone button. It is the artifact page
    ported, refreshing live as other writers change the board.
  - `/milestones/<name>` — a milestone's **review page** (see *The milestone
    loop*).
    Its tab icon is the game's own (`packaging/icon.svg` and PNGs, served in
    place from the checkout).
  - an event feed, which `dist/cli.js wait` blocks on (see *Waking the
    orchestrator*).
- The database is SQLite (WAL) at the **main checkout's** gitignored
  `.dispatch/board.db`, so every worktree sees one board.
  `node tools/dispatch-board/dist/cli.js export` writes the whole board as JSON
  — the backup, and the rollback path to an artifact board.
- The daemon is the user's to run (a terminal of its own), and it must be up
  before a session that uses it starts, or that session reconnects with `/mcp`.
- Localhost only, by design: there is no phone or remote access.

**All writes go through the daemon, which enforces versions and claims.** This
replaces the single-board-writer rule, which existed because the artifact was
last-writer-wins: one automated publisher was safe, several were not. The
daemon refuses what that rule used to prevent by convention:

- every card carries a `version`, and a write naming a stale one is **refused
  with the current card** — nothing is ever overwritten by a writer that had
  not seen the latest state. That includes the web UI's card drawer: its edits
  are based on the version it opened on, Save sends only the fields the user
  changed, and a write that landed meanwhile either survives untouched or
  refuses the save — the drawer then says what changed and the user chooses to
  keep their edits on the new version or discard them;
- a claim is **compare-and-set** (`claim_card`): of two sessions claiming the
  same card, exactly one wins and the other is refused, so a claim can no
  longer be double-spawned by overlapping reads;
- the column rules (the PR gate, the `in_progress` claim reset) hold for
  every writer, the web UI and MCP alike.

What that **relaxes**: a PM session may file cards itself with `create_card`
(the id is allocated by the daemon) and move its own scoping card, so the
`.claude/pm-outbox/` handoff becomes optional (see Roles). What it **does not**
relax: there is still **ONE orchestrator** spawning workers. The claim guard
stops a double spawn of one card, but a second orchestrator would still be
running the whole pipeline alongside the first — and its startup sweep would
release the first one's live claims (see Known limits). Workers (Engineer,
Reviewer, Tester, Release Manager) never write to the board; they report to the
orchestrator.

Every write names an **actor** — the writing session's tag (`orchestrator` for
the orchestrator, `board` for every web-UI gesture, e.g. `pm-AS-28` for a PM
session). It is recorded on the write's event, which is how a waiting session
ignores its own writes. Activity entries keep their `by` (defaulting to the
actor). **`orchestrator` is the orchestrator's tag alone:** its wait ignores
that tag, so a write any other session made under it would never wake the
orchestrator. The tag is caller-supplied — the daemon trusts localhost, it does
not authenticate — so this is a rule every session keeps, not one the daemon
enforces.

### State schema (tables)

The card document keeps the artifact's `schema: 1` fields and meanings, so
the protocol reads as it always has:

```json
{ "id": "AS-1", "title": "...", "body": "<spec>",
  "column": "backlog | needs_input | in_progress | review | merged | done | archived",
  "role": "engineer | tester | release-manager | pm",
  "priority": "P1 | P2 | P3",
  "links": [{"label": "PR #154 (prerequisite)", "url": "..."}],   (references only)
  "pr": {"number": 112, "url": ".../pull/112"} | null,             (the card's OWN PR)
  "worktree": "/abs/path/to/the/engineer/worktree" | null,
  "question": {"text": "...", "answer": "..."} | null,
  "agent": {"status": "working | done", "started": "ISO", "finished": "ISO", "name": "Engineer-AS-1"} | null,
  "released": "v0.2.0" | absent (release tag; set by the orchestrator when a release bundles the card),
  "cancelled": {"t": "ISO", "by": "user", "reason": "superseded by AS-190"} | absent (set by cancel_card only),
  "blocked_by": ["AS-276"] | absent (the cards this one waits on; reads add "waiting_on", the ones not yet merged),
  "milestone": "0.7" | null | absent, "iteration": 1 | 2 | ...,
  "area": "combat | visuals | ai | ui | tooling" | null,
  "summary": "<what changed, in a player's words>", "human_testing": "<the PR's steps, one per line>",
  "sweep": {"status": "done-on-card | deferred-to-milestone | none", "summary": "..."} | null,
  "gaps": "<what the card knowingly leaves out>",
  "rulings": [{"t": "ISO", "by": "user", "text": "...", "numbers": {"z": 5.2}}],   (append-only: record_ruling)
  "merge_sha": "<merge commit>", "merged_at": "ISO",                                 (set by mark_merged only)
  "from_feedback": [{"batch": "FB-3", "comment": "c2", "milestone": "0.7", "outcome": "filed | merged_into"}],   (set by triage_feedback only)
  "source": {"milestone": "0.7", "key": "card:AS-7", "card": "AS-7"},                (a card auto-filed by a review before batches)
  "activity": [{"t": "ISO", "by": "board | claude | orchestrator | engineer | tester | release-manager | pm | user", "msg": "..."}],
  "created": "ISO", "updated": "ISO" }
```

Stored as these tables:

| Table | Holds |
|---|---|
| `cards` | one row per card: the document above minus `activity`, its `version`, and `column`/`role` as indexed generated columns. Every write bumps `version` by one. |
| `activity` | one row per activity entry, **append-only** (triggers refuse UPDATE and DELETE). |
| `events` | one row per write — `cursor` (monotonic), `t`, `actor`, `kind` (`created`, `moved`, `edited`, `answered`, `claimed`, `claim_released`, `claim_finished`, `activity`, `body_appended`, `deleted`, `ruling`, `merged`, `cancelled`, `unblocked`, `milestone_created`, `milestone_updated`, `milestone_sweep`, `milestone_guide`, `milestone_closed`, `review_submitted`, `feedback_triaged`, `migrated`), `card`, `data` (a milestone's name in `data.milestone`). The wake-up feed. |
| `meta` | `next_id` and the id prefix — id allocation is the daemon's, so no caller keeps `nextId` — the board id, and `schema` (2; the daemon refuses any other until `migrate` has run). |
| `milestones` | one row per milestone: `name`, `status` (`open`, `in_review`, `released`), `created`, `released_at`, `tag`, `release_url`, `review_sha`, `sweep`, `submissions` (rounds submitted before feedback batches, with the cards each auto-filed), `first_id`/`end_id` (the card ids issued while it was open), `review_guide` (the review units `set_review_guide` wrote; part of the milestone document, so no schema change), and its own `version`. |
| `review_items` | one row per review-page tick (a checklist step, or a guide check keyed `guide:<unit>:<check>`) or feedback comment (also on a guide unit, `guide:<unit>`), keyed by milestone and item, each with its own `version`. |
| `review_batches` | one row per submitted review: `{id: "FB-<n>", milestone, t, by, comments: [{id, key, target, text, triage}]}` and its own `version`. A comment's `triage` is null (pending) until the orchestrator records `filed` / `merged_into` (with the card) or `no_action` (with a reason). Created on open — no schema change. |

`agent.name` is new: `claim_card` records the spawned agent's name there, so
the live-claim audit joins claims to live agents mechanically.

`pr` and `worktree` are new too. **`pr` is the card's own implementing pull
request; `links` are references** — a prerequisite PR that had to merge before
the card could start, the PR where a finding was made, a workshop page. The
review gate, the review spawn and the release bundle all read `pr`, never
`links`, so a reference can no longer pass for the card's own work.
**`worktree`** is the absolute path of the tree the card's branch is checked
out in (the Engineer's, never a reviewer's detached tree), so the user can `cd`
there and `cargo run --release`. It is informational: the daemon records and
shows it and never checks, creates or deletes the directory; a merged card's
tree may be long gone.

**Importing an artifact-era board migrates it.** A card without `worktree`
gets `null`. A card without `pr` gets it derived from its **hand-off record**:
activity entries by `engineer` whose message starts `READY` (the Engineer's
`READY_FOR_REVIEW — PR #N …`) or by `orchestrator` starting `ENGINEER DONE` /
`READY FOR REVIEW` (the orchestrator's record of that hand-off). The PR is the
first `PR #N` in each such entry. The orchestrator's move record counts too,
but only as `Moved: in_progress -> review. PR #N …` — the PR as the move's
immediate subject — because further into those entries a PR is usually a
reference (a merge order, a sibling card). One distinct `N` across a card's
hand-offs gives `pr`; none gives `null`; several give `null` and are listed as
ambiguous in the import report. The report also lists, by id, every non-pm
card left with `pr: null` while still in flight (`review`, `merged`, or
`done` without `released`) — those need a hand-set `pr` before the Tester or
the release can use them — and every hand-off entry that names more than one
PR, where the first was taken. Link labels are never read — "PR #206 (the authority
this would amend)" is a reference. The url is the card's own link to
`/pull/N` when it has one, else built from the board's single repository base
(the report lists those too). A state that already carries the fields (a
re-import of an export) keeps them. Archived cards
from the artifact era keep their legacy shapes (a bare-string `agent`, a
missing `priority`); `export` returns them exactly as imported.

**Migrating an AS-153 board (schema 1) to milestones (schema 2)** is
`dist/cli.js migrate`, with the daemon stopped: a full copy of the database
first (restoring it is the rollback), then, in one transaction, the milestone
tables, every `human_review` card moved to `merged` on no milestone with no
merge recorded (one activity line each; the orchestrator merges the PR if it
is still open and records it with `mark_merged`), one `migrated` event, and
`schema: 2`. Nothing else changes — the board id and every event cursor
survive, so a running monitor just reconnects. The daemon refuses to serve a
schema 1 database, and importing a schema 1 export applies the same move.

**Reading it costs little.** `list_cards` returns **summaries** — id, title,
column, role, priority, agent, pr, worktree, links, updated, released,
cancelled, milestone, iteration, area, blocked_by, version — never a body or activity, and leaves
`archived` out unless asked; `milestone` and `iteration` filter it. `get_card` is the
one call that returns a body, and `activity_limit` trims its log; `fields` picks
what it returns (`fields: ["activity"], activity_limit: 1` is the version and the
latest log line, without the body). That is the context fix: the artifact put
~15k tokens of page into the orchestrator on every read.

**Writing it costs little too.** A card write returns a **receipt** — `{id,
version, column, agent, updated}` plus only what that write produced (`mark_merged`
its `merge_sha`, `record_ruling` the ruling, `cancel_card` the cancellation,
`claim_card` the `worktree` it recorded) — never the body. The receipt's
`version` is what the next versioned write passes. `full: true` on any write
returns the whole card instead; read with `get_card` when you need the body.

### Column semantics

| Column | Meaning | Automation |
|---|---|---|
| `backlog` | written, not started | none |
| `needs_input` | agent blocked on the user; `question.text` holds the question | answering on the board moves the card back to `in_progress` with `agent: null` |
| `in_progress` | an agent should be / is working it | orchestrator spawns the card's role agent when `agent == null` |
| `review` | PR open, awaiting **review** at its tier (*Review tiers*) | orchestrator spawns the Reviewer or Tester on entry, or self-checks; APPROVE → the orchestrator merges the PR and `mark_merged` moves the card to `merged`; REJECT → back to `in_progress` with findings |
| `merged` | approved **and merged to `main`**, awaiting its milestone's review | none per card — the milestone review is the user's gesture (see The milestone loop) |
| `done` | merged, and its milestone **closed** (the user approved it) | bundled into the next release (see Release flow) |
| `archived` | shipped in a release (or was that release's trigger card), `released` holding the tag — **or** cancelled: retired with `cancel_card`, never shipped, `cancelled` holding why | none — terminal |

**Retiring a card that will not ship.** When the user drops a card, or it is
superseded, `cancel_card(id, reason)` — the drawer's *Cancel card* — moves it to
`archived` carrying `cancelled` instead of a release tag. It never reads as
shipped: the milestone review lists it under *Cancelled — not shipped* and
nowhere else, `close_milestone` neither waits on it nor returns it, and no
release bundles it. It is terminal; to take the work up again, file a new card.
The daemon refuses it for a card whose merge is recorded (that work is on `main`
and ships with its milestone) or that carries a release tag, and for a card
under a working claim — stop the agent and `release_claim` first. If the card
has an open PR, the orchestrator closes it (`gh pr close`); the card keeps `pr`
as its record. Prefer cancelling to deleting: a deleted card leaves the board
and its milestone's review with no trace of why.

**The `agent` field is the dedup guard, and the daemon enforces it.** Any
gesture that moves a card *into* `in_progress` (drag, edit, question answered —
or any `move_card`) sets `agent: null`, which means "needs a spawn". The
orchestrator takes the card with `claim_card` **before** spawning, and
`claim_card` is compare-and-set: it writes `agent: {status: "working", started,
name}` only if the card is claimable *at that instant* — `in_progress` with
`agent == null`, or `review` with `agent == null` *or* `agent.status == "done"`
(the Engineer's normal hand-off; `null` there is a claim reset by startup
recovery). A second claim is refused, so overlapping wakes can never
double-spawn, and a refused claim means "someone holds it — do not spawn".
`claim_card` is also the **only** way a claim is taken: a patch (`update_card`,
`move_card`) may set `agent` to `null` or close a `working` claim out to
`{status: "done"}`, and the daemon refuses any patch that sets `working` or
marks a card `done` that holds no working claim. The web UI never patches
`agent` at all; its one claim gesture is an explicit **Release claim** in the
card drawer (for a claim the user judges stale with no orchestrator running),
which is versioned, logged in the card's activity, and wakes the orchestrator
like any other gesture. A claim never ends silently: every write that changes
`agent` (a patch, or a move into `in_progress`) adds an activity line saying
whose claim was released or finished.
Bouncing a card from Review back to In Progress is therefore automatically a
respawn. **Scoping cards invert the guard's meaning:** nothing is ever spawned
for a `role: "pm"` card, so `agent: null` on one is a *resting state*, not a
spawn request, and stays `null` for the card's whole life. Step 2 skips pm
cards by role, and `claim_card` refuses them outright as a backstop.

#### The milestone loop

Work is planned, merged and reviewed in **milestones** ("0.7"): a release's
worth of cards, reviewed by the user once instead of card by card. Per-card
human review was the bottleneck, and per-card balance sweeps forced every
core-combat card to run serially.

- **`main` is the integration branch.** Each card lands there as soon as it is
  tested; release **tags** are the stable points the outside world relies on,
  so `main` may hold half of a milestone. Keep it green (the default `cargo
  test` passes) whatever else it holds. Feature or version branches only when
  two milestones run at once and ship independently.
- **Review still gates every card**, at the tier *Review tiers* sets. On APPROVE
  the **orchestrator merges the PR itself** and records it with `mark_merged`,
  which moves the card to `merged` with its `merge_sha`. Engineers, Reviewers and
  Testers still never merge.
- **Sequencing is the orchestrator's job**: dependencies, overlapping files,
  and sim changes that would invalidate each other's measurements.
- **Sweeps are deferred to one milestone sweep.** A card runs a balance sweep
  only when the sweep is needed to *decide* what to build (research — AS-125's
  trap behaviour), never to confirm a plain fix (AS-172, Warriors starting at 0
  rage). The card records where its sweep went in `sweep` (`done-on-card`,
  `deferred-to-milestone`, `none`); cheap correctness checks (byte-identity
  controls, pinned-gate re-records, small seeded spot checks) still happen per
  card. The milestone sweep's result goes on the milestone
  (`set_milestone_sweep`) and may itself produce feedback cards.
- **The review guide leads the review page.** The user reviews the milestone,
  not its cards, and many cards often point at one theme. So the orchestrator
  writes a **review guide** from the milestone's merged cards
  (`set_review_guide`): an ordered list of *review units*, each a theme
  ("Druid in a root", "Flare readability") with a stable `id`, a `title`, a
  one-paragraph `summary` (what changed and why it matters), 1-3 `checks` (a
  stable `id`, a short instruction, and optionally a `replay` config — the
  game's headless/replay match config as structured JSON) and the `cards` it
  covers. The page shows the units first, one tick per check, and folds
  everything below into a collapsed *Full detail*. A check's tick is keyed by
  its unit and check ids, so it **carries over** when the orchestrator rewrites
  the guide for the next round — unless the unit is marked changed
  (`changed_since`: a board time, usually the `merged_at` of the feedback card
  that changed it; ticks made before it are cleared) or the check is new. A
  milestone with no guide shows the detail as the page, saying so.
- **The detail** (the rest of the review page; `/milestones/<name>`, the same payload as
  `get_milestone`) builds itself from each card's structured fields, so the
  orchestrator never writes it by hand: *What changed* (each finished card's
  `summary`, grouped by `area`, with its card and PR), *What to check* (every
  line of every finished, uncancelled card's `human_testing` as one checklist, grouped by
  area for one sitting on one build, naming the `review_sha` or tag it applies
  to), *Your decisions* (every `ruling`, dated, with its numbers), *Balance*
  (the milestone sweep, and which cards deferred to it), *Known gaps and
  follow-ups* (each card's `gaps`, and every card filed while the milestone was
  open), and *Feedback*. Ticks and comments persist.
- **Feedback is one batch, triaged by the orchestrator.** A comment box sits on
  every guide unit and check, every change, every checklist step and the
  milestone as a whole, and Submit sits right below the guide. Submitting files
  **no card**: it saves every comment as one feedback batch on the milestone
  (each comment keeping what it was written on, as it read then) and records
  one `review_submitted` event naming the batch — with no comments when the
  user had no feedback, which is the approval. Comments overlap, and some are
  already answered, so turning them into work is a judgement, and it is the
  orchestrator's (*Triage a review* below). The review page shows every past
  comment with its outcome — the card it became, the card it was merged into,
  or why it needed nothing — or *pending* until the orchestrator records one.
- **The release** is cut from `main` after the user approves the milestone:
  `close_milestone` moves every merged card to `done`, and the Release Manager
  bundles them (see Release flow).

**The PR says what to look at — only when a person is needed.** Every PR ends with a
`**Human testing:**` line. It is the *inverse* of the banned Proof/Testing section: that
one lists what passed, this one lists what no machine could verify. A step is written
only for what a person must judge or check by eye — whether a visual reads clearly, a
feel or timing call, or real-device input — since `screencapture` and `osascript` are
permission-blocked on this machine and an agent cannot see pixels. A step never asks the
user to run something and confirm a test's own claim; a machine already checks that.
Each step is one or two sentences: what to look at, and what wrong looks like. A step
watched in a replay gives its config as data the milestone review guide can carry: the
replay config JSON (what `--replay` takes) on its own line directly after the step,
prefixed `replay:`. Otherwise the line reads `**Human testing:** Nothing needs human
testing` — written out rather than omitted, so a genuinely empty eyeball pass is
distinguishable from an author who never considered one. A qualifying clause may say
why ("— headless-only change"), but one that still asks for something ("…, but watch
the glow") makes the line a step, never a nothing-to-check.
The Engineer writes it; the review checks it both ways before APPROVE — a "nothing"
on a diff that changes something visible, and a step asking a person to confirm what a
test already proves, are each a finding; the orchestrator
copies it into the card's `human_testing`, one step per line with each `replay:` line
kept under its step, which is how it reaches the review checklist. An explicit "Nothing needs human testing" is copied as written:
the page lists that card as having nothing to check, never as a checkbox — and a
merged card with no `human_testing` at all is flagged as missing its steps. The user tests the milestone from one build of `main` (the
`review_sha`), not from each card's worktree.

**User decisions are rulings.** When the user decides something about a card —
in the orchestrator session, on a Needs Input answer, in review feedback — the
orchestrator records it with `record_ruling` (the text, and the numbers it turned
on), not as a body section or an activity line: rulings are what *Your decisions*
lists, and they are append-only.

**Board behaviour:** two columns keep their meaning for every writer, the web
UI's drag included. A card enters `merged` only through `mark_merged` (a plain
move is refused unless the card's merge is already recorded); a work card on
an unreleased milestone reaches `done` only through `close_milestone` (pm cards,
and cards on no milestone or a released one, move freely), and a work card
already in `done` cannot be put on an unreleased milestone, where that
milestone's release would list it without its review (to finish a card off its
milestone, move it to `done` with `milestone: null` in the move's patch); and a
card enters `archived` only with its release tag (`released`), or through
`cancel_card`. The PR gate AS-4 added
covers `review` and `merged`, and the daemon enforces it for every writer: a non-pm card cannot enter either column
without its own PR — `pr`, a pull-request URL (a `move_card` may set it in its
own `patch`) — and a card already there cannot have it cleared. Reference `links`
never satisfy the gate. In the web UI, dragging a card with no `pr` there opens the
attach-PR dialog, which sets `pr`; `role: "pm"` cards remain exempt. A card's face
shows its own PR apart from its references, its milestone and iteration, and, while
it is in `in_progress`, `review` or `merged`, its worktree with a copy button. A
merged card shows its merge commit, or "merge not recorded". The drawer edits a
card's milestone, area, summary and human-testing steps, and records rulings.

#### Scoping cards (`role: "pm"`)

A scoping card travels the same columns with different meanings. It ships no
code and spawns no agent: the work happens in an interactive PM session the
*user* opens (see Roles).

| Column | Meaning for a `pm` card | Automation |
|---|---|---|
| `backlog` | topic scoped, no PM session opened yet | none |
| `in_progress` | a PM session is actively refining the card with the user | **none** — the orchestrator never spawns for a pm card (step 2) |
| `needs_input` | the PM session has written its draft card specs to `.claude/pm-outbox/<card-id>.md` and is waiting on the user's agreement; `question.text` points at that file and says what is being asked | answering on the board returns the card to `in_progress` with `agent: null` — for a pm card that means "keep refining", not "respawn" |
| `review` | **skipped by design** — the user's agreement to the drafts *is* the review, and it happens inside the PM session | none |
| `merged` | **skipped by design** — a pm card carries no PR and has nothing to merge | none |
| `done` | the derived cards are filed on the board **and** the user agreed to them — *not* the work-card meaning of "merged" | excluded from release bundles, but stamped and archived alongside one (see Release flow) |
| `archived` | unchanged — terminal | none |

**The draft/agreement loop.** A scoping card cycles `in_progress` →
`needs_input` (a draft is in the outbox) → `in_progress` (the user wants
changes) → `needs_input` (the next draft) → … → `done` (the user agrees and the
cards are filed — by the PM session itself with `create_card`, or by the
orchestrator from the outbox). `needs_input`'s existing automation already
implements this — the return to `in_progress` with `agent: null` is exactly
"the user sent the draft back", and step 2's pm exemption guarantees no agent
is spawned to meet it. Agreement on the *first* draft is explicitly not
expected; the bounce is the normal path, not a failure. The final hop is
`in_progress` → `done` **directly**: a pm card never passes through `review` or
`merged`, because neither of the things those columns wait on — a Tester
verdict, a merge — exists for a card that ships no code.

**Review and Merged are skipped, not policed.** There is no Tester for card
text, and no PR to merge. A pm card misfiled into either column is already inert —
step 3 spawns a Tester only for a card carrying its own `pr`, `merged`
has no automation, `mark_merged` and `claim_card` refuse pm cards, and the PR
gate on both columns exempts them (AS-4). This documents a property the pipeline already
has; nothing new enforces it.

**Done means *filed*, not *written* — and not *merged*.** A scoping card is done
when its derived cards exist on the board and the user has agreed to them. An
outbox file alone is not done: AS-28's outbox was written 2026-09-06 and sat
unfiled with the card still in `backlog`. The work-card sense of `done` (the PR
is merged) simply does not apply — a pm card has no PR, which is also why release
bundles exclude it (see Release flow).

#### Writing a build card

These rules apply to every card a PM session or the orchestrator files. Each one is
here because a card broke it and cost a review round in the 0.9 build wave.

- **Point at the source of truth; don't restate its numbers.** A visual card cites
  its signed-off bench by URL, version and entry name ("the Life Tap entry of the
  baseline-kit bench, version …"). A mechanic card cites its client-data row or
  ruling. Copy a number into the card only when the card itself decides it, and then
  say so. AS-340 and AS-341 paraphrased their bench, got a mote shell and a puff alpha
  wrong, and the testers rejected the code for matching the card. **When a card and
  its source disagree, the source wins.**
- **A talent's stated value wins; its item-budget price is a sanity check.** The
  card's number is the value that ships, e.g. Sacred Duty +3% and Vitality +5% (user
  ruling, 2026-11-12, AS-462). The price that `talents.rs` computes at the class's
  reference combatant is reported for a designer to read. It is never a reason to
  change a value, and an engineer never derives a fraction to make a rank cost 11.
  The milestone sweep tunes values.
- **Known-silent visual tags name the BUILD card that will draw the visual**, never
  the scoping card that designed it. The audit's tag says who owes the visual.
- **A mechanism two cards need is one card's job, on the board.** When two cards
  need the same new mechanism (a triggered absorb, a haste scope, a choice menu),
  name the card that builds it and put that card in the other's `blocked_by`. A
  sentence like "whichever lands second reuses the first" is not enough: both ran at
  once and both built `triggered_absorbs.rs` (AS-421, AS-429).
- **Say which shared seams the card touches.** Name the shared files the card will
  edit: `talent_text.rs`'s exhaustive matches, `lands_silently_audit`'s rows, the
  `ItemId` enum and `items.ron` section a card appends to. The orchestrator orders
  merges by them (*Merging*). Adding content touches no encyclopedia snapshot, aura
  list or tier list: those draw a pinned catalogue, a file per engine aura family,
  and `item_tier`.

## The orchestrator

Any long-running interactive Claude Code session on this machine. It is the only
thing that spawns worker sessions; the board never does. Every board read and
write below is an `mcp__dispatch-board__*` tool call with `actor:
"orchestrator"`; `<main>` is the main checkout's absolute path (the session's
CWD flaps — see *Worktree discipline* — so never rely on a relative one).

**Refusals are answers, not errors to retry blindly.** `stale_version` means
the card changed since you read it: the refusal carries the current card's
receipt (its `version`, `column`, `agent`) — re-read what you need with
`get_card` and re-apply your change to that version. `claim_refused` means another claim holds the card:
do not spawn. `gate_refused` means a non-pm card is missing its own `pr`.

### Merging: rebase only when it buys something

Cards run in parallel. A PR does not rebase just because main moved.

- **Default.** When `git merge-tree` against current main is clean, the review
  verifies the gate record of that merged tree
  (`scripts/gate.py verify --merged-with origin/main`, on the PR head), and the
  orchestrator merges with a merge commit
  (`gh pr merge --merge --match-head-commit <full sha>`). Nothing is re-swept.
- **The merged tree's record includes Lint's two commands** — `cargo fmt --check` and
  `cargo clippy --all-targets -- -D warnings`, as `.github/workflows/lint.yaml` runs
  them. A record is keyed by tree, so a merge whose tree was already gated reuses it.
- **Merge on approve; hold what collides.** Main moving under an approved PR is the
  most expensive thing in a busy wave: every re-merge re-renders snapshots, re-runs
  about half an hour of gates, and often re-tests. AS-298 re-merged three times
  *after* its approval. So:
  - merge an approved PR the moment its verdict lands, before starting anything else;
  - when two cards in review touch the same shared seam, merge the one ready first and
    hold the other's final round until it lands (`blocked_by`, as AS-421 waited on
    AS-429);
  - tell every in-flight engineer whose card touches the seam that main moved, so it
    merges once, not once per landing.
- **Check a small round yourself.** When a round after an approval changes only a merge
  of main, docs or comments, the orchestrator checks the diff itself before merging.
  It diffs the head against `git merge-tree` of the last tested tree with current
  main, confirms the delta is what the engineer said, verifies the gate record of the
  merged tree (`gate.py verify --merged-with origin/main`), and merges with no review agent. A round that changes rule code gets
  the review its tier names, at DELTA scope (*Review tiers*, below).
- **Check for attribution lines before every merge:** `git log --format=%B
  origin/main..<head>` and the PR body, for `Claude-Session:`, `Co-Authored-By` or
  "Generated with". If any are present, don't merge. Getting rid of them needs a
  force-push, which is the user's call: offer a lease-guarded force-push of
  identical-tree copies (`--force-with-lease=<branch>:<full sha>`), and never let an
  agent rewrite history.
- **Rebase only for one of two reasons:**
  - a textual conflict;
  - the change that just landed touches the mechanism this PR measures: the same
    decision function, situation or play.

  The orchestrator makes that call at merge time and records which reason applied in
  the card's activity. After a rebase, re-run the gates and the byte-identity checks.
  Re-measure only for the second reason.
- **A sweep taken on an older base is still DIRECTIONAL evidence.** The combined effect
  of a milestone's changes belongs to the milestone sweep. Re-sweeping each card on
  every new base is not the job of its PR.
- **A dependency that remains goes on the board, not in the orchestrator's head.** The
  waiting card names the card it waits on in `blocked_by` (`update_card` patch
  `{blocked_by: ["AS-276"]}`), plus one activity line saying why. The board shows the
  card as blocked, and when the last card it waits on merges it records an
  `unblocked` event on it (actor `board-rules`, so it wakes the orchestrator's own
  monitor even though the orchestrator wrote the merge): its dependency is met. Where cards keep colliding in one seam, fix the seam so that work there
  can run in parallel (for example, the play pipeline). Don't serialize the cards.

### Waking the orchestrator

**When to arm the monitor.** Workers wake the orchestrator by themselves: every
Engineer, Reviewer and Tester completion arrives as a notification. In the 2026-11-07 build
wave the board monitor expired about 15 times and delivered nothing but the board's
own `unblocked` events, which the orchestrator had just caused. So arm it only when an
event can arrive from outside this session:
- the user is working in the web UI: dragging cards, answering a `needs_input`
  question, or submitting a milestone review;
- a PM session is filing cards.

Otherwise leave it off, and re-read the board on each worker completion. When it is
armed, the rules below apply.

A user gesture in the web UI (drag, edit, answer) — or another session's write
— must wake the orchestrator. The daemon records every write as an event with
a monotonic cursor, and `dist/cli.js wait` turns that feed into the shape
Claude Code's **Monitor** tool consumes: each stdout line becomes one
notification, lines within 200ms arrive as one, and a monitor expires after
at most 30 minutes (`timeout_ms` is capped at 1800000) and must be re-armed.

Arm it with:

```
Monitor({
  command: "node <main>/tools/dispatch-board/dist/cli.js wait --follow --since <cursor> --board <board> --ignore-actor orchestrator",
  description: "Dispatch board events",
  timeout_ms: 1800000
})
```

- Each event is one JSON line: `{"cursor": 42, "t": "...", "actor": "board",
  "kind": "moved", "card": "AS-7", "data": {"from": "backlog", "to":
  "in_progress"}}`. The orchestrator's own writes never appear
  (`--ignore-actor orchestrator`); user gestures (`actor: "board"`), other
  sessions' writes (a PM's `create_card`) and the events the board derives
  itself (`actor: "board-rules"`: `unblocked`) do.
- **On expiry, re-arm** with `--since` set to the `cursor` of the last line it
  printed (or the cursor you armed it with, if it printed none), and the same
  `--board`. Nothing is lost across the gap: events wait in the database, and
  the new monitor prints everything after that cursor at once.
- Take the starting cursor **before** the startup read
  (`node <main>/tools/dispatch-board/dist/cli.js head`, which prints
  `{"cursor": N, "board": "<id>"}`), then read, then arm from it — an event
  landing between the read and the arm is then replayed rather than skipped.
  (`--since head` means "from now" and has exactly that gap.)
- `--board` is the id of the database the cursor counts. Cursors restart when
  the board is re-created (a restore: export, fresh db, import), so a re-armed
  monitor that did not carry the id could read the new board's events as news
  past its old cursor; with it, the monitor notices the swap even though it was
  not running when it happened.
- If the daemon is down, the monitor prints `{"error": "daemon_unreachable",
  ...}` rather than going silent, keeps retrying, and prints `{"reconnected":
  true}` when it is back. Tell the user; the daemon is theirs to start.
- A cursor that no longer means anything is printed too: `{"error":
  "cursor_ahead", ...}` (the cursor is past the board's newest event) or
  `{"error": "board_replaced", ...}` (the daemon now serves a different
  database than `--board` names). The monitor resumes from the board's head;
  events between the two boards cannot be replayed, so **re-read the board**
  (run the wake steps) on either line, and carry the line's `board` into later
  re-arms.
- A notification is only a wake-up. Its line says what changed, but the steps
  below always re-read the board rather than acting on the line alone — several
  events can batch into one notification, and the board is the truth.

(`wait` without `--follow` prints the first batch and exits — the shape for
`Bash run_in_background`, one notification per arm. The orchestrator uses
`--follow`, which needs no re-arm per event.)

**Start one:**
1. Open a session at the repo (or a worktree).
2. Start the daemon with `npm --prefix tools/dispatch-board run serve`, which rebuilds
   `dist/` before serving. A `dist/` built before its source has moved serves an older
   board: on 2026-11-07 it was a month stale and refused `blocked_by` patches. If a
   daemon is already running, compare `dist/cli.js`'s mtime with the newest file
   under `src/`, and restart it if the build is older.
3. Confirm the daemon answers, and take the cursor and board id with `dist/cli.js
   head`, which prints `{"cursor", "board"}`.
4. If the `mcp__dispatch-board__*` tools are absent (the daemon started after the
   session did), ask the user to run `/mcp`.
5. Run the startup recovery below.
6. Arm the monitor from that cursor and board id (`--since <cursor> --board <board>`),
   but only when a board-only event is expected (*When to arm the monitor*).

**Becoming orchestrator (startup recovery).** Workers are in-process subagents,
so they die with the orchestrator session that spawned them — while their card
keeps its `agent: {status: "working"}` claim, which the dedup guard then reads
as "already being worked" forever. A fresh orchestrator has spawned nothing
yet, so **every `working` claim it finds at startup was made by a previous
session and is stale by definition** — no liveness probing is needed. (That
argument holds only under the single-orchestrator assumption — see Known
limits.) Therefore, before arming the monitor, `list_cards(column:
["in_progress", "review"])` once and sweep:

- Every `in_progress` card with `agent.status == "working"` (an Engineer or
  other role agent died mid-run): `release_claim(id, activity: <noting the
  recovery>)`. The normal spawn rule (step 2 below) then respawns it on this
  same pass.
- Every `review` card with `agent.status == "working"` (a Reviewer or Tester
  died mid-run): the same `release_claim`. The review-entry rule (step 3 below)
  then respawns it, since the card's `pr` is still set.

The sweep touches nothing else. `merged` and `done` cards are past their
agent work (no role runs on either); `needs_input` cards already carry
`agent: null` by protocol; and `archived`
cards are terminal with no automation — step 6 closes the trigger card's claim
when it archives it, so a lingering `agent: working` on an archived trigger
implies a crash mid-archival; either way `archived` is terminal, and the sweep
must leave it alone.

Then run the wake steps below against the recovered state.

**Orchestrator death + resume.** When the orchestrator session dies (terminal
closed, machine rebooted, session killed), its in-process workers die with it —
but their PRs and branches survive on GitHub, their worktree changes survive on
disk, and the board survives in the daemon, which is its own process. Two ways
back:

1. **First choice: resume the session.** `claude --resume` (or `--continue`)
   in the orchestrator's directory restores the session but **not** its
   monitor: re-arm it from the last cursor you processed, with the same
   `--board`, which replays every event since (or prints `board_replaced` if
   the board was re-created meanwhile).
2. **Fresh session as the new orchestrator.** In order:
   a. Confirm the old orchestrator session is actually dead (single-orchestrator
      rule — a live predecessor means stop here).
   b. Run *Start one* above: the cursor and board id, the startup-recovery
      sweep (every `working` claim is stale by definition), the live-claim
      audit, then the monitor (`--since <cursor> --board <board>`).

Either way, nothing that matters is lost with the process: the sweep re-spawns
workers from card state, and open PRs are re-discovered via `gh pr list`.

### Spawning: the cap, the brief, the re-test tier

**At most five workers at once**, Engineers, Reviewers and Testers together. In the
2026-11-07 wave, seven to nine pushed the load to about 100. Gates then ran past the
600 s tool limit and went to the background, two Engineers stalled waiting on them, and
when the weekly usage limit hit it stopped nine agents mid-run at once. Fewer workers
finish sooner. When the cap is full, a card that is ready to spawn waits. Take the
next in this order:
1. a review for a card in `review`, since it is the closest to merging;
2. an Engineer for a rejected card;
3. a new card, in the milestone's planned order.

**A brief is short, and cites rather than restates.** The house rules live in the role
definitions and in `docs/solutions/workflows/card-checklist.md`, which every role
applies; a brief that pastes them again costs a page on every spawn. A brief carries:
- the card id;
- for an Engineer: the worktree's absolute path, its branch, and the base SHA it is
  clean at;
- for a Reviewer or Tester: the PR, the head SHA, the main SHA to merge against, and,
  for a later round, the tree that was last reviewed (DELTA scope);
- the card-specific notes: the spec file (the card body and activity, written fresh
  before the spawn), what on main it builds on, the in-flight cards touching its seams,
  and any ruling not yet on the card;
- "Follow `.claude/agents/<role>.md` and `docs/solutions/workflows/card-checklist.md`."

A rule an agent breaks twice goes into its role file or the checklist, not into the
next brief.

**Review tiers.** The kind of round picks the review:

| Kind of round | Review |
|---|---|
| A sweep, an analysis, or anything that changes sim behaviour or the AI | FULL Tester (`.claude/agents/tester.md`), trusting the gate record |
| A visual or tooling card whose tests use the shared probe helpers | Reviewer (`.claude/agents/reviewer.md`); it may run on a smaller model |
| A test-only, comment-only, or merge-only round | Orchestrator self-check (*Merging*, "check a small round yourself") |

- **Every tier trusts the gate record.** The Engineer runs `scripts/gate.py run`
  (AS-516) on its head, and on the head merged with main when main has moved. The review
  runs `scripts/gate.py verify --merged-with origin/main`.
  - Gates are re-run only where that record is missing, RED, or short of the
    byte-identity the card needs, with `run --merged-with origin/main`. The verdict
    says so.
  - Exit 3 is a budget cut: re-run until 0 or 1.
  - A record holds only in the build environment it was made in. Worktrees under the
    main checkout share records; anywhere else, `verify` is RED and names what
    differs. That RED is an environment mismatch, not a code failure.
- **Scope is separate from tier.** A card's first round, and any round that changes rule
  code, is reviewed in full. A later round that fixes named findings is reviewed at
  DELTA scope: the findings, mutants on the changed code, the merged tree's record and a
  byte-identity spot check.
- **When in doubt, take the higher tier.** A visual card that also changes a sim system
  is FULL. A Reviewer that finds such a change opens its FINDINGS with `re-tier: FULL`;
  the orchestrator then spawns a FULL Tester rather than acting on that verdict.

**Pilot: the Reviewer tier, from 2026-11-28.** The next three visual cards are
reviewed on the Reviewer tier. For each, the orchestrator records on the card:
- the rounds it took;
- the agents spawned for it;
- whether the milestone review later found a defect that the review passed.

The baseline is the 0.9 visual cards: about 2.3 rounds a card, each round a full
Tester. Once the third card merges, the orchestrator reports the comparison to the user,
who decides whether the tier stays. Until then, a defect a Reviewer passed is a pilot
finding: note it on the card it was found on.

**Copy the full report onto the card.** On each Engineer, Reviewer or Tester completion,
append the report file it names to the card body with `append_to_body` (heading
`Engineer report r<N>`, `Reviewer report r<N>` or `Tester report r<N>`). Use the short
message for the board write. The next round's brief then points at the card body, and
nothing lives only in the orchestrator's context. If a message arrives truncated and
names no file, ask the agent for the file, not for the rest of the message.

**One report, sent once.** Every role sends its final report exactly once, as one short
message with the detail in the report file, and answers a later message with only what
is new. That is a requirement in each role's definition, not just an orchestrator
habit. Agents in 0.9 often sent the same report two or three times. If one still
arrives twice, act on the first and treat the copy as a no-op unless something in it is
new.

**On each wake** (a monitor notification, or a worker's completion). Every
versioned write passes the `version` of the card as you last read it — from
`list_cards`, `get_card`, or the previous write's receipt:

1. `list_cards()` — summaries of every non-archived card. `get_card(id)` only
   for a card you are about to spawn for (its body is the spec) or whose
   question/activity you need.
2. For every card with `column == "in_progress"` and `agent == null`, **except
   cards with `role: "pm"`** — a scoping card in `in_progress` is worked by an
   interactive session the *user* opens, the orchestrator never spawns for it,
   and its `agent` stays `null` permanently (see Scoping cards). Without this
   exemption the orchestrator would try to spawn a `pm` subagent, which does not
   exist as a role definition, and the documented fallback — a `general-purpose`
   subagent — cannot wait on user input, which is the whole reason PM work is an
   interactive session. The orchestrator may note the skip in the activity log
   (*"PM session expected; no agent spawned"*), but only when no such entry is
   already the card's latest (`get_card(id, activity_limit: 1)`): it wakes on
   every board event, and an unconditional append would spam the log for as
   long as the card sits there.
   a. `claim_card(id, name: <the agent's name, e.g. "Engineer-AS-7">,
      worktree: <the tree's absolute path, when you know it before spawning>)`
      **first**. If it is refused, someone holds the card: skip it, do not
      spawn. A later round's claim re-sets `worktree` when it runs elsewhere.
   b. Spawn the card's role agent via the Agent tool —
      `subagent_type: <card role>` (fall back to `general-purpose` carrying the
      role prompt from `.claude/agents/<role>.md` if the definition isn't
      loaded in this session), `isolation: "worktree"`, `name: <the claimed
      name>`, prompt = card id + title + full spec + any prior findings/answers
      from the activity log and `question.answer`. A `release-manager` card
      additionally gets the Done-card bundle in its prompt (see Release flow) —
      the agent does not read the board. Give it a worktree of its own for the
      card's branch, or refuse to reuse one whose branch is another card's —
      see *Worktree discipline*.
3. For every card matching **all three** of: `column == "review"`; **and**
   (`agent == null` **or** `agent.status == "done"`); **and** its own `pr` is
   set (`done` is the normal Engineer hand-off; `null` is a claim reset by
   startup recovery). Never pick a PR out of `links` — those are references.
   First pick the round's tier (*Review tiers*), and record it in the activity
   line. For an orchestrator self-check, do it now and act on its result as step 5
   does (`by: "orchestrator"`); otherwise:
   a. `claim_card(id, name: "<card id>-test")` for a Tester, or
      `"<card id>-review"` for a Reviewer, first — no `worktree`: the reviewer's
      tree is not the card's branch; refused means skip, as in 2a.
   b. Spawn it via the Agent tool — `subagent_type: "tester"` or `"reviewer"`
      (fall back to `general-purpose` carrying the role prompt from
      `.claude/agents/<role>.md` if the definition isn't loaded in this session),
      `isolation: "worktree"`, `name: <the claimed name>`, prompt = the brief
      (*A brief is short*, above) with `pr.url`. Same worktree allocation rule
      as 2b.
   A `review` card *without* a `pr` is not spawnable — it needs a human (or a
   board fix), so treat it like `needs_input`. (The daemon's PR gate makes
   that a pm card's state only.)
4. On an Engineer's completion notification, parse its `STATUS:` report and
   write the board accordingly:
   - `READY_FOR_REVIEW` → one `move_card(id, "review", patch: {pr: {url:
     <PR>}, worktree: <WORKTREE>, agent: {...agent, status: "done", finished:
     <now>}, human_testing: <the PR's **Human testing:** steps, one per line>,
     summary: <what changed, in a player's words>, area: <combat | visuals |
     ai | ui | tooling>, sweep: <where the card's sweep went>}, activity: <the
     SUMMARY>, by: "engineer")`. PR, tree, column, claim and the review-page
     fields change in the same write, so no interrupted turn can leave one
     without the others. `links` is untouched: the card's own PR is not a
     reference. FOLLOWUPS become backlog cards (`create_card`, on no milestone
     unless the user puts them on one). (Step 3 then starts the review on this
     same pass.)
   - `NEEDS_INPUT` → `move_card(id, "needs_input", patch: {question: {text:
     QUESTION}, agent: null, worktree: <WORKTREE, when the report has one>},
     activity: …)`.
   - `FAILED` → the same single `move_card` as NEEDS_INPUT, with the failure as
     the question text (same claim reset).
5. On a Reviewer's or Tester's completion notification, parse its `VERDICT:`
   report and write the board accordingly (`by: "reviewer"` or `"tester"`; the
   Reviewer's report has the same fields, with `TIER: REVIEWER`):
   - `APPROVE` → merge the PR (`gh pr merge <n> --merge`; the repo keeps merge
     commits), read its merge commit (`gh pr view <n> --json mergeCommit`), then
     one `mark_merged(id, pr: {url}, merge_sha, expected_version, activity:
     <the FINDINGS note>, by: <the role>)`: the card moves to `merged` and the
     review's claim closes in the same write, so an approved card never sits in
     `review` where step 3 would hand it back for review. A card on no
     milestone has no review to wait for: move it `merged` → `done` in the same
     wake, so the next release bundles it. The Engineer,
     Reviewer and Tester contracts still forbid *them* from merging. If the PR no longer
     merges cleanly (`main` moved under it), do not merge: `move_card(id,
     "in_progress", append: {heading: "Merge conflict — <date>", text: "PR #N no
     longer merges into main: merge main, resolve, re-run scripts/gate.py run"})`,
     and step 2 respawns an Engineer on the same branch.
   - `REJECT` → one `move_card(id, "in_progress", append: {heading: "<Reviewer
     or Tester> findings — <date>", text: <the FINDINGS verbatim>}, activity: …,
     by: <the role>)`. The findings (the next Engineer's spec addendum) and the move
     land in the same write, so no interrupted turn can leave findings appended
     to a card still in `review` under the review's claim. Entering
     `in_progress` sets `agent: null` itself — step 2 then spawns a fresh
     Engineer, who receives the findings as part of the spec.
   - A malformed report (no parseable `VERDICT:`) → `move_card(id,
     "needs_input", patch: {question: {text: <the raw report>}, agent: null})`;
     never guess a verdict.
6. On a Release Manager's completion notification, parse its `STATUS:` report:
   - `RELEASED` → for every card in `CARDS:`, `move_card(id, "archived",
     patch: {released: <TAG>})`; the release-manager trigger card itself (if
     the run was card-triggered) is archived like the bundled cards — the same
     `move_card` with `released: <TAG>` — with one extra step the bundled cards
     don't need: close out its claim in the same write (`patch.agent:
     {...agent, status: "done", finished: <now>}` — the trigger entered
     `in_progress` under a `working` claim; archiving without closing it would
     leave a dangling `working` with no `finished` timestamp), appending the tag
     + release URL as activity (`by: "release-manager"`). It never parks in
     `done`: a release run produces no PR, so a trigger card left in `done`
     would block every subsequent bundle. Any `done` `role: "pm"` card without a
     `released` field is stamped and archived on the same pass for the same
     reason, even though it was never bundled (see Release flow).
   - `NEEDS_INPUT` / `FAILED` → same handling as the Engineer's (step 4): the
     triggering card (if the run was card-triggered) goes to `needs_input` with
     the question or failure text; a user-requested run just surfaces it to the
     user. Either way, no board changes to the bundled Done cards — they stay
     in `done` for the next attempt.
   - A malformed report (no parseable `STATUS:`) → treat like `FAILED`: the
     triggering card (if the run was card-triggered) goes to `needs_input` with
     the raw report as the question text, naming the run; a user-requested run
     surfaces it to the user the same way. Never guess whether the release
     happened; the bundled Done cards stay in `done` untouched.
7. On a `review_submitted` event (the user submitted a milestone review):
   `data.batch` names the feedback batch and `data.comments` counts it. A
   batch with no comments is the user approving the milestone: close it and
   release it (see *Running a milestone*). Otherwise triage it (*Triage a
   review*, below) — the submission filed nothing, and nothing is filed until
   you do.
8. Cards the *user* must see promptly (needs_input) warrant a mention in the
   orchestrator session's next visible message.

**Running a milestone.** Milestone writes are versioned like card writes (the
milestone's own `version`; `get_milestone` / `list_milestones` return it).

1. **Plan.** `create_milestone(name)` when the user scopes a release; file its
   cards with `milestone` (or set it with `update_card`). Cards are iteration 1.
2. **Build.** The wake steps above, card by card: each lands on `main` through
   `mark_merged` and waits in `merged`. Sequence the cards; defer sweeps.
3. **Sweep.** Once every card is merged, run the milestone sweep if any card
   deferred to it (`balance.deferred` in `get_milestone`) and record it with
   `set_milestone_sweep(summary, link: <the committed doc or CSV>)`.
4. **Write the review guide.** Read `get_milestone` and group its merged cards
   into themed review units — one per thing the user would judge in one look,
   however many cards it took — and write them with
   `set_review_guide(name, guide: {units}, expected_version)`. Each unit's
   checks say what to watch and what wrong looks like, drawn from the cards'
   `human_testing`; give a check a `replay` config when a seeded headless match
   shows it — the page gives that check a ▶ that opens the replay in the game
   client (the daemon launches the main checkout's `target/release/arenasim`,
   so build it at `review_sha` before handing the review over). A card with nothing to check still belongs to the unit its change
   is part of.
5. **Hand it to the user.** `update_milestone(status: "in_review", review_sha:
   <origin/main HEAD>)` — the build the checklist applies to — and give the user
   the review page, `http://127.0.0.1:7453/milestones/<name>`. Do not restate
   its contents: the page is the review.
6. **Iterate.** Each submission with feedback is triaged into the next
   iteration's cards (step 7 above, *Triage a review*); they go through the
   same pipeline and land in `merged`, and the review page shows them. Before handing the page back, rewrite the guide
   (step 4) from `guide.units` as `get_milestone` returns them: keep every unit
   and check id that still applies, so its tick carries over; set a unit's
   `changed_since` to the `merged_at` of the newest card that changed it, so its
   ticks reset; give a new check a new id. Repeat 3-6 on the new work until a
   submission comes back empty, or the user says the milestone is done.
7. **Close and release.** `close_milestone(name, expected_version)` moves every
   merged card to `done` in one write (refused while any card on the milestone is
   unfinished — finish it, or move it to the next milestone) and returns the
   cards for the release bundle; spawn the Release Manager with them (Release
   flow). On `RELEASED`, archive the bundle as usual and record the release on
   the milestone: `update_milestone(tag, release_url)`.

**Triage a review.** A submitted review is one feedback batch, and turning it
into work is the orchestrator's job — the board files nothing on its own,
because comments overlap and some need no card at all.

1. **Read the whole batch first.** `get_feedback_batch(id)` (or
   `list_feedback_batches(pending: true)` to find any left untriaged — check it
   on startup too). Read every comment against its `target` — the guide unit or
   check, card, checklist step or milestone it was written on, as the user saw
   it — before filing anything.
2. **Merge overlaps.** Comments that describe one problem (a unit comment and
   a check comment on the same delay; the same complaint on two cards) become
   one card. Fold a comment into an in-flight card that already covers it
   rather than filing a duplicate.
3. **Drop what is already handled.** A comment already fixed on `main`, already
   answered by the guide or a ruling, or not asking for a change needs no card
   — record why.
4. **File only the cards that are needed.** `create_card` on the milestone at
   the next `iteration`, its body quoting the comments it answers (and the
   source card's PR as a reference link, where there is one). Ask the user
   (`needs_input`) only where a comment needs a product decision.
5. **Record every comment's outcome.** `triage_feedback(id, triage:
   [{comment, outcome, card?, reason?}], expected_version)`: `filed` with the
   card it became, `merged_into` with the card that answers it, or `no_action`
   with a one-line reason. One write can cover the whole batch, and it links
   each named card back (`from_feedback`). Leave no comment pending: the review
   page shows the user what became of each one, and *pending* reads as
   ignored. Then sequence the new cards into `in_progress` like any other
   work.

**Live-claim audit — every wake, not just startup.** Steps 2a and 3a claim
before spawning, so a turn interrupted between the two leaves `agent: working`
on the board with no agent ever spawned — under a *live* orchestrator, where
startup recovery never fires because there was no restart. So on each wake,
before processing the steps above, the orchestrator audits the `working`
claims on `in_progress` and `review` cards (the same two columns the startup
sweep covers — never `archived`) against its actual live agent list (the
agents addressable in this session), joining on `agent.name`: any `working`
claim with no matching live agent is a dropped spawn — respawn it (run the
spawn half of step 2b/3b under the existing claim) or `release_claim(id, name:
<that name>)` and let the normal spawn rules pick it up on the same pass.
Claims with a matching live agent are untouched.

**Writing cards as Claude:** `create_card(title, body, role, priority?, actor:
<your session tag>, by: "claude")` — the daemon allocates the id and the card
lands in `backlog`. Any session may do this, a PM session included (see Roles);
it is also how the orchestrator files specs a PM session left in the outbox.

## Worktree discipline

A session's worktree pin **flaps between tool calls**: the process CWD can move to
another card's tree mid-run, with no warning and no gesture from the agent. Why it
flaps is a harness question outside this repo; the pipeline's job is to survive it.
In a single day's session it fired 15+ times across at least four engineers, and
both ways it goes wrong have already happened:

- **A lost commit** — a write lands in another card's tree. `card-AS-60-dual-wield`
  was assigned to one Engineer and re-checked-out onto `card/AS-68-trap-dispellers`
  by a second session that had made no worktree of its own. It is still there, and
  still being written to: its HEAD moved under the fix's own author, mid-review.
- **A stale pass** — a Tester read another tree's files and nearly graded them as the
  PR's, caught only by re-fetching each one via `gh api` at the PR head SHA.

Everything below follows from that one mechanism, and is not re-argued per rule.

**The spawn requirement — allocate a worktree per card, or refuse to reuse one.**
Before spawning a role agent for a card, the orchestrator either creates a worktree
of its own for that card's branch, or — if it hands over a tree that already exists
— confirms that tree's `git branch --show-current` equals the card's branch and
refuses the spawn otherwise. **This is the orchestrator's defect, not an agent's:**
the spawn path today hands an agent whatever tree happens to be current, and handing
over a tree sitting on another card's branch *is* the collision, at the one moment it
is still cheap to prevent. The rules below teach agents to survive the fault; this is
the half that stops it happening.

There is **no orchestrator code in this repo** — the orchestrator is an interactive
Claude Code session following this document — so this is a written requirement to
check compliance against, not an implemented mechanism, and nothing enforces it.

**Checking it** means joining `git worktree list` against the board's live cards: each
one's worktree is on *that card's branch and no other*. The join is the whole check,
and it only runs where a card→tree mapping exists — most trees are harness-named
`agent-a<hash>`, which records no card, so branch name is the only handle and the check
says nothing about the rest. When this was written the live list held 49 worktrees, 27
of them `agent-a<hash>` and 16 detached, and the check **failed** for at least three:
`card-AS-60-dual-wield` sitting on `card/AS-68-trap-dispellers` (the incident above,
still live and still being committed to), `card-AS-101-same-role-beats` on
`card/AS-103-banter-vocab-tokens`, and `as87` on `as97/shaman-weapon-damage`. Nothing
had asked for the requirement yet — that is the point of writing it down.

**The rules — every agent, every run.**

1. **Every command names its tree.** `git -C <absolute worktree path> <cmd>`, and the
   same for anything else that reads the tree
   (`cargo --manifest-path <abs>/Cargo.toml ...`). Pinning the tool to the tree in the
   same process as the action fails loudly against a wrong path, where a bare command
   fails silently against a wrong tree.
2. **Know which tree you are in before anything that writes** — commit, reset,
   checkout, push; the push is the one that loses *other people's* work, but it is the
   earlier writes that do the damage locally. `pwd` alone will not tell you: it reports
   the flapped location, not your tree's branch. A detached HEAD **in your card's
   worktree** means stop and recover; a second tree kept deliberately detached for
   before/after baselining is not a fault. (A Tester's or Reviewer's whole checkout is detached by
   sanctioned fallback, so it pins on the PR head SHA, and its trigger is *before it
   measures and again before it reports* rather than a push it never makes. See
   `.claude/agents/tester.md` and `reviewer.md`.)
3. **The push precondition.** Immediately before pushing, confirm that
   `git -C <abs> branch --show-current` equals the card's branch **and**
   `git -C <abs> rev-parse HEAD` equals the SHA the verification actually ran on. If
   either has moved, **discard the measurement and re-run the gates** rather than
   reasoning about whether the move could have mattered. AS-87's Engineer re-ran after
   a move and was right to, even though its evidence later showed the earlier run had
   been on the correct commit.
4. **The check cannot itself be a git command.** After a drift the guard inverts: it
   refuses a correct `git -C <the right tree>` and a `cd` to it, while permitting a
   bare `git` against the wrong one — so `branch --show-current`, the obvious check, is
   exactly what you may be unable to run. It also refuses anything it cannot *prove* is
   not git, which is a wider net than it sounds: one Tester's `for` loop over `git -C`
   came back "too complex to verify", and AS-117's own run was refused for a heredoc
   whose only offence was containing the word and for a `sed` the guard could not rule
   out. **Keep every check a single plain command.** What always works is reading the tree's
   own files, which the guard does not mediate: `<abs>/.git` gives the gitdir, and
   `<gitdir>/HEAD` gives the branch or SHA. Use `gh api` for the remote side. That read
   is the identity check — not a fallback to it.

**When it happens anyway — re-pin the session first.** Once the CWD has drifted, the
guard refuses *both* obvious ways back: a correct `git -C <the right tree>` and a `cd`
to it. So the first move is **`EnterWorktree` at your worktree's explicit path**, which
re-pins the session; only then re-attach with `git -C <abs> checkout <branch>` (the
branch ref usually survives — a rebase moves the ref before HEAD can be disturbed) and
re-run the gates. Treat `EnterWorktree` as an **observed** remedy, not a guarantee: it
is what worked for AS-68's run and repeatedly during AS-117's own, and no one has
tested where it fails.

Rule 4's file read and `EnterWorktree` are the two halves of this and neither
substitutes for the other: the read is guard-immune but tells you **only where you
are**, and `EnterWorktree` is the one that gets you out.

**When local git stays refused, report BLOCKED. Never route around it.** Building a
commit through the GitHub Git Data API skips local hooks, authors through the `gh`
credentials, and is a guard bypass. Auto mode flagged one Engineer that did this
(AS-291), so it is not an option. Report `NEEDS_INPUT` with the refusal text. The
orchestrator then re-spawns the agent.

**The guard belongs to the harness, not the repo.** The refusal text ("This agent is
isolated in the worktree `<path>`, but this command redirects git to the shared
checkout via -C ...") is written by Claude Code's worktree isolation. No repo hook
produces it: `.claude/settings.json` holds only a PostToolUse commit reminder,
`settings.local.json` and the user settings hold no PreToolUse hook, and no enabled
plugin registers one. So the pin cannot be fixed from this repo. The guard is right
when its pinned path is your own tree, and it calls *every* other path, sibling
worktrees included, "the shared checkout".

**What was reproduced (AS-345, 2026-10-17).** An Engineer spawned with worktree
isolation from an orchestrator sitting in `card-as162-druid-control`, plus one
worktree-isolated subagent spawned from that Engineer, ran `pwd`, a bare `git`,
`git -C <own tree>`, `git -C <parent tree>` and `git -C <orchestrator tree>` over
several calls each. Both guards stayed pinned to their **own** trees every time.
Own-tree git ran, and every other tree was refused. The AS-291 pin onto the
orchestrator's tree **did not reproduce** in this shape, so it is intermittent
and not caused by nesting alone. One process-global leak *was* visible, though.
Both agents' session-start `gitStatus` snapshot named `card/AS-358-ice-barrier-visual`.
That branch is checked out in neither agent's tree nor the orchestrator's. It
belongs to a sibling Engineer spawned around the same time. The harness records
an agent's "current tree" from state that concurrent spawns share. The AS-291 pin
fits that race: the guard took a tree that was current *when the agent was
spawned*, not the agent's own tree.

**Workaround: check the pin first, and re-spawn on a wrong one.** An agent's first
command is `git -C <own tree> status`. If it is refused, and the refusal names a
tree that is not the agent's, the pin is wrong from the start. `EnterWorktree` did
not move it in AS-291, so the agent reports `NEEDS_INPUT` with the refusal text
before doing any work. The orchestrator then re-spawns it, ideally when no other
spawn is in flight, since a spawn that does not overlap another one has nothing to
race. Running the orchestrator from the main checkout does not help: a pin that
leaks onto the main checkout refuses own-tree git just the same.

**Scope.** This section is about *losing commits*. The same flap has a second
consequence — a headless run reading another tree's **assets** and silently measuring
the wrong content — which the rules here do not address and which needs its own fix
(a binary run beside its own pinned assets). Keep the two apart: one costs work, the
other costs a result you believed.

## Roles

- **PM** — a **dedicated interactive session** the user opens for scoping and
  product discussions that span many user-paced turns. Not the orchestrator
  session (scoping turns would interleave with orchestration updates and
  scroll or compact out of history) and not a spawned subagent (workers cannot
  wait on user input). A `role: "pm"` scoping card is the handoff: its body
  carries the full context; the PM session reads the board and the relevant
  files, refines with the user for as long as needed, and ends with the
  derived cards filed on the board. PM sessions do not spawn engineers; their
  actionable output is card text, not code.

  **Starting one.** The start gesture is the same as an engineer card's: the
  **user drags the scoping card into In Progress**. The only difference is who
  opens the session — a human, because step 2 skips pm cards and the
  orchestrator never spawns one. So the PM session's *first* turn reads the
  board (`get_card`) and, if its card is still in `backlog`, asks the user to
  drag it. From there the card follows the draft/agreement loop in Scoping
  cards, and is done only once the derived cards are filed on the board and the
  user has agreed to them.

  **The handoff.** A PM session writes to the board directly, through the
  daemon, with its own actor tag (e.g. `pm-AS-28`): once the user agrees, it
  files the derived cards with `create_card` and moves its scoping card to
  `done` itself. Its writes wake the orchestrator like any other session's, so
  there is nothing to relay. The `.claude/pm-outbox/<card-id>.md` file
  (gitignored: working files, not repo content) is now **optional** — still
  the right home for a long draft the user is asked to agree to (the
  `needs_input` question can point at it), and the fallback when the daemon is
  down: the user tells the orchestrator ("AS-25 scoping is done"), which reads
  the file and files the cards itself.
- **Engineer** — `.claude/agents/engineer.md`. Isolated worktree → PR, whose description
  states what a human must check (see The milestone loop). Reports
  `READY_FOR_REVIEW / NEEDS_INPUT / FAILED` in a fixed format, with the tree hash
  of its green `scripts/gate.py` record.
- **Reviewer** — `.claude/agents/reviewer.md`. The Reviewer tier (*Review tiers*):
  an adversarial review scoped to the diff, read and verify only. Verifies the gate
  record of the head merged with main instead of re-running the gates, re-reads the
  card and the source it cites, plants mutants on every new rule, call site and
  claimed property, checks every claim in the PR body against code or data, and
  applies the checklist. Reports the Tester's `VERDICT:` format with `TIER:
  REVIEWER`, in one message under about 1,500 characters.
- **Tester** — `.claude/agents/tester.md`. The FULL tier. Verification only: no
  Edit/Write tools by definition. Checks out the card's PR in its own isolated
  worktree (detached fetch), verifies the merged tree's gate record, runs the
  probe/snapshot suites the diff touches (movement probes, registration audit,
  layout/egui snapshots) and measures what the card claims, and does
  an independent review of the diff (correctness, repo conventions,
  byte-identity constraints, missing registrations) plus a check that the PR's
  human-testing statement is present, true, and asks a person only for what a
  person must judge. Reports a machine-parsed
  `VERDICT: APPROVE | REJECT` with a PR URL and FINDINGS; on APPROVE the
  orchestrator merges the PR and marks the card merged, where it waits for the
  milestone review; on REJECT the card goes straight back to In Progress
  (findings appended to the spec, `agent: null`). Never fixes the Engineer's
  work, never merges, never pushes.
- **Release Manager** — `.claude/agents/release-manager.md`. Bundles the Done
  cards the orchestrator hands it into a tagged GitHub release: verifies each
  listed PR is merged to the `origin/main` HEAD it will tag, drafts
  **player-facing** notes grouped by what a player experiences — no card ids, no
  PR links, no pipeline section — with the standing install section from
  `packaging/release-notes.md` appended verbatim, picks the next `v0.x.y` tag
  from the existing scheme, and publishes with `gh release create --target
  <verified sha>`. Bash/Read/Grep/Glob only — it writes no repo files (notes go straight
  through `gh`), never merges, never pushes branches, never touches the board.
  Reports `RELEASED / NEEDS_INPUT / FAILED` in a fixed format; board archival
  of the bundled cards — and of the trigger card, when the run was
  card-triggered — is the orchestrator's job (see Release flow).

## Release flow

A release is cut from `main` when the user approves a milestone: closing it
moves its cards to Done (see *Running a milestone*), and Done cards are what a
release bundles.

**Requesting a release.** Either the user asks the orchestrator directly (the
normal end of a milestone), or a card with `role: "release-manager"` is dragged
to In Progress (the normal step-2 spawn path then fires). Both routes converge
on the same spawn.

**What the orchestrator passes.** The Release Manager cannot read the board, so
the orchestrator assembles the bundle from board state and puts it in the spawn
prompt: every card in `done` without a `released` field **and without
`role: "pm"`**, each as its id, title, its own PR (`pr.url`), and the
Engineer's SUMMARY from the activity log. Two kinds of card are excluded by
construction:

- A **release-manager trigger card** — the current run's trigger sits in
  `in_progress`, and every previous run's trigger was stamped and archived with
  its bundle (see post-release archival below).
- A **scoping card** (`role: "pm"`) — it ships no code and carries no PR, so
  handing it to the Release Manager would trip the missing-PR blocker on a
  card that cannot satisfy it. It is stamped and archived with the release
  anyway (below), just never bundled.

So this rule only ever collects work cards, each of which has a PR. An empty
bundle is not spawnable — tell the user there is nothing to release.

**The bundle's shape is not the notes' shape.** The ids and PR links travel in
the bundle so the Release Manager can verify each PR is merged and in the tagged
HEAD — they are verification *input*, and nothing in the bundle's structure
implies a section, a heading or a bullet in the published notes. v0.3.0 shipped
with a card id on every bullet and a `## Pipeline & tooling` section listing
twelve of them because that separation was not stated anywhere; it now is, in
the agent's contract (items 1 and 2).

**The bundle is correct by construction.** A work card reaches `done` only
through `close_milestone`, which moves `merged` cards — each merged by the
orchestrator and recorded by `mark_merged` — so every work card the bundle picks
up already has its PR in `main` (the list `close_milestone` returns is the same
set). The Release Manager's merged-and-ancestor check is a genuine safety net
that should never fire. If it ever does, a card reached `done` ahead of its
merge: fix that card (or merge its PR), never release around it.

**What the agent does** (`.claude/agents/release-manager.md` is authoritative):
verifies each listed PR is `MERGED` and its merge commit is an ancestor of the
`origin/main` HEAD it records; drafts player-facing notes — Steam-patch-note
register, grouped by what a player experiences, with no card ids, no PR links
and no pipeline section, and the standing install section from
`packaging/release-notes.md` appended verbatim; picks the next tag by inspecting
`git tag` / `gh release list` (pre-1.0 semver — minor bump for any feature in
the bundle, patch for fix-only; `v0.1.0` if the repo had no version tags); and
publishes with `gh release create <tag> --target <verified sha>`. The tag push
triggers `.github/workflows/release.yaml`, whose idempotent create step reuses
the agent's release (notes survive) and attaches the platform binaries — the
release is public for a few minutes before its assets land, which is expected.
Any unmerged PR, tag collision, or empty bundle is a NEEDS_INPUT, never a
silent drop. The merged-and-ancestor check guards the merge from the far side:
merging is the **orchestrator's** step (no worker role merges), and a card is
bundled only after its milestone closed — so an unmerged PR in a bundle means a
card reached `done` early, not that it is simply waiting its turn. The agent's NEEDS_INPUT naming it is the prompt to
correct the board (or merge the PR) and re-request the release.

**Post-release board archival — orchestrator, not agent.** On a `RELEASED`
report the orchestrator sets `released: <tag>` on every bundled card and moves
it to `column: "archived"` (off the Done column; the card and its history stay
in board state). A card-triggered run's trigger card gets the identical stamp —
`released: <tag>`, `column: "archived"` — plus the claim closeout
(`agent.status: "done"`, `agent.finished: <now>`; see step 6) — so it is never
left in `done` to leak into the next bundle, nor archived with a dangling
`working` claim. **Scoping cards are stamped from the other side:** every
`done` `role: "pm"` card without a `released` field gets the same
`released: <tag>` + `column: "archived"` treatment on the same pass, even
though it was never in the bundle — so Done stays clean and no pm card lingers
to be re-considered by a later run. The `released` field is also the dedup
guard for the *next* bundle: only Done cards without it are release candidates.

## Known limits

- **One orchestrator at a time.** The startup-recovery argument — "every
  `working` claim found at startup is stale by definition" — is only true
  because a fresh orchestrator has spawned nothing yet *and no other session
  has either*. A second orchestrator starting while the first still has live
  workers would read those live claims as stale, release them to `agent:
  null`, and duplicate-spawn every card the first orchestrator is already
  working. The daemon's compare-and-set claim stops two claims on one card; it
  cannot stop a sweep that deliberately releases a live claim, and nothing
  records which orchestrator a claim belongs to. The protocol simply assumes one
  orchestrator session exists at a time, and the user must not start a second
  while one is running.
- Workers are in-process subagents: they die if the orchestrator session dies
  (their worktree changes survive). The stale `agent: working` claim they leave
  behind is handled by the next orchestrator's startup recovery sweep (see
  *Becoming orchestrator*), which resets it so the normal spawn rules respawn
  the card — but until an orchestrator session connects, the card simply sits
  claimed.
- Wake-up needs a live monitor. If no orchestrator session is open — or its
  monitor expired and was not re-armed — gestures simply queue up as events and
  board state until one arms a monitor from its last cursor (which replays
  them) or reads the board.
- The daemon is a single point of failure by design: while it is down, the
  MCP tools fail, the web UI shows a banner, and `wait` prints
  `daemon_unreachable`. No state is lost — the database is on disk — and
  `export` works without it.
- Localhost only: one human and a few sessions on one machine, not a team, and
  no phone or remote access.
