//! The Shadow cast hands observed in a REAL match: every Shadow instant —
//! the Priest's (AS-449) and the Warlock's (AS-512) — lights its caster's two
//! spell hands exactly ONCE, every Shadow cast with a cast bar (Mind Blast,
//! Shadow Bolt, Fear) loops them from its start, and an interrupted or
//! fizzled one's hands are gone on the frame it ends.
//!
//! The instants the class AIs apply inline have no cast state, so their hands
//! come off their `InstantAbilityFired`; a zero-length cast's (Shadowburn, and
//! a Shadow Bolt Shadow Trance made instant) off its `Landed` marker; a cast
//! bar's off its `CastingState`, ending off its `CastEnding`. Which schedule
//! reads which signal, and in what order against the systems that retire it,
//! is a property of `states/mod.rs`'s registration, so this boots `PlayMatch`
//! through the real `StatesPlugin` the way `--replay` does
//! (`shield_cast_hands_match_flow.rs`'s shape) and counts, per cast, the hand
//! rigs its caster grew.
//!
//! Runs with no window or GPU. Visual-only systems never touch the sim, so
//! the matches are the seeded ones, but for two staged facts: team 1's
//! Priests and Warlocks are topped up to full health before every frame, so
//! they live to cast all match (a Shadowform Priest's death tripped a crash
//! in `shadowform.rs`'s shroud that predates these hands, AS-507); and team
//! 1's first Warlock is put in Shadow Trance every ten seconds it is out of
//! it, as Nightfall's proc puts it, so its instant Shadow Bolt is cast in
//! every match rather than at a 10% chance a Corruption tick.

use std::time::Duration;

use bevy::asset::AssetPlugin;
use bevy::prelude::*;
use bevy::state::app::StatesPlugin as BevyStatesPlugin;
use bevy::time::TimeUpdateStrategy;

use arenasim::combat::CombatPlugin;
use arenasim::states::play_match::abilities::AbilityType;
use arenasim::states::play_match::ability_config::AbilityDefinitions;
use arenasim::states::play_match::components::{
    ActiveAuras, Aura, AuraType, CastEnding, CastEndingKind, CastingState, Combatant, HealCastHand,
    HealCastKind, HealCastPhase, InstantAbilityFired, LandedCast, PlayMatchEntity,
};
use arenasim::states::play_match::equipment::EquipmentPlugin;
use arenasim::states::play_match::next_cast::{NextCastModifier, NextCastScope};
use arenasim::states::play_match::systems::CombatSystemPhase;
use arenasim::states::play_match::{
    consume_cast_ending_signals, consume_heal_cast_endings, consume_instant_ability_signals,
    AbilityConfigPlugin, GameRng, MapConfigPlugin, MovementConfigPlugin,
};
use arenasim::states::{GameState, StatesPlugin};
use arenasim::{CharacterClass, HeadlessMatchConfig};

/// One rendered frame at 60 fps — one sim tick, the client's own cadence.
const FRAME: Duration = Duration::from_micros(16_667);
/// Long enough for the seeded matches below to reach their end.
const MAX_FRAMES: usize = 60 * 90;
/// A cast's hands are spawned on its own frame; this many frames after it is
/// generous, and far shorter than any caster's next Shadow cast (a global
/// cooldown).
const HANDS_WITHIN: usize = 2;

fn shadow(ability: AbilityType) -> bool {
    HealCastKind::for_ability(ability) == Some(HealCastKind::Shadow)
}

#[derive(Resource, Default)]
struct Seen {
    frame: usize,
    /// `(frame, caster, ability)` per Shadow instant, read off its marker.
    instants: Vec<(usize, Entity, AbilityType)>,
    /// `(frame, caster, ability)` per Shadow zero-length cast landed: a
    /// `Landed` marker that names a Shadow ability, ending no loop.
    zero_length: Vec<(usize, Entity, AbilityType)>,
    /// `(frame, ability)` per Shadow instant marker spawned without
    /// `PlayMatchEntity`, which headless (where nothing consumes it) needs
    /// for the match-end sweep to reclaim it.
    untagged: Vec<(usize, AbilityType)>,
    /// `(frame, caster, ability)` per Shadow cast begun with a cast bar.
    casts: Vec<(usize, Entity, AbilityType)>,
    /// `(frame, caster, kind)` per such cast ended this frame: `Landed`
    /// from its `LandedCast`, the rest read off a live loop.
    endings: Vec<(usize, Entity, CastEndingKind)>,
    /// `(frame, caster, phase is loop)` per Shadow hand rig spawned.
    rigs: Vec<(usize, Entity, bool)>,
    /// Endings whose loop was still drawn at the end of their frame.
    survivors: Vec<(usize, Entity, CastEndingKind)>,
}

fn boot(cfg: &str) -> App {
    let cfg: HeadlessMatchConfig = serde_json::from_str(cfg).unwrap();
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .add_plugins(AssetPlugin::default())
        .add_plugins(BevyStatesPlugin)
        .add_plugins(bevy::input::InputPlugin)
        .add_plugins(bevy::window::WindowPlugin {
            primary_window: None,
            exit_condition: bevy::window::ExitCondition::DontExit,
            ..default()
        })
        .add_plugins(bevy::transform::TransformPlugin)
        .init_resource::<bevy_egui::EguiUserTextures>()
        .init_asset::<Mesh>()
        .init_asset::<StandardMaterial>()
        .init_asset::<Image>()
        .init_asset::<Shader>()
        .init_asset::<bevy::scene::Scene>()
        .init_asset::<bevy::gltf::Gltf>()
        .init_asset::<bevy::gltf::GltfNode>()
        .init_asset::<bevy::gltf::GltfMesh>()
        .init_asset::<bevy::gltf::GltfPrimitive>()
        .add_plugins((
            AbilityConfigPlugin,
            MovementConfigPlugin,
            MapConfigPlugin,
            EquipmentPlugin,
            CombatPlugin,
            arenasim::settings::SettingsPlugin,
            StatesPlugin,
        ));
    app.insert_resource(cfg.to_match_config().unwrap())
        .insert_resource(cfg.ai_profiles().unwrap())
        .insert_resource(GameRng::from_seed(cfg.random_seed.unwrap()))
        .insert_state(GameState::PlayMatch)
        .insert_resource(TimeUpdateStrategy::ManualDuration(FRAME))
        .init_resource::<Seen>();

    // The marker lives from the Priest AI's cast to
    // `consume_instant_ability_signals` in the same tick; the ending from the
    // cast's resolution to `consume_cast_ending_signals`.
    app.add_systems(
        FixedUpdate,
        (
            observe_fired,
            observe_endings.before(consume_heal_cast_endings),
        )
            .after(CombatSystemPhase::CombatResolution)
            .before(consume_instant_ability_signals)
            .before(consume_cast_ending_signals),
    )
    .add_systems(PreUpdate, (top_up_shadow_casters, put_in_shadow_trance))
    .add_systems(Last, (observe_casts, observe_rigs, observe_survivors))
    .add_systems(
        Last,
        (|mut seen: ResMut<Seen>| seen.frame += 1)
            .after(observe_rigs)
            .after(observe_survivors),
    );
    app
}

/// The staged fact: team 1's Priests and Warlocks start every frame at full
/// health.
fn top_up_shadow_casters(mut combatants: Query<&mut Combatant>) {
    for mut c in combatants.iter_mut() {
        if c.team == 1
            && matches!(c.class, CharacterClass::Priest | CharacterClass::Warlock)
            && c.is_alive()
        {
            c.current_health = c.max_health;
        }
    }
}

/// The second staged fact: every ten seconds, team 1's first Warlock out of
/// Shadow Trance enters it, the aura Nightfall's proc lands
/// (`talents.ron`): its next Shadow Bolt is instant.
fn put_in_shadow_trance(seen: Res<Seen>, mut combatants: Query<(&Combatant, &mut ActiveAuras)>) {
    if seen.frame % 600 != 300 {
        return;
    }
    for (c, mut auras) in combatants.iter_mut() {
        let tranced = auras
            .auras
            .iter()
            .any(|a| a.effect_type == AuraType::NextCast);
        if c.team == 1 && c.slot == 0 && c.class == CharacterClass::Warlock && !tranced {
            auras.auras.push(Aura {
                effect_type: AuraType::NextCast,
                duration: 10.0,
                magnitude: 1.0,
                ability_name: "Shadow Trance".into(),
                next_cast: Some(NextCastModifier {
                    applies_to: NextCastScope::Abilities(vec![AbilityType::Shadowbolt]),
                    instant: true,
                    free: false,
                    crit_chance: 0.0,
                    cast_time_reduction: 0.0,
                    cost_reduction: 0.0,
                    power: 0.0,
                }),
                ..Default::default()
            });
        }
    }
}

fn observe_fired(
    mut seen: ResMut<Seen>,
    fired: Query<(&InstantAbilityFired, Has<PlayMatchEntity>)>,
) {
    let frame = seen.frame;
    for (f, tagged) in fired.iter() {
        if shadow(f.ability) {
            seen.instants.push((frame, f.caster, f.ability));
            if !tagged {
                seen.untagged.push((frame, f.ability));
            }
        }
    }
}

/// A Shadow cast ends, read before the hands read it: a cast bar's ending is
/// known by the loop it ends; a `Landed` marker naming a Shadow ability with
/// no loop to end is a zero-length cast's, which the instant's own marker
/// does not announce.
fn observe_endings(
    mut seen: ResMut<Seen>,
    endings: Query<(&CastEnding, Option<&LandedCast>)>,
    rigs: Query<&HealCastHand>,
) {
    let frame = seen.frame;
    for (ending, landed) in endings.iter() {
        let looping = rigs.iter().any(|r| {
            r.caster == ending.caster
                && r.kind == HealCastKind::Shadow
                && r.phase == HealCastPhase::Loop
        });
        if looping {
            seen.endings.push((frame, ending.caster, ending.kind));
        } else if let Some(cast) = landed {
            if shadow(cast.ability) && !InstantAbilityFired::is_spawned_for(cast.ability) {
                seen.zero_length.push((frame, ending.caster, cast.ability));
            }
        }
    }
}

fn observe_casts(
    mut seen: ResMut<Seen>,
    casts: Query<(Entity, &CastingState), Added<CastingState>>,
) {
    let frame = seen.frame;
    for (caster, cast) in casts.iter() {
        if shadow(cast.ability) && !cast.interrupted && cast.time_remaining > 0.0 {
            seen.casts.push((frame, caster, cast.ability));
        }
    }
}

fn observe_rigs(mut seen: ResMut<Seen>, rigs: Query<&HealCastHand, Added<HealCastHand>>) {
    let frame = seen.frame;
    for rig in rigs.iter() {
        if rig.kind == HealCastKind::Shadow {
            seen.rigs
                .push((frame, rig.caster, rig.phase == HealCastPhase::Loop));
        }
    }
}

/// At the end of every frame an ending was seen in: a landed cast's hands
/// play its cast kit, and any other ending's are gone.
fn observe_survivors(mut seen: ResMut<Seen>, rigs: Query<&HealCastHand>) {
    let frame = seen.frame;
    let ended: Vec<_> = seen
        .endings
        .iter()
        .filter(|e| e.0 == frame)
        .cloned()
        .collect();
    for (f, caster, kind) in ended {
        let looping = rigs.iter().any(|r| {
            r.caster == caster && r.kind == HealCastKind::Shadow && r.phase == HealCastPhase::Loop
        });
        let playing = rigs
            .iter()
            .filter(|r| r.caster == caster && r.kind == HealCastKind::Shadow)
            .count();
        let wrong = match kind {
            CastEndingKind::Landed => looping || playing < 2,
            _ => looping,
        };
        if wrong {
            seen.survivors.push((f, caster, kind));
        }
    }
}

fn play_seen(cfg: &str) -> Seen {
    let mut app = boot(cfg);
    for _ in 0..MAX_FRAMES {
        app.update();
        if app.world().resource::<State<GameState>>().get() != &GameState::PlayMatch {
            break;
        }
    }
    std::mem::take(&mut *app.world_mut().resource_mut::<Seen>())
}

/// A Shadowform Priest (Vampiric Embrace, Silence) and a Warrior against a
/// Discipline Priest and a Rogue on TwinPillars, under the team AI: both
/// Priests Mind Blast, the Shadow one casts all three instants, and the
/// Warrior and Rogue interrupt.
fn priest_config(seed: u64) -> String {
    format!(
        r#"{{"team1":["Priest","Warrior"],"team2":["Priest","Rogue"],
            "team1_builds":[{{"ImprovedMindBlast":2,"ImprovedPsychicScream":1,"Shadowform":1,
                              "VampiricEmbrace":1,"Silence":1}},{{}}],
            "team2_builds":[{{"UnbreakableWill":2,"ImprovedPowerWordShield":1,"InnerFocus":1,
                              "ReflectiveShield":1,"PainSuppression":1,"HolySpecialization":2}},{{}}],
            "team1_priest_forms":["Shadowform","NoForm"],
            "ai_profile":"TeamPlan","map":"TwinPillars","random_seed":{seed}}}"#
    )
}

/// Two Warlocks and a Warrior against a Priest, a Rogue and a Paladin on
/// TwinPillars, under the team AI: an Affliction Warlock (Siphon Life, and
/// Shadow Trance making Shadow Bolts instant) cursing the three with
/// Weakness, Agony and Tongues, and one with Shadowburn and Curse of
/// Exhaustion cursing them with Tongues, Exhaustion and Agony. Both Shadow
/// Bolt, Corruption, Life Tap, Fear the healers and Death Coil the Rogue,
/// which Kicks them.
fn warlock_config(seed: u64) -> String {
    format!(
        r#"{{"team1":["Warlock","Warlock","Warrior"],"team2":["Priest","Rogue","Paladin"],
            "team1_builds":["Affliction",
                            {{"ImprovedShadowBolt":2,"Shadowburn":1,"ImprovedDrainLife":2,
                              "Nightfall":2,"CurseOfExhaustion":1}},{{}}],
            "team1_warlock_curse_prefs":[["Weakness","Agony","Tongues"],
                                         ["Tongues","Exhaustion","Agony"]],
            "ai_profile":"TeamPlan","map":"TwinPillars","random_seed":{seed}}}"#
    )
}

/// The matches played: each config at two seeds.
fn bank() -> Vec<(String, String)> {
    let mut bank = Vec::new();
    for seed in [1, 2] {
        bank.push((format!("priest seed {seed}"), priest_config(seed)));
        bank.push((format!("warlock seed {seed}"), warlock_config(seed)));
    }
    bank
}

/// The rigs `caster` grew of one phase within [`HANDS_WITHIN`] of `frame`.
fn grew(seen: &Seen, frame: usize, caster: Entity, looping: bool) -> usize {
    seen.rigs
        .iter()
        .filter(|(f, c, l)| {
            *c == caster && *l == looping && (frame..=frame + HANDS_WITHIN).contains(f)
        })
        .count()
}

#[test]
fn every_shadow_cast_plays_its_hands_once_in_a_real_match() {
    let mut casts_of: std::collections::BTreeMap<String, usize> = Default::default();
    let (mut landed, mut cut, mut instant_bolts, mut cast_bolts) = (0, 0, 0, 0);
    for (name, cfg) in bank() {
        let seen = play_seen(&cfg);

        // Every marker the class AIs spawn is swept with the match.
        assert!(
            seen.untagged.is_empty(),
            "{name}: Shadow markers spawned without PlayMatchEntity: {:?}",
            seen.untagged
        );
        // Each instant, by its marker or its zero-length landing: two hands,
        // launched, on its own frame or the next.
        for &(frame, caster, ability) in seen.instants.iter().chain(&seen.zero_length) {
            let rigs = grew(&seen, frame, caster, false);
            assert_eq!(
                rigs, 2,
                "{name}: the {ability:?} at frame {frame} grew {rigs} hand rigs"
            );
        }
        // Each cast bar: two hands, looping from its start.
        for &(frame, caster, ability) in &seen.casts {
            let rigs = grew(&seen, frame, caster, true);
            assert_eq!(
                rigs, 2,
                "{name}: the {ability:?} begun at frame {frame} grew {rigs} loop rigs"
            );
        }
        // ...and nothing else: every rig belongs to one of those casts.
        let launched = seen.rigs.iter().filter(|r| !r.2).count();
        let looped = seen.rigs.iter().filter(|r| r.2).count();
        assert_eq!(
            launched,
            2 * (seen.instants.len() + seen.zero_length.len()),
            "{name}: launch rigs"
        );
        assert_eq!(looped, 2 * seen.casts.len(), "{name}: loop rigs");
        // A landing turns the loop into the cast kit; anything else ends it.
        assert!(
            seen.survivors.is_empty(),
            "{name}: endings whose hands were wrong at the end of their frame: {:?}",
            seen.survivors
        );

        for &(_, _, ability) in seen
            .instants
            .iter()
            .chain(&seen.zero_length)
            .chain(&seen.casts)
        {
            *casts_of.entry(format!("{ability:?}")).or_default() += 1;
        }
        instant_bolts += seen
            .zero_length
            .iter()
            .filter(|c| c.2 == AbilityType::Shadowbolt)
            .count();
        cast_bolts += seen
            .casts
            .iter()
            .filter(|c| c.2 == AbilityType::Shadowbolt)
            .count();
        landed += seen
            .endings
            .iter()
            .filter(|e| e.2 == CastEndingKind::Landed)
            .count();
        cut += seen
            .endings
            .iter()
            .filter(|e| e.2 == CastEndingKind::Interrupted)
            .count();
        println!(
            "{name}: {} instants, {} zero-length, {} cast bars, endings {:?}",
            seen.instants.len(),
            seen.zero_length.len(),
            seen.casts.len(),
            seen.endings.iter().map(|e| e.2).collect::<Vec<_>>()
        );
    }
    // Not vacuous: every Shadow cast in the config was cast over the bank.
    // The four curses count as one: they reach their hands through one site
    // (`try_cast_curse`, which `instant_ability_audit.rs` pins), and which
    // curse a Warlock casts is its per-enemy choice; each curse's own marker
    // is held by `shadow_cast_hands_visual_probes.rs`'s scenes.
    let defs = AbilityDefinitions::default();
    let curse = |a: AbilityType| {
        matches!(
            a,
            AbilityType::CurseOfAgony
                | AbilityType::CurseOfWeakness
                | AbilityType::CurseOfTongues
                | AbilityType::CurseOfExhaustion
        )
    };
    let mut missing = Vec::new();
    let mut curses = 0;
    for (ability, _) in defs.iter() {
        if !shadow(*ability) {
            continue;
        }
        let n = casts_of.get(&format!("{ability:?}")).copied().unwrap_or(0);
        println!("{ability:?}: {n} casts over the bank");
        if curse(*ability) {
            curses += n;
        } else if n == 0 {
            missing.push(*ability);
        }
    }
    assert!(
        missing.is_empty(),
        "vacuous: none of {missing:?} over the bank"
    );
    assert!(curses > 0, "vacuous: no curse over the bank");
    println!(
        "cast bars: {landed} landed, {cut} interrupted; Shadow Bolts: {cast_bolts} cast, \
         {instant_bolts} instant"
    );
    assert!(landed > 0, "vacuous: no cast bar landed");
    assert!(
        cut > 0,
        "vacuous: no cast bar was interrupted over the bank"
    );
    assert!(
        instant_bolts > 0,
        "vacuous: Shadow Trance made no Shadow Bolt instant over the bank"
    );
    // A Warlock's cast bar: its Fear, the cast the bank's Warlocks always
    // reach (their hard Shadow Bolt waits behind three enemies' DoTs, curses
    // and Life Tap; its loop is the scenes' and the probes').
    let fears = casts_of.get("Fear").copied().unwrap_or(0);
    assert!(fears > 0, "vacuous: no Fear cast bar over the bank");
}
