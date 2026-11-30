//! Every cast-hand family ends with its caster's hands (AS-513).
//!
//! A cast-hand rig (`rendering/effects/heal_cast.rs`) is a [`HealCastHand`]
//! of one family — Holy, Nature, Arcane, Frost, HolyFlash or Shadow — in one
//! phase: the precast loop of a cast bar, or the launch that plays on after
//! it (a hard cast's landing, or an instant's flash alone). Whatever the
//! family and the phase, the rig goes the frame its caster dies, is
//! polymorphed (the sheep has no hands), is cycloned (lifted out of the
//! fight, its cast stopped) or is despawned: `caster_keeps_its_hands`, read
//! from the caster's auras and asked by `cleanup_heal_cast_glows` of every
//! rig. A sheep broken by its own hands' cast (the Medallion, Divine Shield)
//! keeps the launch, on the real break chain.
//!
//! Each case is staged so the rule is the only thing that can end it: a loop
//! keeps its `CastingState` (the cast's own end would otherwise stop it), and
//! a launch is caught a few frames in, well inside its own lifetime. Each
//! fate is paired with its control, the same caster left alone, which keeps
//! its hands.

use std::time::Duration;

use bevy::prelude::*;
use bevy::time::TimeUpdateStrategy;

use arenasim::combat::log::CombatLog;
use arenasim::states::play_match::abilities::AbilityType;
use arenasim::states::play_match::ability_config::AbilityDefinitions;
use arenasim::states::play_match::components::{
    ActiveAuras, Aura, AuraType, CastEnding, CastEndingKind, CastingState, Combatant,
    DivineShieldPending, HealCastBurstMote, HealCastHand, HealCastKind, HealCastLeaf,
    HealCastPhase, HealCastPiece, InstantAbilityFired, LandedCast, OriginalMesh, PlayMatchEntity,
    PolymorphedVisual, VisualBody,
};
use arenasim::states::play_match::equipment::ItemId;
use arenasim::states::play_match::on_use_items::{
    OnUseConfig, OnUseCooldown, OnUseEffect, OnUsePending,
};
use arenasim::states::play_match::systems::process_divine_shield;
use arenasim::states::play_match::{
    billboard_heal_cast_glows, caster_keeps_its_hands, cleanup_heal_cast_glows,
    consume_cast_ending_signals, consume_heal_cast_endings, heal_cast_flare_secs,
    process_on_use_items, spawn_divine_shield_cast_hands, spawn_heal_cast_glows,
    spawn_instant_cast_hands, spawn_medallion_breaks, update_heal_cast_glows,
    update_heal_cast_posture, update_polymorph_visuals,
};
use arenasim::CharacterClass;

const TICK: Duration = Duration::from_millis(16);

struct Harness {
    app: App,
}

impl Harness {
    /// The graphical hand chain in production order (`heal_cast_visual_probes`'s).
    fn new() -> Self {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::asset::AssetPlugin::default(),
            bevy::transform::TransformPlugin,
        ));
        app.init_asset::<Mesh>();
        app.init_asset::<StandardMaterial>();
        app.init_asset::<Image>();
        app.insert_resource(TimeUpdateStrategy::ManualDuration(TICK));
        app.insert_resource(AbilityDefinitions::default());
        app.add_systems(
            Update,
            (
                consume_heal_cast_endings,
                spawn_instant_cast_hands,
                consume_cast_ending_signals,
                spawn_heal_cast_glows,
                update_heal_cast_glows,
                cleanup_heal_cast_glows,
                update_heal_cast_posture,
                billboard_heal_cast_glows,
            )
                .chain(),
        );
        Harness { app }
    }

    fn tick(&mut self, frames: u32) {
        for _ in 0..frames {
            self.app.update();
        }
    }

    /// A caster with the rendered hierarchy `spawn_combatant` builds.
    fn caster(&mut self, class: CharacterClass) -> Entity {
        let caster = self
            .app
            .world_mut()
            .spawn((
                Combatant::new(0, 0, class),
                ActiveAuras::default(),
                Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)),
            ))
            .id();
        let body = self
            .app
            .world_mut()
            .spawn((VisualBody { rest_y: 0.0 }, Transform::default()))
            .id();
        self.app.world_mut().entity_mut(caster).add_child(body);
        caster
    }

    fn begin_cast(&mut self, caster: Entity, ability: AbilityType) {
        let cast_time = AbilityDefinitions::default()
            .get_unchecked(&ability)
            .cast_time;
        self.app
            .world_mut()
            .entity_mut(caster)
            .insert(CastingState::new(ability, caster, cast_time));
    }

    /// A cast bar lands: its state goes and its `Landed` marker is spawned.
    fn land_cast(&mut self, caster: Entity) {
        self.app
            .world_mut()
            .entity_mut(caster)
            .remove::<CastingState>();
        self.app.world_mut().spawn(CastEnding {
            caster,
            kind: CastEndingKind::Landed,
        });
    }

    /// An instant lands the way its ability announces itself: its
    /// `InstantAbilityFired` marker, or a zero-length cast's `Landed` one.
    fn land_instant(&mut self, caster: Entity, ability: AbilityType) {
        if InstantAbilityFired::is_spawned_for(ability) {
            self.app.world_mut().spawn(InstantAbilityFired {
                caster,
                target: Some(caster),
                ability,
                is_crit: false,
            });
        } else {
            self.app.world_mut().spawn((
                CastEnding {
                    caster,
                    kind: CastEndingKind::Landed,
                },
                LandedCast { ability },
            ));
        }
    }

    fn rigs(&mut self) -> Vec<(HealCastKind, HealCastPhase)> {
        let mut q = self.app.world_mut().query::<&HealCastHand>();
        q.iter(self.app.world())
            .map(|r| (r.kind, r.phase))
            .collect()
    }

    fn count<C: Component>(&mut self) -> usize {
        let mut q = self.app.world_mut().query::<&C>();
        q.iter(self.app.world()).count()
    }
}

/// How a rig is staged: its loop mid-cast, a cast bar's launch, or an
/// instant's flash.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Loop,
    Launch,
    Flash,
}

/// The casts each family is staged with, in each phase it plays. A family
/// with no precast loop (Arcane, Frost, HolyFlash) only ever flashes. The
/// match has no wildcard: a new family does not compile until it names its
/// cases here.
fn cases(kind: HealCastKind) -> &'static [(CharacterClass, AbilityType, Stage)] {
    use AbilityType as A;
    use CharacterClass as C;
    match kind {
        HealCastKind::Holy => &[
            (C::Priest, A::FlashHeal, Stage::Loop),
            (C::Priest, A::FlashHeal, Stage::Launch),
            (C::Priest, A::PowerWordShield, Stage::Flash),
        ],
        HealCastKind::Nature => &[
            (C::Shaman, A::LesserHealingWave, Stage::Loop),
            (C::Shaman, A::LesserHealingWave, Stage::Launch),
            (C::Druid, A::Rejuvenation, Stage::Flash),
        ],
        HealCastKind::Arcane => &[(C::Druid, A::Moonfire, Stage::Flash)],
        HealCastKind::Frost => &[(C::Mage, A::IceBarrier, Stage::Flash)],
        HealCastKind::HolyFlash => &[(C::Priest, A::HolyNova, Stage::Flash)],
        HealCastKind::Shadow => &[
            (C::Priest, A::MindBlast, Stage::Loop),
            (C::Warlock, A::Shadowbolt, Stage::Launch),
            (C::Priest, A::ShadowWordPain, Stage::Flash),
        ],
    }
}

const KINDS: [HealCastKind; 6] = [
    HealCastKind::Holy,
    HealCastKind::Nature,
    HealCastKind::Arcane,
    HealCastKind::Frost,
    HealCastKind::HolyFlash,
    HealCastKind::Shadow,
];

/// What happens to the caster once its hands are up.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fate {
    Control,
    Dies,
    Sheeped,
    Cycloned,
    Despawned,
}

const FATES: [Fate; 5] = [
    Fate::Control,
    Fate::Dies,
    Fate::Sheeped,
    Fate::Cycloned,
    Fate::Despawned,
];

/// `ability`'s hands, staged at `stage` on a fresh `class` caster: two rigs
/// of `kind`, in the phase the stage plays.
fn staged(
    kind: HealCastKind,
    class: CharacterClass,
    ability: AbilityType,
    stage: Stage,
) -> (Harness, Entity) {
    let label = format!("{kind:?} {ability:?} {stage:?}");
    assert_eq!(
        HealCastKind::for_ability(ability),
        Some(kind),
        "{label}: routes to its family"
    );
    let mut h = Harness::new();
    let caster = h.caster(class);
    match stage {
        Stage::Loop => {
            h.begin_cast(caster, ability);
            h.tick(10);
        }
        Stage::Launch => {
            h.begin_cast(caster, ability);
            h.tick(10);
            h.land_cast(caster);
            h.tick(3);
        }
        Stage::Flash => {
            h.land_instant(caster, ability);
            h.tick(3);
        }
    }
    let rigs = h.rigs();
    assert_eq!(rigs.len(), 2, "{label}: both hands are up");
    for (rig_kind, phase) in rigs {
        assert_eq!(rig_kind, kind, "{label}");
        let looping = matches!(phase, HealCastPhase::Loop);
        assert_eq!(looping, stage == Stage::Loop, "{label}: {phase:?}");
        if let HealCastPhase::Flare { remaining } = phase {
            // Caught well inside its own life, so only the rule can end it.
            assert!(
                remaining > 0.1 && remaining < heal_cast_flare_secs(kind),
                "{label}: {remaining}s of the launch left"
            );
        }
    }
    (h, caster)
}

fn befall(h: &mut Harness, caster: Entity, fate: Fate) {
    let world = h.app.world_mut();
    match fate {
        Fate::Control => {}
        Fate::Dies => world.get_mut::<Combatant>(caster).unwrap().current_health = 0.0,
        Fate::Sheeped => {
            world.entity_mut(caster).insert(PolymorphedVisual);
            world
                .get_mut::<ActiveAuras>(caster)
                .unwrap()
                .auras
                .push(Aura {
                    effect_type: AuraType::Polymorph,
                    duration: 8.0,
                    ability_name: "Polymorph".into(),
                    ..Default::default()
                });
        }
        Fate::Cycloned => world
            .get_mut::<ActiveAuras>(caster)
            .unwrap()
            .auras
            .push(Aura {
                effect_type: AuraType::Cyclone,
                duration: 6.0,
                ability_name: "Cyclone".into(),
                ..Default::default()
            }),
        Fate::Despawned => {
            world.entity_mut(caster).despawn();
        }
    }
}

/// Every case of `kind`, in every phase it plays, ends the frame its caster
/// dies, is sheeped, is cycloned or is despawned — pieces, leaves and launch
/// motes with it — and the control keeps both hands. Returns how many cases
/// were staged and ended.
fn ends_with_its_casters_hands(kind: HealCastKind) -> usize {
    let mut ended = 0;
    for &(class, ability, stage) in cases(kind) {
        for fate in FATES {
            let label = format!("{kind:?} {ability:?} {stage:?} {fate:?}");
            let (mut h, caster) = staged(kind, class, ability, stage);
            befall(&mut h, caster, fate);
            h.tick(1);
            if fate == Fate::Control {
                assert_eq!(h.rigs().len(), 2, "{label}: the control keeps its hands");
                continue;
            }
            assert_eq!(h.rigs(), vec![], "{label}: the hands go");
            assert_eq!(h.count::<HealCastPiece>(), 0, "{label}: pieces");
            assert_eq!(h.count::<HealCastLeaf>(), 0, "{label}: leaves");
            assert_eq!(h.count::<HealCastBurstMote>(), 0, "{label}: launch motes");
            ended += 1;
        }
    }
    ended
}

/// The Holy hands: Flash Heal's loop and its launch, Power Word: Shield's
/// flash.
#[test]
fn the_holy_hands_end_with_their_caster() {
    assert_eq!(ends_with_its_casters_hands(HealCastKind::Holy), 3 * 4);
}

/// The Nature hands: Lesser Healing Wave's loop and its launch jet,
/// Rejuvenation's flash.
#[test]
fn the_nature_hands_end_with_their_caster() {
    assert_eq!(ends_with_its_casters_hands(HealCastKind::Nature), 3 * 4);
}

/// The Arcane hands: Moonfire's flash.
#[test]
fn the_arcane_hands_end_with_their_caster() {
    assert_eq!(ends_with_its_casters_hands(HealCastKind::Arcane), 4);
}

/// The Frost hands: Ice Barrier's flash.
#[test]
fn the_frost_hands_end_with_their_caster() {
    assert_eq!(ends_with_its_casters_hands(HealCastKind::Frost), 4);
}

/// The instant Holy flash: Holy Nova's.
#[test]
fn the_instant_holy_flash_ends_with_its_caster() {
    assert_eq!(ends_with_its_casters_hands(HealCastKind::HolyFlash), 4);
}

/// The Shadow hands: Mind Blast's loop, Shadow Bolt's launch, Shadow Word:
/// Pain's flash.
#[test]
fn the_shadow_hands_end_with_their_caster() {
    assert_eq!(ends_with_its_casters_hands(HealCastKind::Shadow), 3 * 4);
}

/// Each family above is one of these, and each has a case.
#[test]
fn every_family_is_staged() {
    for kind in KINDS {
        assert!(!cases(kind).is_empty(), "{kind:?}");
    }
}

/// A held caster keeps its launch: the rule is about hands, not crowd
/// control, and a stunned or feared body still has them. Each hold is paired
/// with its control, a Polymorph, which ends the same launch.
#[test]
fn a_stunned_or_feared_caster_keeps_its_launch() {
    for (hold, keeps) in [
        (AuraType::Stun, true),
        (AuraType::Fear, true),
        (AuraType::Polymorph, false),
    ] {
        let (mut h, caster) = staged(
            HealCastKind::Holy,
            CharacterClass::Priest,
            AbilityType::PowerWordShield,
            Stage::Flash,
        );
        h.app
            .world_mut()
            .get_mut::<ActiveAuras>(caster)
            .unwrap()
            .auras
            .push(Aura {
                effect_type: hold,
                duration: 4.0,
                ..Default::default()
            });
        h.tick(1);
        let want = if keeps { 2 } else { 0 };
        assert_eq!(h.rigs().len(), want, "{hold:?}");
    }
}

/// The rule itself: alive, not a sheep, not cycloned, all read from the
/// auras. A Cyclone on a corpse (aura processing skips the dead) is still no
/// hands.
#[test]
fn the_rule_is_alive_unsheeped_and_uncycloned() {
    let alive = Combatant::new(0, 0, CharacterClass::Priest);
    let mut dead = Combatant::new(0, 0, CharacterClass::Priest);
    dead.current_health = 0.0;
    let on = |effect_type: AuraType| ActiveAuras {
        auras: vec![Aura {
            effect_type,
            duration: 6.0,
            ..Default::default()
        }],
    };
    assert!(caster_keeps_its_hands(&alive, None));
    assert!(caster_keeps_its_hands(&alive, Some(&on(AuraType::Stun))));
    assert!(caster_keeps_its_hands(&alive, Some(&on(AuraType::Fear))));
    assert!(!caster_keeps_its_hands(&dead, None));
    assert!(!caster_keeps_its_hands(
        &alive,
        Some(&on(AuraType::Polymorph))
    ));
    assert!(!caster_keeps_its_hands(
        &alive,
        Some(&on(AuraType::Cyclone))
    ));
    assert!(!caster_keeps_its_hands(&dead, Some(&on(AuraType::Cyclone))));
}

// ── A sheep broken by its own hands' cast ───────────────────────────────────
//
// The Medallion's break and Divine Shield flash the Holy launch as they take
// the Polymorph off. On the real chain the hands are read just before the
// break resolves (FixedUpdate), and `update_polymorph_visuals` takes the
// sheep's `PolymorphedVisual` marker off by a deferred command in Update, in
// no order against `cleanup_heal_cast_glows`. This harness runs the cleanup
// BEFORE the body swap, the order in which the marker is still on as the
// hands are judged, so a rule that read the marker would lose the launch.

/// How the sheep is broken.
#[derive(Clone, Copy, Debug)]
enum Break {
    Medallion,
    DivineShield,
}

fn medallion() -> OnUseConfig {
    OnUseConfig {
        effect: OnUseEffect::CcBreak,
        cooldown: OnUseCooldown::OncePerMatch,
        price: Some(24.0),
        magnitude: 0.0,
        duration: 0.0,
        heal_over_time: None,
    }
}

/// A sheeped `class` caster on the real break chain: the sheep's body swap
/// has run and its marker is on.
fn sheep_on_the_break_chain(class: CharacterClass) -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::asset::AssetPlugin::default(),
        bevy::transform::TransformPlugin,
    ));
    app.init_asset::<Mesh>();
    app.init_asset::<StandardMaterial>();
    app.init_asset::<Image>();
    app.insert_resource(TimeUpdateStrategy::ManualDuration(TICK));
    app.insert_resource(AbilityDefinitions::default());
    app.init_resource::<CombatLog>();
    app.add_systems(
        Update,
        (
            // FixedUpdate: the hands read each break's pending, then the
            // break resolves.
            spawn_divine_shield_cast_hands,
            process_divine_shield,
            spawn_medallion_breaks,
            process_on_use_items,
            // Update: the hands, then the sheep's body swap.
            update_heal_cast_glows,
            cleanup_heal_cast_glows,
            update_polymorph_visuals,
        )
            .chain(),
    );
    let mesh = app
        .world_mut()
        .resource_mut::<Assets<Mesh>>()
        .add(Capsule3d::new(0.5, 1.5));
    let material = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let caster = app
        .world_mut()
        .spawn((
            Combatant::new(0, 0, class),
            ActiveAuras {
                auras: vec![Aura {
                    effect_type: AuraType::Polymorph,
                    duration: 8.0,
                    break_on_damage_threshold: -1.0,
                    ability_name: "Polymorph".into(),
                    ..Default::default()
                }],
            },
            Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)),
            PlayMatchEntity,
        ))
        .id();
    let body = app
        .world_mut()
        .spawn((
            Mesh3d(mesh.clone()),
            MeshMaterial3d(material),
            OriginalMesh(mesh),
            VisualBody { rest_y: 0.0 },
            Transform::default(),
        ))
        .id();
    app.world_mut().entity_mut(caster).add_child(body);
    for _ in 0..3 {
        app.update();
    }
    assert!(
        app.world().get::<PolymorphedVisual>(caster).is_some(),
        "the sheep is drawn"
    );
    (app, caster)
}

fn hand_count(app: &mut App) -> usize {
    let mut q = app.world_mut().query::<&HealCastHand>();
    q.iter(app.world()).count()
}

/// A sheep broken by the Medallion, or by Divine Shield, keeps the Holy
/// launch its break flashes, from the frame of the break until the launch has
/// played out: the break takes the Polymorph off, so the caster has its hands
/// back, whatever the sheep's marker says that frame. Each is paired with its
/// control, the same sheep left unbroken, which draws no hands.
#[test]
fn a_sheep_broken_by_its_own_cast_keeps_its_launch() {
    for broken in [Break::Medallion, Break::DivineShield] {
        let class = match broken {
            Break::Medallion => CharacterClass::Mage,
            Break::DivineShield => CharacterClass::Paladin,
        };
        let (mut control, _) = sheep_on_the_break_chain(class);
        control.update();
        assert_eq!(hand_count(&mut control), 0, "{broken:?}: control");

        let (mut app, caster) = sheep_on_the_break_chain(class);
        match broken {
            Break::Medallion => {
                app.world_mut().spawn(OnUsePending {
                    wearer: caster,
                    item: ItemId::MedallionOfTheAlliance,
                    item_name: "Medallion of the Alliance".into(),
                    config: medallion(),
                });
            }
            Break::DivineShield => {
                app.world_mut().spawn(DivineShieldPending {
                    caster,
                    caster_team: 0,
                    caster_slot: 0,
                    caster_class: CharacterClass::Paladin,
                });
            }
        }
        app.update();
        let polymorphed = app.world().get::<ActiveAuras>(caster).is_some_and(|a| {
            a.auras
                .iter()
                .any(|au| au.effect_type == AuraType::Polymorph)
        });
        assert!(!polymorphed, "{broken:?}: the break took the Polymorph off");
        assert_eq!(
            hand_count(&mut app),
            2,
            "{broken:?}: the frame of the break"
        );
        // Inside the Holy launch's 0.45 s.
        for frame in 0..10 {
            app.update();
            assert_eq!(hand_count(&mut app), 2, "{broken:?}: frame {frame} after");
        }
        assert!(
            app.world().get::<PolymorphedVisual>(caster).is_none(),
            "{broken:?}: the sheep is drawn no longer"
        );
    }
}
