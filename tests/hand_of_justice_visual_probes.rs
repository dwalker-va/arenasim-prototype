//! Probes for Hand of Justice's extra-swing visual (AS-434,
//! `rendering/effects/hand_of_justice.rs`): Cheap Shot's crescents over the
//! wearer's drawn body, on the extra swing that LANDED, and never Windfury
//! Totem's tornado.
//!
//! The first half drives the real `combat_auto_attack` (as
//! `tests/extra_swing.rs` does) with the graphical systems riding on it, so the
//! swing that draws is the sim's own: every proc is certain (chance 1.0), and
//! each claim is paired with a control that removes its one condition. The
//! second half feeds the visual a landed swing's marker directly and asserts
//! WORLD positions on the drawn body, the hold in front of it, and the
//! crescents' spec and material.
//!
//! The spec's numbers are transcribed here from Cheap Shot's shipped crescents
//! (the client plays one model for both) and the AS-435 level, independently of
//! the module's constants, so a wrong constant fails a probe rather than moving
//! it. Bench: the Trinket Effects Bench, artifact
//! https://claude.ai/artifact/1FRTwgEeJZWYK1iFcHPkY2, version 1793333359-b46c,
//! "Signed off" preset, Hand of Justice tab.
//!
//! Runs on `MinimalPlugins` + `AssetPlugin` + `TransformPlugin`: no window, no
//! GPU.

use std::collections::BTreeMap;
use std::f32::consts::TAU;
use std::time::Duration;

use bevy::ecs::system::RunSystemOnce;
use bevy::prelude::*;
use bevy::time::TimeUpdateStrategy;

use arenasim::combat::log::CombatLog;
use arenasim::states::play_match::ability_config::AbilityDefinitions;
use arenasim::states::play_match::combat_core::{combat_auto_attack, ExtraSwingSource};
use arenasim::states::play_match::components::{
    ActiveAuras, Aura, AuraType, AutoAttackKind, AutoAttackSwing, Combatant, CrescentAnchor,
    CrescentFlare, ExtraSwingLanded, GameRng, MatchCountdown, PlayMatchEntity, VisualBody,
    WeaponHand, WindfuryTornado,
};
use arenasim::states::play_match::equipment::ItemId;
use arenasim::states::play_match::map_config::ActiveMapGeometry;
use arenasim::states::play_match::proc_trinkets::{ProcConfig, ProcEffect, ProcSlot, ProcTrigger};
use arenasim::states::play_match::{
    cleanup_crescent_flares, place_anchored_crescents, spawn_extra_swing_crescents,
    update_crescent_flares, ExtraSwingDraw,
};
use arenasim::CharacterClass;

// ── Cheap Shot's crescents, transcribed ─────────────────────────────────────

/// Four crescents, two strokes of two 100 ms apart (50 ms per crescent).
const COUNT: usize = 4;
const STAGGER: f32 = 0.05;
/// Each crescent's dwell, inside the client's 634 ms model.
const LIFETIME: f32 = 0.42;
const MODEL_SECS: f32 = 0.634;
const SIZE: f32 = 1.75;
/// The halo: 1.55 over the body centre, radius 1.05, tipped 0.42 of its
/// radius off horizontal.
const HEIGHT: f32 = 1.55;
const RADIUS: f32 = 1.05;
const TILT: f32 = 0.42;
/// Cheap Shot's colour track at birth (sRGB), and the AS-435 level every
/// crescent shares, in linear light.
const BIRTH: [f32; 3] = [0.97, 0.80, 0.97];
const LEVEL: f32 = 1.0;

/// The combatant capsule (`Capsule3d::new(0.5, 1.5)`) and the hold's
/// clearance in front of it.
const BODY_RADIUS: f32 = 0.5;
const BODY_HALF_SEGMENT: f32 = 0.75;
const HOLD_CLEARANCE: f32 = 0.05;

/// Crescent `i`'s place relative to the wearer's rendered root.
fn halo_offset(i: usize) -> Vec3 {
    let a = i as f32 / COUNT as f32 * TAU;
    Vec3::new(
        a.cos() * RADIUS,
        HEIGHT + a.sin() * TILT * RADIUS,
        a.sin() * RADIUS,
    )
}

fn assert_vec(label: &str, got: Vec3, want: Vec3) {
    assert!(
        got.distance(want) <= 1e-4,
        "{label}: got {got}, want {want} (off {})",
        got.distance(want)
    );
}

// ── Through the real auto-attack ────────────────────────────────────────────

const SIM_TICK: Duration = Duration::from_millis(16);
const FRAMES: u32 = 150;

/// What a run drew: every landed swing marker the attacker's swings carried,
/// and every crescent spawned, by frame.
#[derive(Resource, Default)]
struct Seen {
    frame: u32,
    /// (frame, hand, what granted it) for each landed swing.
    swings: Vec<(u32, WeaponHand, Option<ExtraSwingSource>)>,
    /// (frame, the unit it stands on, its offset) for each crescent.
    crescents: Vec<(u32, Entity, Vec3)>,
}

/// `consume_swing_signals`' part: read each landed swing's marker, then
/// despawn it.
fn sweep_swings(
    mut commands: Commands,
    mut seen: ResMut<Seen>,
    swings: Query<(Entity, &AutoAttackSwing, Option<&ExtraSwingLanded>)>,
) {
    let frame = seen.frame;
    for (e, s, extra) in swings.iter() {
        seen.swings.push((frame, s.hand, extra.map(|x| x.0)));
        commands.entity(e).despawn();
    }
}

fn record_crescents(
    mut seen: ResMut<Seen>,
    new: Query<&CrescentAnchor, (Added<CrescentAnchor>, With<CrescentFlare>)>,
) {
    let frame = seen.frame;
    for a in new.iter() {
        seen.crescents.push((frame, a.unit, a.offset));
    }
    seen.frame += 1;
}

fn sim_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::asset::AssetPlugin::default(),
        TransformPlugin,
    ));
    app.init_asset::<Mesh>();
    app.init_asset::<StandardMaterial>();
    app.init_asset::<Image>();
    app.insert_resource(TimeUpdateStrategy::ManualDuration(SIM_TICK))
        .insert_resource(MatchCountdown {
            time_remaining: 0.0,
            gates_opened: true,
        })
        .insert_resource(CombatLog::default())
        .insert_resource(GameRng::from_seed(7))
        .insert_resource(AbilityDefinitions::default())
        .insert_resource(ActiveMapGeometry {
            bounds: Default::default(),
            volumes: Vec::new(),
            cover_anchors: Vec::new(),
        })
        .init_resource::<Seen>();
    // The client's order: the swings land, the crescents are read off their
    // markers, then the markers are consumed; the crescents animate in
    // `Update` and stand on the body in `PostUpdate`.
    app.add_systems(
        Update,
        (
            combat_auto_attack,
            spawn_extra_swing_crescents,
            sweep_swings,
            record_crescents,
            update_crescent_flares,
            cleanup_crescent_flares,
        )
            .chain(),
    );
    app.add_systems(
        PostUpdate,
        place_anchored_crescents.before(TransformSystem::TransformPropagate),
    );
    app
}

fn certain_extra_swing(item: ItemId) -> ProcSlot {
    ProcSlot {
        item,
        name: format!("{item:?}"),
        config: ProcConfig {
            trigger: ProcTrigger::MeleeHit,
            chance: 1.0,
            effect: ProcEffect::ExtraSwing,
            magnitude: 0.0,
            duration: 0.0,
            internal_cooldown: 0.0,
        },
        remaining_icd: 0.0,
    }
}

fn certain_windfury() -> ActiveAuras {
    ActiveAuras {
        auras: vec![Aura {
            effect_type: AuraType::WindfuryBuff,
            magnitude: 1.0,
            duration: 1000.0,
            ..Default::default()
        }],
    }
}

/// How a run is set up.
#[derive(Clone, Copy)]
struct Setup {
    /// The extra-swing item the Warrior wears, if any.
    item: Option<ItemId>,
    windfury: bool,
    /// The target's dodge chance.
    dodge: f32,
    /// The target's health.
    health: f32,
    /// A dual-wielder whose main hand never comes round: every main-hand
    /// swing seen is one an off-hand hit procced.
    dual: bool,
    /// One swing only: the main hand is ready and slow.
    one_swing: bool,
    /// Frames to play (`one_swing` plays its own few).
    frames: u32,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            item: Some(ItemId::HandOfJustice),
            windfury: false,
            dodge: 0.0,
            health: 1.0e6,
            dual: false,
            one_swing: false,
            frames: FRAMES,
        }
    }
}

struct Run {
    attacker: Entity,
    target: Entity,
    seen: Seen,
    tornadoes: usize,
    procs: usize,
}

impl Run {
    /// Landed main-hand swings.
    fn landed_main(&self) -> usize {
        self.seen
            .swings
            .iter()
            .filter(|(_, h, _)| *h == WeaponHand::Main)
            .count()
    }

    /// Landed swings an item granted.
    fn landed_item_swings(&self) -> usize {
        self.seen
            .swings
            .iter()
            .filter(|(_, _, s)| matches!(s, Some(ExtraSwingSource::Trinket(_))))
            .count()
    }

    /// The crescent fans drawn: four crescents a fan, all spawned on one frame.
    fn fans(&self) -> usize {
        let mut by_frame: BTreeMap<u32, usize> = BTreeMap::new();
        for (f, _, _) in &self.seen.crescents {
            *by_frame.entry(*f).or_default() += 1;
        }
        for (f, n) in &by_frame {
            assert_eq!(n % COUNT, 0, "frame {f} drew {n} crescents, not whole fans");
        }
        self.seen.crescents.len() / COUNT
    }
}

fn run(setup: Setup) -> Run {
    let mut app = sim_app();
    let mut mage = Combatant::new(2, 0, CharacterClass::Mage);
    mage.max_health = setup.health.max(1.0);
    mage.current_health = setup.health;
    mage.dodge_chance = setup.dodge;
    mage.parry_chance = 0.0;
    let target = app
        .world_mut()
        .spawn((
            mage,
            Transform::from_translation(Vec3::new(1.5, 1.0, 0.0)),
            PlayMatchEntity,
        ))
        .id();
    let mut warrior = Combatant::new(1, 0, CharacterClass::Warrior);
    warrior.target = Some(target);
    if setup.one_swing {
        warrior.weapon_speed = 2.0;
        warrior.attack_timer = 2.0;
    } else if setup.dual {
        warrior.weapon_speed = 1000.0;
        warrior.offhand_damage = 20.0;
        warrior.offhand_weapon_speed = 0.2;
    } else {
        warrior.weapon_speed = 0.2;
    }
    if let Some(item) = setup.item {
        warrior.proc_trinkets.push(certain_extra_swing(item));
    }
    let mut entity = app.world_mut().spawn((
        warrior,
        Transform::from_translation(Vec3::new(0.0, 1.0, 0.0)),
        PlayMatchEntity,
    ));
    if setup.windfury {
        entity.insert(certain_windfury());
    }
    let attacker = entity.id();
    let body = app
        .world_mut()
        .spawn((VisualBody { rest_y: 0.0 }, Transform::default()))
        .id();
    app.world_mut().entity_mut(attacker).add_child(body);

    let frames = if setup.one_swing { 10 } else { setup.frames };
    let mut tornadoes = 0;
    for _ in 0..frames {
        app.update();
        let mut funnels = app.world_mut().query::<(Entity, &WindfuryTornado)>();
        let spun: Vec<Entity> = funnels
            .iter(app.world())
            .filter(|(_, t)| t.target == attacker)
            .map(|(e, _)| e)
            .collect();
        for e in spun {
            tornadoes += 1;
            app.world_mut().despawn(e);
        }
    }
    let procs = app
        .world()
        .resource::<CombatLog>()
        .entries
        .iter()
        .filter(|e| e.message.contains("(extra attack)"))
        .count();
    let seen = std::mem::take(&mut *app.world_mut().resource_mut::<Seen>());
    Run {
        attacker,
        target,
        seen,
        tornadoes,
        procs,
    }
}

/// Every Hand of Justice swing that lands draws one fan of Cheap Shot's four
/// crescents, on the frame it lands, standing on the WEARER, and no tornado.
/// Control: the same Warrior bare lands its swings and draws none.
#[test]
fn a_landed_hand_of_justice_swing_draws_the_crescents_on_its_wearer() {
    let worn = run(Setup::default());
    assert!(worn.procs >= 5, "too few procs to judge: {}", worn.procs);
    // Nothing is avoided and the target outlives the run, so every proc's
    // swing landed.
    assert_eq!(worn.landed_item_swings(), worn.procs);
    assert_eq!(worn.fans(), worn.procs, "one fan per landed extra swing");
    assert_eq!(worn.tornadoes, 0, "Hand of Justice spun a Windfury tornado");
    for (_, unit, _) in &worn.seen.crescents {
        assert_eq!(*unit, worn.attacker, "a crescent stands on someone else");
        assert_ne!(*unit, worn.target);
    }
    // Each fan is drawn on the frame its swing landed.
    let landed: Vec<u32> = worn
        .seen
        .swings
        .iter()
        .filter(|(_, _, s)| s.is_some())
        .map(|(f, _, _)| *f)
        .collect();
    let mut drawn: Vec<u32> = worn.seen.crescents.iter().map(|(f, _, _)| *f).collect();
    drawn.dedup();
    assert_eq!(drawn, landed);

    let bare = run(Setup {
        item: None,
        ..Setup::default()
    });
    assert!(bare.landed_main() >= 5, "control: too few swings");
    assert_eq!(bare.procs, 0);
    assert_eq!(bare.fans(), 0, "a plain swing drew the crescents");
}

/// Windfury Totem's extra swing is marked as landed too, and still draws its
/// tornado and never the crescents.
#[test]
fn windfury_totems_extra_swing_draws_its_tornado_not_the_crescents() {
    let totem = run(Setup {
        item: None,
        windfury: true,
        ..Setup::default()
    });
    let marked = totem
        .seen
        .swings
        .iter()
        .filter(|(_, _, s)| *s == Some(ExtraSwingSource::WindfuryTotem))
        .count();
    assert!(marked >= 5, "too few totem swings to judge: {marked}");
    assert!(totem.tornadoes > 0, "the totem's swing spun no tornado");
    assert_eq!(totem.fans(), 0, "the totem's swing drew the crescents");
}

/// An extra swing the target DODGES draws nothing, though the trinket procced:
/// against a target that dodges half of everything, the fans are exactly the
/// extra swings that landed. Every swing of the timer's that lands procs, so
/// `procs` of the landed main-hand swings were the timer's.
#[test]
fn a_dodged_extra_swing_draws_nothing() {
    let r = run(Setup {
        dodge: 0.5,
        frames: 4 * FRAMES,
        ..Setup::default()
    });
    let landed_extra = r.landed_main() - r.procs;
    let dodged_extra = r.procs - landed_extra;
    assert!(dodged_extra > 0, "no extra swing was dodged");
    assert!(landed_extra > 0, "no extra swing landed");
    assert_eq!(r.landed_item_swings(), landed_extra);
    assert_eq!(r.fans(), landed_extra, "a dodged extra swing drew a fan");
}

/// An extra swing whose target the swing before it killed is never applied
/// (dying-blow order), so it draws nothing though its proc was logged. Control:
/// the same one swing against a target that survives draws one fan.
#[test]
fn an_extra_swing_whose_target_died_draws_nothing() {
    let killed = run(Setup {
        health: 1.0,
        one_swing: true,
        ..Setup::default()
    });
    assert_eq!(killed.procs, 1, "the killing swing procced");
    assert_eq!(killed.landed_main(), 1, "only the killing swing landed");
    assert_eq!(killed.fans(), 0, "an extra swing at a corpse drew a fan");

    let lived = run(Setup {
        one_swing: true,
        ..Setup::default()
    });
    assert_eq!(lived.procs, 1);
    assert_eq!(lived.landed_main(), 2);
    assert_eq!(lived.fans(), 1);
}

/// An OFF-hand hit procs a main-hand extra swing: the fan is drawn for it all
/// the same, on the wearer.
#[test]
fn an_off_hand_proc_draws_the_crescents() {
    let r = run(Setup {
        dual: true,
        ..Setup::default()
    });
    assert!(r.procs >= 5, "too few procs: {}", r.procs);
    assert_eq!(
        r.landed_main(),
        r.procs,
        "every main-hand swing is an extra"
    );
    assert_eq!(r.fans(), r.procs);
    assert!(r.seen.crescents.iter().all(|(_, u, _)| *u == r.attacker));
}

/// Every item extra swing carries Hand of Justice's proc in this sim (Gressil's
/// by design), so it draws Hand of Justice's crescents: Gressil's as well.
#[test]
fn gressils_extra_swing_draws_the_crescents_too() {
    let r = run(Setup {
        item: Some(ItemId::Gressil),
        ..Setup::default()
    });
    assert!(r.procs >= 5);
    assert_eq!(r.fans(), r.procs);
    assert_eq!(r.tornadoes, 0);
    assert_eq!(
        ExtraSwingDraw::of(ExtraSwingSource::Trinket(ItemId::Gressil)),
        ExtraSwingDraw::Crescents
    );
}

// ── The visual, fed a landed swing ──────────────────────────────────────────

const TICK: Duration = Duration::from_millis(16);
const WEARER_AT: Vec3 = Vec3::new(2.0, 1.0, -3.0);
const TARGET_AT: Vec3 = Vec3::new(4.0, 1.0, -3.0);

/// How the wearer's root runs and its drawn body sits off it.
#[derive(Resource, Default)]
struct Motion {
    run: Vec3,
    /// The body's local offset off its rest, as a gait or a swing step sets it.
    body: Vec3,
}

#[derive(Component)]
struct Runner;

fn run_and_step(
    time: Res<Time>,
    motion: Res<Motion>,
    mut units: Query<&mut Transform, (With<Runner>, Without<VisualBody>)>,
    mut bodies: Query<&mut Transform, (With<VisualBody>, Without<Runner>)>,
) {
    for mut t in units.iter_mut() {
        t.translation += motion.run * time.delta_secs();
    }
    for mut t in bodies.iter_mut() {
        t.translation = motion.body;
    }
}

struct Harness {
    app: App,
    wearer: Entity,
    target: Entity,
    frames: u32,
}

impl Harness {
    fn new() -> Self {
        Self::with_tick(TICK)
    }

    fn with_tick(tick: Duration) -> Self {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::asset::AssetPlugin::default(),
            TransformPlugin,
        ));
        app.init_asset::<Mesh>();
        app.init_asset::<StandardMaterial>();
        app.init_asset::<Image>();
        app.insert_resource(TimeUpdateStrategy::ManualDuration(tick));
        app.init_resource::<Motion>();
        app.add_systems(
            Update,
            (
                run_and_step,
                spawn_extra_swing_crescents,
                despawn_markers,
                update_crescent_flares,
                cleanup_crescent_flares,
            )
                .chain(),
        );
        app.add_systems(
            PostUpdate,
            place_anchored_crescents.before(TransformSystem::TransformPropagate),
        );
        let wearer = Self::unit(&mut app, 1, CharacterClass::Warrior, WEARER_AT);
        app.world_mut().entity_mut(wearer).insert(Runner);
        let target = Self::unit(&mut app, 2, CharacterClass::Mage, TARGET_AT);
        app.update();
        Harness {
            app,
            wearer,
            target,
            frames: 0,
        }
    }

    fn unit(app: &mut App, team: u8, class: CharacterClass, at: Vec3) -> Entity {
        let unit = app
            .world_mut()
            .spawn((
                Transform::from_translation(at),
                Combatant::new(team, 0, class),
                PlayMatchEntity,
            ))
            .id();
        let body = app
            .world_mut()
            .spawn((VisualBody { rest_y: 0.0 }, Transform::default()))
            .id();
        app.world_mut().entity_mut(unit).add_child(body);
        unit
    }

    fn tick(&mut self) {
        self.frames += 1;
        assert!(self.frames < 600, "the crescents never ended");
        self.app.update();
    }

    /// A landed swing by the wearer at the target, as the sim marks it.
    fn land(&mut self, extra: Option<ExtraSwingSource>) {
        let (w, t) = (self.wearer, self.target);
        let mut swing = self.app.world_mut().spawn(AutoAttackSwing {
            attacker: w,
            target: t,
            kind: AutoAttackKind::Melee,
            is_crit: false,
            hand: WeaponHand::Main,
        });
        if let Some(source) = extra {
            swing.insert(ExtraSwingLanded(source));
        }
    }

    fn hand_of_justice(&mut self) {
        self.land(Some(ExtraSwingSource::Trinket(ItemId::HandOfJustice)));
    }

    fn camera(&mut self, eye: Vec3) {
        let at = WEARER_AT + Vec3::Y;
        self.app.world_mut().spawn((
            Camera3d::default(),
            Transform::from_translation(eye).looking_at(at, Vec3::Y),
        ));
    }

    fn crescents(&mut self) -> Vec<(CrescentFlare, CrescentAnchor, Transform)> {
        let mut q = self
            .app
            .world_mut()
            .query::<(&CrescentFlare, &CrescentAnchor, &Transform)>();
        let mut v: Vec<_> = q
            .iter(self.app.world())
            .map(|(f, a, t)| (f.clone(), *a, *t))
            .collect();
        v.sort_by(|a, b| a.0.delay.total_cmp(&b.0.delay));
        v
    }

    /// The wearer's rendered root: its root, moved by its body's offset.
    fn drawn_root(&mut self) -> Vec3 {
        let root = self.app.world().get::<Transform>(self.wearer).unwrap();
        root.translation + root.rotation * self.app.world().resource::<Motion>().body
    }
}

fn despawn_markers(mut commands: Commands, swings: Query<Entity, With<AutoAttackSwing>>) {
    for e in swings.iter() {
        commands.entity(e).despawn();
    }
}

/// The halo stands over the wearer's DRAWN body — its root moved by the
/// body's own offset (a swing step, a bob) — not over its sim root and not
/// over the unit it hit, and follows that body as the wearer runs.
#[test]
fn the_halo_stands_on_the_wearers_drawn_body_and_follows_it() {
    let mut h = Harness::new();
    h.app.world_mut().resource_mut::<Motion>().body = Vec3::new(0.0, 0.4, 0.25);
    h.hand_of_justice();
    h.tick();
    let cs = h.crescents();
    assert_eq!(cs.len(), COUNT);
    for (i, (_, anchor, _)) in cs.iter().enumerate() {
        assert_eq!(anchor.unit, h.wearer);
        assert_vec(
            &format!("crescent {i}'s offset"),
            anchor.offset,
            halo_offset(i),
        );
    }
    // Run the wearer and move its body; every frame each crescent stands at
    // its place on the drawn body.
    {
        let mut m = h.app.world_mut().resource_mut::<Motion>();
        m.run = Vec3::new(7.0, 0.0, -3.0);
    }
    for frame in 0..20 {
        let step = Vec3::new(0.0, 0.3 * (frame as f32 * 0.7).sin(), -0.2);
        h.app.world_mut().resource_mut::<Motion>().body = step;
        h.tick();
        let root = h.drawn_root();
        let sim_root = h
            .app
            .world()
            .get::<Transform>(h.wearer)
            .unwrap()
            .translation;
        assert!(
            root.distance(sim_root) > 0.1,
            "the body stands off its root"
        );
        for (i, (_, _, t)) in h.crescents().iter().enumerate() {
            assert_vec(
                &format!("frame {frame}, crescent {i}"),
                t.translation,
                root + halo_offset(i),
            );
        }
    }
    let travelled = h
        .app
        .world()
        .get::<Transform>(h.wearer)
        .unwrap()
        .translation
        - WEARER_AT;
    assert!(travelled.length() > 2.0, "the wearer barely moved");
}

/// The fan is Cheap Shot's: four crescents in two strokes 100 ms apart, each
/// living 0.42 s, every one done inside the client's 634 ms, and the whole
/// draw is those four quads — no tornado, no floor ripple.
#[test]
fn the_fan_is_cheap_shots_four_crescents_and_nothing_else() {
    let mut h = Harness::new();
    h.app
        .world_mut()
        .spawn(AutoAttackSwing {
            attacker: h.wearer,
            target: h.target,
            kind: AutoAttackKind::Melee,
            is_crit: false,
            hand: WeaponHand::Main,
        })
        .insert(ExtraSwingLanded(ExtraSwingSource::Trinket(
            ItemId::HandOfJustice,
        )));
    h.app
        .world_mut()
        .run_system_once(spawn_extra_swing_crescents)
        .unwrap();
    // `consume_swing_signals`' part, so the next frame does not read it again.
    h.app.world_mut().run_system_once(despawn_markers).unwrap();
    let mut meshes = h.app.world_mut().query::<&Mesh3d>();
    assert_eq!(
        meshes.iter(h.app.world()).count(),
        COUNT,
        "only the crescents"
    );
    let mut tornadoes = h.app.world_mut().query::<&WindfuryTornado>();
    assert_eq!(tornadoes.iter(h.app.world()).count(), 0);

    let cs = h.crescents();
    let delays: Vec<f32> = cs.iter().map(|(f, _, _)| f.delay).collect();
    for (i, d) in delays.iter().enumerate() {
        assert!((d - STAGGER * i as f32).abs() < 1e-6, "delays {delays:?}");
    }
    // Two strokes: the second pair starts 100 ms after the first.
    assert!((delays[2] - delays[0] - 0.1).abs() < 1e-6);
    for (f, _, t) in &cs {
        assert_eq!(f.lifetime, LIFETIME);
        assert_eq!(f.size, SIZE);
        assert_eq!(t.scale, Vec3::splat(SIZE));
        assert!(
            f.delay + f.lifetime <= MODEL_SECS,
            "outlives the 634 ms model"
        );
    }

    // It plays out and ends: nothing left once the last crescent's dwell is
    // over.
    let frames_to_end = ((3.0 * STAGGER + LIFETIME) / TICK.as_secs_f32()).ceil() as u32 + 2;
    for _ in 0..frames_to_end {
        h.tick();
    }
    assert!(h.crescents().is_empty(), "the fan outlived its 0.57 s");
}

/// The stroke is alpha-blended in Cheap Shot's colour track at the shared
/// AS-435 level: at birth, the track's first stop at level 1.0 in linear light,
/// fully opaque on its rung.
#[test]
fn the_crescents_are_blended_at_the_shared_crescent_level() {
    let mut h = Harness::new();
    h.hand_of_justice();
    h.app
        .world_mut()
        .run_system_once(spawn_extra_swing_crescents)
        .unwrap();
    let mut q = h
        .app
        .world_mut()
        .query::<&MeshMaterial3d<StandardMaterial>>();
    let handles: Vec<Handle<StandardMaterial>> =
        q.iter(h.app.world()).map(|m| m.0.clone()).collect();
    assert_eq!(handles.len(), COUNT);
    let materials = h.app.world().resource::<Assets<StandardMaterial>>();
    let birth = Color::srgb(BIRTH[0], BIRTH[1], BIRTH[2]).to_linear();
    for handle in handles {
        let m = materials.get(&handle).unwrap();
        assert_eq!(m.alpha_mode, AlphaMode::Blend);
        assert!(m.unlit);
        assert!(m.base_color_texture.is_some());
        let c = m.base_color.to_linear();
        for (got, want) in [
            (c.red, birth.red * LEVEL),
            (c.green, birth.green * LEVEL),
            (c.blue, birth.blue * LEVEL),
            (c.alpha, 1.0),
        ] {
            assert!((got - want).abs() < 1e-5, "{c:?}");
        }
    }
}

/// The fan's roll: crescent `i` lies tangent to the ring, plus Cheap Shot's
/// roll step.
const ROLL_STEP: f32 = 0.40;

/// With a camera, every crescent stands on its true point's view ray at or in
/// front of the body's nearest point, scaled so it covers the same pixels, and
/// faces the camera at its roll: the halo behind the head is drawn over the
/// body, not buried by it. Each frame the drawn body moves (a bob, a step, a
/// lift), and each crescent is checked against THIS frame's body. Control: the
/// same frames with no camera stand each at its true point, at the animator's
/// scale.
fn held_in_front(label: &str, eye_offset: Vec3, lift: f32) {
    let eye = WEARER_AT + eye_offset;
    let mut held = Harness::new();
    held.camera(eye);
    let cam_rot = Transform::from_translation(eye)
        .looking_at(WEARER_AT + Vec3::Y, Vec3::Y)
        .rotation;
    let mut free = Harness::new();
    for h in [&mut held, &mut free] {
        h.hand_of_justice();
    }
    let mut moved = 0;
    for frame in 0..20 {
        let body = Vec3::new(
            0.1 * (frame as f32 * 0.9).cos(),
            lift + 0.25 * (frame as f32 * 1.3).sin(),
            0.15 * (frame as f32 * 0.5).sin(),
        );
        for h in [&mut held, &mut free] {
            h.app.world_mut().resource_mut::<Motion>().body = body;
            h.tick();
        }
        // From the second stroke on, every crescent is showing.
        if frame < 10 {
            continue;
        }
        let root = held.drawn_root();
        let forward = (WEARER_AT + Vec3::Y - eye).normalize();
        let nearest = [
            root - Vec3::Y * BODY_HALF_SEGMENT,
            root + Vec3::Y * BODY_HALF_SEGMENT,
        ]
        .iter()
        .map(|p| (*p - eye).dot(forward))
        .fold(f32::INFINITY, f32::min)
            - BODY_RADIUS
            - HOLD_CLEARANCE;
        let (h_cs, f_cs) = (held.crescents(), free.crescents());
        assert_eq!(h_cs.len(), COUNT, "{label}");
        for (i, ((_, _, h), (_, _, f))) in h_cs.iter().zip(f_cs.iter()).enumerate() {
            let at = format!("{label}, frame {frame}, crescent {i}");
            let truly = root + halo_offset(i);
            assert_vec(&format!("{at} (no camera)"), f.translation, truly);
            assert!(f.scale.x > 0.0, "{at} is not showing yet");
            let depth = (h.translation - eye).dot(forward);
            assert!(depth <= nearest + 1e-4, "{at} is behind the body");
            // On its own view ray, scaled by the same ratio.
            let ray = (truly - eye).normalize();
            assert!(
                (h.translation - eye).normalize().distance(ray) < 1e-4,
                "{at}"
            );
            let k = (h.translation - eye).length() / (truly - eye).length();
            assert!((h.scale.x / f.scale.x - k).abs() < 1e-4, "{at}");
            if k < 0.999 {
                moved += 1;
            }
            // It faces the camera, rolled about the view axis by its own roll.
            let roll = i as f32 / COUNT as f32 * TAU + ROLL_STEP;
            let want = cam_rot * Quat::from_rotation_z(roll);
            assert!(
                (h.rotation * Vec3::Z).distance(cam_rot * Vec3::Z) < 1e-5,
                "{at} does not face the camera"
            );
            assert!(
                (h.rotation * Vec3::X).distance(want * Vec3::X) < 1e-5,
                "{at} is rolled wrong"
            );
        }
    }
    assert!(
        moved > 0,
        "{label}: no crescent stood behind the body to hold"
    );
}

/// At the match camera: 64 yd off, pitched about 50 degrees down.
#[test]
fn the_halo_is_held_in_front_of_the_body_at_the_match_camera() {
    held_in_front("match camera", Vec3::new(0.0, 49.0, 41.0), 0.0);
}

/// At a low pitch, from the side.
#[test]
fn the_halo_is_held_in_front_of_the_body_at_a_low_pitch() {
    held_in_front("low pitch", Vec3::new(28.0, 6.0, 9.0), 0.0);
}

/// Zoomed in near.
#[test]
fn the_halo_is_held_in_front_of_the_body_up_close() {
    held_in_front("near zoom", Vec3::new(-4.0, 7.0, 8.0), 0.0);
}

/// On a body lifted 1.5 yd (a Cyclone's lift): the halo rides the drawn body,
/// not the root left on the ground.
#[test]
fn the_halo_rides_a_lifted_body() {
    held_in_front("lifted", Vec3::new(0.0, 14.0, 16.0), 1.5);
}

/// The fan lasts its seconds at any frame rate: at 8, 16 and 33 ms a frame,
/// each crescent shows from its stagger to its stagger plus 0.42 s on an
/// independent clock (frames × dt), and the last is gone by 0.57 s.
#[test]
fn the_fan_keeps_its_timing_at_any_frame_rate() {
    for ms in [8u64, 16, 33] {
        let dt = ms as f32 / 1000.0;
        let mut h = Harness::with_tick(Duration::from_millis(ms));
        h.hand_of_justice();
        let mut frames = 0u32;
        loop {
            h.tick();
            frames += 1;
            let t = frames as f32 * dt;
            let cs = h.crescents();
            if cs.is_empty() {
                break;
            }
            for (i, (_, _, tr)) in cs.iter().enumerate() {
                let from = STAGGER * i as f32;
                if (t - from).abs() < 1e-3 {
                    continue;
                }
                assert_eq!(
                    tr.scale.x > 0.0,
                    t > from,
                    "{ms} ms: crescent {i} at {t:.3} s"
                );
            }
        }
        let last = 3.0 * STAGGER + LIFETIME;
        let shown = (frames - 1) as f32 * dt;
        assert!(
            shown < last + 1e-4 && shown > last - dt - 1e-4,
            "{ms} ms: the fan showed {shown:.3} s, not {last} s"
        );
    }
}

/// Every crescent is tagged for the match, so the match's cleanup takes it.
#[test]
fn the_crescents_are_tagged_for_the_match() {
    let mut h = Harness::new();
    h.hand_of_justice();
    h.tick();
    let mut q = h
        .app
        .world_mut()
        .query_filtered::<(), (With<CrescentFlare>, With<PlayMatchEntity>)>();
    assert_eq!(q.iter(h.app.world()).count(), COUNT);
}

/// A swing with no extra-swing marker, and a totem's marked swing, draw no
/// crescents; Hand of Justice's does. All three by the same wearer.
#[test]
fn only_an_items_landed_extra_swing_draws() {
    let mut h = Harness::new();
    h.land(None);
    h.land(Some(ExtraSwingSource::WindfuryTotem));
    h.tick();
    assert!(h.crescents().is_empty());
    h.hand_of_justice();
    h.tick();
    assert_eq!(h.crescents().len(), COUNT);
}

/// A wearer that is despawned mid-flash leaves its crescents where they last
/// stood, still drawn at the animator's scale frame by frame, and they still
/// end on time. Control: a twin whose wearer stays draws each crescent at the
/// same scale on the same frame.
#[test]
fn the_crescents_outlive_a_despawned_wearer() {
    let mut h = Harness::new();
    let mut twin = Harness::new();
    for x in [&mut h, &mut twin] {
        x.hand_of_justice();
        x.tick();
        x.tick();
    }
    let before: Vec<Vec3> = h
        .crescents()
        .iter()
        .map(|(_, _, t)| t.translation)
        .collect();
    let w = h.wearer;
    h.app.world_mut().entity_mut(w).despawn();
    let mut shown = 0;
    for frame in 0..20 {
        h.tick();
        twin.tick();
        let (cs, ts) = (h.crescents(), twin.crescents());
        assert_eq!(cs.len(), COUNT, "frame {frame}: a crescent was dropped");
        assert_eq!(ts.len(), COUNT);
        for (i, ((_, _, c), (_, _, t))) in cs.iter().zip(ts.iter()).enumerate() {
            assert_eq!(
                c.translation, before[i],
                "frame {frame}: crescent {i} moved off where it stood"
            );
            assert_eq!(
                c.scale, t.scale,
                "frame {frame}: crescent {i} is not drawn at the animator's scale"
            );
            if c.scale.x > 0.0 {
                shown += 1;
            }
        }
    }
    assert!(shown > 0, "no crescent was showing after the despawn");
    for _ in 0..60 {
        h.tick();
    }
    assert!(h.crescents().is_empty());
}
