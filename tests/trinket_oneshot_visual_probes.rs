//! Probes for the trinket one-shots (AS-433,
//! `rendering/effects/trinket_oneshots.rs`): Talisman of Ephemeral Power's
//! runes, Earthstrike's wolf glyph, Kiss of the Spider's ring and the
//! Dragonspine Trophy's fire, each played on its wearer as its buff lands, in
//! place of the aura band.
//!
//! Everything runs through the real graphical systems, fed with the auras the
//! items themselves land (`OnUseConfig::aura`, `ProcConfig::aura`, built from
//! `items.ron`), and is asserted on WORLD positions, the drawn materials and
//! the rigs' lifetimes. Two probes play the landing through the real headless
//! sim.
//!
//! The bench's numbers are transcribed here from the signed-off Trinket
//! Effects Bench (artifact https://claude.ai/artifact/1FRTwgEeJZWYK1iFcHPkY2,
//! version 1793333359-b46c, "Signed off" preset), independently of the
//! module's constants, so a wrong constant fails a probe rather than moving
//! it.
//!
//! Runs on `MinimalPlugins` + `AssetPlugin` + `TransformPlugin`: no window,
//! no GPU.

use std::collections::HashMap;
use std::time::Duration;

use bevy::ecs::system::RunSystemOnce;
use bevy::prelude::*;
use bevy::time::TimeUpdateStrategy;

use arenasim::headless::runner::{build_headless_app_staged, HeadlessMatchState};
use arenasim::headless::{HeadlessMatchConfig, Stage, Unit};
use arenasim::states::play_match::components::{
    ActiveAuras, Aura, AuraApplyOwner, AuraApplyRoute, AuraBand, AuraType, Combatant, HealCastHand,
    HealCastKind, PlayMatchEntity, PolymorphedVisual, TrinketOneShotKind, VisualBody,
};
use arenasim::states::play_match::equipment::{load_item_definitions, ItemDefinitions, ItemId};
use arenasim::states::play_match::{
    cleanup_aura_bands, cleanup_heal_cast_glows, cleanup_play_match, detect_aura_applications,
    place_trinket_oneshots, spawn_trinket_oneshots, trinket_mote_launch, trinket_piece_frame,
    update_aura_bands, update_heal_cast_glows, update_trinket_oneshots, TrinketOneShot,
    TrinketPiece, TrinketPieceId, TrinketWedge,
};
use arenasim::CharacterClass;

// ── The bench, transcribed ──────────────────────────────────────────────────

/// Client model yards to the 2.5 yd capsule: `R = 2.5 / 2.034`.
const R: f32 = 2.5 / 2.034;
/// `FLOOR_Y`: a floor decal's height.
const FLOOR_Y: f32 = 0.03;
/// The body's centre stands 1.0 above the floor; `pos.y - BODY_HALF` is
/// 0.25 under it; `HEAD_Y` is 1.05 over the centre.
const CENTRE: f32 = 1.0;
const BASE: f32 = CENTRE - 1.25;
const HEAD_Y: f32 = 1.05;
/// The nudge between two layers sharing a place.
const NUDGE: f32 = 0.002;

/// The bench's `keys`.
fn keys(k: &[(f32, f32)], t: f32) -> f32 {
    if t <= k[0].0 {
        return k[0].1;
    }
    for w in k.windows(2) {
        if t <= w[1].0 {
            let span = w[1].0 - w[0].0;
            let u = if span > 0.0 { (t - w[0].0) / span } else { 1.0 };
            return w[0].1 + (w[1].1 - w[0].1) * u;
        }
    }
    k[k.len() - 1].1
}

/// How a layer composites, from the bench's signed-off preset.
#[derive(Clone, Copy, Debug)]
enum Comp {
    Add,
    Blend(f32),
}

/// One piece as the bench draws it `ms` in: its height above the floor, its
/// horizontal offset, its half-size (a disc's radius), its sRGB colour, the
/// drawn alpha (weight × gain) and how it composites. `None` when undrawn.
#[derive(Clone, Copy, Debug)]
struct Want {
    height: f32,
    offset: Vec2,
    half: f32,
    rgb: [f32; 3],
    alpha: f32,
    comp: Comp,
}

fn want(piece: TrinketPieceId, ms: f32) -> Option<Want> {
    use TrinketPieceId as P;
    let w = |height, half, rgb, weight: f32, gain: f32, comp| {
        (weight > 0.0).then_some(Want {
            height,
            offset: Vec2::ZERO,
            half,
            rgb,
            alpha: (weight * gain).min(1.0),
            comp,
        })
    };
    match piece {
        // drawTalisman: `if (ms > 2500) return`; floor `blend 0.5 / 0.6`.
        P::TalismanFloor { pink } => {
            if ms >= 2500.0 {
                return None;
            }
            let sc = keys(&[(0.0, 2.48), (200.0, 0.91), (334.0, 0.98)], ms);
            let (rgb, wk): ([f32; 3], &[(f32, f32)]) = if pink {
                (
                    [1.0, 0.41, 0.41],
                    &[(0.0, 0.0), (200.0, 0.0), (334.0, 1.0), (1600.0, 0.0)],
                )
            } else {
                (
                    [1.0, 0.0, 0.0],
                    &[
                        (0.0, 0.0),
                        (200.0, 0.0),
                        (334.0, 1.0),
                        (1100.0, 1.0),
                        (1600.0, 0.0),
                    ],
                )
            };
            w(
                FLOOR_Y,
                1.25 * R * sc,
                rgb,
                keys(wk, ms),
                0.5,
                Comp::Blend(0.6),
            )
        }
        P::TalismanColumn(k) => {
            if ms >= 2500.0 {
                return None;
            }
            let radii = [1.61, 1.76, 1.69, 1.39, 1.51, 1.74, 1.74, 1.51, 1.39, 1.25];
            let k = k as usize;
            let rise = keys(&[(0.0, 0.0), (200.0, 0.0), (2500.0, 5.06)], ms);
            let st = 300.0 + k as f32 * 100.0;
            let peak = 0.45 - k as f32 * 0.044;
            let weight = keys(
                &[
                    (0.0, 0.0),
                    (st, 0.0),
                    (st + 134.0, peak),
                    (st + 900.0, peak),
                    (st + 1400.0, 0.0),
                ],
                ms,
            );
            let h = (-((k + 1) as f32) * 0.22 + rise) * R;
            if h <= 0.05 {
                return None;
            }
            w(
                FLOOR_Y + h,
                radii[k] * R * 0.98,
                [1.0, 0.0, 0.0],
                weight,
                0.5,
                Comp::Blend(0.6),
            )
        }
        // drawEarthstrike: the wolf `ms < 667`, head `pos.y + HEAD_Y + 1.03 R`.
        P::EarthstrikeWolf(q) => {
            if ms >= 667.0 {
                return None;
            }
            let head = CENTRE + HEAD_Y + 1.03 * R;
            let (hw, weight, rgb) = if q == 0 {
                (
                    0.175 * keys(&[(0.0, 1.0), (167.0, 3.56), (667.0, 0.58)], ms),
                    keys(&[(0.0, 0.0), (167.0, 0.5), (667.0, 0.0)], ms),
                    [0.33, 0.56, 0.03],
                )
            } else {
                (
                    0.35 * keys(&[(0.0, 1.0), (167.0, 1.78), (667.0, 2.74)], ms),
                    keys(&[(0.0, 0.0), (167.0, 0.5), (500.0, 0.0), (667.0, 0.0)], ms),
                    [0.78, 0.85, 0.0],
                )
            };
            w(head, hw * R, rgb, weight, 1.0, Comp::Blend(0.6))
        }
        // drawKiss: ring 1 `ms < 1000`, ring 2 `ms < 500`, each `sc > 0.01`.
        P::KissRing(i) => {
            let (until, sc, a, rgb) = if i == 0 {
                (
                    1000.0,
                    keys(&[(0.0, 2.5), (500.0, 0.0), (1000.0, 2.5)], ms),
                    keys(&[(0.0, 1.0), (500.0, 0.0), (1000.0, 1.0)], ms),
                    [0.16, 0.40, 1.0],
                )
            } else {
                (
                    500.0,
                    keys(&[(0.0, 0.0), (267.0, 2.5), (500.0, 0.0)], ms),
                    keys(&[(0.0, 0.0), (267.0, 1.0), (500.0, 0.0)], ms),
                    [0.55, 0.67, 1.0],
                )
            };
            if ms >= until || sc <= 0.01 {
                return None;
            }
            w(FLOOR_Y, 1.39 * R * sc, rgb, a, 0.75, Comp::Blend(0.6))
        }
        // drawDragonspine: `if (ms > 1900) return`.
        P::DragonspineFire => {
            if ms >= 1900.0 {
                return None;
            }
            let weight = keys(
                &[
                    (0.0, 1.0),
                    (67.0, 0.0),
                    (133.0, 0.0),
                    (167.0, 0.26),
                    (1033.0, 0.64),
                    (1367.0, 0.55),
                    (1600.0, 0.37),
                    (1800.0, 0.0),
                ],
                ms,
            );
            w(
                FLOOR_Y,
                1.35 * R,
                [1.0, 0.30, 0.02],
                weight,
                0.6,
                Comp::Blend(0.6),
            )
        }
        P::DragonspineGlyph => {
            if ms >= 1900.0 {
                return None;
            }
            let weight = keys(
                &[
                    (0.0, 0.0),
                    (567.0, 0.6),
                    (1033.0, 1.0),
                    (1233.0, 1.0),
                    (1633.0, 0.0),
                ],
                ms,
            );
            w(
                BASE + 3.78 * R,
                0.5 * R,
                [0.99, 0.44, 0.0],
                weight,
                0.8,
                Comp::Blend(0.6),
            )
        }
        P::DragonspineFlare(i) => {
            if ms >= 1467.0 {
                return None;
            }
            let sc = keys(&[(0.0, 1.0), (667.0, 5.9), (1467.0, 1.48)], ms);
            let rise = keys(&[(0.0, 0.0), (1533.0, 2.56)], ms);
            let a = keys(&[(0.0, 1.0), (1467.0, 0.0)], ms);
            let (rgb, sz) = [
                ([1.0, 0.28, 0.0], 0.25),
                ([0.25, 0.85, 1.0], 0.08),
                ([0.98, 1.0, 0.66], 0.18),
            ][i as usize];
            w(
                BASE + (0.53 + rise) * R,
                sz * sc * R,
                rgb,
                a,
                1.0,
                Comp::Add,
            )
        }
        // The motes: 36.2/s from 33 ms to 1100 ms (the accumulator owes the
        // j-th whole one at (j + 1) / rate), 0.4 s life, rising from
        // `BASE + 0.23 R`.
        P::DragonspineMote(j) => {
            let born = 33.0 + (j as f32 + 1.0) * 1000.0 / 36.2;
            if born >= 1100.0 || ms >= 1900.0 {
                return None;
            }
            let page = (ms - born) / 1000.0;
            if !(0.0..0.4).contains(&page) {
                return None;
            }
            let u = page / 0.4;
            let (offset, rise) = bench_mote_launch(j);
            let rad = keys(&[(0.0, 0.12), (0.5, 0.2), (1.0, 0.08)], u) * R;
            let ch = |c: [f32; 3]| keys(&[(0.0, c[0]), (0.5, c[1]), (1.0, c[2])], u) / 255.0;
            let rgb = [
                ch([252.0, 255.0, 255.0]),
                ch([91.0, 255.0, 255.0]),
                ch([3.0, 255.0, 255.0]),
            ];
            let a = keys(&[(0.0, 0.0), (0.5, 0.76), (1.0, 0.0)], u);
            w(
                BASE + 0.23 * R + rise * page,
                2.0 * rad,
                rgb,
                a,
                1.0,
                Comp::Add,
            )
            .map(|x| Want { offset, ..x })
        }
    }
}

/// The pieces each one-shot draws, by the bench's kept layers.
fn bench_pieces(kind: TrinketOneShotKind) -> Vec<TrinketPieceId> {
    use TrinketPieceId as P;
    match kind {
        TrinketOneShotKind::Talisman => {
            let mut v = vec![
                P::TalismanFloor { pink: false },
                P::TalismanFloor { pink: true },
            ];
            v.extend((0..10).map(P::TalismanColumn));
            v
        }
        TrinketOneShotKind::Earthstrike => vec![P::EarthstrikeWolf(0), P::EarthstrikeWolf(1)],
        TrinketOneShotKind::KissOfTheSpider => vec![P::KissRing(0), P::KissRing(1)],
        TrinketOneShotKind::Dragonspine => {
            let mut v = vec![P::DragonspineFire, P::DragonspineGlyph];
            v.extend((0..3).map(P::DragonspineFlare));
            // 33 + (j + 1) / 36.2 s < 1100 ms: j = 0..=37.
            v.extend((0..38).map(P::DragonspineMote));
            v
        }
    }
}

/// How long each plays, and the hands it flashes.
fn bench_secs(kind: TrinketOneShotKind) -> f32 {
    match kind {
        TrinketOneShotKind::Talisman => 2.5,
        TrinketOneShotKind::Earthstrike => 0.667,
        TrinketOneShotKind::KissOfTheSpider => 1.0,
        TrinketOneShotKind::Dragonspine => 1.9,
    }
}

fn bench_hands(kind: TrinketOneShotKind) -> Option<HealCastKind> {
    match kind {
        // kit 267, magic_cast_hand.m2: the engine's Arcane launch.
        TrinketOneShotKind::Talisman => Some(HealCastKind::Arcane),
        // kit 2810, nature_cast_hand.m2: the engine's Nature launch.
        TrinketOneShotKind::Earthstrike => Some(HealCastKind::Nature),
        TrinketOneShotKind::KissOfTheSpider | TrinketOneShotKind::Dragonspine => None,
    }
}

/// What a piece is: a floor disc (flat, cut into wedges), an upright card
/// yawed to the camera, or a sprite facing it.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Shape {
    Disc,
    Card,
    Sprite,
}

fn shape(piece: TrinketPieceId) -> Shape {
    use TrinketPieceId as P;
    match piece {
        P::TalismanFloor { .. } | P::TalismanColumn(_) | P::KissRing(_) | P::DragonspineFire => {
            Shape::Disc
        }
        P::DragonspineGlyph | P::DragonspineFlare(_) => Shape::Card,
        // The client's wolf quads are spherical billboards; the motes are
        // the bench's round dots.
        P::EarthstrikeWolf(_) | P::DragonspineMote(_) => Shape::Sprite,
    }
}

/// The later of two layers sharing a place stands one nudge nearer.
fn nudged(piece: TrinketPieceId) -> bool {
    matches!(
        piece,
        TrinketPieceId::TalismanFloor { pink: true }
            | TrinketPieceId::EarthstrikeWolf(1)
            | TrinketPieceId::KissRing(1)
    )
}

// ── Items ───────────────────────────────────────────────────────────────────

fn items() -> ItemDefinitions {
    load_item_definitions().expect("items.ron loads")
}

fn item_of(kind: TrinketOneShotKind) -> ItemId {
    match kind {
        TrinketOneShotKind::Talisman => ItemId::TalismanOfEphemeralPower,
        TrinketOneShotKind::Earthstrike => ItemId::Earthstrike,
        TrinketOneShotKind::KissOfTheSpider => ItemId::KissOfTheSpider,
        TrinketOneShotKind::Dragonspine => ItemId::DragonspineTrophy,
    }
}

/// The buff `id` lands, built as the sim builds it: an on-use's, or a proc's.
fn item_buff(items: &ItemDefinitions, id: ItemId) -> Aura {
    let item = items.get_unchecked(&id);
    if let Some(on_use) = item.on_use.as_ref() {
        on_use.aura(id, &item.name)
    } else {
        item.proc
            .as_ref()
            .expect("a buff trinket")
            .aura(id, &item.name)
    }
}

fn aura(effect_type: AuraType, name: &str) -> Aura {
    Aura {
        effect_type,
        duration: 8.0,
        magnitude: 1.0,
        break_on_damage_threshold: -1.0,
        ability_name: name.to_string(),
        ..Default::default()
    }
}

// ── Helpers ─────────────────────────────────────────────────────────────────

fn close(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() <= tol * (1.0 + b.abs())
}

fn assert_vec(label: &str, got: Vec3, want: Vec3, tol: f32) {
    assert!(
        got.distance(want) <= tol,
        "{label}: got {got}, want {want} (off {})",
        got.distance(want)
    );
}

fn camera_at(target: Vec3, distance: f32, pitch_deg: f32, yaw: f32) -> Transform {
    let p = pitch_deg.to_radians();
    let offset = Quat::from_rotation_y(yaw) * Vec3::new(0.0, p.sin(), p.cos()) * distance;
    Transform::from_translation(target + offset).looking_at(target, Vec3::Y)
}

fn summed(dt: f32, n: u32) -> f32 {
    let mut s = 0.0f32;
    for _ in 0..n {
        s += dt;
    }
    s
}

fn frames_to(dt: f32, secs: f32) -> u32 {
    let mut s = 0.0f32;
    let mut n = 0;
    while s < secs {
        s += dt;
        n += 1;
    }
    n
}

// ── The unit harness ────────────────────────────────────────────────────────

const TICK: Duration = Duration::from_millis(16);
const WEARER_AT: Vec3 = Vec3::new(2.0, 1.0, -3.0);

#[derive(Resource, Default)]
struct Motion {
    run: Vec3,
    bob: f32,
    lift: f32,
    lift_rate: f32,
}

#[derive(Component)]
struct Runner;

/// The wearer runs and its body bobs and is held up, as the gaits and the
/// Cyclone lift move them, before any visual reads them.
fn run_and_bob(
    time: Res<Time>,
    mut motion: ResMut<Motion>,
    mut units: Query<&mut Transform, (With<Runner>, Without<VisualBody>)>,
    mut bodies: Query<&mut Transform, (With<VisualBody>, Without<Runner>)>,
) {
    let dt = time.delta_secs();
    for mut t in units.iter_mut() {
        t.translation += motion.run * dt;
    }
    motion.lift = (motion.lift + motion.lift_rate * dt).max(0.0);
    let y = motion.lift + motion.bob * (time.elapsed_secs() * 9.0).sin();
    for mut t in bodies.iter_mut() {
        t.translation.y = y;
    }
}

struct Harness {
    app: App,
    wearer: Entity,
    body: Entity,
    items: ItemDefinitions,
    dt: f32,
    frames: u32,
}

impl Harness {
    fn new() -> Self {
        Self::build(TICK)
    }

    fn build(tick: Duration) -> Self {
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
        // The client's order: the band, the cast hands, then the one-shots
        // (Update); the placement (PostUpdate, before propagation).
        app.add_systems(
            Update,
            (
                run_and_bob,
                detect_aura_applications,
                update_aura_bands,
                cleanup_aura_bands,
                update_heal_cast_glows,
                cleanup_heal_cast_glows,
                spawn_trinket_oneshots,
                update_trinket_oneshots,
            )
                .chain(),
        );
        app.add_systems(
            PostUpdate,
            place_trinket_oneshots.before(TransformSystem::TransformPropagate),
        );
        let wearer = Self::spawn_unit(&mut app, WEARER_AT, true);
        let body = app.world().get::<Children>(wearer).unwrap()[0];
        app.update();
        Harness {
            app,
            wearer,
            body,
            items: items(),
            dt: tick.as_secs_f32(),
            frames: 0,
        }
    }

    fn spawn_unit(app: &mut App, at: Vec3, runner: bool) -> Entity {
        let unit = app
            .world_mut()
            .spawn((
                Transform::from_translation(at),
                Combatant::new(1, 0, CharacterClass::Warrior),
                ActiveAuras { auras: Vec::new() },
                PlayMatchEntity,
            ))
            .id();
        if runner {
            app.world_mut().entity_mut(unit).insert(Runner);
        }
        let body = app
            .world_mut()
            .spawn((VisualBody { rest_y: 0.0 }, Transform::default()))
            .id();
        app.world_mut().entity_mut(unit).add_child(body);
        unit
    }

    fn other(&mut self, at: Vec3) -> Entity {
        Self::spawn_unit(&mut self.app, at, false)
    }

    fn tick(&mut self) {
        self.frames += 1;
        assert!(self.frames < 3000, "an effect never ended");
        self.app.update();
    }

    fn ticks(&mut self, n: u32) {
        for _ in 0..n {
            self.tick();
        }
    }

    fn camera(&mut self, cam: Transform) {
        self.app.world_mut().spawn((Camera3d::default(), cam));
    }

    fn put_on(&mut self, unit: Entity, a: Aura) {
        self.app
            .world_mut()
            .get_mut::<ActiveAuras>(unit)
            .unwrap()
            .auras
            .push(a);
    }

    fn put(&mut self, a: Aura) {
        let w = self.wearer;
        self.put_on(w, a);
    }

    fn land_on(&mut self, unit: Entity, kind: TrinketOneShotKind) {
        let a = item_buff(&self.items, item_of(kind));
        self.put_on(unit, a);
    }

    fn land(&mut self, kind: TrinketOneShotKind) {
        let w = self.wearer;
        self.land_on(w, kind);
    }

    fn clear_on(&mut self, unit: Entity) {
        self.app
            .world_mut()
            .get_mut::<ActiveAuras>(unit)
            .unwrap()
            .auras
            .clear();
    }

    fn rigs(&mut self) -> Vec<(Entity, Entity, TrinketOneShotKind, f32)> {
        let mut q = self.app.world_mut().query::<(Entity, &TrinketOneShot)>();
        q.iter(self.app.world())
            .map(|(e, r)| (e, r.wearer, r.kind, r.age))
            .collect()
    }

    fn rig(&mut self) -> (Entity, TrinketOneShotKind, f32) {
        let rigs = self.rigs();
        assert_eq!(rigs.len(), 1, "one rig: {rigs:?}");
        (rigs[0].0, rigs[0].2, rigs[0].3)
    }

    fn pieces(&self, rig: Entity) -> Vec<(Entity, TrinketPieceId)> {
        self.app
            .world()
            .get::<Children>(rig)
            .map(|c| c.iter().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| self.app.world().get::<TrinketPiece>(c).map(|p| (c, p.id)))
            .collect()
    }

    fn count<C: Component>(&mut self) -> usize {
        let mut q = self.app.world_mut().query_filtered::<(), With<C>>();
        q.iter(self.app.world()).count()
    }

    fn bands_on(&mut self, unit: Entity) -> usize {
        let mut q = self.app.world_mut().query::<&AuraBand>();
        q.iter(self.app.world())
            .filter(|b| b.target == unit)
            .count()
    }

    fn hands(&mut self) -> Vec<(Entity, HealCastKind, Entity)> {
        let mut q = self.app.world_mut().query::<(Entity, &HealCastHand)>();
        q.iter(self.app.world())
            .map(|(_, h)| (h.caster, h.kind, h.body))
            .collect()
    }

    fn global(&self, e: Entity) -> GlobalTransform {
        *self.app.world().get::<GlobalTransform>(e).unwrap()
    }

    fn material_of(&self, piece: Entity) -> StandardMaterial {
        let h = self
            .app
            .world()
            .get::<TrinketPiece>(piece)
            .unwrap()
            .material
            .clone();
        self.app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .get(&h)
            .unwrap()
            .clone()
    }

    /// The floor under the drawn body's axis, this frame: the body's centre
    /// stands 1.0 above it.
    fn floor_axis(&self) -> Vec3 {
        self.global(self.body).translation() - Vec3::Y * CENTRE
    }

    fn kill(&mut self) {
        let w = self.wearer;
        let mut c = self.app.world_mut().get_mut::<Combatant>(w).unwrap();
        c.current_health = 0.0;
        c.is_dead = true;
    }
}

// ── Routing ─────────────────────────────────────────────────────────────────

/// Each trinket's buff, built from `items.ron` as the sim builds it, routes
/// to its own one-shot; its type's siblings, the Diamond Flask and Blue
/// Dragon keep the band.
#[test]
fn each_trinket_buff_routes_to_its_one_shot_and_its_siblings_keep_the_band() {
    let items = items();
    let owned = AuraApplyRoute::Owned(AuraApplyOwner::TrinketOneShot);
    for kind in TrinketOneShotKind::ALL {
        let buff = item_buff(&items, item_of(kind));
        assert_eq!(
            TrinketOneShotKind::for_aura(buff.effect_type, &buff.ability_name),
            Some(kind)
        );
        assert_eq!(
            AuraApplyRoute::for_instance(buff.effect_type, &buff.ability_name),
            owned,
            "{kind:?}"
        );
        // Its type by any other name keeps the band.
        assert_eq!(
            AuraApplyRoute::for_instance(buff.effect_type, "Battle Shout"),
            AuraApplyRoute::Band
        );
    }
    // Another trinket's name on a type it does not land routes by the type.
    assert_eq!(
        AuraApplyRoute::for_instance(AuraType::SpellPowerIncrease, "Earthstrike"),
        AuraApplyRoute::Band
    );
    // The AS-338 rulings: the Diamond Flask the aura band only, Blue Dragon
    // its icon only (nothing in the world); Blue Dragon's type by another
    // name keeps the band.
    let flask = item_buff(&items, ItemId::DiamondFlask);
    assert_eq!(
        AuraApplyRoute::for_instance(flask.effect_type, &flask.ability_name),
        AuraApplyRoute::Band
    );
    let dragon = item_buff(&items, ItemId::DarkmoonCardBlueDragon);
    assert_eq!(
        AuraApplyRoute::for_instance(dragon.effect_type, &dragon.ability_name),
        AuraApplyRoute::Owned(AuraApplyOwner::IconOnly)
    );
    assert_eq!(
        AuraApplyRoute::for_instance(dragon.effect_type, "Mana Spring Totem"),
        AuraApplyRoute::Band
    );
    // Its name on a type it does not land routes by the type.
    assert_eq!(
        AuraApplyRoute::for_instance(AuraType::AttackPowerIncrease, &dragon.ability_name),
        AuraApplyRoute::Band
    );
}

// ── Spawn ───────────────────────────────────────────────────────────────────

/// When each trinket's buff lands, its one-shot (every piece the bench
/// keeps) and its hands play on the wearer, and no band does.
#[test]
fn each_landing_plays_its_one_shot_and_hands_and_no_band() {
    for kind in TrinketOneShotKind::ALL {
        let mut h = Harness::new();
        h.land(kind);
        h.tick();
        let rigs = h.rigs();
        assert_eq!(rigs.len(), 1, "{kind:?}: {rigs:?}");
        let (rig, wearer, got, _) = rigs[0];
        assert_eq!((wearer, got), (h.wearer, kind));
        let mut pieces: Vec<TrinketPieceId> = h.pieces(rig).into_iter().map(|p| p.1).collect();
        pieces.sort();
        let mut want = bench_pieces(kind);
        want.sort();
        assert_eq!(pieces, want, "{kind:?}");
        assert_eq!(h.bands_on(h.wearer), 0, "{kind:?}: no band");
        assert!(h.app.world().get::<PlayMatchEntity>(rig).is_some());
        let hands = h.hands();
        match bench_hands(kind) {
            Some(k) => {
                assert_eq!(hands.len(), 2, "{kind:?}: both hands");
                for (caster, hk, body) in hands {
                    assert_eq!((caster, hk, body), (h.wearer, k, h.body), "{kind:?}");
                }
            }
            None => assert!(hands.is_empty(), "{kind:?}: no hands"),
        }
    }
}

/// The controls: the Diamond Flask's buff, Battle Shout's attack power, an
/// unnamed mana regeneration and an unnamed haste each raise the band and no
/// one-shot.
#[test]
fn a_buff_without_a_one_shot_keeps_the_band() {
    let items = items();
    let controls = [
        item_buff(&items, ItemId::DiamondFlask),
        aura(AuraType::ManaRegenIncrease, "Mana Spring Totem"),
        aura(AuraType::AttackPowerIncrease, "Battle Shout"),
        aura(AuraType::AttackSpeedIncrease, "Haste"),
    ];
    for control in controls {
        let mut h = Harness::new();
        h.put(control.clone());
        h.tick();
        assert!(h.rigs().is_empty(), "{}", control.ability_name);
        assert_eq!(h.bands_on(h.wearer), 1, "{}", control.ability_name);
        assert!(h.hands().is_empty());
    }
}

/// Blue Dragon's buff is icon only (the AS-338 ruling): it lands and draws
/// nothing in the world, no band and no one-shot, beside a control that does
/// raise a band.
#[test]
fn blue_dragons_buff_draws_nothing_in_the_world() {
    let items = items();
    let mut h = Harness::new();
    let mate = h.other(Vec3::new(-4.0, 1.0, 2.0));
    h.put(item_buff(&items, ItemId::DarkmoonCardBlueDragon));
    h.put_on(mate, aura(AuraType::ManaRegenIncrease, "Mana Spring Totem"));
    h.tick();
    assert_eq!(h.bands_on(h.wearer), 0, "no band on Blue Dragon's wearer");
    assert_eq!(h.bands_on(mate), 1, "the control raises its band");
    assert!(h.rigs().is_empty());
    assert!(h.hands().is_empty());
    h.ticks(60);
    assert_eq!(h.bands_on(h.wearer), 0);
    assert!(h.rigs().is_empty());
}

/// A buff that stays up plays once; one that lands afresh (expired and
/// re-applied) plays again; two wearers landing at once each play their own,
/// on themselves.
#[test]
fn each_landing_plays_once_on_its_own_wearer() {
    let mut h = Harness::new();
    h.land(TrinketOneShotKind::KissOfTheSpider);
    h.tick();
    let first = h.rig().0;
    let secs = bench_secs(TrinketOneShotKind::KissOfTheSpider);
    h.ticks(frames_to(h.dt, secs) + 10);
    assert!(h.rigs().is_empty(), "played out, buff still up");
    let w = h.wearer;
    h.clear_on(w);
    h.tick();
    h.land(TrinketOneShotKind::KissOfTheSpider);
    h.tick();
    let again = h.rig().0;
    assert_ne!(first, again, "a fresh landing plays again");

    let mut h = Harness::new();
    let mate = h.other(Vec3::new(-4.0, 1.0, 2.0));
    h.land(TrinketOneShotKind::Dragonspine);
    h.land_on(mate, TrinketOneShotKind::Dragonspine);
    h.tick();
    let mut wearers: Vec<Entity> = h.rigs().into_iter().map(|r| r.1).collect();
    wearers.sort();
    let mut want = vec![h.wearer, mate];
    want.sort();
    assert_eq!(wearers, want);
    // Each stands on its own wearer.
    for (rig, wearer, _, _) in h.rigs() {
        let unit = h.global(wearer).translation();
        let at = h.global(rig).translation();
        assert_vec("rig on its wearer", at, unit - Vec3::Y * CENTRE, 1e-4);
    }
}

/// A dead wearer's buff plays nothing.
#[test]
fn a_dead_wearer_plays_nothing() {
    let mut h = Harness::new();
    h.kill();
    h.land(TrinketOneShotKind::Talisman);
    h.tick();
    assert!(h.rigs().is_empty());
    assert!(h.hands().is_empty());
}

// ── Geometry ────────────────────────────────────────────────────────────────

/// Every piece, every frame of its life, stands where the bench draws it,
/// at its size, in its colour, composited as the signed-off preset says.
/// No camera, so no hold: the true positions.
#[test]
fn every_piece_is_drawn_as_the_bench_draws_it() {
    for kind in TrinketOneShotKind::ALL {
        let mut h = Harness::new();
        h.land(kind);
        let mut drawn = 0;
        let mut hidden = 0;
        for frame in 1..frames_to(h.dt, bench_secs(kind)) {
            h.tick();
            let Some((rig, _, _, age)) = h.rigs().into_iter().next() else {
                panic!("{kind:?}: gone at frame {frame}");
            };
            assert!(close(age, summed(h.dt, frame), 1e-5), "{kind:?} age");
            let ms = age * 1000.0;
            let floor = h.floor_axis();
            for (piece, id) in h.pieces(rig) {
                let g = h.global(piece);
                let mat = h.material_of(piece);
                match want(id, ms) {
                    None => {
                        assert!(g.scale().x <= 1e-3, "{id:?} at {ms}: should be hidden");
                        assert_eq!(mat.base_color.alpha(), 0.0, "{id:?} at {ms}");
                        hidden += 1;
                    }
                    Some(w) => {
                        let nudge = if nudged(id) { NUDGE } else { 0.0 };
                        let at = floor + Vec3::new(w.offset.x, w.height, w.offset.y);
                        let at = match shape(id) {
                            Shape::Disc => at + Vec3::Y * nudge,
                            _ => at,
                        };
                        assert_vec(&format!("{id:?} at {ms}"), g.translation(), at, 1e-4);
                        assert!(
                            close(g.scale().x, w.half, 1e-4),
                            "{id:?} at {ms}: size {} want {}",
                            g.scale().x,
                            w.half
                        );
                        let lin = Color::srgb(w.rgb[0], w.rgb[1], w.rgb[2]).to_linear();
                        let got = mat.base_color.to_linear();
                        let (want_rgb, mode) = match w.comp {
                            Comp::Blend(level) => (
                                [lin.red * level, lin.green * level, lin.blue * level],
                                AlphaMode::Blend,
                            ),
                            Comp::Add => ([lin.red, lin.green, lin.blue], AlphaMode::Add),
                        };
                        assert_eq!(mat.alpha_mode, mode, "{id:?}");
                        assert!(mat.unlit, "{id:?}");
                        for (g, w) in [got.red, got.green, got.blue].into_iter().zip(want_rgb) {
                            assert!(
                                close(g, w, 1e-3),
                                "{id:?} at {ms}: {got:?} want {want_rgb:?}"
                            );
                        }
                        assert!(close(got.alpha, w.alpha, 1e-4), "{id:?} at {ms}: alpha");
                        drawn += 1;
                    }
                }
            }
        }
        assert!(
            drawn > 20 && hidden > 0,
            "{kind:?}: {drawn} drawn, {hidden} hidden"
        );
        h.tick();
        assert!(h.rigs().is_empty(), "{kind:?} retires after its seconds");
    }
}

/// A disc's wedges lie on it: each wedge is flat, facing up, and stands on
/// the disc, so the part of a disc in front of the body sorts in front of it.
#[test]
fn a_discs_wedges_lie_on_it() {
    let mut h = Harness::new();
    h.land(TrinketOneShotKind::Dragonspine);
    h.ticks(30);
    let (rig, _, _) = h.rig();
    let (fire, _) = h
        .pieces(rig)
        .into_iter()
        .find(|p| p.1 == TrinketPieceId::DragonspineFire)
        .unwrap();
    let centre = h.global(fire).translation();
    let radius = 1.35 * R;
    let wedges: Vec<Entity> = h
        .app
        .world()
        .get::<Children>(fire)
        .unwrap()
        .iter()
        .collect();
    assert_eq!(wedges.len(), 16);
    let mut bearings = Vec::new();
    for w in wedges {
        assert!(h.app.world().get::<TrinketWedge>(w).is_some());
        let g = h.global(w);
        let off = g.translation() - centre;
        assert!(off.y.abs() < 1e-5, "flat");
        let d = Vec2::new(off.x, off.z).length();
        assert!(d > 0.5 * radius && d < radius, "on the disc: {d}");
        assert_vec("faces up", g.rotation() * Vec3::Y, Vec3::Y, 1e-5);
        bearings.push(off.z.atan2(off.x));
    }
    // Spread all the way round.
    bearings.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let gaps: Vec<f32> = bearings.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps
        .iter()
        .all(|g| (*g - std::f32::consts::TAU / 16.0).abs() < 1e-3));
}

/// A disc's texture lies on the floor at the bench's scale: at every vertex of
/// every wedge, the texture coordinate is the vertex's world offset from the
/// disc's centre over the texture's span (1.1 of the radius, so the fire
/// ring's tongues past the radius are kept), x across and z up the image.
/// With the texture test below, a texel at world offset `p` is the bench's
/// texture at `p / radius`.
#[test]
fn a_discs_texture_lies_at_the_benchs_scale() {
    let mut h = Harness::new();
    h.land(TrinketOneShotKind::Dragonspine);
    h.ticks(30);
    let (rig, _, _) = h.rig();
    let (fire, _) = h
        .pieces(rig)
        .into_iter()
        .find(|p| p.1 == TrinketPieceId::DragonspineFire)
        .unwrap();
    let centre = h.global(fire).translation();
    let span = 1.1 * 1.35 * R;
    let mut rim = 0;
    for w in h.app.world().get::<Children>(fire).unwrap().iter() {
        let g = h.global(w);
        let handle = h.app.world().get::<Mesh3d>(w).unwrap().0.clone();
        let meshes = h.app.world().resource::<Assets<Mesh>>();
        let mesh = meshes.get(&handle).unwrap();
        let Some(bevy::render::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let Some(bevy::render::mesh::VertexAttributeValues::Float32x2(uv)) =
            mesh.attribute(Mesh::ATTRIBUTE_UV_0)
        else {
            panic!("uvs");
        };
        for (p, uv) in pos.iter().zip(uv) {
            let off = g.transform_point(Vec3::from_array(*p)) - centre;
            let want = [(off.x / span + 1.0) * 0.5, (1.0 - off.z / span) * 0.5];
            assert!(
                (uv[0] - want[0]).abs() < 1e-4 && (uv[1] - want[1]).abs() < 1e-4,
                "uv {uv:?} at {off}, want {want:?}"
            );
            if (Vec2::new(off.x, off.z).length() - span).abs() < 1e-3 {
                rim += 1;
            }
        }
    }
    assert!(rim >= 16 * 5, "{rim} rim vertices");
}

/// The bench's procedural stand-ins (`TEX`), over `[-1, 1]` of their quad.
fn bench_texture(name: &str, x: f32, y: f32) -> f32 {
    let smooth = |a: f32, b: f32, x: f32| {
        let u = ((x - a) / (b - a)).clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let ring = |r: f32, r0: f32, w: f32| (-((r - r0) / w).powi(2)).exp();
    let r = x.hypot(y);
    let th = y.atan2(x);
    let v = match name {
        "rune" => {
            let tick = if r > 0.64 && r < 0.8 && (th * 14.0).sin() > 0.35 {
                0.75 * (std::f32::consts::PI * (r - 0.64) / 0.16).sin()
            } else {
                0.0
            };
            [
                0.9 * ring(r, 0.86, 0.045),
                0.7 * ring(r, 0.6, 0.03),
                tick,
                0.35 * ring(r, 0.2, 0.05),
            ]
            .into_iter()
            .fold(0.0, f32::max)
        }
        "shock" => {
            if r > 1.0 {
                0.0
            } else {
                (0.15 * smooth(0.2, 0.75, r)).max(ring(r, 0.86, 0.11))
            }
        }
        "fire" => ring(r, 0.85 + 0.06 * (th * 9.0).sin(), 0.07) * (0.7 + 0.3 * (th * 23.0).sin()),
        "star" => (-r * 6.0)
            .exp()
            .max((2.0 * th).cos().abs().powi(40) * (-r * 2.5).exp() * 0.9),
        // Drawn ears up: the bench writes it y-down (canvas), so its own card
        // stands it on its ears. Its y is negated here.
        "wolf" => {
            let y = -y;
            let head = 1.0 - smooth(0.42, 0.5, x.hypot(y + 0.05));
            let ear = |cx: f32| {
                let (u, v) = (x - cx, y + 0.42);
                if v < 0.0 && v > -0.42 && u.abs() < 0.2 * (1.0 + v / 0.42) {
                    1.0
                } else {
                    0.0
                }
            };
            let snout = if y > 0.2 && y < 0.7 && x.abs() < 0.22 * (1.0 - (y - 0.2) / 0.7) {
                1.0
            } else {
                0.0
            };
            head.max(ear(-0.28)).max(ear(0.28)).max(snout)
                * (0.65 + 0.35 * smooth(0.5, 0.0, x.hypot(y)))
        }
        "chevron" => {
            let v = y + x.abs() * 0.9;
            if r < 0.95 && ((v > -0.55 && v < -0.2) || (v > 0.05 && v < 0.4)) {
                0.9
            } else {
                0.0
            }
        }
        // `dotAt`: a gaussian of the dot's radius, drawn out to two radii
        // (the quad's half-width).
        "dot" => (-(2.0 * r).powi(2)).exp(),
        _ => unreachable!(),
    };
    v.clamp(0.0, 1.0)
}

/// Every piece wears the bench's stand-in for its client texture: sampled
/// over the whole image, its alpha is the bench's, y up the image, over the
/// piece's quad (a disc's over 1.1 of its radius).
#[test]
fn each_piece_wears_its_bench_texture() {
    use TrinketPieceId as P;
    let texture = |id: TrinketPieceId| match id {
        P::TalismanFloor { .. } | P::TalismanColumn(_) => ("rune", 1.1),
        P::KissRing(_) => ("shock", 1.1),
        P::DragonspineFire => ("fire", 1.1),
        P::EarthstrikeWolf(_) => ("wolf", 1.0),
        P::DragonspineGlyph => ("chevron", 1.0),
        P::DragonspineFlare(_) => ("star", 1.0),
        P::DragonspineMote(_) => ("dot", 1.0),
    };
    let mut checked = std::collections::BTreeSet::new();
    for kind in TrinketOneShotKind::ALL {
        let mut h = Harness::new();
        h.land(kind);
        h.tick();
        let (rig, _, _) = h.rig();
        for (piece, id) in h.pieces(rig) {
            let (name, span) = texture(id);
            let mat = h.material_of(piece);
            let images = h.app.world().resource::<Assets<Image>>();
            let image = images
                .get(mat.base_color_texture.as_ref().expect("textured"))
                .unwrap();
            let n = image.width();
            assert_eq!(image.height(), n);
            let data = image.data.as_ref().unwrap();
            let mut lit = 0;
            for row in (0..n).step_by(5) {
                for col in (0..n).step_by(5) {
                    let x = ((col as f32 + 0.5) / n as f32 * 2.0 - 1.0) * span;
                    let y = -((row as f32 + 0.5) / n as f32 * 2.0 - 1.0) * span;
                    let i = ((row * n + col) * 4) as usize;
                    assert_eq!(&data[i..i + 3], &[255, 255, 255], "white texels");
                    let got = data[i + 3] as f32 / 255.0;
                    let want = bench_texture(name, x, y);
                    assert!(
                        (got - want).abs() <= 0.6 / 255.0,
                        "{id:?} {name} at ({x}, {y}): {got} want {want}"
                    );
                    if want > 0.2 {
                        lit += 1;
                    }
                }
            }
            assert!(lit > 10, "{id:?}: {lit} lit texels");
            checked.insert(name);
        }
    }
    assert_eq!(checked.len(), 7, "{checked:?}");
}

/// The Talisman's column disc is drawn only once it stands above the floor:
/// at the bench's edge (`h > 0.05`), the age where disc 0 climbs past
/// 0.05 yd is refused just short and drawn just past. So is a Kiss ring at
/// its scale floor (`sc > 0.01`).
#[test]
fn a_column_disc_and_a_ring_are_drawn_from_their_edges() {
    // h0 = (-0.22 + rise) R = 0.05, rise = 5.06 (ms - 200) / 2300.
    let edge = 200.0 + (0.22 + 0.05 / R) * 2300.0 / 5.06;
    let col = TrinketPieceId::TalismanColumn(0);
    assert!(trinket_piece_frame(col, (edge - 0.05) / 1000.0).is_none());
    assert!(trinket_piece_frame(col, (edge + 0.05) / 1000.0).is_some());
    // The pale ring: sc = 2.5 ms / 267 = 0.01.
    let ring_edge = 0.01 * 267.0 / 2.5;
    let ring = TrinketPieceId::KissRing(1);
    assert!(trinket_piece_frame(ring, (ring_edge - 0.02) / 1000.0).is_none());
    assert!(trinket_piece_frame(ring, (ring_edge + 0.02) / 1000.0).is_some());
    // And through the systems: the frame before the column's edge shows no
    // disc 0, the first frame past it does.
    let mut h = Harness::new();
    h.land(TrinketOneShotKind::Talisman);
    let mut seen = None;
    for frame in 1..60 {
        h.tick();
        let (rig, _, age) = h.rig();
        let (piece, _) = h.pieces(rig).into_iter().find(|p| p.1 == col).unwrap();
        let up = h.global(piece).scale().x > 1e-3;
        assert_eq!(up, age * 1000.0 > edge, "frame {frame} at {}", age * 1000.0);
        if up && seen.is_none() {
            seen = Some(frame);
        }
    }
    assert!(seen.is_some());
}

/// The bench's `hash` (a PCG step), transcribed.
fn bench_hash(n: u32) -> f32 {
    let s = n.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let s = ((s >> ((s >> 28) + 4)) ^ s).wrapping_mul(277_803_737);
    ((s >> 22) ^ s) as f32 / 4_294_967_295.0
}

/// Mote `j`'s launch as the bench draws it, from the bench's hash: born at
/// angle `TAU u1`, radius `0.89 R sqrt(u2)` about the axis, rising at
/// `(1.11 + 0.97 u3) R`. The bench seeds its hash per frame; the draws here
/// are mote `j`'s own (`3j + 11`, `+ 12`, `+ 13`), so every mote is fixed.
fn bench_mote_launch(j: u8) -> (Vec2, f32) {
    let j = j as u32;
    let angle = bench_hash(3 * j + 11) * std::f32::consts::TAU;
    let radius = 0.89 * R * bench_hash(3 * j + 12).sqrt();
    let rise = (1.11 + 0.97 * bench_hash(3 * j + 13)) * R;
    (Vec2::new(angle.cos(), angle.sin()) * radius, rise)
}

/// Each mote launches exactly as the bench's formula, and the draws fill the
/// bench's spread: the births reach the rim of the 0.89 R disc and the rises
/// span its 0.97 R range.
#[test]
fn the_motes_launch_as_the_bench_spreads_them() {
    let mut radii = Vec::new();
    let mut rises = Vec::new();
    for j in 0..38 {
        let (offset, rise) = trinket_mote_launch(j);
        let (want_offset, want_rise) = bench_mote_launch(j);
        assert!(
            offset.distance(want_offset) < 1e-5,
            "{j}: {offset} want {want_offset}"
        );
        assert!(
            (rise - want_rise).abs() < 1e-5,
            "{j}: {rise} want {want_rise}"
        );
        radii.push(offset.length());
        rises.push(rise);
    }
    let max = |v: &[f32]| v.iter().cloned().fold(f32::MIN, f32::max);
    let min = |v: &[f32]| v.iter().cloned().fold(f32::MAX, f32::min);
    assert!(max(&radii) > 0.9 * 0.89 * R, "rim {}", max(&radii));
    assert!(max(&radii) <= 0.89 * R + 1e-5);
    assert!(max(&rises) - min(&rises) > 0.8 * 0.97 * R, "range");
    assert!(min(&rises) >= 1.11 * R - 1e-5 && max(&rises) <= 2.08 * R + 1e-5);
}

// ── The drawn body ──────────────────────────────────────────────────────────

/// Every piece stands on the body as drawn THIS frame: a wearer that runs,
/// bobs, and is held 1.5 yd up and set down under the one-shot. A piece
/// placed off the root, or off last frame's body, misses it.
#[test]
fn every_piece_follows_the_drawn_body() {
    for kind in TrinketOneShotKind::ALL {
        let mut h = Harness::new();
        {
            let mut m = h.app.world_mut().resource_mut::<Motion>();
            m.lift = 1.5;
        }
        h.ticks(3);
        {
            let mut m = h.app.world_mut().resource_mut::<Motion>();
            m.run = Vec3::new(6.0, 0.0, 2.0);
            m.bob = 0.08;
            m.lift_rate = -1.0;
        }
        h.land(kind);
        let mut heights = Vec::new();
        let mut checked = 0;
        for _ in 0..frames_to(h.dt, bench_secs(kind)) {
            h.tick();
            let Some((rig, _, _, age)) = h.rigs().into_iter().next() else {
                break;
            };
            let floor = h.floor_axis();
            heights.push(floor.y);
            let root = h.global(h.wearer).translation();
            assert!(
                (floor.y + CENTRE - root.y).abs() > 1e-3
                    || h.app.world().resource::<Motion>().lift == 0.0,
                "the drawn body stands off the root"
            );
            for (piece, id) in h.pieces(rig) {
                let Some(w) = want(id, age * 1000.0) else {
                    continue;
                };
                let nudge = if nudged(id) && shape(id) == Shape::Disc {
                    NUDGE
                } else {
                    0.0
                };
                let at = floor + Vec3::new(w.offset.x, w.height + nudge, w.offset.y);
                assert_vec(
                    &format!("{kind:?} {id:?}"),
                    h.global(piece).translation(),
                    at,
                    1e-4,
                );
                checked += 1;
            }
        }
        let fell = heights.first().unwrap() - heights.iter().cloned().fold(f32::INFINITY, f32::min);
        assert!(fell > 0.3, "{kind:?}: the body fell {fell}");
        assert!(checked > 10, "{kind:?}: {checked}");
    }
}

/// The cards and sprites are held in front of the drawn body: each is drawn
/// on its own view ray, scaled by the same ratio, and stands no deeper than
/// the body's nearest point less the clearance — from far and near, high
/// and low cameras, on all sides, the wearer running. Discs are not held.
#[test]
fn no_card_or_sprite_is_buried_by_the_body() {
    let mut held = 0;
    for (distance, pitch) in [(60.0, 38.7), (60.0, 10.0), (14.0, 38.7), (10.0, 6.0)] {
        for yaw in [0.0, 1.6, 3.2, 4.7] {
            for kind in [
                TrinketOneShotKind::Earthstrike,
                TrinketOneShotKind::Dragonspine,
            ] {
                let mut h = Harness::new();
                let cam = camera_at(WEARER_AT, distance, pitch, yaw);
                h.camera(cam);
                h.app.world_mut().resource_mut::<Motion>().run = Vec3::new(3.0, 0.0, -2.0);
                h.land(kind);
                let eye = cam.translation;
                let fwd = cam.forward().as_vec3();
                let depth = |p: Vec3| (p - eye).dot(fwd);
                loop {
                    h.tick();
                    let Some((rig, _, _, age_now)) = h.rigs().into_iter().next() else {
                        break;
                    };
                    let floor = h.floor_axis();
                    let centre = h.global(h.body).translation();
                    let nearest =
                        depth(centre - Vec3::Y * 0.75).min(depth(centre + Vec3::Y * 0.75)) - 0.5;
                    for (piece, id) in h.pieces(rig) {
                        if shape(id) == Shape::Disc {
                            continue;
                        }
                        let Some(w) = want(id, age_now * 1000.0) else {
                            continue;
                        };
                        let truly = floor + Vec3::new(w.offset.x, w.height, w.offset.y);
                        let g = h.global(piece);
                        let drawn = g.translation();
                        // On its own view ray.
                        let ray = (truly - eye).normalize();
                        let off = (drawn - eye) - ray * (drawn - eye).dot(ray);
                        assert!(
                            off.length() < 1e-3,
                            "{id:?} off its ray by {}",
                            off.length()
                        );
                        // Scaled with its distance.
                        let k = (drawn - eye).length() / (truly - eye).length();
                        assert!(close(g.scale().x, w.half * k, 1e-3), "{id:?} scale");
                        // In front of the body.
                        let nudge = if nudged(id) { NUDGE } else { 0.0 };
                        let want_depth = depth(truly).min(nearest - 0.05);
                        assert!(
                            (depth(drawn) - (want_depth - nudge * fwd.dot(ray).abs())).abs() < 2e-3,
                            "{id:?}: depth {} want {want_depth}",
                            depth(drawn)
                        );
                        if depth(truly) > nearest - 0.05 {
                            held += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(held > 100, "{held} piece-frames were held");
}

// ── Facing ──────────────────────────────────────────────────────────────────

/// The wolf glyph and the motes face the camera (Z is the camera's back, X
/// square to the screen); the strength glyph and the starburst stand upright
/// yawed to it; the discs lie flat.
#[test]
fn every_piece_faces_as_it_is_drawn() {
    for yaw in [0.0f32, 1.9, 3.6, 5.2] {
        let cam = camera_at(WEARER_AT, 60.0, 38.7, yaw);
        let back = cam.back().as_vec3();
        let right = cam.right().as_vec3();
        let mut seen = HashMap::new();
        for kind in TrinketOneShotKind::ALL {
            let mut h = Harness::new();
            h.camera(cam);
            h.land(kind);
            for _ in 0..frames_to(h.dt, bench_secs(kind)) {
                h.tick();
                let Some((rig, _, _, age)) = h.rigs().into_iter().next() else {
                    break;
                };
                for (piece, id) in h.pieces(rig) {
                    if want(id, age * 1000.0).is_none() {
                        continue;
                    }
                    let r = h.global(piece).rotation();
                    match shape(id) {
                        Shape::Sprite => {
                            assert_vec("sprite Z", r * Vec3::Z, back, 1e-5);
                            assert_vec("sprite X", r * Vec3::X, right, 1e-5);
                        }
                        Shape::Card => {
                            let to = cam.translation - h.global(piece).translation();
                            let flat = Vec3::new(to.x, 0.0, to.z).normalize();
                            assert_vec("card Y", r * Vec3::Y, Vec3::Y, 1e-5);
                            assert_vec("card Z", r * Vec3::Z, flat, 1e-4);
                        }
                        Shape::Disc => assert_vec("disc", r * Vec3::Y, Vec3::Y, 1e-6),
                    }
                    *seen.entry(format!("{:?}", shape(id))).or_insert(0) += 1;
                }
            }
        }
        assert_eq!(seen.len(), 3, "{seen:?}");
    }
}

// ── Frame-rate independence ─────────────────────────────────────────────────

/// At 8, 16 and 33 ms a frame, each one-shot lasts exactly the frames its
/// seconds take, and its age is the frames times the tick.
#[test]
fn each_one_shot_lasts_its_seconds_at_any_frame_rate() {
    for ms in [8u64, 16, 33] {
        for kind in TrinketOneShotKind::ALL {
            let mut h = Harness::build(Duration::from_millis(ms));
            h.land(kind);
            let mut frames = 0;
            loop {
                h.tick();
                let Some((_, _, _, age)) = h.rigs().into_iter().next() else {
                    break;
                };
                frames += 1;
                assert!(close(age, summed(h.dt, frames), 1e-5), "{ms} ms {kind:?}");
            }
            assert_eq!(
                frames + 1,
                frames_to(h.dt, bench_secs(kind)),
                "{ms} ms {kind:?}"
            );
        }
    }
}

// ── Lifecycle ───────────────────────────────────────────────────────────────

/// Beside other auras, a wearer that dies under its one-shot sees it out;
/// one despawned takes it with it at once; a sheep's is hidden while it is
/// one; and the match's end clears every rig, piece and wedge.
#[test]
fn a_one_shot_survives_death_hides_on_a_sheep_and_ends_with_the_match() {
    let others = || {
        [
            aura(AuraType::MaxHealthIncrease, "Power Word: Fortitude"),
            aura(AuraType::DamageOverTime, "Corruption"),
            aura(AuraType::Root, "Frost Nova"),
        ]
    };
    // Death.
    let mut h = Harness::new();
    for a in others() {
        h.put(a);
    }
    h.ticks(2);
    h.land(TrinketOneShotKind::Talisman);
    h.tick();
    assert_eq!(h.rigs().len(), 1);
    h.kill();
    let mut frames = 1;
    while !h.rigs().is_empty() {
        h.tick();
        frames += 1;
    }
    assert_eq!(
        frames,
        frames_to(h.dt, 2.5),
        "played out on the dead wearer"
    );

    // Despawn.
    let mut h = Harness::new();
    h.land(TrinketOneShotKind::Dragonspine);
    h.ticks(5);
    let (rig, _, _) = h.rig();
    let pieces: Vec<Entity> = h.pieces(rig).into_iter().map(|p| p.0).collect();
    let w = h.wearer;
    h.app.world_mut().entity_mut(w).despawn();
    h.tick();
    assert!(h.rigs().is_empty(), "gone with its wearer");
    assert!(pieces.iter().all(|p| h.app.world().get_entity(*p).is_err()));

    // A sheep.
    let mut h = Harness::new();
    h.land(TrinketOneShotKind::KissOfTheSpider);
    h.tick();
    let (rig, _, _) = h.rig();
    let w = h.wearer;
    h.app.world_mut().entity_mut(w).insert(PolymorphedVisual);
    h.tick();
    assert_eq!(
        h.app.world().get::<Visibility>(rig),
        Some(&Visibility::Hidden)
    );
    h.app
        .world_mut()
        .entity_mut(w)
        .remove::<PolymorphedVisual>();
    h.tick();
    assert_eq!(
        h.app.world().get::<Visibility>(rig),
        Some(&Visibility::Inherited)
    );

    // Match end, mid-everything.
    let mut h = Harness::new();
    for kind in TrinketOneShotKind::ALL {
        h.land(kind);
    }
    h.ticks(10);
    assert_eq!(h.rigs().len(), 4);
    assert!(h.count::<TrinketWedge>() > 0);
    h.app
        .world_mut()
        .run_system_once(cleanup_play_match)
        .unwrap();
    assert_eq!(h.count::<TrinketOneShot>(), 0);
    assert_eq!(h.count::<TrinketPiece>(), 0);
    assert_eq!(h.count::<TrinketWedge>(), 0);
    assert_eq!(h.count::<HealCastHand>(), 0);
}

// ── Through the real sim ────────────────────────────────────────────────────

const WEARER: Unit = Unit::new(1, 0);
const FOE: Unit = Unit::new(2, 0);

/// A staged 1v1: `class` wearing `item`, against `foe` at `foe_health`.
fn staged_app(class: &str, item: &str, foe: &str, foe_health: f32) -> App {
    let mut gear = HashMap::new();
    gear.insert("Trinket2".to_string(), item.to_string());
    let config = HeadlessMatchConfig {
        team1: vec![class.into()],
        team2: vec![foe.into()],
        team1_equipment: vec![gear],
        random_seed: Some(11),
        max_duration_secs: 30.0,
        ..Default::default()
    };
    // A proc trinket's chance is made certain, so it fires on the first
    // swing that lands (the chance is the item's, not what is under test).
    let stage = Stage::new()
        .place(WEARER, 0.0, 0.0)
        .place(FOE, 2.0, 0.0)
        .health(FOE, foe_health)
        .world(|world| {
            let wearer = WEARER.entity(world);
            let mut c = world.get_mut::<Combatant>(wearer).unwrap();
            for slot in c.proc_trinkets.iter_mut() {
                slot.config.chance = 1.0;
            }
        });
    let mut app = build_headless_app_staged(&config, true, None, stage);
    app.add_plugins(bevy::asset::AssetPlugin::default());
    app.init_asset::<Mesh>();
    app.init_asset::<StandardMaterial>();
    app.init_asset::<Image>();
    // The client's registration: Update, after the sim's tick.
    app.add_systems(
        Update,
        (
            detect_aura_applications,
            update_aura_bands,
            cleanup_aura_bands,
            spawn_trinket_oneshots,
            update_trinket_oneshots,
        )
            .chain(),
    );
    app.add_systems(PostUpdate, place_trinket_oneshots);
    app
}

/// In a played match, the frame the trinket's buff first stands in its
/// wearer's auras is the frame its one-shot starts on that wearer, with no
/// band; and it is the only one-shot the match plays.
fn played_landing(class: &str, item: &str, foe: &str, foe_health: f32, kind: TrinketOneShotKind) {
    let mut app = staged_app(class, item, foe, foe_health);
    let mut wearer = None;
    let mut landed = None;
    let mut started = Vec::new();
    let mut bands: Vec<Entity> = Vec::new();
    for frame in 0..(60 * 30) {
        app.update();
        let world = app.world_mut();
        if wearer.is_none() {
            let mut q = world.query::<(Entity, &Combatant)>();
            wearer = q
                .iter(world)
                .find(|(_, c)| c.team == 1 && c.slot == 0)
                .map(|(e, _)| e);
        }
        let Some(w) = wearer else { continue };
        let has = world
            .get::<ActiveAuras>(w)
            .is_some_and(|a| a.auras.iter().any(|a| a.ability_name == kind.aura_name()));
        if has && landed.is_none() {
            landed = Some(frame);
        }
        let mut q = world.query::<(Entity, &TrinketOneShot)>();
        for (e, r) in q.iter(world) {
            if !started.iter().any(|(x, _, _)| *x == e) {
                started.push((e, frame, (r.wearer, r.kind)));
            }
        }
        let mut q = world.query::<(Entity, &AuraBand)>();
        for (e, b) in q.iter(world) {
            if b.target == w && !bands.contains(&e) {
                bands.push(e);
                assert_ne!(landed, Some(frame), "a band raised on the landing frame");
            }
        }
        if world.resource::<HeadlessMatchState>().match_complete {
            break;
        }
    }
    let landed = landed.unwrap_or_else(|| panic!("{item} never landed"));
    let w = wearer.unwrap();
    assert_eq!(
        started.len(),
        1,
        "the only one-shot the match plays: {started:?}"
    );
    assert_eq!(
        started.first().map(|s| (s.1, s.2)),
        Some((landed, (w, kind))),
        "{started:?}"
    );
}

/// A Mage uses its Talisman on a dying Warrior (its kill window).
#[test]
fn a_played_talisman_use_plays_its_one_shot() {
    played_landing(
        "Mage",
        "TalismanOfEphemeralPower",
        "Warrior",
        0.2,
        TrinketOneShotKind::Talisman,
    );
}

/// A Warrior's Dragonspine procs on its swings.
#[test]
fn a_played_dragonspine_proc_plays_its_one_shot() {
    played_landing(
        "Warrior",
        "DragonspineTrophy",
        "Mage",
        1.0,
        TrinketOneShotKind::Dragonspine,
    );
}
