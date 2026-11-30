//! AS-521 — Devour Magic heals its Felhunter every time it devours, whether
//! or not the Felhunter carries an aura of its own.
//!
//! `update_auras` removes an empty `ActiveAuras`, so a Felhunter wearing no
//! aura has none; `process_dispels` used to look the heal's target up through
//! a query that required one, and dropped the heal silently. Staged here: a
//! Warlock slowed by a held Mage's Frostbolt, its Felhunter at half health
//! beside it. The Felhunter devours the slow as the gates open and heals for
//! a tenth of its maximum health — bare, and (the pair) wearing an aura that
//! does nothing, for the same amount. Under a healing cut it is healed for
//! the cut amount: the heal still lands through `apply_healing`, with the
//! Felhunter's auras. The control lands no slow: nothing is devoured, and the
//! Felhunter is not healed.
//!
//! The same lookup reads the teams the Unstable Affliction backlash compares:
//! a bare Felhunter that devours an enemy's Unstable Affliction off its
//! Warlock takes the backlash, and one that devours its own Warlock's does
//! not.

mod common;

use arenasim::headless::{FrameObservation, HeadlessMatchConfig, Stage, Unit};
use arenasim::states::play_match::components::{Aura, AuraType, Combatant, DispelType, PetType};
use arenasim::states::play_match::AbilityType;
use common::staged::{play, Played};

const LOCK: Unit = Unit::new(1, 0);
const FELHUNTER: Unit = Unit::pet_of(1, 0);
const FOE: Unit = Unit::new(2, 0);
const FELHUNTER_ID: &str = "Team 1 Felhunter #1";
const DEVOURED: &str = "[DEVOUR] Frostbolt removed from Team 1 Warlock #1";

/// A stun no damage breaks, for `secs`.
fn held(secs: f32) -> Aura {
    Aura {
        effect_type: AuraType::Stun,
        duration: secs,
        break_on_damage_threshold: -1.0,
        ability_name: "Staged Stun".into(),
        ..Default::default()
    }
}

/// An armor buff of nothing, for `secs`: an aura that changes nothing.
fn inert(secs: f32) -> Aura {
    Aura {
        effect_type: AuraType::ArmorIncrease,
        duration: secs,
        magnitude: 0.0,
        break_on_damage_threshold: -1.0,
        ability_name: "Staged Inert".into(),
        ..Default::default()
    }
}

/// A healing cut to `remainder` of every heal, for `secs`, that no dispel
/// takes (so the Felhunter devours the Warlock's slow, not this).
fn healing_cut(remainder: f32, secs: f32) -> Aura {
    Aura {
        effect_type: AuraType::HealingReduction,
        duration: secs,
        magnitude: remainder,
        break_on_damage_threshold: -1.0,
        ability_name: "Staged Cut".into(),
        dispel_type: DispelType::Physical,
        ..Default::default()
    }
}

/// The staged match. `slowed`: the Mage's Frostbolt lands on the Warlock, so
/// the Felhunter has something to devour. `wearing`: an aura the Felhunter
/// carries.
fn devour(slowed: bool, wearing: Option<Aura>) -> Played {
    let config = HeadlessMatchConfig {
        team1: vec!["Warlock".into()],
        team2: vec!["Mage".into()],
        random_seed: Some(521),
        max_duration_secs: 2.0,
        ..Default::default()
    };
    let mut stage = Stage::new()
        .place(LOCK, -10.0, 0.0)
        .place(FELHUNTER, -8.0, 2.0)
        .place(FOE, 30.0, 0.0)
        .aura(FOE, held(7.0))
        .world(|world| {
            let e = FELHUNTER.entity(world);
            let mut c = world.get_mut::<Combatant>(e).unwrap();
            c.current_health = c.max_health * 0.5;
        });
    if let Some(aura) = wearing {
        stage = stage.aura(FELHUNTER, aura);
    }
    if slowed {
        stage = stage.land(LOCK, AbilityType::Frostbolt, FOE);
    }
    play(config, stage)
}

/// The Felhunter as each staged frame observed it.
fn felhunter_frames(played: &Played) -> Vec<&arenasim::headless::runner::ObservedCombatant> {
    played
        .staged_frames()
        .map(|f: &FrameObservation| {
            f.combatants
                .values()
                .find(|c| c.team == 1 && c.pet_type == Some(PetType::Felhunter))
                .expect("the Felhunter")
        })
        .collect()
}

/// What the Felhunter's devour did: (its heal lines' amounts, the health it
/// gained over the staged frames, a tenth of its maximum health, whether it
/// wore any aura on a staged frame).
struct Devoured {
    devours: usize,
    heals: Vec<String>,
    gained: f32,
    tenth: f32,
    wore_an_aura: bool,
}

fn read(played: &Played) -> Devoured {
    let frames = felhunter_frames(played);
    let first = frames.first().expect("a staged frame");
    let last = frames.last().expect("a staged frame");
    let prefix = format!("[DEVOUR] {FELHUNTER_ID} heals for ");
    Devoured {
        devours: played.log.lines().filter(|l| l.contains(DEVOURED)).count(),
        heals: played
            .log
            .lines()
            .filter_map(|l| {
                let at = l.find(&prefix)? + prefix.len();
                let rest = &l[at..];
                Some(rest[..rest.find(' ')?].to_string())
            })
            .collect(),
        gained: last.current_health - first.current_health,
        tenth: first.max_health * 0.10,
        wore_an_aura: frames.iter().any(|c| !c.aura_types.is_empty()),
    }
}

/// A bare Felhunter — no aura on any staged frame, so no `ActiveAuras` —
/// devours its Warlock's slow and is healed for a tenth of its maximum
/// health: the log says so, and its health rises by that much.
#[test]
fn a_felhunter_with_no_aura_is_healed_by_its_devour() {
    let played = devour(true, None);
    let d = read(&played);
    assert!(!d.wore_an_aura, "the Felhunter wore no aura");
    assert_eq!(d.devours, 1, "one devour:\n{}", played.log);
    assert_eq!(
        d.heals,
        vec![format!("{:.0}", d.tenth)],
        "one Devour Magic heal:\n{}",
        played.log
    );
    assert!(
        (d.gained - d.tenth).abs() < 1e-3,
        "the Felhunter gained {} health, its heal {}",
        d.gained,
        d.tenth
    );
}

/// The pair: the same Felhunter wearing an aura that does nothing is healed
/// exactly as much.
#[test]
fn a_felhunter_wearing_an_aura_is_healed_the_same() {
    let bare = read(&devour(true, None));
    let played = devour(true, Some(inert(7.0)));
    let d = read(&played);
    assert!(d.wore_an_aura, "the Felhunter wore its aura");
    assert_eq!(d.devours, 1, "one devour:\n{}", played.log);
    assert_eq!(
        d.heals,
        vec![format!("{:.0}", d.tenth)],
        "one Devour Magic heal:\n{}",
        played.log
    );
    assert_eq!((d.gained, d.heals), (bare.gained, bare.heals));
}

/// A Felhunter under a healing cut to half is healed for half its devour's
/// heal: the cut applies, as to every heal.
#[test]
fn a_felhunters_devour_heal_meets_its_healing_cut() {
    let played = devour(true, Some(healing_cut(0.5, 7.0)));
    let d = read(&played);
    assert_eq!(d.devours, 1, "one devour:\n{}", played.log);
    assert_eq!(
        d.heals,
        vec![format!("{:.0}", d.tenth * 0.5)],
        "one Devour Magic heal, cut to half:\n{}",
        played.log
    );
    assert!(
        (d.gained - d.tenth * 0.5).abs() < 1e-3,
        "the Felhunter gained {} health, half its heal {}",
        d.gained,
        d.tenth
    );
}

/// The control: no slow on the Warlock, so nothing is devoured and the
/// Felhunter's health does not move.
#[test]
fn with_nothing_to_devour_the_felhunter_is_not_healed() {
    let played = devour(false, None);
    let d = read(&played);
    assert_eq!(d.devours, 0, "no devour:\n{}", played.log);
    assert!(d.heals.is_empty(), "no heal:\n{}", played.log);
    assert_eq!(d.gained, 0.0);
}

// ---------------------------------------------------------------------------
// The Unstable Affliction backlash, on a bare Felhunter
// ---------------------------------------------------------------------------

const FOE_FELHUNTER: Unit = Unit::pet_of(2, 0);

/// A Warlock with Unstable Affliction on it, cast by `caster`, its bare
/// Felhunter at its side; the enemy Warlock and its Felhunter held across
/// the arena. Returns the log.
fn devour_affliction(caster: Unit) -> Played {
    let config = HeadlessMatchConfig {
        team1: vec!["Warlock".into()],
        team2: vec!["Warlock".into()],
        random_seed: Some(521),
        max_duration_secs: 2.0,
        ..Default::default()
    };
    let stage = Stage::new()
        .place(LOCK, -10.0, 0.0)
        .place(FELHUNTER, -8.0, 2.0)
        .place(FOE, 30.0, 0.0)
        .place(FOE_FELHUNTER, 32.0, 2.0)
        .aura(FOE, held(7.0))
        .aura(FOE_FELHUNTER, held(7.0))
        .land(LOCK, AbilityType::UnstableAffliction, caster);
    play(config, stage)
}

const AFFLICTION_DEVOURED: &str = "[DEVOUR] Unstable Affliction removed from Team 1 Warlock #1";
const FELHUNTER_BACKLASH: &str = "[BACKLASH] Team 1 Felhunter #1 takes ";

/// An enemy's Unstable Affliction devoured by a bare Felhunter backlashes on
/// the Felhunter: the backlash reads both teams, the bare dispeller's too.
#[test]
fn a_bare_felhunter_that_devours_an_enemys_affliction_takes_the_backlash() {
    let played = devour_affliction(FOE);
    // Bare until the backlash silences it.
    let frames = felhunter_frames(&played);
    let before_backlash: Vec<_> = frames
        .iter()
        .take_while(|c| !c.aura_types.contains(&AuraType::Silence))
        .collect();
    assert!(
        !before_backlash.is_empty() && before_backlash.iter().all(|c| c.aura_types.is_empty()),
        "the Felhunter wore no aura before the backlash"
    );
    let devoured = played
        .log
        .lines()
        .filter(|l| l.contains(AFFLICTION_DEVOURED))
        .count();
    assert_eq!(devoured, 1, "one devour:\n{}", played.log);
    assert!(
        played.log.lines().any(|l| l.contains(FELHUNTER_BACKLASH)),
        "the backlash hit the Felhunter:\n{}",
        played.log
    );
}

/// The pair: its own Warlock's Unstable Affliction, devoured, does not
/// backlash.
#[test]
fn a_felhunter_that_devours_its_own_warlocks_affliction_takes_no_backlash() {
    let played = devour_affliction(LOCK);
    assert!(
        felhunter_frames(&played)
            .iter()
            .all(|c| c.aura_types.is_empty()),
        "the Felhunter wore no aura"
    );
    let devoured = played
        .log
        .lines()
        .filter(|l| l.contains(AFFLICTION_DEVOURED))
        .count();
    assert_eq!(devoured, 1, "one devour:\n{}", played.log);
    assert!(
        !played.log.contains("[BACKLASH]"),
        "no backlash:\n{}",
        played.log
    );
}
