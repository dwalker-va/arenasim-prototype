//! Audits that `InstantAbilityFired::is_spawned_for` matches the real spawn
//! sites in the source.
//!
//! That list is the seam between combat code and the animation sandbox: the
//! sandbox runs neither the class AIs nor `instant_landings.rs`'s `QueuedInstantAttack`
//! drain, so it spawns the marker itself for exactly the abilities the list
//! names. The sandbox's own test asserts every LISTED ability previews.
//!
//! It cannot assert the converse. A `commands.spawn((InstantAbilityFired {..}))`
//! added to a class AI without being added to the list is invisible to any
//! runtime check — the ability simply never previews and its signature never
//! fires there, with nothing failing. This scans the source the way
//! `tests/registration_audit.rs` scans it for unregistered systems.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use arenasim::states::play_match::abilities::AbilityType;
use arenasim::states::play_match::ability_config::AbilityDefinitions;
use arenasim::states::play_match::components::InstantAbilityFired;

/// Files that legitimately spawn the marker, and are therefore scanned.
///
/// `animation_sandbox/playback.rs` is deliberately excluded: it spawns the
/// marker DERIVED from the list, so including it would make this circular.
const SPAWN_SOURCES: &[&str] = &[
    "src/states/play_match/instant_landings.rs",
    "src/states/play_match/class_ai/interrupts.rs",
    "src/states/play_match/class_ai/mage.rs",
    "src/states/play_match/class_ai/rogue.rs",
    "src/states/play_match/class_ai/paladin.rs",
    "src/states/play_match/class_ai/warrior.rs",
    "src/states/play_match/class_ai/hunter.rs",
    "src/states/play_match/class_ai/priest.rs",
    "src/states/play_match/class_ai/priest_holy.rs",
    "src/states/play_match/class_ai/priest_shadow.rs",
    "src/states/play_match/class_ai/warlock.rs",
    "src/states/play_match/class_ai/shaman.rs",
];

/// Abilities that reach the marker through `instant_landings.rs`'s generic
/// `QueuedInstantAttack` drain rather than by name. The drain spawns one marker
/// for whatever ability was queued, so the scan cannot see these literally.
const VIA_DRAIN: &[AbilityType] = &[
    AbilityType::MortalStrike,
    AbilityType::Ambush,
    AbilityType::SinisterStrike,
    AbilityType::CrusaderStrike,
    AbilityType::Hemorrhage,
];

/// Abilities that reach the marker through the interrupt system
/// (`class_ai/interrupts.rs`'s `fire_interrupt`, run by `check_interrupts`),
/// which selects the ability per class at runtime — the spawn site names
/// `interrupt_ability`, not a literal, so the scan cannot see these either.
/// Guarded by `the_interrupt_gestures_are_spawned_and_gated` below.
const VIA_INTERRUPT: &[AbilityType] = &[AbilityType::Pummel, AbilityType::Kick];

/// The Warlock's curses, which reach the marker through `warlock.rs`'s
/// `try_cast_curse`: one site for all four, naming its `curse` parameter,
/// which `try_spread_curses` picks per enemy at runtime. Guarded by
/// `the_curse_gestures_are_spawned_by_the_one_curse_site` below.
const VIA_CURSE: &[AbilityType] = &[
    AbilityType::CurseOfAgony,
    AbilityType::CurseOfWeakness,
    AbilityType::CurseOfTongues,
    AbilityType::CurseOfExhaustion,
];

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
}

fn all_abilities() -> Vec<AbilityType> {
    AbilityDefinitions::default()
        .iter()
        .map(|(a, _)| *a)
        .collect()
}

fn listed() -> Vec<AbilityType> {
    all_abilities()
        .into_iter()
        .filter(|a| InstantAbilityFired::is_spawned_for(*a))
        .collect()
}

/// Resolves the ability named at a spawn site, which is rarely a literal.
///
/// Call sites bind the ability first (`let kidney_shot = AbilityType::KidneyShot;`
/// then `ability: kidney_shot`), including via field shorthand, so the scan has
/// to walk BACKWARD from the spawn for the nearest binding of that name. A
/// file-wide map would be ambiguous — `rogue.rs` binds `ability` three separate
/// times, once per ability it can use.
///
/// `None` means the name resolves to no local binding, which is the generic
/// `QueuedInstantAttack` drain forwarding a runtime value.
fn resolve_ability(src: &str, before: usize, name: &str) -> Option<String> {
    if let Some(variant) = name.strip_prefix("AbilityType::") {
        return Some(variant.trim().to_string());
    }
    let needle = format!("let {name} = AbilityType::");
    let idx = src[..before].rfind(&needle)?;
    let tail = &src[idx + needle.len()..];
    let variant: String = tail
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!variant.is_empty()).then_some(variant)
}

/// Every ability named in an `InstantAbilityFired { .. ability: X .. }` spawn.
fn scanned_spawn_sites() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for rel in SPAWN_SOURCES {
        let src = read(rel);
        for (idx, _) in src.match_indices("InstantAbilityFired {") {
            let tail = &src[idx..];
            let end = tail.find("},").unwrap_or(tail.len().min(400));
            let block = &tail[..end];
            let Some(a) = block.find("ability:") else {
                // Field shorthand (`ability,`) — the binding is named `ability`.
                if block.contains("ability,") {
                    if let Some(v) = resolve_ability(&src, idx, "ability") {
                        found.insert(v);
                    }
                }
                continue;
            };
            let expr = block[a + "ability:".len()..]
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if let Some(v) = resolve_ability(&src, idx, &expr) {
                found.insert(v);
            }
        }
    }
    found
}

#[test]
fn every_spawn_site_is_listed_in_is_spawned_for() {
    let scanned = scanned_spawn_sites();
    assert!(
        !scanned.is_empty(),
        "the scan found no spawn sites at all — it has broken, not passed"
    );
    let names: BTreeSet<String> = listed().iter().map(|a| format!("{a:?}")).collect();
    for name in &scanned {
        assert!(
            names.contains(name),
            "{name} spawns an InstantAbilityFired but is missing from \
             InstantAbilityFired::is_spawned_for, so the animation sandbox will \
             never preview it and its signature will never fire there"
        );
    }
}

#[test]
fn every_listed_ability_has_a_spawn_site() {
    // The other direction: a name left behind after its spawn site was removed
    // makes the sandbox preview something a real match never shows.
    let scanned = scanned_spawn_sites();
    for ability in listed() {
        if VIA_DRAIN.contains(&ability)
            || VIA_INTERRUPT.contains(&ability)
            || VIA_CURSE.contains(&ability)
        {
            continue;
        }
        let name = format!("{ability:?}");
        assert!(
            scanned.contains(&name),
            "{name} is listed in is_spawned_for but no spawn site names it"
        );
    }
}

#[test]
fn the_drain_abilities_still_queue_instant_attacks() {
    // The ones that reach the marker generically. If one stopped pushing a
    // QueuedInstantAttack it would drop out of the pipeline silently, and the
    // scan above cannot see it because the drain forwards a variable.
    let all = format!(
        "{}{}{}",
        read("src/states/play_match/class_ai/rogue.rs"),
        read("src/states/play_match/class_ai/warrior.rs"),
        read("src/states/play_match/class_ai/paladin_retribution.rs")
    );
    for ability in VIA_DRAIN {
        let name = format!("{ability:?}");
        assert!(
            all.contains(&format!("AbilityType::{name}")),
            "{name} is said to reach the marker via the QueuedInstantAttack \
             drain, but no class AI mentions it"
        );
    }
    assert!(
        all.matches("instant_attacks.push").count() >= VIA_DRAIN.len(),
        "fewer instant_attacks.push sites than abilities said to use the drain"
    );
}

#[test]
fn the_interrupt_gestures_are_spawned_and_gated() {
    // The two VIA_INTERRUPT abilities reach the marker through the interrupt
    // system's runtime `interrupt_ability`, which the literal scan cannot see.
    // Pin the site directly: the guard names exactly Pummel and Kick (Wind
    // Shear is deliberately outside it — no weapon sockets, victim-side answer
    // per roadmap B), and an InstantAbilityFired spawn sits inside the guard.
    let src = read("src/states/play_match/class_ai/interrupts.rs");
    let guard = "matches!(interrupt_ability, AbilityType::Pummel | AbilityType::Kick)";
    let Some(at) = src.find(guard) else {
        panic!(
            "interrupts.rs no longer gates the interrupt gesture on \
             Pummel | Kick — update VIA_INTERRUPT and this test together"
        );
    };
    let window = &src[at..(at + 800).min(src.len())];
    assert!(
        window.contains("InstantAbilityFired {"),
        "the Pummel | Kick guard no longer wraps an InstantAbilityFired spawn"
    );
    // Scoped to the guard's own window and matched in ANY position — an
    // earlier whole-file scan for "WindShear | " missed the likeliest
    // regression (WindShear appended LAST in the guard has no trailing " | ")
    // and false-positived on unrelated or-patterns elsewhere in the file.
    assert!(
        !window.contains("WindShear"),
        "Wind Shear appears near the gesture guard; it has no weapon sockets \
         and its interrupt answer is victim-side (roadmap B)"
    );
}

#[test]
fn the_curse_gestures_are_spawned_by_the_one_curse_site() {
    // The VIA_CURSE abilities reach the marker through `try_cast_curse`'s
    // `curse` parameter, which the literal scan cannot resolve. Pin the site:
    // the function spawns the marker naming `curse`, and the one caller that
    // picks the curse maps exactly the VIA_CURSE abilities onto it.
    let src = read("src/states/play_match/class_ai/warlock.rs");
    let start = src
        .find("fn try_cast_curse(")
        .expect("warlock.rs no longer has try_cast_curse — update VIA_CURSE and this test");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").expect("try_cast_curse has no end")];
    let spawn = body
        .find("InstantAbilityFired {")
        .expect("try_cast_curse no longer spawns an InstantAbilityFired");
    assert!(
        body[spawn..].contains("ability: curse,"),
        "try_cast_curse's marker no longer names its curse"
    );

    let pick = src
        .find("fn try_spread_curses(")
        .expect("warlock.rs no longer has try_spread_curses");
    let pick = &src[pick..];
    let pick = &pick[..pick.find("\n}\n").expect("try_spread_curses has no end")];
    let mapped: BTreeSet<String> = pick
        .match_indices("=> (AbilityType::")
        .map(|(i, m)| {
            pick[i + m.len()..]
                .chars()
                .take_while(|c| c.is_alphanumeric())
                .collect()
        })
        .collect();
    let want: BTreeSet<String> = VIA_CURSE.iter().map(|a| format!("{a:?}")).collect();
    assert_eq!(mapped, want, "the curses try_spread_curses casts");
    assert!(
        pick.contains("try_cast_curse("),
        "try_spread_curses no longer casts through try_cast_curse"
    );
    for curse in VIA_CURSE {
        assert!(
            InstantAbilityFired::is_spawned_for(*curse),
            "{curse:?} is spawned by the curse site but not listed"
        );
    }
}
