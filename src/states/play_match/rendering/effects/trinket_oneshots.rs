//! The trinket one-shots (AS-433): Talisman of Ephemeral Power, Earthstrike,
//! Kiss of the Spider and the Dragonspine Trophy — graphical only.
//!
//! From the client data joined in
//! `docs/design/2026-10-29-trinket-effects-client-data.md` §3, §4, §6 and §8
//! (AS-338; its bench is `docs/design/benches/2026-10-29-trinket-effects-bench.html`):
//! every one is a one-shot on the moment its buff lands — an on-use fires, or
//! the Dragonspine procs — and none has a state, in the client or here. The
//! buff bar's icon carries the duration. Each is routed by its buff's NAME to
//! its one-shot in place of the aura band
//! ([`TrinketOneShotKind::for_aura`], through `AuraApplyRoute::for_instance`).
//! Darkmoon Card: Blue Dragon's buff draws nothing in the world: the user's
//! AS-338 ruling is "icon only" (`AuraApplyOwner::IconOnly`).
//!
//! Played as the signed-off Trinket Effects Bench draws them
//! ([`TRINKET_BENCH`], version id [`TRINKET_BENCH_VERSION`], the "Signed off"
//! preset, the Talisman, Earthstrike, Kiss of the Spider and Dragonspine
//! tabs). Sizes are client yards × `PWS_CLIENT_TO_RIG`; heights are the
//! bench's, above the floor of the wearer's DRAWN body.
//!
//! - **Talisman** (`amplifymagic_impact_base.m2`, 2.5 s): the arcane hand
//!   flash (kit 267, `magic_cast_hand.m2`); a red and a pink `aurarune_a`
//!   disc at the feet that slam down (scale 2.48 → 0.91 at 200 ms → 0.98);
//!   and ten red rune discs rising 0 → 5.06 client yd from 200 ms, each
//!   fading in and out on its own stagger, drawn only above the floor. The
//!   small runes and the motes are dropped.
//! - **Earthstrike** (`aspectwolf_impact_head.m2`, 0.67 s): the nature hand
//!   flash (kit 2810, `nature_cast_hand.m2`), and two `aspect_wolf` glyph
//!   quads over the head, dark and yellow-green, popping and dissolving.
//! - **Kiss of the Spider** (`sprint_cast_base.m2`, 1.0 s): two
//!   `shockwave_invertgrey` rings on the floor, the blue one contracting onto
//!   the feet and re-opening, the pale one flaring out and back between.
//! - **Dragonspine** (`blessingofstrength_base.m2`, 1.9 s): the `firering1a`
//!   ring at the feet, the `strength_128` glyph over the head, the rising
//!   starburst at the waist and the orange motes. The fire wall and the glow
//!   column are dropped (user ruling, 2026-10-29).
//!
//! **The legibility rule (AS-401's).** Every client layer is additive light,
//! and on the sand each measures under 3 ΔL*: the sand sits on the
//! tonemapper's shoulder. The kept "blend" layers are drawn ALPHA-BLENDED in
//! their own client colour at `level` × the colour (in linear light), with
//! alpha = texture × the client weight × `gain`; the starburst and the motes
//! stay additive. Each layer's gain and blend is the bench's Rust-constants
//! panel, transcribed ([`TALISMAN_FLOOR`] and the rest).
//!
//! **Departures from the bench**, each deliberate:
//!
//! 1. **The hands are the engine's.** Kit 267's `magic_cast_hand.m2` and kit
//!    2810's `nature_cast_hand.m2` are the models `heal_cast.rs` already
//!    draws as the Arcane and Nature launches (Moonfire's and the Druid's);
//!    they play here at their shipped values, as the Medallion plays the Holy
//!    launch (AS-432). The bench stands a soft glow in for each.
//! 2. **Textures are the bench's procedural stand-ins** for the client BLPs
//!    (`aurarune_a`, `aspect_wolf`, `shockwave_invertgrey`, `firering1a`,
//!    `strength_128`, the starburst's flares), transcribed. The wolf is drawn
//!    ears up: the bench's stand-in is defined in canvas coordinates (y down)
//!    and drawn on a y-up card, so it stands on its ears there.
//! 3. **Earthstrike's glyph is a spherical billboard**, as the client's quads
//!    are; the bench draws every card yawed to the camera. The Dragonspine's
//!    glyph and starburst keep the bench's yawed card.
//! 4. **Floor and column discs are cut into wedges** ([`TRINKET_DISC_WEDGES`]), each
//!    a mesh whose origin is on the disc, so the part in front of the body
//!    sorts in front of it and the part behind sorts behind: the bench's
//!    depth test against the body. A blended body writes no depth, and one
//!    disc mesh would sort whole by its centre (`aura_band.rs`'s arcs).
//! 5. **Cards and motes are held in front of the drawn body** (the shared
//!    hold, `body_hold.rs`), so a piece deeper than the body's centre is not
//!    painted over by it.
//! 6. **Two layers that share a place are nudged apart** ([`TRINKET_SORT_NUDGE`]):
//!    the bench draws the Talisman's red disc then its pink one, Kiss's blue
//!    ring then its pale one, and Earthstrike's dark glyph then its yellow
//!    one; an exact tie in the transparent sort would flicker. The later one
//!    stands [`TRINKET_SORT_NUDGE`] nearer, a homothety about the eye for a billboard
//!    (so it covers the same pixels), and that much higher for a disc.
//! 7. **Every piece rides the wearer**, motes included; the bench's
//!    particles are world-space, but its unit stands still. The motes are
//!    born on a fixed schedule ([`trinket_mote_birth`]) rather than per frame, so
//!    the effect is the same at any frame rate.
//!
//! **Lifecycle.** Spawned when the buff APPEARS in the wearer's
//! `ActiveAuras` (a per-wearer ledger, `aura_band.rs`'s idiom), so any
//! application site reaches it; a buff already up never re-fires. A one-shot
//! plays out on a wearer that dies under it, goes at once with one that is
//! gone, and is hidden while its wearer is a sheep. A `PlayMatchEntity`.
//!
//! Graphical-only: nothing here writes sim state, no `game_rng` is drawn (the
//! motes' scatter is the bench's own hash), and every system is registered
//! in `states/mod.rs` only. Headless never runs any of it.

use std::f32::consts::PI;

use bevy::pbr::NotShadowCaster;
use bevy::prelude::*;
use bevy::render::mesh::{Indices, PrimitiveTopology};
use bevy::render::render_asset::RenderAssetUsages;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use super::aura_band::AuraApplyLedger;
use super::body_hold::{held_in, BodyCapsule, BodyHold, HoldDisjoint, HoldView};
use super::druid_heals::{keyed, keyed_color, BODY_CENTRE_ABOVE_FLOOR};
use super::heal_cast::{flash_hands_of_kind, HealCastAssets};
use super::sand_legibility::linear_level;
use super::school_impact::IMPACT_HEAD_Y;
use super::shield::PWS_CLIENT_TO_RIG;
use crate::states::play_match::components::*;

/// The bench the one-shots were signed off on (AS-338).
pub const TRINKET_BENCH: &str = "https://claude.ai/artifact/1FRTwgEeJZWYK1iFcHPkY2";
/// Its signed-off version id.
pub const TRINKET_BENCH_VERSION: &str = "1793333359-b46c";

// ── The bench's Rust-constants panel, "Signed off" preset ───────────────────

/// How a layer composites: the client's additive light, or AS-401's
/// alpha-blended layer at `level` × its colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrinketBlend {
    Add,
    Blend { level: f32 },
}

/// One kept layer: its gain over the client weight, and how it composites.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrinketLayer {
    pub gain: f32,
    pub blend: TrinketBlend,
}

// Talisman of Ephemeral Power — Ephemeral Power 23271, visual 969:
// amplifymagic_impact_base.m2, 2.5 s. hands: on (the engine's Arcane launch
// at its shipped values, [`trinket_hands`]); small: off; motes: off; band: off.
pub const TALISMAN_FLOOR: TrinketLayer = TrinketLayer {
    gain: 0.5,
    blend: TrinketBlend::Blend { level: 0.6 },
};
pub const TALISMAN_COLUMN: TrinketLayer = TrinketLayer {
    gain: 0.5,
    blend: TrinketBlend::Blend { level: 0.6 },
};
// Earthstrike — Earthstrike 25891, visual 3160: aspectwolf_impact_head.m2,
// 0.67 s. hands: on (the engine's Nature launch at its shipped values,
// [`trinket_hands`]); band: off.
pub const EARTHSTRIKE_WOLF: TrinketLayer = TrinketLayer {
    gain: 1.0,
    blend: TrinketBlend::Blend { level: 0.6 },
};
// Kiss of the Spider — Kiss of the Spider 28866, visual 1508:
// sprint_cast_base.m2, 1.0 s. band: off.
pub const KISS_RING: TrinketLayer = TrinketLayer {
    gain: 0.75,
    blend: TrinketBlend::Blend { level: 0.6 },
};
pub const KISS_RING2: TrinketLayer = TrinketLayer {
    gain: 0.75,
    blend: TrinketBlend::Blend { level: 0.6 },
};
// Dragonspine Trophy — Haste 34775, visual 4345: blessingofstrength_base.m2,
// 1.9 s. wall: off; column: off; band: off.
pub const DRAGONSPINE_FLOOR: TrinketLayer = TrinketLayer {
    gain: 0.6,
    blend: TrinketBlend::Blend { level: 0.6 },
};
pub const DRAGONSPINE_GLYPH: TrinketLayer = TrinketLayer {
    gain: 0.8,
    blend: TrinketBlend::Blend { level: 0.6 },
};
pub const DRAGONSPINE_FLARE: TrinketLayer = TrinketLayer {
    gain: 1.0,
    blend: TrinketBlend::Add,
};
pub const DRAGONSPINE_MOTES: TrinketLayer = TrinketLayer {
    gain: 1.0,
    blend: TrinketBlend::Add,
};

// ── The rig's frame ──────────────────────────────────────────────────────────

/// Client model yards to our 2.5 yd capsule (the bench's `R`).
pub const TRINKET_R: f32 = PWS_CLIENT_TO_RIG;
/// A floor card's height above the floor (the bench's `FLOOR_Y`).
pub const TRINKET_FLOOR_Y: f32 = 0.03;
/// The foot of the body's capsule — the bench's `pos.y - BODY_HALF`, its
/// base attachment — 1.25 under the body's centre, so 0.25 under the floor.
pub const TRINKET_BASE: f32 = BODY_CENTRE_ABOVE_FLOOR - 1.25;
/// How much nearer the later of two layers sharing a place stands.
pub const TRINKET_SORT_NUDGE: f32 = 0.002;
/// The wedges a disc is cut into.
pub const TRINKET_DISC_WEDGES: u32 = 16;
/// Arc segments per wedge.
const WEDGE_SEGMENTS: u32 = 4;
/// The span a disc texture covers, over the disc's radius: the bench's disc
/// is `[-1, 1]²`, and the fire ring's tongues reach past 1.
pub const TRINKET_DISC_SPAN: f32 = 1.1;
/// Texture side, pixels (the bench's `TS`).
const TEXTURE_PX: u32 = 192;

// ── The pieces ───────────────────────────────────────────────────────────────

/// One drawn piece of a one-shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TrinketPieceId {
    /// The Talisman's floor rune: red (`pink: false`) then pink.
    TalismanFloor { pink: bool },
    /// Disc `k` (0..10) of the Talisman's rising column.
    TalismanColumn(u8),
    /// Earthstrike's glyph quads: 0 dark green, 1 yellow-green.
    EarthstrikeWolf(u8),
    /// Kiss of the Spider's rings: 0 the blue, 1 the pale.
    KissRing(u8),
    /// The Dragonspine's fire ring at the feet.
    DragonspineFire,
    /// The Dragonspine's strength glyph over the head.
    DragonspineGlyph,
    /// The Dragonspine's starburst cards: 0 orange, 1 blue, 2 pale yellow.
    DragonspineFlare(u8),
    /// The Dragonspine's motes, by birth.
    DragonspineMote(u8),
}

/// How a piece is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrinketPieceShape {
    /// Flat on the floor (or a level above it), cut into wedges.
    Disc,
    /// Upright and yawed to face the camera (a cylindrical billboard).
    Card,
    /// Facing the camera (a spherical billboard).
    Sprite,
}

/// A piece's texture: the bench's procedural stand-ins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrinketTexture {
    Rune,
    Shock,
    Fire,
    Wolf,
    Chevron,
    Star,
    Dot,
}

impl TrinketTexture {
    const ALL: [TrinketTexture; 7] = [
        TrinketTexture::Rune,
        TrinketTexture::Shock,
        TrinketTexture::Fire,
        TrinketTexture::Wolf,
        TrinketTexture::Chevron,
        TrinketTexture::Star,
        TrinketTexture::Dot,
    ];
}

/// The Talisman's ten column discs' radii, client yards.
pub const TALISMAN_COLUMN_RADII: [f32; 10] =
    [1.61, 1.76, 1.69, 1.39, 1.51, 1.74, 1.74, 1.51, 1.39, 1.25];
/// The Dragonspine's motes: 36.2 a second from 33 ms to 1100 ms.
pub const TRINKET_MOTE_RATE: f32 = 36.2;
pub const TRINKET_MOTE_WINDOW_MS: (f32, f32) = (33.0, 1100.0);
pub const TRINKET_MOTE_LIFE: f32 = 0.4;

/// When mote `j` is born, seconds after the proc: the bench's accumulator
/// first owes a whole one `1 / rate` into the window.
pub fn trinket_mote_birth(j: u8) -> Option<f32> {
    let ms = TRINKET_MOTE_WINDOW_MS.0 + (j as f32 + 1.0) * 1000.0 / TRINKET_MOTE_RATE;
    (ms < TRINKET_MOTE_WINDOW_MS.1).then_some(ms / 1000.0)
}

/// How many motes the window bears.
pub fn trinket_mote_count() -> u8 {
    (0..=u8::MAX)
        .take_while(|j| trinket_mote_birth(*j).is_some())
        .count() as u8
}

/// How long a one-shot plays, seconds.
pub fn trinket_secs(kind: TrinketOneShotKind) -> f32 {
    match kind {
        TrinketOneShotKind::Talisman => 2.5,
        TrinketOneShotKind::Earthstrike => 0.667,
        TrinketOneShotKind::KissOfTheSpider => 1.0,
        TrinketOneShotKind::Dragonspine => 1.9,
    }
}

/// The hands a one-shot flashes on its wearer, if any.
pub fn trinket_hands(kind: TrinketOneShotKind) -> Option<HealCastKind> {
    match kind {
        TrinketOneShotKind::Talisman => Some(HealCastKind::Arcane),
        TrinketOneShotKind::Earthstrike => Some(HealCastKind::Nature),
        TrinketOneShotKind::KissOfTheSpider | TrinketOneShotKind::Dragonspine => None,
    }
}

/// What a one-shot draws, for the lands-silently audit.
pub fn trinket_oneshot_visual(kind: TrinketOneShotKind) -> &'static str {
    match kind {
        TrinketOneShotKind::Talisman => {
            "arcane hands, a slamming rune disc and a rising rune column (trinket_oneshots.rs)"
        }
        TrinketOneShotKind::Earthstrike => {
            "nature hands and a wolf glyph over the head (trinket_oneshots.rs)"
        }
        TrinketOneShotKind::KissOfTheSpider => {
            "a blue floor ring that contracts and re-opens (trinket_oneshots.rs)"
        }
        TrinketOneShotKind::Dragonspine => {
            "a fire ring, a strength glyph, a starburst and motes (trinket_oneshots.rs)"
        }
    }
}

/// Every piece a one-shot draws.
pub fn trinket_pieces(kind: TrinketOneShotKind) -> Vec<TrinketPieceId> {
    use TrinketPieceId as P;
    match kind {
        TrinketOneShotKind::Talisman => {
            let mut v = vec![
                P::TalismanFloor { pink: false },
                P::TalismanFloor { pink: true },
            ];
            v.extend((0..TALISMAN_COLUMN_RADII.len() as u8).map(P::TalismanColumn));
            v
        }
        TrinketOneShotKind::Earthstrike => vec![P::EarthstrikeWolf(0), P::EarthstrikeWolf(1)],
        TrinketOneShotKind::KissOfTheSpider => vec![P::KissRing(0), P::KissRing(1)],
        TrinketOneShotKind::Dragonspine => {
            let mut v = vec![P::DragonspineFire, P::DragonspineGlyph];
            v.extend((0..3).map(P::DragonspineFlare));
            v.extend((0..trinket_mote_count()).map(P::DragonspineMote));
            v
        }
    }
}

impl TrinketPieceId {
    /// How the piece is drawn.
    pub fn shape(self) -> TrinketPieceShape {
        use TrinketPieceId as P;
        match self {
            P::TalismanFloor { .. }
            | P::TalismanColumn(_)
            | P::KissRing(_)
            | P::DragonspineFire => TrinketPieceShape::Disc,
            P::DragonspineGlyph | P::DragonspineFlare(_) => TrinketPieceShape::Card,
            P::EarthstrikeWolf(_) | P::DragonspineMote(_) => TrinketPieceShape::Sprite,
        }
    }

    /// Its texture.
    pub fn texture(self) -> TrinketTexture {
        use TrinketPieceId as P;
        match self {
            P::TalismanFloor { .. } | P::TalismanColumn(_) => TrinketTexture::Rune,
            P::EarthstrikeWolf(_) => TrinketTexture::Wolf,
            P::KissRing(_) => TrinketTexture::Shock,
            P::DragonspineFire => TrinketTexture::Fire,
            P::DragonspineGlyph => TrinketTexture::Chevron,
            P::DragonspineFlare(_) => TrinketTexture::Star,
            P::DragonspineMote(_) => TrinketTexture::Dot,
        }
    }

    /// Its layer: gain and composite.
    pub fn layer(self) -> TrinketLayer {
        use TrinketPieceId as P;
        match self {
            P::TalismanFloor { .. } => TALISMAN_FLOOR,
            P::TalismanColumn(_) => TALISMAN_COLUMN,
            P::EarthstrikeWolf(_) => EARTHSTRIKE_WOLF,
            P::KissRing(0) => KISS_RING,
            P::KissRing(_) => KISS_RING2,
            P::DragonspineFire => DRAGONSPINE_FLOOR,
            P::DragonspineGlyph => DRAGONSPINE_GLYPH,
            P::DragonspineFlare(_) => DRAGONSPINE_FLARE,
            P::DragonspineMote(_) => DRAGONSPINE_MOTES,
        }
    }

    /// How many [`TRINKET_SORT_NUDGE`]s nearer it stands than the layer it shares a
    /// place with.
    pub fn nudges(self) -> u8 {
        use TrinketPieceId as P;
        match self {
            P::TalismanFloor { pink: true } | P::EarthstrikeWolf(1) | P::KissRing(1) => 1,
            _ => 0,
        }
    }
}

/// One piece at a moment, before the hold.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrinketPieceFrame {
    /// Where it truly is: its centre's height above the drawn body's floor,
    /// and its horizontal offset from the body's axis.
    pub height: f32,
    pub offset: Vec2,
    /// A disc's radius, or a card's or sprite's half-width (its quad spans
    /// `±half` in both axes).
    pub half: f32,
    /// Its colour (sRGB) and its opacity before the texture: the client
    /// weight × the layer's gain.
    pub color: Color,
    pub alpha: f32,
}

const RED: [u8; 3] = [255, 0, 0];

fn srgb(c: [f32; 3]) -> Color {
    Color::srgb(c[0], c[1], c[2])
}

/// The bench's `hash` (a PCG step), for the motes' scatter.
pub fn trinket_hash(n: u32) -> f32 {
    let s = n.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let s = ((s >> ((s >> 28) + 4)) ^ s).wrapping_mul(277_803_737);
    ((s >> 22) ^ s) as f32 / 4_294_967_295.0
}

/// Mote `j`'s launch: where it is born about the axis (the bench's
/// `0.89 R √u` disc) and how fast it rises (`(1.11 + 0.97 u) R`).
pub fn trinket_mote_launch(j: u8) -> (Vec2, f32) {
    let j = j as u32;
    let angle = trinket_hash(j.wrapping_mul(3).wrapping_add(11)) * std::f32::consts::TAU;
    let radius = 0.89 * TRINKET_R * trinket_hash(j.wrapping_mul(3).wrapping_add(12)).sqrt();
    let rise = (1.11 + trinket_hash(j.wrapping_mul(3).wrapping_add(13)) * 0.97) * TRINKET_R;
    (Vec2::new(angle.cos(), angle.sin()) * radius, rise)
}

/// A piece `age` seconds into its one-shot, or `None` when it is not drawn
/// then. Pure: the probes and the placement read one definition.
pub fn trinket_piece_frame(piece: TrinketPieceId, age: f32) -> Option<TrinketPieceFrame> {
    use TrinketPieceId as P;
    let ms = age * 1000.0;
    let layer = piece.layer();
    let frame = |height: f32, half: f32, color: Color, weight: f32| {
        (weight > 0.0).then_some(TrinketPieceFrame {
            height,
            offset: Vec2::ZERO,
            half,
            color,
            alpha: (weight * layer.gain).clamp(0.0, 1.0),
        })
    };
    match piece {
        P::TalismanFloor { pink } => {
            if ms >= 2500.0 {
                return None;
            }
            let scale = keyed(&[(0.0, 2.48), (200.0, 0.91), (334.0, 0.98)], ms);
            let (color, weight) = if pink {
                (
                    [1.0, 0.41, 0.41],
                    keyed(&[(0.0, 0.0), (200.0, 0.0), (334.0, 1.0), (1600.0, 0.0)], ms),
                )
            } else {
                (
                    [1.0, 0.0, 0.0],
                    keyed(
                        &[
                            (0.0, 0.0),
                            (200.0, 0.0),
                            (334.0, 1.0),
                            (1100.0, 1.0),
                            (1600.0, 0.0),
                        ],
                        ms,
                    ),
                )
            };
            frame(
                TRINKET_FLOOR_Y,
                1.25 * TRINKET_R * scale,
                srgb(color),
                weight,
            )
        }
        P::TalismanColumn(k) => {
            if ms >= 2500.0 {
                return None;
            }
            let k = k as usize;
            let rise = keyed(&[(0.0, 0.0), (200.0, 0.0), (2500.0, 5.06)], ms);
            let start = 300.0 + 100.0 * k as f32;
            let peak = 0.45 - 0.044 * k as f32;
            let weight = keyed(
                &[
                    (0.0, 0.0),
                    (start, 0.0),
                    (start + 134.0, peak),
                    (start + 900.0, peak),
                    (start + 1400.0, 0.0),
                ],
                ms,
            );
            let h = (-((k + 1) as f32) * 0.22 + rise) * TRINKET_R;
            if h <= TALISMAN_COLUMN_CLEARANCE {
                return None;
            }
            let c = Color::srgb_u8(RED[0], RED[1], RED[2]);
            frame(
                TRINKET_FLOOR_Y + h,
                TALISMAN_COLUMN_RADII[k] * TRINKET_R * 0.98,
                c,
                weight,
            )
        }
        P::EarthstrikeWolf(q) => {
            if ms >= 667.0 {
                return None;
            }
            let head = BODY_CENTRE_ABOVE_FLOOR + IMPACT_HEAD_Y + 1.03 * TRINKET_R;
            let (half, color, weight) = if q == 0 {
                (
                    0.175 * keyed(&[(0.0, 1.0), (167.0, 3.56), (667.0, 0.58)], ms),
                    [0.33, 0.56, 0.03],
                    keyed(&[(0.0, 0.0), (167.0, 0.5), (667.0, 0.0)], ms),
                )
            } else {
                (
                    0.35 * keyed(&[(0.0, 1.0), (167.0, 1.78), (667.0, 2.74)], ms),
                    [0.78, 0.85, 0.0],
                    keyed(&[(0.0, 0.0), (167.0, 0.5), (500.0, 0.0), (667.0, 0.0)], ms),
                )
            };
            frame(head, half * TRINKET_R, srgb(color), weight)
        }
        P::KissRing(i) => {
            let (until, scale, alpha, color) = if i == 0 {
                (
                    1000.0,
                    keyed(&[(0.0, 2.5), (500.0, 0.0), (1000.0, 2.5)], ms),
                    keyed(&[(0.0, 1.0), (500.0, 0.0), (1000.0, 1.0)], ms),
                    [0.16, 0.40, 1.0],
                )
            } else {
                (
                    500.0,
                    keyed(&[(0.0, 0.0), (267.0, 2.5), (500.0, 0.0)], ms),
                    keyed(&[(0.0, 0.0), (267.0, 1.0), (500.0, 0.0)], ms),
                    [0.55, 0.67, 1.0],
                )
            };
            if ms >= until || scale <= KISS_RING_MIN_SCALE {
                return None;
            }
            frame(
                TRINKET_FLOOR_Y,
                1.39 * TRINKET_R * scale,
                srgb(color),
                alpha,
            )
        }
        P::DragonspineFire => {
            if ms >= 1900.0 {
                return None;
            }
            let weight = keyed(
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
            frame(
                TRINKET_FLOOR_Y,
                1.35 * TRINKET_R,
                srgb(DRAGONSPINE_ORANGE),
                weight,
            )
        }
        P::DragonspineGlyph => {
            if ms >= 1900.0 {
                return None;
            }
            let weight = keyed(
                &[
                    (0.0, 0.0),
                    (567.0, 0.6),
                    (1033.0, 1.0),
                    (1233.0, 1.0),
                    (1633.0, 0.0),
                ],
                ms,
            );
            frame(
                TRINKET_BASE + 3.78 * TRINKET_R,
                0.5 * TRINKET_R,
                srgb([0.99, 0.44, 0.0]),
                weight,
            )
        }
        P::DragonspineFlare(i) => {
            if ms >= 1467.0 {
                return None;
            }
            let scale = keyed(&[(0.0, 1.0), (667.0, 5.9), (1467.0, 1.48)], ms);
            let rise = keyed(&[(0.0, 0.0), (1533.0, 2.56)], ms);
            let alpha = keyed(&[(0.0, 1.0), (1467.0, 0.0)], ms);
            let (color, size) = match i {
                0 => ([1.0, 0.28, 0.0], 0.25),
                1 => ([0.25, 0.85, 1.0], 0.08),
                _ => ([0.98, 1.0, 0.66], 0.18),
            };
            frame(
                TRINKET_BASE + (0.53 + rise) * TRINKET_R,
                size * scale * TRINKET_R,
                srgb(color),
                alpha,
            )
        }
        P::DragonspineMote(j) => {
            let page = age - trinket_mote_birth(j)?;
            if !(0.0..TRINKET_MOTE_LIFE).contains(&page) || ms >= 1900.0 {
                return None;
            }
            let u = page / TRINKET_MOTE_LIFE;
            let (offset, rise) = trinket_mote_launch(j);
            let radius = keyed(&[(0.0, 0.12), (0.5, 0.2), (1.0, 0.08)], u) * TRINKET_R;
            let color = keyed_color(
                &[
                    (0.0, [252, 91, 3]),
                    (0.5, [255, 255, 255]),
                    (1.0, [255, 255, 255]),
                ],
                u,
            );
            let alpha = keyed(&[(0.0, 0.0), (0.5, 0.76), (1.0, 0.0)], u);
            // The bench's dot is a gaussian of its radius drawn out to twice
            // it: the quad's half-width is two radii.
            frame(
                TRINKET_BASE + 0.23 * TRINKET_R + rise * page,
                2.0 * radius,
                color,
                alpha,
            )
            .map(|f| TrinketPieceFrame { offset, ..f })
        }
    }
}

/// The Dragonspine's orange (the bench's `ORANGE`).
pub const DRAGONSPINE_ORANGE: [f32; 3] = [1.0, 0.30, 0.02];
/// A Talisman column disc is drawn only once it stands this far above the
/// floor (the bench's `h <= 0.05`).
pub const TALISMAN_COLUMN_CLEARANCE: f32 = 0.05;
/// A Kiss ring is not drawn below this scale (the bench's `sc > 0.01`).
pub const KISS_RING_MIN_SCALE: f32 = 0.01;

/// The colour a piece's material is drawn in at `frame`: alpha-blended at its
/// level × its colour in linear light, or its colour added.
pub fn trinket_piece_color(layer: TrinketLayer, frame: Option<TrinketPieceFrame>) -> Color {
    let (color, alpha) = frame
        .map(|f| (f.color, f.alpha))
        .unwrap_or((Color::WHITE, 0.0));
    match layer.blend {
        TrinketBlend::Blend { level } => linear_level(color, level, alpha),
        TrinketBlend::Add => color.with_alpha(alpha),
    }
}

// ── Textures ─────────────────────────────────────────────────────────────────

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let u = ((x - a) / (b - a)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

fn ring(r: f32, r0: f32, w: f32) -> f32 {
    (-((r - r0) / w).powi(2)).exp()
}

/// A texture's alpha at `(x, y)` (y up, the unit square), the bench's
/// `TEX` stand-ins.
pub fn trinket_texture_alpha(texture: TrinketTexture, x: f32, y: f32) -> f32 {
    let r = x.hypot(y);
    let th = y.atan2(x);
    let a = match texture {
        TrinketTexture::Rune => {
            let ticks = if r > 0.64 && r < 0.8 && (th * 14.0).sin() > 0.35 {
                0.75 * (PI * (r - 0.64) / 0.16).sin()
            } else {
                0.0
            };
            (0.9 * ring(r, 0.86, 0.045))
                .max(0.7 * ring(r, 0.6, 0.03))
                .max(ticks)
                .max(0.35 * ring(r, 0.2, 0.05))
        }
        TrinketTexture::Shock => {
            if r > 1.0 {
                0.0
            } else {
                (0.15 * smoothstep(0.2, 0.75, r)).max(ring(r, 0.86, 0.11))
            }
        }
        TrinketTexture::Fire => {
            ring(r, 0.85 + 0.06 * (th * 9.0).sin(), 0.07) * (0.7 + 0.3 * (th * 23.0).sin())
        }
        TrinketTexture::Wolf => {
            // The bench's stand-in, ears up (it is written y-down).
            let y = -y;
            let head = 1.0 - smoothstep(0.42, 0.5, x.hypot(y + 0.05));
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
                * (0.65 + 0.35 * smoothstep(0.5, 0.0, x.hypot(y)))
        }
        TrinketTexture::Chevron => {
            let v = y + x.abs() * 0.9;
            if r < 0.95 && ((v > -0.55 && v < -0.2) || (v > 0.05 && v < 0.4)) {
                0.9
            } else {
                0.0
            }
        }
        TrinketTexture::Star => (-r * 6.0)
            .exp()
            .max((2.0 * th).cos().abs().powi(40) * (-r * 2.5).exp() * 0.9),
        // A gaussian of radius one half the quad, out to its edge.
        TrinketTexture::Dot => (-(2.0 * r).powi(2)).exp(),
    };
    a.clamp(0.0, 1.0)
}

/// The texture over `[-span, span]²`, white texels with the shape in alpha.
/// Row 0 is the top (`v = 0`), so `y` runs up the image.
pub fn trinket_texture_image(texture: TrinketTexture, span: f32) -> Image {
    let n = TEXTURE_PX;
    let mut data = vec![0u8; (n * n * 4) as usize];
    for row in 0..n {
        for col in 0..n {
            let x = ((col as f32 + 0.5) / n as f32 * 2.0 - 1.0) * span;
            let y = -((row as f32 + 0.5) / n as f32 * 2.0 - 1.0) * span;
            let i = ((row * n + col) * 4) as usize;
            data[i..i + 3].fill(255);
            data[i + 3] = (trinket_texture_alpha(texture, x, y) * 255.0).round() as u8;
        }
    }
    Image::new(
        Extent3d {
            width: n,
            height: n,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    )
}

/// The span a piece's texture covers over its quad's half-width.
pub fn trinket_texture_span(shape: TrinketPieceShape) -> f32 {
    match shape {
        TrinketPieceShape::Disc => TRINKET_DISC_SPAN,
        TrinketPieceShape::Card | TrinketPieceShape::Sprite => 1.0,
    }
}

// ── Meshes ───────────────────────────────────────────────────────────────────

/// Where wedge `i` of a unit disc stands: the centroid of its sector, on the
/// disc. Its mesh is built about this point.
pub fn trinket_wedge_origin(i: u32) -> Vec3 {
    let span = std::f32::consts::TAU / TRINKET_DISC_WEDGES as f32;
    let mid = (i as f32 + 0.5) * span;
    // A sector's centroid: 2 r sin(a) / (3 a) from the centre, a its half-angle.
    let half = span * 0.5;
    let d = 2.0 * TRINKET_DISC_SPAN * half.sin() / (3.0 * half);
    Vec3::new(mid.cos() * d, 0.0, mid.sin() * d)
}

/// Wedge `i` of a flat disc of radius [`TRINKET_DISC_SPAN`] facing up, built
/// about [`trinket_wedge_origin`], its UVs the disc's own (so the texture is whole
/// across the wedges).
fn build_wedge(i: u32) -> Mesh {
    let span = std::f32::consts::TAU / TRINKET_DISC_WEDGES as f32;
    let origin = trinket_wedge_origin(i);
    let uv = |p: Vec3| {
        [
            (p.x / TRINKET_DISC_SPAN + 1.0) * 0.5,
            (1.0 - p.z / TRINKET_DISC_SPAN) * 0.5,
        ]
    };
    let mut points = vec![Vec3::ZERO];
    for s in 0..=WEDGE_SEGMENTS {
        let a = (i as f32 + s as f32 / WEDGE_SEGMENTS as f32) * span;
        points.push(Vec3::new(a.cos(), 0.0, a.sin()) * TRINKET_DISC_SPAN);
    }
    let positions: Vec<[f32; 3]> = points.iter().map(|p| (*p - origin).to_array()).collect();
    let uvs: Vec<[f32; 2]> = points.iter().map(|p| uv(*p)).collect();
    let normals = vec![[0.0, 1.0, 0.0]; points.len()];
    let mut indices = Vec::new();
    for s in 0..WEDGE_SEGMENTS {
        indices.extend_from_slice(&[0, s + 2, s + 1]);
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

/// The meshes and textures every one-shot shares, built once.
pub struct TrinketAssets {
    /// A 2 × 2 quad facing +Z: a card or sprite scaled by its half-width.
    quad: Handle<Mesh>,
    wedges: Vec<Handle<Mesh>>,
    textures: Vec<(TrinketTexture, Handle<Image>)>,
}

impl TrinketAssets {
    fn build(meshes: &mut Assets<Mesh>, images: &mut Assets<Image>) -> Self {
        Self {
            quad: meshes.add(Rectangle::new(2.0, 2.0)),
            wedges: (0..TRINKET_DISC_WEDGES)
                .map(|i| meshes.add(build_wedge(i)))
                .collect(),
            textures: TrinketTexture::ALL
                .into_iter()
                .map(|t| {
                    let span = match t {
                        TrinketTexture::Rune | TrinketTexture::Shock | TrinketTexture::Fire => {
                            TRINKET_DISC_SPAN
                        }
                        _ => 1.0,
                    };
                    (t, images.add(trinket_texture_image(t, span)))
                })
                .collect(),
        }
    }

    fn texture(&self, t: TrinketTexture) -> Handle<Image> {
        self.textures
            .iter()
            .find(|(k, _)| *k == t)
            .map(|(_, h)| h.clone())
            .expect("every texture is built")
    }
}

// ── Components ───────────────────────────────────────────────────────────────

/// One one-shot on its wearer, parent of its pieces.
#[derive(Component, Debug)]
pub struct TrinketOneShot {
    pub wearer: Entity,
    pub kind: TrinketOneShotKind,
    pub age: f32,
}

/// One piece of a [`TrinketOneShot`]. A disc's material is on its wedges.
#[derive(Component, Debug)]
pub struct TrinketPiece {
    pub id: TrinketPieceId,
    pub material: Handle<StandardMaterial>,
}

/// One wedge of a disc piece.
#[derive(Component, Debug)]
pub struct TrinketWedge;

fn hidden(sheep: bool) -> Visibility {
    if sheep {
        Visibility::Hidden
    } else {
        Visibility::Inherited
    }
}

// ── Systems ──────────────────────────────────────────────────────────────────

/// Update (graphical-only): diff every combatant's `ActiveAuras` against the
/// ledger and play the one-shot of every trinket buff that has newly landed
/// on a living wearer — its pieces, and its hands. Dead wearers are still
/// observed, so the ledger stays true.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_trinket_oneshots(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut assets: Local<Option<TrinketAssets>>,
    mut hand_assets: Local<Option<HealCastAssets>>,
    mut ledger: Local<AuraApplyLedger>,
    wearers: Query<(
        Entity,
        &Combatant,
        Option<&ActiveAuras>,
        Has<PolymorphedVisual>,
    )>,
    casters: Query<&Children>,
    bodies: Query<(), With<VisualBody>>,
) {
    for (wearer, combatant, auras, sheep) in wearers.iter() {
        let current: &[Aura] = auras.map(|a| a.auras.as_slice()).unwrap_or(&[]);
        let fresh: Vec<TrinketOneShotKind> = ledger
            .observe(wearer, current)
            .into_iter()
            .filter_map(|a| TrinketOneShotKind::for_aura(a.effect_type, &a.ability_name))
            .collect();
        if !combatant.is_alive() {
            continue;
        }
        for kind in fresh {
            if let Some(hands) = trinket_hands(kind) {
                flash_hands_of_kind(
                    &mut commands,
                    &mut meshes,
                    &mut materials,
                    &mut images,
                    &mut hand_assets,
                    &casters,
                    &bodies,
                    wearer,
                    hands,
                );
            }
            let assets =
                assets.get_or_insert_with(|| TrinketAssets::build(&mut meshes, &mut images));
            spawn_rig(&mut commands, &mut materials, assets, wearer, kind, sheep);
        }
    }
    ledger.retain(|entity| wearers.contains(entity));
}

fn spawn_rig(
    commands: &mut Commands,
    materials: &mut Assets<StandardMaterial>,
    assets: &TrinketAssets,
    wearer: Entity,
    kind: TrinketOneShotKind,
    sheep: bool,
) {
    let rig = commands
        .spawn((
            TrinketOneShot {
                wearer,
                kind,
                age: 0.0,
            },
            Transform::default(),
            hidden(sheep),
            PlayMatchEntity,
        ))
        .id();
    for id in trinket_pieces(kind) {
        let layer = id.layer();
        let material = materials.add(StandardMaterial {
            base_color: trinket_piece_color(layer, None),
            base_color_texture: Some(assets.texture(id.texture())),
            // Unlit: the bench composites colour × texture × alpha and
            // nothing else.
            unlit: true,
            alpha_mode: match layer.blend {
                TrinketBlend::Add => AlphaMode::Add,
                TrinketBlend::Blend { .. } => AlphaMode::Blend,
            },
            cull_mode: None,
            double_sided: true,
            ..default()
        });
        let piece = match id.shape() {
            TrinketPieceShape::Disc => {
                let wedges: Vec<Entity> = assets
                    .wedges
                    .iter()
                    .enumerate()
                    .map(|(i, mesh)| {
                        commands
                            .spawn((
                                TrinketWedge,
                                Mesh3d(mesh.clone()),
                                MeshMaterial3d(material.clone()),
                                Transform::from_translation(trinket_wedge_origin(i as u32)),
                                NotShadowCaster,
                            ))
                            .id()
                    })
                    .collect();
                commands
                    .spawn((
                        TrinketPiece {
                            id,
                            material: material.clone(),
                        },
                        Transform::from_scale(Vec3::splat(1e-4)),
                        Visibility::default(),
                    ))
                    .add_children(&wedges)
                    .id()
            }
            TrinketPieceShape::Card | TrinketPieceShape::Sprite => commands
                .spawn((
                    TrinketPiece {
                        id,
                        material: material.clone(),
                    },
                    Mesh3d(assets.quad.clone()),
                    MeshMaterial3d(material),
                    Transform::from_scale(Vec3::splat(1e-4)),
                    NotShadowCaster,
                ))
                .id(),
        };
        commands.entity(rig).add_child(piece);
    }
}

/// Update (graphical-only): age each one-shot, hide it while its wearer is a
/// sheep, and retire it after its seconds, or at once when its wearer is
/// gone. A wearer that has died keeps its one-shot to the end.
pub fn update_trinket_oneshots(
    mut commands: Commands,
    time: Res<Time>,
    mut rigs: Query<(Entity, &mut TrinketOneShot, &mut Visibility)>,
    wearers: Query<Has<PolymorphedVisual>, With<Combatant>>,
) {
    let dt = time.delta_secs();
    for (entity, mut rig, mut visibility) in rigs.iter_mut() {
        let Ok(sheep) = wearers.get(rig.wearer) else {
            commands.entity(entity).despawn();
            continue;
        };
        rig.age += dt;
        if rig.age >= trinket_secs(rig.kind) {
            commands.entity(entity).despawn();
            continue;
        }
        visibility.set_if_neq(hidden(sheep));
    }
}

/// Where a piece is drawn and how it faces, from its `frame` on a body whose
/// floor-level axis point is `axis` (a point `h` above the floor is
/// `axis + h Y`), for `view`: `(translation, rotation, scale)` in the world.
pub fn trinket_piece_pose(
    id: TrinketPieceId,
    frame: TrinketPieceFrame,
    floor_axis: Vec3,
    capsule: BodyCapsule,
    view: Option<HoldView>,
) -> (Vec3, Quat, Vec3) {
    let at = floor_axis + Vec3::new(frame.offset.x, frame.height, frame.offset.y);
    let nudge = id.nudges() as f32 * TRINKET_SORT_NUDGE;
    match id.shape() {
        TrinketPieceShape::Disc => (
            at + Vec3::Y * nudge,
            Quat::IDENTITY,
            Vec3::splat(frame.half.max(1e-4)),
        ),
        TrinketPieceShape::Card | TrinketPieceShape::Sprite => {
            let (held, k) = held_in(view, at, capsule);
            let (drawn, k) = match view {
                Some(v) if nudge > 0.0 => {
                    let d = (held - v.eye).length();
                    let f = ((d - nudge) / d).max(0.0);
                    (v.eye + (held - v.eye) * f, k * f)
                }
                _ => (held, k),
            };
            let rotation = match (id.shape(), view) {
                (TrinketPieceShape::Sprite, Some(v)) => v.rotation,
                (TrinketPieceShape::Card, Some(v)) => {
                    let to = v.eye - at;
                    Quat::from_rotation_y(to.x.atan2(to.z))
                }
                _ => Quat::IDENTITY,
            };
            let half = (frame.half * k).max(1e-4);
            (drawn, rotation, Vec3::new(half, half, 1.0))
        }
    }
}

/// PostUpdate (graphical-only), after every writer of a body's transform and
/// before propagation: stand each one-shot on its wearer's RENDERED body, and
/// place, face, size and colour each piece along its life — the cards and
/// motes held in front of that body for the camera. The rig is unrotated, so
/// a piece's local pose is its world pose less the rig's translation.
#[allow(clippy::type_complexity)]
pub fn place_trinket_oneshots(
    hold: BodyHold,
    mut rigs: Query<
        (&TrinketOneShot, &mut Transform, &Children),
        (Without<TrinketPiece>, HoldDisjoint),
    >,
    mut pieces: Query<(&TrinketPiece, &mut Transform), (Without<TrinketOneShot>, HoldDisjoint)>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let view = hold.view();
    for (rig, mut rig_transform, children) in rigs.iter_mut() {
        let Some(body) = hold.body(rig.wearer) else {
            continue;
        };
        let floor_axis = body.point(0.0);
        rig_transform.translation = floor_axis;
        let capsule = body.capsule();
        for child in children.iter() {
            let Ok((piece, mut transform)) = pieces.get_mut(child) else {
                continue;
            };
            let frame = trinket_piece_frame(piece.id, rig.age);
            match frame {
                Some(f) => {
                    let (at, rotation, scale) =
                        trinket_piece_pose(piece.id, f, floor_axis, capsule, view);
                    transform.translation = at - floor_axis;
                    transform.rotation = rotation;
                    transform.scale = scale;
                }
                None => transform.scale = Vec3::splat(1e-4),
            }
            let color = trinket_piece_color(piece.id.layer(), frame);
            // Only touch the asset when the look moved: `get_mut` marks it
            // changed and re-uploads it.
            if materials
                .get(&piece.material)
                .is_some_and(|m| m.base_color != color)
            {
                if let Some(m) = materials.get_mut(&piece.material) {
                    m.base_color = color;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_motes_are_born_inside_their_window() {
        assert_eq!(trinket_mote_count(), 38);
        let last = trinket_mote_birth(trinket_mote_count() - 1).unwrap();
        assert!(last * 1000.0 < TRINKET_MOTE_WINDOW_MS.1);
        assert!(trinket_mote_birth(trinket_mote_count()).is_none());
        assert!((trinket_mote_birth(0).unwrap() - (0.033 + 1.0 / 36.2)).abs() < 1e-6);
    }

    #[test]
    fn the_wedges_tile_the_disc_about_their_origins() {
        // Each wedge's origin sits on the disc, round the centre.
        for i in 0..TRINKET_DISC_WEDGES {
            let o = trinket_wedge_origin(i);
            assert!(o.y == 0.0 && o.length() > 0.5 && o.length() < TRINKET_DISC_SPAN);
        }
    }
}
