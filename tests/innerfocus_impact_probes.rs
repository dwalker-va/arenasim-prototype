//! Probes for `innerfocus_impact_chest.m2`'s one implementation
//! (`rendering/effects/innerfocus_impact.rs`, AS-506), which Inner Focus and
//! Divine Favor both play, each at its own bench's look: Inner Focus's comets
//! and stars ride the chest, Divine Favor's points, streaks and flares are
//! world-space client particles.
//!
//! These drive the graphical chain off the sim's `AuraLanding` markers and
//! assert WORLD geometry through `GlobalTransform`, on both looks at once:
//! where each impact plays (the drawn chest), that every riding piece and
//! every particle is drawn on its own view ray in front of the drawn body (a
//! unit that runs, bobs and is lifted, a combatant and a pet, at 8, 16 and
//! 33 ms frames, under the match camera and the near low one), that every
//! live unowned particle is held on the unit it was emitted on, and that a
//! bearer despawned mid-flight leaves its particles flying on their true
//! path. Each look's own numbers are pinned elsewhere: Inner Focus's against
//! its bench in `tests/inner_focus_visual_probes.rs`, Divine Favor's emitter
//! records in `paladin_oneshots.rs`'s tests.
//!
//! Runs on `MinimalPlugins` + `AssetPlugin` + `TransformPlugin` — no window,
//! no GPU. The systems run in the order `states/mod.rs` registers them.

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use bevy::prelude::*;
use bevy::time::TimeUpdateStrategy;

use arenasim::states::play_match::ability_config::AbilityDefinitions;
use arenasim::states::play_match::components::{
    AuraLanding, AuraLandingKind, ClientParticle, Combatant, HealCastHand, HealCastKind, Pet,
    PetType, PolymorphedVisual, VisualBody,
};
use arenasim::states::play_match::{
    animate_client_particles, billboard_hunter_shots, hold_body_particles,
    place_innerfocus_impacts, spawn_innerfocus_impacts, spawn_instant_cast_hands,
    unhold_body_particles, update_heal_cast_glows, update_innerfocus_impacts, BodyHeldParticle,
    FlashPiece, InnerFocusImpact, InnerFocusImpactKind, InnerFocusImpactPiece,
};
use arenasim::CharacterClass;
use common::drawn_body::{
    assert_held, cameras, drawn_centre, drawn_point, gait, COMBATANT_Y, PET_BODY_Y, PET_SIM_Y,
    PET_STATURE,
};

const TICK: Duration = Duration::from_millis(16);
const DT: f32 = 0.016;
/// The chest attachment both benches draw the model at (`ANCH.chest`).
const CHEST: f32 = 1.45;
/// Both landings, each played on the unit itself.
const LANDINGS: [AuraLandingKind; 2] = [
    AuraLandingKind::InnerFocusFlash,
    AuraLandingKind::DivineFavorBurst,
];

struct Harness {
    app: App,
}

impl Harness {
    fn new() -> Self {
        Self::at_frame(TICK)
    }

    fn at_frame(frame: Duration) -> Self {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::asset::AssetPlugin::default(),
            bevy::transform::TransformPlugin,
        ));
        app.init_asset::<Mesh>();
        app.init_asset::<StandardMaterial>();
        app.init_asset::<Image>();
        app.insert_resource(TimeUpdateStrategy::ManualDuration(frame));
        app.insert_resource(AbilityDefinitions::default());
        // As `states/mod.rs` orders them, then the `BodyPlacement` pass
        // (PostUpdate in the client).
        app.add_systems(
            Update,
            (
                unhold_body_particles,
                spawn_instant_cast_hands,
                spawn_innerfocus_impacts,
                update_innerfocus_impacts,
                update_heal_cast_glows,
                animate_client_particles,
                billboard_hunter_shots,
                place_innerfocus_impacts,
                hold_body_particles,
            )
                .chain(),
        );
        // Warm the clock: Bevy's first update has a zero delta.
        app.update();
        Harness { app }
    }

    fn unit(&mut self, class: CharacterClass, at: Vec3) -> Entity {
        let world = self.app.world_mut();
        let unit = world
            .spawn((Combatant::new(1, 0, class), Transform::from_translation(at)))
            .id();
        let body = world
            .spawn((VisualBody { rest_y: 0.0 }, Transform::default()))
            .id();
        world.entity_mut(unit).add_child(body);
        unit
    }

    fn land(&mut self, target: Entity, kind: AuraLandingKind) {
        self.app.world_mut().spawn(AuraLanding {
            target,
            kind,
            caster: Some(target),
        });
    }

    fn tick(&mut self, frames: u32) {
        for _ in 0..frames {
            self.app.update();
        }
    }

    fn impacts(&mut self) -> Vec<(Entity, InnerFocusImpactKind, Entity, Vec3, Visibility)> {
        let mut q = self
            .app
            .world_mut()
            .query::<(Entity, &InnerFocusImpact, &GlobalTransform, &Visibility)>();
        q.iter(self.app.world())
            .map(|(e, r, g, v)| (e, r.kind, r.bearer, g.translation(), *v))
            .collect()
    }

    fn pieces(&mut self) -> usize {
        let mut q = self.app.world_mut().query::<&InnerFocusImpactPiece>();
        q.iter(self.app.world()).count()
    }

    fn hands(&mut self) -> Vec<(HealCastKind, Entity)> {
        let mut q = self.app.world_mut().query::<&HealCastHand>();
        q.iter(self.app.world())
            .map(|h| (h.kind, h.caster))
            .collect()
    }

    fn markers(&mut self) -> usize {
        let mut q = self.app.world_mut().query::<&AuraLanding>();
        q.iter(self.app.world()).count()
    }
}

/// Every live world-space particle, `(entity, the unit its hold names, if any,
/// where it truly is)`: read off `ClientParticle` alone, so a particle held on
/// nobody, or on the wrong unit, is still seen.
fn every_particle(h: &mut Harness) -> Vec<(Entity, Option<Entity>, Vec3)> {
    let world = h.app.world_mut();
    let mut q = world.query::<(
        Entity,
        &ClientParticle,
        Option<&BodyHeldParticle>,
        &GlobalTransform,
    )>();
    q.iter(world)
        .filter(|(_, p, _, _)| !p.owned && p.age < p.life)
        .map(|(e, _, held, g)| {
            (
                e,
                held.map(|b| b.body),
                held.map_or(g.translation(), |b| b.at),
            )
        })
        .collect()
}

/// A bearer — or a pet — at its start, its drawn body a `VisualBody` child at
/// its rest pose: the unit, its body, its start.
fn bearer(h: &mut Harness, pet: bool) -> (Entity, Entity, Vec3) {
    let (start, rest) = if pet {
        (Vec3::new(1.0, PET_SIM_Y, -2.0), PET_BODY_Y)
    } else {
        (Vec3::new(1.0, COMBATANT_Y, -2.0), 0.0)
    };
    let world = h.app.world_mut();
    let unit = world
        .spawn((
            Combatant::new(1, 0, CharacterClass::Priest),
            Transform::from_translation(start),
        ))
        .id();
    if pet {
        world.entity_mut(unit).insert(Pet {
            owner: Entity::PLACEHOLDER,
            pet_type: PetType::Boar,
        });
    }
    let body = world
        .spawn((
            VisualBody { rest_y: rest },
            Transform::from_xyz(0.0, rest, 0.0),
        ))
        .id();
    world.entity_mut(unit).add_child(body);
    (unit, body, start)
}

fn pose(h: &mut Harness, unit: Entity, body: Entity, root: Vec3, offset: f32, pet: bool) {
    let rest = if pet { PET_BODY_Y } else { 0.0 };
    let world = h.app.world_mut();
    world.get_mut::<Transform>(unit).unwrap().translation = root;
    world.get_mut::<Transform>(body).unwrap().translation.y = rest + offset;
}

/// What is drawn on `unit`: every impact (its kind and world transform), and
/// every SHOWN riding piece and every live particle (its entity, what it is,
/// and its world transform).
#[allow(clippy::type_complexity)]
fn drawn(
    h: &mut Harness,
    unit: Entity,
) -> (
    Vec<(InnerFocusImpactKind, GlobalTransform)>,
    Vec<(Entity, String, GlobalTransform)>,
) {
    let world = h.app.world_mut();
    let mut q = world.query::<(Entity, &InnerFocusImpact, &GlobalTransform)>();
    let rigs: Vec<(Entity, InnerFocusImpactKind, GlobalTransform)> = q
        .iter(world)
        .filter(|(_, r, _)| r.bearer == unit)
        .map(|(e, r, g)| (e, r.kind, *g))
        .collect();
    let mut pieces: Vec<(Entity, String, GlobalTransform)> = Vec::new();
    let mut q = world.query::<(Entity, &InnerFocusImpactPiece, &ChildOf, &GlobalTransform)>();
    for (e, p, parent, g) in q.iter(world) {
        if rigs.iter().any(|(r, ..)| *r == parent.parent()) {
            let what = match p.piece {
                FlashPiece::CometHead { .. } => "comet head",
                FlashPiece::CometTrail { .. } => "comet trail",
                FlashPiece::Pop { .. } => "star",
            };
            pieces.push((e, what.to_string(), *g));
        }
    }
    let mut q = world.query::<(Entity, &ClientParticle, &BodyHeldParticle, &GlobalTransform)>();
    for (e, p, held, g) in q.iter(world) {
        if p.age < p.life && held.body == unit {
            pieces.push((e, "particle".to_string(), *g));
        }
    }
    (rigs.into_iter().map(|(_, k, g)| (k, g)).collect(), pieces)
}

// ── one implementation, two looks ───────────────────────────────────────────

/// Each landing plays one impact of its own kind on its bearer, after the
/// arcane hands, and is consumed: Inner Focus's riding comets and stars and
/// no particles, Divine Favor's world-space burst at the chest and no riding
/// pieces. Each retires with its look: Divine Favor's rig after the 0.4 s
/// sequence (its particles living on), Inner Focus's after 1.0 s.
#[test]
fn each_landing_plays_the_one_impact_at_its_own_look() {
    for (landing, kind, class) in [
        (
            AuraLandingKind::InnerFocusFlash,
            InnerFocusImpactKind::InnerFocus,
            CharacterClass::Priest,
        ),
        (
            AuraLandingKind::DivineFavorBurst,
            InnerFocusImpactKind::DivineFavor,
            CharacterClass::Paladin,
        ),
    ] {
        let mut h = Harness::new();
        let at = Vec3::new(3.0, COMBATANT_Y, -2.0);
        let unit = h.unit(class, at);
        h.land(unit, landing);
        // Another renderer's marker is left alone.
        h.land(unit, AuraLandingKind::RejuvenationSwirl);
        h.tick(1);
        assert_eq!(h.markers(), 1, "{kind:?}: its own marker only");
        let impacts = h.impacts();
        assert_eq!(impacts.len(), 1, "{kind:?}");
        assert_eq!((impacts[0].1, impacts[0].2), (kind, unit));
        assert!(
            (impacts[0].3 - (at + Vec3::Y * (CHEST - COMBATANT_Y))).length() < 1e-4,
            "{kind:?}: at the chest"
        );
        assert_eq!(h.hands(), vec![(HealCastKind::Arcane, unit); 2], "{kind:?}");
        // Twenty frames in: 0.32 s.
        h.tick(19);
        let particles = every_particle(&mut h);
        match kind {
            InnerFocusImpactKind::InnerFocus => {
                assert_eq!(h.pieces(), 4 * 6 + 18, "four comets and the pop");
                assert!(particles.is_empty(), "nothing world-space");
            }
            InnerFocusImpactKind::DivineFavor => {
                assert_eq!(h.pieces(), 0, "nothing rides the chest");
                // Six flares, 60/s streaks and 280/s points: about 114 by now.
                assert!(particles.len() > 100, "{} particles", particles.len());
                for (_, on, p) in &particles {
                    assert_eq!(*on, Some(unit));
                    assert!((p.xz() - at.xz()).length() < 1.6, "{p}");
                    assert!((p.y - CHEST).abs() < 1.6, "{p}");
                }
            }
        }
        // A sheep hides what rides the chest; what is in the world flies on.
        h.app.world_mut().entity_mut(unit).insert(PolymorphedVisual);
        h.tick(1);
        assert_eq!(h.impacts()[0].4, Visibility::Hidden, "{kind:?} on a sheep");
        let particles = every_particle(&mut h);
        assert!(
            particles
                .iter()
                .all(|(e, ..)| h.app.world().get::<Visibility>(*e) != Some(&Visibility::Hidden)),
            "{kind:?}"
        );
        let life = match kind {
            InnerFocusImpactKind::InnerFocus => 1.0,
            InnerFocusImpactKind::DivineFavor => 0.4,
        };
        let mut frames = 21;
        while !h.impacts().is_empty() {
            h.tick(1);
            frames += 1;
            assert!(frames < 200, "{kind:?} never retires");
        }
        let gone = frames as f32 * DT;
        assert!(
            (gone - life).abs() <= DT + 1e-4,
            "{kind:?} retires at {gone} s, not its {life} s"
        );
        assert_eq!(h.pieces(), 0);
        if kind == InnerFocusImpactKind::DivineFavor {
            // Every particle its 400 ms owes, the last frame's included: six
            // flares, 60/s streaks and 280/s points for 0.4 s, 142 (to a
            // float's carry), every one still alive (none lives under 0.8 s).
            let n = every_particle(&mut h).len();
            assert!((141..=142).contains(&n), "{n} particles, not 142");
        }
    }
}

/// The comets' plane turns with the DRAWN body: a body spun by a Cyclone
/// (0.9 rad beyond its root's 0.7) and leaning 0.4 rad carries the comets in
/// the upright plane of its total yaw, 0.3 yd along its facing — on a pet
/// (its body laid along its facing) at the pet's stature, from its drawn
/// chest. No camera, so nothing is held.
#[test]
fn the_comets_turn_with_the_drawn_body() {
    for pet in [false, true] {
        let mut h = Harness::new();
        let (unit, body, at) = bearer(&mut h, pet);
        let root_yaw = 0.7;
        h.app
            .world_mut()
            .get_mut::<Transform>(unit)
            .unwrap()
            .rotation = Quat::from_rotation_y(root_yaw);
        let lie = if pet {
            Quat::from_rotation_x(std::f32::consts::FRAC_PI_2)
        } else {
            Quat::from_rotation_x(0.4)
        };
        h.app
            .world_mut()
            .get_mut::<Transform>(body)
            .unwrap()
            .rotation = Quat::from_rotation_y(0.9) * lie;
        h.land(unit, AuraLandingKind::InnerFocusFlash);
        h.tick(10);
        let age = 10.0 * DT;
        let turn = Quat::from_rotation_y(root_yaw + 0.9);
        let (right, forward) = (turn * Vec3::X, turn * Vec3::Z);
        let chest = drawn_point(at, 0.0, CHEST, pet);
        let stature = if pet { PET_STATURE } else { 1.0 };
        let u = (age / 0.4).min(1.0);
        let corners = [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
        let mut q = h
            .app
            .world_mut()
            .query::<(&InnerFocusImpactPiece, &GlobalTransform)>();
        let heads: Vec<(u8, Vec3, f32)> = q
            .iter(h.app.world())
            .filter_map(|(p, g)| match p.piece {
                FlashPiece::CometHead { comet } => Some((comet, g.translation(), g.scale().x)),
                _ => None,
            })
            .collect();
        assert_eq!(heads.len(), 4);
        for (comet, drawn, width) in heads {
            let (sx, sy): (f32, f32) = corners[comet as usize];
            let lerp = |s: f32| 0.74 * s + (-0.37 * s - 0.74 * s) * u;
            let off = right * lerp(sx) + Vec3::Y * lerp(sy) + forward * 0.3;
            let want = chest + off * stature;
            assert!(
                (drawn - want).length() < 1e-4,
                "pet {pet} comet {comet}: {drawn} vs {want}"
            );
            let full = 0.66 * (1.0 - 0.6 * u) * stature;
            assert!((width - full).abs() < 1e-5, "pet {pet}: width {width}");
        }
    }
}

// ── on the drawn body, in front of it ───────────────────────────────────────

/// Both looks on one unit that runs at real-play speed, bobs on its gait and
/// is lifted 1.5 yd as a Cyclone lifts one, a combatant and a pet, at 8, 16
/// and 33 ms frames, from the match camera and the near low one. Every
/// frame, against twins with no camera (which hold nothing):
///
/// - each impact stands at the unit's DRAWN chest this frame;
/// - each particle is born at the drawn body as it stands that frame: against
///   a twin whose body never leaves its rest pose it is that frame's offset
///   higher, and stays so as it flies;
/// - each riding piece and particle is drawn on its own view ray from where
///   it truly is, at least the clearance in front of the drawn body's nearest
///   point, scaled by its depth ratio.
#[test]
fn every_impact_rides_the_drawn_body_and_is_drawn_in_front_of_it() {
    let mut checked: BTreeMap<String, usize> = BTreeMap::new();
    let mut moved: BTreeMap<String, usize> = BTreeMap::new();
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    let mut births = 0;
    for frame in [8u64, 16, 33].map(Duration::from_millis) {
        let dt = frame.as_secs_f32();
        for pet in [false, true] {
            let start = bearer(&mut Harness::new(), pet).2;
            for cam in cameras(start) {
                let mut held = Harness::at_frame(frame);
                let mut truly = Harness::at_frame(frame);
                let mut flat = Harness::at_frame(frame);
                let (uh, bh, _) = bearer(&mut held, pet);
                let (ut, bt, _) = bearer(&mut truly, pet);
                let (uf, bf, _) = bearer(&mut flat, pet);
                held.app.world_mut().spawn((Camera3d::default(), cam));
                // The twins allocate the same entities, and hold nothing.
                truly.app.world_mut().spawn_empty();
                flat.app.world_mut().spawn_empty();
                let land = (0.3 / dt).ceil() as u32;
                let mut born: HashMap<Entity, f32> = HashMap::new();
                for f in 0..((1.6 / dt) as u32) {
                    if f == land {
                        for kind in LANDINGS {
                            held.land(uh, kind);
                            truly.land(ut, kind);
                            flat.land(uf, kind);
                        }
                    }
                    let (root, offset) = gait(start, f, dt);
                    pose(&mut held, uh, bh, root, offset, pet);
                    pose(&mut truly, ut, bt, root, offset, pet);
                    pose(&mut flat, uf, bf, root, 0.0, pet);
                    held.tick(1);
                    truly.tick(1);
                    flat.tick(1);
                    let label = format!(
                        "{} ms pet {pet} cam {} frame {f}",
                        frame.as_millis(),
                        cam.translation
                    );
                    let (held_rigs, held_pieces) = drawn(&mut held, uh);
                    let (true_rigs, true_pieces) = drawn(&mut truly, ut);
                    let (_, flat_pieces) = drawn(&mut flat, uf);
                    let chest = drawn_point(root, offset, CHEST, pet);
                    assert_eq!(held_rigs.len(), true_rigs.len(), "{label}");
                    for (kind, g) in held_rigs.iter().chain(&true_rigs) {
                        kinds.insert(format!("{kind:?}"));
                        assert!(
                            g.translation().distance(chest) < 1e-4,
                            "{label}: {kind:?} at {}, the drawn chest {chest}",
                            g.translation()
                        );
                    }
                    let truth: HashMap<Entity, (String, GlobalTransform)> = true_pieces
                        .iter()
                        .map(|(e, w, g)| (*e, (w.clone(), *g)))
                        .collect();
                    let flats: HashMap<Entity, GlobalTransform> =
                        flat_pieces.iter().map(|(e, _, g)| (*e, *g)).collect();
                    let centre = drawn_centre(root, offset, pet);
                    let mut seen = 0;
                    for (e, what, g) in held_pieces {
                        let (_, t) = &truth[&e];
                        // A riding piece that draws nothing this frame is
                        // shrunk to nothing in both twins.
                        if what != "particle" && t.scale().x <= 2e-3 {
                            assert!(g.scale().x <= 2e-3, "{label}: {what} shown when held");
                            continue;
                        }
                        seen += 1;
                        if what == "particle" {
                            let birth = *born.entry(e).or_insert_with(|| {
                                births += 1;
                                offset
                            });
                            let twin = flats[&e].translation();
                            assert!(
                                (t.translation() - twin - Vec3::Y * birth).length() < 1e-4,
                                "{label}: a particle {} above its twin, born {birth} off rest",
                                (t.translation() - twin).y
                            );
                        }
                        let k = g.scale().x / t.scale().x;
                        let label = format!("{label}: {what}");
                        if assert_held(
                            &label,
                            &cam,
                            t.translation(),
                            g.translation(),
                            k,
                            centre,
                            pet,
                        ) {
                            *moved.entry(what.clone()).or_default() += 1;
                        }
                        *checked.entry(what).or_default() += 1;
                    }
                    let shown_true = truth
                        .values()
                        .filter(|(w, g)| w == "particle" || g.scale().x > 2e-3)
                        .count();
                    assert_eq!(seen, shown_true, "{label}: held and true twins draw alike");
                }
            }
        }
    }
    let want: BTreeSet<String> = InnerFocusImpactKind::ALL
        .iter()
        .map(|k| format!("{k:?}"))
        .collect();
    assert_eq!(kinds, want, "both looks played");
    let every: BTreeSet<String> = ["comet head", "comet trail", "star", "particle"]
        .map(String::from)
        .into();
    assert_eq!(checked.keys().cloned().collect::<BTreeSet<_>>(), every);
    assert_eq!(moved.keys().cloned().collect::<BTreeSet<_>>(), every);
    assert!(births > 0);
}

/// Every live unowned client particle is held on the unit it was emitted on.
/// Divine Favor lands on a unit that runs, bobs and is lifted (a combatant,
/// then a pet) and on a teammate standing 9 yd and more away, and Inner Focus
/// on both too; each particle is held on the unit it was born nearer, both
/// units emit, and the moving unit's are held in front of its body for the
/// match camera.
#[test]
fn every_impact_particle_is_held_on_the_unit_it_was_emitted_on() {
    for pet in [false, true] {
        let mut h = Harness::new();
        let (unit, body, start) = bearer(&mut h, pet);
        let ally_at = Vec3::new(-8.0, COMBATANT_Y, 6.0);
        let ally = h.unit(CharacterClass::Paladin, ally_at);
        let cam = cameras(start)[0];
        h.app.world_mut().spawn((Camera3d::default(), cam));
        for kind in LANDINGS {
            h.land(unit, kind);
            h.land(ally, kind);
        }
        let mut born: HashMap<Entity, Entity> = HashMap::new();
        let mut emitted: BTreeMap<Entity, usize> = BTreeMap::new();
        let mut held_in_front = 0;
        for f in 0..((1.4 / DT) as u32) {
            let (root, offset) = gait(start, f, DT);
            pose(&mut h, unit, body, root, offset, pet);
            h.tick(1);
            let centre = drawn_centre(root, offset, pet);
            for (e, held_on, truly) in every_particle(&mut h) {
                let emitter = *born.entry(e).or_insert_with(|| {
                    let (to_unit, to_ally) = (truly.distance(centre), truly.distance(ally_at));
                    assert!(
                        to_unit.min(to_ally) < 3.0,
                        "pet {pet}: a particle born {to_unit} from the unit, {to_ally} from the teammate"
                    );
                    if to_unit < to_ally {
                        unit
                    } else {
                        ally
                    }
                });
                assert_eq!(
                    held_on,
                    Some(emitter),
                    "pet {pet} frame {f}: a particle emitted on {emitter:?} is held on {held_on:?}"
                );
                *emitted.entry(emitter).or_default() += 1;
                if emitter == unit {
                    let drawn = h
                        .app
                        .world()
                        .get::<GlobalTransform>(e)
                        .unwrap()
                        .translation();
                    held_in_front += usize::from(drawn.distance(truly) > 1e-3);
                }
            }
        }
        assert_eq!(
            emitted.keys().copied().collect::<BTreeSet<_>>(),
            BTreeSet::from([unit, ally]),
            "pet {pet}: both units emitted"
        );
        assert!(held_in_front > 0, "pet {pet}: nothing was held in front");
    }
}

/// A bearer despawned mid-flight: its impacts and their riding pieces go at
/// once, and its particles fly on — from the frame it is gone, every particle
/// it had emitted is drawn exactly where it truly is, at its true size, frame
/// after frame, against a twin with no camera, which holds nothing, and whose
/// unit stays. None vanishes early, and before the despawn some were held in
/// front of the body.
#[test]
fn a_despawned_bearers_particles_keep_their_true_path_and_size() {
    for pet in [false, true] {
        let mut held = Harness::new();
        let mut twin = Harness::new();
        let (uh, bh, start) = bearer(&mut held, pet);
        let (ut, bt, _) = bearer(&mut twin, pet);
        held.app
            .world_mut()
            .spawn((Camera3d::default(), cameras(start)[1]));
        twin.app.world_mut().spawn_empty();
        for kind in LANDINGS {
            held.land(uh, kind);
            twin.land(ut, kind);
        }
        let gone_at = (0.3 / DT) as u32;
        let mut flying: Vec<Entity> = Vec::new();
        let (mut held_before, mut checked_after) = (0, 0);
        for f in 0..((1.2 / DT) as u32) {
            if f == gone_at {
                assert_eq!(held.impacts().len(), 2, "pet {pet}: both playing");
                held.app.world_mut().entity_mut(uh).despawn();
                flying = every_particle(&mut held)
                    .into_iter()
                    .map(|(e, ..)| e)
                    .collect();
                assert!(
                    !flying.is_empty(),
                    "pet {pet}: nothing in flight at the despawn"
                );
            }
            if f < gone_at {
                let (root, offset) = gait(start, f, DT);
                pose(&mut held, uh, bh, root, offset, pet);
                pose(&mut twin, ut, bt, root, offset, pet);
            }
            held.tick(1);
            twin.tick(1);
            if f < gone_at {
                for (e, _, truly) in every_particle(&mut held) {
                    let drawn = held
                        .app
                        .world()
                        .get::<GlobalTransform>(e)
                        .unwrap()
                        .translation();
                    held_before += usize::from(drawn.distance(truly) > 1e-3);
                }
                continue;
            }
            assert!(
                held.impacts().is_empty(),
                "pet {pet}: the impacts go with it"
            );
            assert_eq!(held.pieces(), 0, "pet {pet}: and their pieces");
            for e in &flying {
                let alive = |h: &Harness| {
                    h.app
                        .world()
                        .get::<ClientParticle>(*e)
                        .is_some_and(|p| p.age < p.life)
                };
                assert_eq!(
                    alive(&held),
                    alive(&twin),
                    "pet {pet} frame {f}: a particle's life ended apart from its twin's"
                );
                if !alive(&held) {
                    continue;
                }
                let g = held.app.world().get::<GlobalTransform>(*e).unwrap();
                let t = twin.app.world().get::<GlobalTransform>(*e).unwrap();
                assert!(
                    g.translation().distance(t.translation()) < 1e-4,
                    "pet {pet} frame {f}: drawn at {}, truly at {}",
                    g.translation(),
                    t.translation()
                );
                assert!(
                    (g.scale() - t.scale()).length() < 1e-5,
                    "pet {pet} frame {f}: size {} against its true {}",
                    g.scale(),
                    t.scale()
                );
                checked_after += 1;
            }
        }
        assert!(
            held_before > 0,
            "pet {pet}: nothing was held before the despawn"
        );
        assert!(checked_after > 0, "pet {pet}: nothing flew on after it");
    }
}
