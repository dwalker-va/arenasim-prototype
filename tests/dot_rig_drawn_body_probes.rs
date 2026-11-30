//! The Warlock DoT rigs and Mind Flay's channel on the DRAWN body (AS-519):
//! the kit-117 apply burst, Corruption's shroud, the three curse apparitions,
//! Immolate's burn, and Mind Flay's two stars and its beam's ends.
//!
//! Each rig stands on its unit's rendered body (`VisualBody`, through
//! `BodyHold`) and is drawn held whole in front of it: a homothety about the
//! camera's eye, at the ratio that brings its deepest piece in front of the
//! body (`body_hold::held_whole`). These probes play every family on a unit
//! that runs, bobs on its gait and is lifted 1.5 yd as a Cyclone lifts one —
//! a combatant and a pet — at 8, 16 and 33 ms frames, under the match camera
//! and the near low one, each moving every frame. Every expectation comes
//! from `tests/common/drawn_body.rs` and the frame count, never from the
//! rig: where this frame's drawn chest, head, feet and hand stand, where the
//! body's nearest point is, and how the camera faces.
//!
//! Runs on `MinimalPlugins` + `AssetPlugin` + `TransformPlugin`, the systems
//! chained in the order `states/mod.rs` registers them, the `BodyPlacement`
//! pass (PostUpdate in the client) last.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::TAU;
use std::time::Duration;

use bevy::prelude::*;
use bevy::render::mesh::VertexAttributeValues;
use bevy::time::TimeUpdateStrategy;

use arenasim::states::play_match::abilities::AbilityType;
use arenasim::states::play_match::ability_config::AbilityDefinitions;
use arenasim::states::play_match::components::{
    ActiveAuras, Aura, AuraType, ChannelingState, ClientParticle, Combatant, CorruptionShroudRig,
    CurseApparitionRig, CurseKind, DotApplyBurst, DotMote, DotSprite, DotSpriteRole, DotWisp, Pet,
    PetType, VisualBody,
};
use arenasim::states::play_match::{
    age_immolate_sparks, age_warlock_dot_particles, animate_client_particles,
    animate_corruption_shrouds, animate_curse_apparitions, animate_dot_apply_bursts,
    animate_immolate_burns, animate_mind_flay_channels, animate_ua_states,
    billboard_mind_flay_particles, cleanup_immolate_burns, cleanup_warlock_dot_visuals, curse_spec,
    place_corruption_shrouds, place_curse_apparitions, place_dot_apply_bursts,
    place_immolate_burns, place_mana_funnel_channels, spawn_immolate_burns,
    spawn_warlock_dot_visuals, sync_mind_flay_channels, ChannelBeam, ImmolateBurnRig,
    ImmolateSpark, ManaFunnelChannel, ManaFunnelStar, ManaFunnelStarQuad, StarEnd, CORRUPTION_AURA,
    IMMOLATE_AURA,
};
use arenasim::CharacterClass;
use common::drawn_body::{
    body_nearest, depth, drawn_centre, drawn_point, gait, orbit, CLEARANCE, COMBATANT_Y, LOW_PITCH,
    MATCH_PITCH, MATCH_ZOOM, NEAR_ZOOM, PET_BODY_Y, PET_SIM_Y, PET_STATURE,
};

/// The client's spell-hand socket in the drawn body's frame (the main hand).
const SOCKET: Vec3 = Vec3::new(0.72, 0.05, 0.30);
/// Heights above the drawn feet, on a combatant: the chest the apply burst,
/// the shroud and Curse of Tongues stand on (the benches' 1.45); the head
/// the skulls hang over (2.05); Mind Flay's chest attachment (1.55).
const CHEST: f32 = 1.45;
const HEAD: f32 = 2.05;
const MANA_CHEST: f32 = 1.55;
/// The crown Immolate's embers are born at (the capsule's top, 2.25).
const CROWN: f32 = 2.25;
/// Immolate's fire never starts below this (the floor).
const FLOOR: f32 = 0.02;
/// How long a run plays: past the Cyclone lift at 0.5 s, inside every
/// one-shot's life but Curse of Tongues' last fade.
const RUN_SECS: f32 = 1.3;

struct Harness {
    app: App,
}

impl Harness {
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
        // The three chains as `states/mod.rs` registers them in `Update`,
        // then the `BodyPlacement` pass.
        app.add_systems(
            Update,
            (
                (
                    spawn_warlock_dot_visuals,
                    animate_dot_apply_bursts,
                    animate_corruption_shrouds,
                    animate_curse_apparitions,
                    animate_ua_states,
                    age_warlock_dot_particles,
                    cleanup_warlock_dot_visuals,
                )
                    .chain(),
                (
                    spawn_immolate_burns,
                    animate_immolate_burns,
                    age_immolate_sparks,
                    cleanup_immolate_burns,
                )
                    .chain(),
                (
                    sync_mind_flay_channels,
                    animate_mind_flay_channels,
                    animate_client_particles,
                    billboard_mind_flay_particles,
                )
                    .chain(),
                (
                    place_dot_apply_bursts,
                    place_corruption_shrouds,
                    place_curse_apparitions,
                    place_immolate_burns,
                    place_mana_funnel_channels,
                ),
            )
                .chain(),
        );
        Harness { app }
    }

    /// A unit at `at` with its drawn body a `VisualBody` child at rest: the
    /// unit and its body.
    fn unit(&mut self, class: CharacterClass, team: u8, at: Vec3, pet: bool) -> (Entity, Entity) {
        let rest = if pet { PET_BODY_Y } else { 0.0 };
        let world = self.app.world_mut();
        let unit = world
            .spawn((
                Combatant::new(team, 0, class),
                Transform::from_translation(at),
            ))
            .id();
        if pet {
            world.entity_mut(unit).insert(Pet {
                owner: Entity::PLACEHOLDER,
                pet_type: PetType::Felhunter,
            });
        }
        let body = world
            .spawn((
                VisualBody { rest_y: rest },
                Transform::from_xyz(0.0, rest, 0.0),
            ))
            .id();
        world.entity_mut(unit).add_child(body);
        (unit, body)
    }

    /// Every Warlock DoT this card places: Corruption (the shroud and the
    /// kit-117 burst), the three curses, and Immolate.
    fn afflict(&mut self, victim: Entity) {
        let aura = |name: &str, effect_type: AuraType| Aura {
            effect_type,
            duration: 30.0,
            magnitude: 10.0,
            tick_interval: 3.0,
            time_until_next_tick: 3.0,
            ability_name: name.to_string(),
            ..Default::default()
        };
        let mut auras = vec![
            aura(CORRUPTION_AURA, AuraType::DamageOverTime),
            aura(IMMOLATE_AURA, AuraType::DamageOverTime),
        ];
        for curse in CurseKind::ALL {
            let spec = curse_spec(curse);
            auras.push(aura(spec.aura_name, spec.aura_type));
        }
        self.app
            .world_mut()
            .entity_mut(victim)
            .insert(ActiveAuras { auras });
    }

    fn channel(&mut self, priest: Entity, victim: Entity) {
        let defs = AbilityDefinitions::default();
        let def = defs.get(&AbilityType::MindFlay).expect("Mind Flay").clone();
        self.app
            .world_mut()
            .entity_mut(priest)
            .insert(ChannelingState::new(AbilityType::MindFlay, victim, &def));
    }

    fn camera(&mut self, cam: Transform) -> Entity {
        self.app.world_mut().spawn((Camera3d::default(), cam)).id()
    }

    fn tick(&mut self) {
        self.app.update();
    }
}

/// How a piece is turned.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Faces {
    /// Square to the camera: every mote and wisp, the skull's core glow, the
    /// star quads.
    Camera,
    /// About the vertical only, toward the eye: Immolate's licks and embers.
    Upright,
    /// Keeps its own pose (3D shells, flat rings and discs, the tablets, and
    /// Mind Flay's particles, which their own billboard turns).
    Own,
}

struct Piece {
    entity: Entity,
    kind: String,
    at: GlobalTransform,
    faces: Faces,
}

/// One drawn rig: its family, the unit whose body it stands on, its world
/// transform, and its pieces.
struct RigView {
    family: &'static str,
    unit: Entity,
    at: GlobalTransform,
    pieces: Vec<Piece>,
}

fn curse_name(curse: CurseKind) -> &'static str {
    match curse {
        CurseKind::Agony => "Agony",
        CurseKind::Weakness => "Weakness",
        CurseKind::Tongues => "Tongues",
    }
}

/// Every rig of every family in the world, read off the components the
/// effects spawn, with every piece under it.
fn rigs(h: &mut Harness) -> Vec<RigView> {
    let world = h.app.world_mut();
    let mut list: Vec<(Entity, &'static str, Entity)> = Vec::new();
    let mut q = world.query::<(Entity, &DotApplyBurst)>();
    list.extend(q.iter(world).map(|(e, r)| (e, "ApplyBurst", r.target)));
    let mut q = world.query::<(Entity, &CorruptionShroudRig)>();
    list.extend(q.iter(world).map(|(e, r)| (e, "Shroud", r.target)));
    let mut q = world.query::<(Entity, &CurseApparitionRig)>();
    list.extend(
        q.iter(world)
            .map(|(e, r)| (e, curse_name(r.curse), r.target)),
    );
    let mut q = world.query::<(Entity, &ImmolateBurnRig)>();
    list.extend(q.iter(world).map(|(e, r)| (e, "Immolate", r.target)));
    let mut q = world.query::<(&ManaFunnelChannel, &Children)>();
    let channels: Vec<(Entity, Entity, Vec<Entity>)> = q
        .iter(world)
        .map(|(c, kids)| (c.caster, c.target, kids.iter().collect()))
        .collect();
    for (caster, target, kids) in channels {
        for kid in kids {
            if let Some(star) = world.get::<ManaFunnelStar>(kid) {
                list.push(match star.end {
                    StarEnd::Hand => (kid, "HandStar", caster),
                    StarEnd::Chest => (kid, "ChestStar", target),
                });
            }
        }
    }
    list.into_iter()
        .map(|(entity, family, unit)| {
            let kids: Vec<Entity> = world
                .get::<Children>(entity)
                .map(|c| c.iter().collect())
                .unwrap_or_default();
            let pieces = kids
                .into_iter()
                .filter_map(|e| {
                    let at = *world.get::<GlobalTransform>(e)?;
                    let (kind, faces) = if let Some(s) = world.get::<DotSprite>(e) {
                        let faces = if s.role == DotSpriteRole::SkullCore {
                            Faces::Camera
                        } else {
                            Faces::Own
                        };
                        (format!("{:?}", s.role), faces)
                    } else if let Some(m) = world.get::<DotMote>(e) {
                        (format!("{:?}", m.kind), Faces::Camera)
                    } else if let Some(w) = world.get::<DotWisp>(e) {
                        (format!("{:?}", w.kind), Faces::Camera)
                    } else if let Some(s) = world.get::<ImmolateSpark>(e) {
                        (format!("{:?}", s.kind), Faces::Upright)
                    } else if let Some(q) = world.get::<ManaFunnelStarQuad>(e) {
                        (format!("{:?}", q.quad), Faces::Camera)
                    } else {
                        let p = world.get::<ClientParticle>(e)?;
                        if p.age >= p.life {
                            return None;
                        }
                        ("particle".to_string(), Faces::Own)
                    };
                    Some(Piece {
                        entity: e,
                        kind,
                        at,
                        faces,
                    })
                })
                .collect();
            RigView {
                family,
                unit,
                at: *world.get::<GlobalTransform>(entity).expect("a placed rig"),
                pieces,
            }
        })
        .collect()
}

/// Every piece of every family in the world, wherever it hangs.
fn every_piece(h: &mut Harness) -> BTreeSet<Entity> {
    let world = h.app.world_mut();
    let mut out = BTreeSet::new();
    let mut q =
        world.query_filtered::<Entity, Or<(With<DotSprite>, With<DotMote>, With<DotWisp>)>>();
    out.extend(q.iter(world));
    let mut q =
        world.query_filtered::<Entity, Or<(With<ImmolateSpark>, With<ManaFunnelStarQuad>)>>();
    out.extend(q.iter(world));
    let mut q = world.query::<(Entity, &ClientParticle)>();
    out.extend(
        q.iter(world)
            .filter(|(_, p)| p.age < p.life)
            .map(|(e, _)| e),
    );
    out
}

/// Every piece label the families draw, by family: the set each probe must
/// see drawn and held.
fn every_label() -> BTreeSet<String> {
    let rows: [(&str, &[&str]); 8] = [
        ("ApplyBurst", &["ShadowRing", "ApplySpark"]),
        ("Shroud", &["ShroudShell", "Fizz", "CorruptionMurk"]),
        (
            "Agony",
            &[
                "SkullCranium",
                "SkullJaw",
                "SkullEye",
                "SkullCore",
                "SkullSpark",
                "SkullFall",
            ],
        ),
        (
            "Weakness",
            &[
                "SkullCranium",
                "SkullJaw",
                "SkullEye",
                "SkullCore",
                "SkullBone",
                "SkullSpark",
                "CurseBloom",
            ],
        ),
        (
            "Tongues",
            &["RuneDisc", "RuneTablet", "RuneMote", "RuneGlow"],
        ),
        ("Immolate", &["Lick", "Ember"]),
        ("HandStar", &["Outer", "Inner"]),
        ("ChestStar", &["Outer", "Inner", "particle"]),
    ];
    rows.iter()
        .flat_map(|(f, kinds)| kinds.iter().map(move |k| format!("{f}/{k}")))
        .collect()
}

/// The point `height` above the drawn feet of a unit standing at `root`, its
/// body `offset` off rest.
fn on(root: Vec3, offset: f32, height: f32, pet: bool) -> Vec3 {
    drawn_point(root, offset, height, pet)
}

/// Where a family's rig truly stands this frame, computed from the unit's
/// pose: its root, its body's offset off rest, and (for the caster's hand)
/// its facing and its body's lean.
fn anchor(family: &str, root: Vec3, offset: f32, pet: bool, facing: Quat, lean: Quat) -> Vec3 {
    match family {
        "ApplyBurst" | "Shroud" | "Tongues" => on(root, offset, CHEST, pet),
        "Agony" | "Weakness" => on(root, offset, HEAD, pet),
        "ChestStar" => on(root, offset, MANA_CHEST, pet),
        "Immolate" => {
            // The rest pose's feet, kept off the floor, carried by the body.
            let rest = on(root, 0.0, 0.0, pet);
            rest.with_y(rest.y.max(FLOOR)) + Vec3::Y * offset
        }
        "HandStar" => root + facing * (Vec3::Y * offset + lean * SOCKET),
        other => panic!("no anchor for {other}"),
    }
}

/// A unit's pose in frame `f`: (root, offset off rest, facing, body lean).
struct Pose {
    root: Vec3,
    offset: f32,
    facing: Quat,
    lean: Quat,
    pet: bool,
}

fn pose(h: &mut Harness, unit: Entity, body: Entity, p: &Pose) {
    let rest = if p.pet { PET_BODY_Y } else { 0.0 };
    let world = h.app.world_mut();
    let mut t = world.get_mut::<Transform>(unit).unwrap();
    t.translation = p.root;
    t.rotation = p.facing;
    let mut b = world.get_mut::<Transform>(body).unwrap();
    b.translation = Vec3::new(0.0, rest + p.offset, 0.0);
    b.rotation = p.lean;
}

/// The victim's pose and the Priest's in frame `f` of `dt`: both run, bob and
/// are lifted (`gait`); the Priest turns and leans as it casts.
fn poses(victim_start: Vec3, priest_start: Vec3, pet: bool, f: u32, dt: f32) -> (Pose, Pose) {
    let (root, offset) = gait(victim_start, f, dt);
    let (proot, poffset) = gait(priest_start, f + 23, dt);
    let t = f as f32 * dt;
    (
        Pose {
            root,
            offset,
            facing: Quat::from_rotation_y(0.4 * t),
            lean: Quat::IDENTITY,
            pet,
        },
        Pose {
            root: proot,
            offset: poffset,
            facing: Quat::from_rotation_y(1.1 + 0.7 * t),
            lean: Quat::from_rotation_x(0.25 * (t * 4.0).sin()),
            pet: false,
        },
    )
}

/// The three cameras, each moving every frame: the match camera and the near
/// low one at two yaws, orbiting `target` a little further each frame.
fn moving_cameras(target: Vec3, f: u32) -> [Transform; 3] {
    let turn = 0.02 * f as f32;
    [
        orbit(target, MATCH_PITCH, MATCH_ZOOM, 0.4 + turn),
        orbit(target, LOW_PITCH, NEAR_ZOOM, 1.9 + turn),
        orbit(target, LOW_PITCH, NEAR_ZOOM, 4.1 + turn),
    ]
}

fn aligned(a: Vec3, b: Vec3) -> bool {
    a.normalize().dot(b.normalize()) > 1.0 - 1e-5
}

/// Every family plays on a unit that runs, bobs and is lifted 1.5 yd, a
/// combatant and a pet, and Mind Flay from a Priest that runs, turns and
/// leans as it casts, at 8, 16 and 33 ms frames, under a match camera and two
/// near low ones that move every frame. Every frame, for every rig:
///
/// - it truly stands at THIS frame's drawn anchor — the chest, the head, the
///   feet (kept off the floor at rest, carried with the body), the drawn
///   spell hand: drawn on that anchor's view ray at the ratio of its own
///   scale, a homothety about the eye;
/// - every piece is drawn at least the clearance in front of the drawn
///   body's nearest point, and a rig that was moved at all was moved exactly
///   far enough: its deepest piece stands at that clearance;
/// - every flat piece faces this frame's camera (Immolate's sparks about the
///   vertical, toward the eye); a skull yaws to face the eye from its anchor;
///   Curse of Tongues' ring turns once in 2 s of frames x dt;
/// - Mind Flay's beam runs from the drawn hand to the drawn chest.
///
/// Every piece of every family is drawn, and held, somewhere in the runs.
#[test]
fn every_dot_rig_rides_the_drawn_body_and_is_drawn_in_front_of_it() {
    let mut checked: BTreeMap<String, usize> = BTreeMap::new();
    let mut moved: BTreeSet<String> = BTreeSet::new();
    let mut lifted = 0;
    let mut births: BTreeMap<String, usize> = BTreeMap::new();
    for frame in [8u64, 16, 33].map(Duration::from_millis) {
        let dt = frame.as_secs_f32();
        for pet in [false, true] {
            for c in 0..3 {
                let mut h = Harness::at_frame(frame);
                let victim_start = if pet {
                    Vec3::new(1.0, PET_SIM_Y, -2.0)
                } else {
                    Vec3::new(1.0, COMBATANT_Y, -2.0)
                };
                let priest_start = Vec3::new(-4.0, COMBATANT_Y, 2.0);
                let (victim, vbody) = h.unit(CharacterClass::Warrior, 2, victim_start, pet);
                let (priest, pbody) = h.unit(CharacterClass::Priest, 1, priest_start, false);
                let camera = h.camera(moving_cameras(victim_start, 0)[c]);
                h.afflict(victim);
                h.channel(priest, victim);
                let mut seen: BTreeSet<Entity> = BTreeSet::new();
                for f in 0..((RUN_SECS / dt) as u32) {
                    let (v, p) = poses(victim_start, priest_start, pet, f, dt);
                    pose(&mut h, victim, vbody, &v);
                    pose(&mut h, priest, pbody, &p);
                    let cam = moving_cameras(victim_start, f)[c];
                    *h.app.world_mut().get_mut::<Transform>(camera).unwrap() = cam;
                    h.tick();
                    if v.offset > 1.0 {
                        lifted += 1;
                    }
                    let eye = cam.translation;
                    let label = format!("{} ms pet {pet} camera {c} frame {f}", frame.as_millis());
                    let views = rigs(&mut h);
                    let mut beam_ends = None;
                    for rig in &views {
                        let (pose, is_pet) = if rig.unit == victim {
                            (&v, pet)
                        } else {
                            assert_eq!(rig.unit, priest, "{label}: {} on nobody", rig.family);
                            (&p, false)
                        };
                        let a = anchor(
                            rig.family,
                            pose.root,
                            pose.offset,
                            is_pet,
                            pose.facing,
                            pose.lean,
                        );
                        let (scale, rotation, drawn) = rig.at.to_scale_rotation_translation();
                        let k = scale.x;
                        let label = format!("{label}: {}", rig.family);
                        assert!(
                            drawn.distance(eye + (a - eye) * k) < 2e-4,
                            "{label}: drawn at {drawn}, not on its anchor {a}'s ray at {k}"
                        );
                        if rig.family == "HandStar" {
                            beam_ends.get_or_insert((Vec3::ZERO, Vec3::ZERO)).0 = a;
                        }
                        if rig.family == "ChestStar" {
                            beam_ends.get_or_insert((Vec3::ZERO, Vec3::ZERO)).1 = a;
                        }
                        let centre = drawn_centre(pose.root, pose.offset, is_pet);
                        let nearest = body_nearest(&cam, centre, is_pet) - CLEARANCE;
                        let mut deepest = f32::NEG_INFINITY;
                        for piece in &rig.pieces {
                            let d = depth(&cam, piece.at.translation());
                            deepest = deepest.max(d);
                            assert!(
                                d <= nearest + 1e-3,
                                "{label}: {} drawn at depth {d}, behind the drawn body's {nearest}",
                                piece.kind
                            );
                            let (_, r, _) = piece.at.to_scale_rotation_translation();
                            match piece.faces {
                                Faces::Camera => {
                                    assert!(
                                        aligned(r * Vec3::Z, cam.rotation * Vec3::Z)
                                            && aligned(r * Vec3::Y, cam.rotation * Vec3::Y),
                                        "{label}: {} does not face this frame's camera",
                                        piece.kind
                                    );
                                }
                                Faces::Upright => {
                                    let truly = eye + (piece.at.translation() - eye) / k;
                                    let to_eye = (eye - truly).with_y(0.0);
                                    assert!(
                                        aligned(r * Vec3::Y, Vec3::Y)
                                            && aligned(r * Vec3::Z, to_eye),
                                        "{label}: {} is not upright toward the eye",
                                        piece.kind
                                    );
                                }
                                Faces::Own => {}
                            }
                            if rig.family == "Immolate" && seen.insert(piece.entity) {
                                // Born this frame, at this frame's drawn
                                // feet (a lick, on a ring just outside the
                                // body) or crown (an ember), and flown one
                                // frame from there.
                                let truly = eye + (piece.at.translation() - eye) / k;
                                let s = if is_pet { PET_STATURE } else { 1.0 };
                                let (from, rise, reach) = if piece.kind == "Lick" {
                                    (a, (0.3 + 2.4 * dt) * dt * s, (0.55 * s, 0.75 * s))
                                } else {
                                    let crown = on(pose.root, pose.offset, CROWN, is_pet);
                                    (crown, 1.81 * dt * s, (0.0, 0.14 * 2f32.sqrt() * s))
                                };
                                let up = truly.y - from.y;
                                let out = (truly - from).with_y(0.0).length();
                                assert!(
                                    (-1e-4..=rise + 1e-4).contains(&up)
                                        && (reach.0 - 1e-3..=reach.1 + 1e-3).contains(&out),
                                    "{label}: a {} born {up} above and {out} out from {from}",
                                    piece.kind
                                );
                                *births.entry(piece.kind.clone()).or_default() += 1;
                            }
                            let key = format!("{}/{}", rig.family, piece.kind);
                            *checked.entry(key.clone()).or_default() += 1;
                            if k < 1.0 - 1e-5 {
                                moved.insert(key);
                            }
                        }
                        if k < 1.0 - 1e-5 {
                            assert!(
                                (deepest - nearest).abs() < 1e-3,
                                "{label}: held at {k}, its deepest piece at {deepest}, not {nearest}"
                            );
                        } else {
                            assert!((k - 1.0).abs() < 1e-5, "{label}: scaled {k}");
                        }
                        match rig.family {
                            "Agony" | "Weakness" => {
                                let to_eye = (eye - a).with_y(0.0);
                                assert!(
                                    aligned(rotation * Vec3::Z, to_eye),
                                    "{label}: the skull does not face the eye"
                                );
                            }
                            "Tongues" => {
                                // The clock's first frame is zero long: frame `f` is
                                // `f x dt` in, the rune circle's age.
                                let turned = Quat::from_rotation_y(f as f32 * dt / 2.0 * TAU);
                                assert!(
                                    rotation.dot(turned).abs() > 1.0 - 1e-5,
                                    "{label}: the ring is not at its turn: {:?} vs {:?}",
                                    rotation.to_axis_angle(),
                                    turned.to_axis_angle()
                                );
                            }
                            _ => {}
                        }
                    }
                    let (hand, chest) = beam_ends.expect("both stars drawn");
                    let beam = {
                        let world = h.app.world_mut();
                        let mut q = world.query::<(&ChannelBeam, &Mesh3d)>();
                        let (_, mesh) = q.iter(world).next().expect("the beam");
                        let mesh = world.resource::<Assets<Mesh>>().get(&mesh.0).unwrap();
                        match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
                            Some(VertexAttributeValues::Float32x3(p)) => {
                                p.iter().map(|v| Vec3::from(*v)).collect::<Vec<_>>()
                            }
                            _ => panic!("the beam has no positions"),
                        }
                    };
                    let n = beam.len();
                    let (first, last) =
                        ((beam[0] + beam[1]) / 2.0, (beam[n - 2] + beam[n - 1]) / 2.0);
                    assert!(
                        first.distance(hand) < 1e-4 && last.distance(chest) < 1e-4,
                        "{label}: the beam runs {first} .. {last}, not the drawn hand {hand} .. chest {chest}"
                    );
                }
            }
        }
    }
    let every = every_label();
    assert_eq!(
        checked.keys().cloned().collect::<BTreeSet<_>>(),
        every,
        "every piece of every family was drawn"
    );
    assert_eq!(moved, every, "every piece of every family was held");
    assert!(lifted > 0, "no frame lifted the body");
    assert_eq!(
        births.keys().cloned().collect::<BTreeSet<_>>(),
        BTreeSet::from(["Ember".to_string(), "Lick".to_string()]),
        "both of Immolate's streams were born on the drawn body"
    );
}

/// Two victims carry every family at once, a combatant and a pet, each under
/// its own Priest's Mind Flay, all four running: every piece in the world
/// hangs under a rig whose unit it truly stands nearest, and is drawn in
/// front of that unit's drawn body; and every piece kind of every family is
/// held, on each victim.
#[test]
fn every_piece_is_held_on_the_unit_it_belongs_to() {
    let dt = 0.016;
    let mut h = Harness::at_frame(Duration::from_millis(16));
    let starts = [
        (Vec3::new(1.0, COMBATANT_Y, -2.0), false),
        (Vec3::new(12.0, PET_SIM_Y, 8.0), true),
        (Vec3::new(-8.0, COMBATANT_Y, -3.0), false),
        (Vec3::new(22.0, COMBATANT_Y, 9.0), false),
    ];
    let mut units = Vec::new();
    for (i, (at, pet)) in starts.iter().enumerate() {
        let class = if i < 2 {
            CharacterClass::Warrior
        } else {
            CharacterClass::Priest
        };
        units.push(h.unit(class, if i < 2 { 2 } else { 1 }, *at, *pet));
    }
    let (a, b) = (units[0].0, units[1].0);
    h.afflict(a);
    h.afflict(b);
    h.channel(units[2].0, a);
    h.channel(units[3].0, b);
    let mid = Vec3::new(7.0, 0.0, 3.0);
    let camera = h.camera(orbit(mid, MATCH_PITCH, MATCH_ZOOM, 0.4));
    let mut held: BTreeMap<Entity, BTreeSet<String>> = BTreeMap::new();
    for f in 0..((RUN_SECS / dt) as u32) {
        let mut drawn = Vec::new();
        for (i, (unit, body)) in units.clone().into_iter().enumerate() {
            let (start, pet) = starts[i];
            let (root, offset) = gait(start, f + 17 * i as u32, dt);
            let p = Pose {
                root,
                offset,
                facing: Quat::IDENTITY,
                lean: Quat::IDENTITY,
                pet,
            };
            pose(&mut h, unit, body, &p);
            drawn.push((unit, drawn_centre(root, offset, pet), pet));
        }
        let cam = orbit(mid, MATCH_PITCH, MATCH_ZOOM, 0.4 + 0.02 * f as f32);
        *h.app.world_mut().get_mut::<Transform>(camera).unwrap() = cam;
        h.tick();
        let eye = cam.translation;
        let views = rigs(&mut h);
        let mut under_rigs = BTreeSet::new();
        for rig in &views {
            let k = rig.at.scale().x;
            let (_, centre, pet) = drawn
                .iter()
                .find(|(u, ..)| *u == rig.unit)
                .copied()
                .unwrap_or_else(|| panic!("frame {f}: {} on a unit that is not there", rig.family));
            let nearest = body_nearest(&cam, centre, pet) - CLEARANCE;
            for piece in &rig.pieces {
                under_rigs.insert(piece.entity);
                let truly = eye + (piece.at.translation() - eye) / k;
                let closest = drawn
                    .iter()
                    .min_by(|x, y| x.1.distance(truly).total_cmp(&y.1.distance(truly)))
                    .unwrap()
                    .0;
                assert_eq!(
                    closest, rig.unit,
                    "frame {f}: a {}/{} truly at {truly} stands nearest another unit",
                    rig.family, piece.kind
                );
                assert!(
                    depth(&cam, piece.at.translation()) <= nearest + 1e-3,
                    "frame {f}: a {}/{} is not in front of its own unit's body",
                    rig.family,
                    piece.kind
                );
                if k < 1.0 - 1e-5 {
                    // A hand star is counted with its Priest's victim.
                    let victim = match rig.unit {
                        u if u == units[2].0 => a,
                        u if u == units[3].0 => b,
                        u => u,
                    };
                    held.entry(victim)
                        .or_default()
                        .insert(format!("{}/{}", rig.family, piece.kind));
                }
            }
        }
        assert_eq!(
            every_piece(&mut h),
            under_rigs,
            "frame {f}: a piece hangs under no rig"
        );
    }
    let every = every_label();
    assert_eq!(held.get(&a), Some(&every), "the combatant's families");
    assert_eq!(held.get(&b), Some(&every), "the pet's families");
}

/// A victim despawned mid-flight takes every family off it the next frame,
/// as each is designed to end (`cleanup_warlock_dot_visuals`,
/// `cleanup_immolate_burns`, `sync_mind_flay_channels`): no rig and no piece
/// is left drawn where the body was, and none is drawn stale. So does the
/// Priest despawned mid-channel, for Mind Flay.
#[test]
fn a_despawned_unit_takes_its_rigs_with_it() {
    for (pet, gone) in [(false, 0), (true, 0), (false, 1)] {
        let dt = 0.016;
        let mut h = Harness::at_frame(Duration::from_millis(16));
        let start = if pet {
            Vec3::new(1.0, PET_SIM_Y, -2.0)
        } else {
            Vec3::new(1.0, COMBATANT_Y, -2.0)
        };
        let (victim, vbody) = h.unit(CharacterClass::Warrior, 2, start, pet);
        let (priest, _) = h.unit(CharacterClass::Priest, 1, Vec3::new(-4.0, 1.0, 2.0), false);
        h.camera(orbit(start, LOW_PITCH, NEAR_ZOOM, 1.9));
        h.afflict(victim);
        h.channel(priest, victim);
        let gone_at = (0.6 / dt) as u32;
        for f in 0..gone_at {
            let (root, offset) = gait(start, f, dt);
            pose(
                &mut h,
                victim,
                vbody,
                &Pose {
                    root,
                    offset,
                    facing: Quat::IDENTITY,
                    lean: Quat::IDENTITY,
                    pet,
                },
            );
            h.tick();
        }
        let families: BTreeSet<&str> = rigs(&mut h).iter().map(|r| r.family).collect();
        let want: BTreeSet<&str> = [
            "ApplyBurst",
            "Shroud",
            "Agony",
            "Weakness",
            "Tongues",
            "Immolate",
            "HandStar",
            "ChestStar",
        ]
        .into();
        assert_eq!(families, want, "pet {pet}: every family in flight");
        assert!(!every_piece(&mut h).is_empty());
        let unit = if gone == 0 { victim } else { priest };
        h.app.world_mut().entity_mut(unit).despawn();
        h.tick();
        let left: Vec<&str> = rigs(&mut h).iter().map(|r| r.family).collect();
        if gone == 0 {
            assert!(left.is_empty(), "pet {pet}: {left:?} outlived the victim");
            assert!(
                every_piece(&mut h).is_empty(),
                "pet {pet}: pieces outlived the victim"
            );
        } else {
            assert!(
                !left.contains(&"HandStar") && !left.contains(&"ChestStar"),
                "Mind Flay outlived its Priest: {left:?}"
            );
            let mut q = h.app.world_mut().query::<&ManaFunnelChannel>();
            assert_eq!(q.iter(h.app.world()).count(), 0);
            assert_eq!(left.len(), 6, "the victim's own rigs play on: {left:?}");
        }
    }
}

/// Every piece the rigs emit — the apply burst's sparks and ring, the
/// shroud's wisps and fizz, each curse's sparks, falling motes and blooms,
/// Immolate's licks and embers — is drawn at a pet's stature on a pet: the
/// same rig played on a combatant and on a pet, with no camera, emits the
/// same pieces, each the combatant's size times 0.55.
#[test]
fn a_pet_wears_every_emitted_piece_at_its_stature() {
    let sizes = |pet: bool| -> BTreeMap<Entity, (String, f32)> {
        let mut h = Harness::at_frame(Duration::from_millis(16));
        let at = if pet {
            Vec3::new(1.0, PET_SIM_Y, -2.0)
        } else {
            Vec3::new(1.0, COMBATANT_Y, -2.0)
        };
        let (victim, _) = h.unit(CharacterClass::Warrior, 2, at, pet);
        h.afflict(victim);
        for _ in 0..40 {
            h.tick();
        }
        let mut out = BTreeMap::new();
        for rig in rigs(&mut h) {
            for piece in rig.pieces {
                let emitted = matches!(piece.faces, Faces::Camera | Faces::Upright)
                    && piece.kind != "SkullCore"
                    || piece.kind == "ShadowRing";
                if emitted {
                    let key = format!("{}/{}", rig.family, piece.kind);
                    out.insert(piece.entity, (key, piece.at.scale().x));
                }
            }
        }
        out
    };
    let (combatant, pet) = (sizes(false), sizes(true));
    assert_eq!(
        combatant.keys().collect::<Vec<_>>(),
        pet.keys().collect::<Vec<_>>(),
        "the two rigs emit the same pieces"
    );
    let mut kinds = BTreeSet::new();
    for (e, (kind, size)) in &combatant {
        if *size < 1e-3 {
            continue;
        }
        let pet_size = pet[e].1;
        assert!(
            (pet_size - PET_STATURE * size).abs() < 1e-4 * size.max(1.0),
            "{kind}: {pet_size} on the pet, {size} on the combatant"
        );
        kinds.insert(kind.clone());
    }
    let want: BTreeSet<String> = [
        "ApplyBurst/ShadowRing",
        "ApplyBurst/ApplySpark",
        "Shroud/Fizz",
        "Shroud/CorruptionMurk",
        "Agony/SkullSpark",
        "Agony/SkullFall",
        "Weakness/SkullSpark",
        "Weakness/CurseBloom",
        "Tongues/RuneMote",
        "Tongues/RuneGlow",
        "Immolate/Lick",
        "Immolate/Ember",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(kinds, want, "every emitted kind was compared");
}
