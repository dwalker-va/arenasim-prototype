//! `innerfocus_impact_chest.m2` — the one implementation of the model two
//! abilities draw at the chest: Priest Inner Focus's converging flash (AS-352)
//! and Paladin Divine Favor's burst (AS-374). Unified by AS-506.
//!
//! **The model** (kit 3772, shared by the two spells and no other; joined in
//! `docs/design/2026-10-17-priest-talent-client-data.md` §1 and
//! `docs/design/2026-10-18-paladin-talent-client-data.md` §1): a 400 ms
//! one-shot at the chest attachment, no mesh, every layer additive.
//!
//! - **Four bones** start at (±0.74, ±0.74) yd in the upright plane and cross
//!   the chest to (∓0.37, ∓0.37) at 400 ms. Each trails a ribbon
//!   (`gradient128`, 0.17 yd, `(0, 121, 198)`) and carries a `flare` emitter
//!   (70/s, 0.8 s, 0.56 yd/s, deep blue -> cyan -> lavender).
//! - **P1**, from the centre: `gradient64flipa`, 60/s, 3.3 yd/s, violet ->
//!   red -> sky blue.
//! - **P0**, from the centre: a `flare` burst, 100/s for 60 ms, 2.2 yd/s,
//!   blue -> yellow -> red.
//!
//! **Two signed-off looks.** Each ability's bench drew the model its own way,
//! and both were signed off; no ruling picks one. So the model is played
//! here once, and what each bench draws is an [`ImpactLook`] — one field per
//! client layer — that the ability's landing names:
//!
//! - [`INNER_FOCUS_LOOK`]: the AS-335 Priest Talent Visuals Bench
//!   (https://claude.ai/artifact/PaMJeCzqUTVThWXZcNsyoc, version
//!   1792207490-53c9, the "Inner Focus" tab; committed as
//!   `docs/design/benches/2026-10-17-priest-talent-bench.html`). The bones
//!   and their ribbons are four comets that ride the chest; P1 is a pop of
//!   stars riding the chest too (`follow: true`); no P0.
//! - [`DIVINE_FAVOR_LOOK`]: the AS-337 Paladin Talent Visuals Bench
//!   (https://claude.ai/artifact/31rnhhKpACF51iUsqK5g7k, version
//!   1792379243-e3d6, the "Divine Favor" tab; committed as
//!   `docs/design/benches/2026-10-18-paladin-talent-bench.html`). No comets
//!   or ribbons; the bones' flare emitters are world-space points born in a
//!   box round the chest; P1 is world-space streaks; P0 is drawn.
//!
//! Where the two disagree, layer by layer (each is the open question of which
//! look the model should have, for the milestone review):
//!
//! | client layer | Inner Focus (Priest bench) | Divine Favor (Paladin bench) |
//! |---|---|---|
//! | bones + ribbons | 4 comets: a 0.66 -> 0.26 yd star head and five 0.17 yd trail glows, blended, riding the chest | not drawn |
//! | bone flares | drawn as the comet heads | `points`: 280/s, 0-400 ms, in a 0.72 yd box, world-space |
//! | P1 | `pop`: 0 -> 60/s over 200 ms then held to 400 ms, 0.6 s, 2.6 yd/s, stars, radius 0.02 -> 0.12 -> 0.03, mid colour (255, 60, 60), alpha 1 -> 0, riding | `streak`: 60/s, 0-400 ms, 0.8 s, 3.33 yd/s, streaks, radius 0.15 -> 0.08, mid colour (255, 0, 0), alpha 0 -> 1 -> 0, world-space |
//! | P0 | not drawn | `flare`: 100/s at 40-100 ms of the landing, world-space |
//!
//! **How each look's layers play.** A layer that rides the chest is a piece
//! ([`FlashPiece`]) of the rig, posed on the impact's own clock by a pure
//! function ([`flash_piece_pose`]), so it is the same at any frame rate. A
//! world-space layer is a [`OneShotLayer`] emitted by the one-shots' own
//! emitter ([`emit_oneshot_layers`]): client particles born at the bearer's
//! drawn chest and left behind as it moves, which fly on after it is gone.
//!
//! **On the drawn body, in front of it.** The rig stands at the bearer's
//! RENDERED chest (the walk bob, the swing step, the Cyclone lift), and the
//! comets' plane turns with the drawn body's facing (a Cyclone's spin, the
//! swing's turn), leaving out its lean and a pet's lay-down tilt. The body is
//! an `AlphaMode::Blend` capsule that writes no depth, and the transparent
//! pass sorts by translation, so every piece is drawn on its own view ray,
//! slid in front of the drawn body's nearest point and scaled by the same
//! ratio (the shared hold, `body_hold.rs`), and every particle is held the
//! same way by `hold_body_particles`.
//!
//! **Lifecycle.** The impact rides the sim's `AuraLanding` marker
//! (`apply_pending_auras`, on the buff's application), which also flashes the
//! arcane hands (`flash_instant_hands`): the AI applies both buffs inline,
//! with no cast state to flash from. A polymorphed bearer's riding pieces are
//! hidden with its body, their clock running on; its world-space particles
//! have left the body and fly on. An impact plays out over a bearer that dies
//! under it, and its pieces go at once with one that is gone. Everything is a
//! `PlayMatchEntity`.
//!
//! **Departures from the benches**, each deliberate: the hold above, which
//! the 2D canvas does not need; the comets' plane turns with the bearer (the
//! Priest bench has no facing: its comets fly in its world x-y plane, 0.3 yd
//! toward +z) as the client's chest attachment does; riding pieces ride the
//! chest in height too (the bench's `follow` moves them in x and z only); the
//! stars' white core is tinted (the shared star sprite is white throughout).
//!
//! **At the match camera** (60 yd, pitch 38.7°, FOV 45°, about 22 px a yard at
//! 1080p): a comet's head is about 15 px across at its start and 6 px as the
//! four cross.
//!
//! Graphical-only: nothing here writes sim state, no `game_rng` is drawn (the
//! scatter is the benches' own hash and the one-shots' seed), and every
//! system is registered in `states/mod.rs` only. Headless never runs any of
//! it.

use std::f32::consts::TAU;

use bevy::pbr::NotShadowCaster;
use bevy::prelude::*;

use super::body_hold::{BodyHold, HoldDisjoint, RenderedBody};
use super::druid_heals::keyed;
use super::heal_cast::{flash_instant_hands, HealCastAssets};
use super::hunter_shots::{ClientEmitter, EmitterAssets, EmitterSprite};
use super::inner_focus::{
    focus_track_rgb, hidden, piece_material, scatter, sphere_dir, track_births, write_piece,
    FocusPose, FocusSprite, InnerFocusAssets, INNER_FOCUS_COMETS, INNER_FOCUS_OPACITY_MUL,
    INNER_FOCUS_SIZE_MUL, INNER_FOCUS_SPARK_POP,
};
use super::paladin_oneshots::{
    at_knobs, emit_oneshot_layers, emitter, mid_of, stature, OneShotEmission, OneShotKnobs,
    OneShotLaunch, OneShotLayer, CLIENT_KNOBS, ONESHOT_CHEST,
};
use crate::states::play_match::components::*;

// ── Divine Favor's bench constants (signed off at version 1792379243-e3d6) ──
// (Inner Focus's are in `inner_focus.rs`, with its palms'.)

// Divine Favor (visual 7424): kit 425 magic_cast_hand.m2 @Hands on cast; kit
// 3772 innerfocus_impact_chest.m2 @Chest on the Paladin.
pub const DIVINE_FAVOR_CAST_HANDS: bool = true;
pub const DIVINE_FAVOR_FLARE: bool = true;
pub const DIVINE_FAVOR_STREAKS: bool = true;
pub const DIVINE_FAVOR_POINTS: bool = true;
pub const DIVINE_FAVOR_KNOBS: OneShotKnobs = CLIENT_KNOBS;

// ── The model ────────────────────────────────────────────────────────────────

/// The chest attachment (34), yards above the feet: both benches' `ANCH.chest`.
pub const FOCUS_CHEST: f32 = ONESHOT_CHEST;
/// The model's sequence: every emitter has stopped by 400 ms.
pub const IMPACT_SEQUENCE_SECS: f32 = 0.4;

// ── The comets: the bones and their ribbons, as the Priest bench draws them ──

/// The comets' plane stands this far in front of the bearer (`vp[2] + 0.3`).
pub const COMET_FORWARD: f32 = 0.3;
/// Each comet starts at (±START, ±START) and ends at (∓END, ∓END) yd in the
/// plane: `lerp(0.74 s, -0.37 s, u)`.
pub const COMET_START: f32 = 0.74;
pub const COMET_END: f32 = 0.37;
/// The four corners a comet starts from, `(sx, sy)`, in the bench's order.
pub const COMET_CORNERS: [(f32, f32); 4] = [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)];
/// The flight, then the fade after it: drawn while under 900 ms.
pub const COMET_FLIGHT_SECS: f32 = 0.4;
pub const COMET_FADE_SECS: f32 = 0.5;
/// A head's full width at the start (`0.33 × 2`), and the share it loses by
/// the end of the flight (`1 − 0.6 u`).
pub const COMET_HEAD_WIDTH: f32 = 0.66;
pub const COMET_HEAD_SHRINK: f32 = 0.6;
pub const COMET_HEAD_RGB: [u8; 3] = [44, 155, 225];
/// The trail: five glows, glow `k` at `u − 0.06 k` of the flight, its alpha
/// `1 − k / 6` of the head's.
pub const COMET_TRAIL_DOTS: u8 = 5;
pub const COMET_TRAIL_STEP: f32 = 0.06;
pub const COMET_TRAIL_WIDTH: f32 = 0.17;
pub const COMET_TRAIL_RGB: [u8; 3] = [0, 121, 198];

// ── P1 riding the chest: the Priest bench's `pop` ────────────────────────────

/// The pop's rate, per second, keyed in seconds from the cast (the bench's
/// `rate:[[0,0],[200,60],[400,60],[401,0]]`).
pub const POP_RATE: [(f32, f32); 4] = [(0.0, 0.0), (0.2, 60.0), (0.4, 60.0), (0.401, 0.0)];
/// Stars it bears: the floor of the track's integral, 18.03.
pub const POP_STARS: u8 = 18;
pub const POP_SPEED: f32 = 2.6;
pub const POP_LIFE: f32 = 0.6;
pub const POP_RGB: [(f32, [u8; 3]); 3] = [
    (0.0, [88, 0, 248]),
    (0.5, [255, 60, 60]),
    (1.0, [98, 181, 239]),
];
pub const POP_ALPHA: [(f32, f32); 2] = [(0.0, 1.0), (1.0, 0.0)];
/// The bench's `scale`: the star's RADIUS, yards.
pub const POP_RADIUS: [(f32, f32); 3] = [(0.0, 0.02), (0.5, 0.12), (1.0, 0.03)];

// ── The world-space layers: the Paladin bench's emitters ─────────────────────

/// P0's 60 ms window (`flare` 100/s from 40 to 100 ms, ramped over a
/// millisecond at each end as the bench keys it): about six flares.
const DIVINE_FAVOR_FLARE_TRACK: &[(f32, f32)] = &[
    (0.0, 0.0),
    (0.040, 0.0),
    (0.041, 100.0),
    (0.100, 100.0),
    (0.101, 0.0),
];

/// P0, `flare`: blue -> yellow -> red stars bursting out at 2.2 yd/s.
const DIVINE_FAVOR_FLARE_LAYER: OneShotLayer = at_knobs(
    OneShotLayer {
        on: DIVINE_FAVOR_FLARE,
        emitter: emitter(
            "innerfocus_impact_chest/flare",
            EmitterSprite::Flare,
            0.0,
            ClientEmitter::tracked(DIVINE_FAVOR_FLARE_TRACK),
            Some(DIVINE_FAVOR_FLARE_TRACK),
            1.0,
            2.22,
            Some((0.28, 0.28)),
            [[64, 121, 251], [255, 255, 0], [220, 0, 0]],
            [1.0, 1.0, 0.0],
            [0.25, mid_of(0.25, 0.12, 0.5), 0.12],
            0.5,
        ),
        height: FOCUS_CHEST,
        launch: OneShotLaunch::Sphere,
        drag: 0.0,
    },
    DIVINE_FAVOR_KNOBS,
);

/// P1, `gradient64flipa`: violet -> red -> sky streaks at 3.3 yd/s.
const DIVINE_FAVOR_STREAK_LAYER: OneShotLayer = at_knobs(
    OneShotLayer {
        on: DIVINE_FAVOR_STREAKS,
        emitter: emitter(
            "innerfocus_impact_chest/violet streaks",
            EmitterSprite::Streak,
            60.0,
            Some((0.0, IMPACT_SEQUENCE_SECS)),
            None,
            0.8,
            3.33,
            None,
            [[88, 0, 248], [255, 0, 0], [98, 181, 239]],
            [0.0, 1.0, 0.0],
            [0.15, mid_of(0.15, 0.08, 0.5), 0.08],
            0.5,
        ),
        height: FOCUS_CHEST,
        launch: OneShotLaunch::Sphere,
        drag: 0.0,
    },
    DIVINE_FAVOR_KNOBS,
);

/// The bones' four `flare` emitters, 70/s each, on a 0.36 yd box: deep blue
/// -> cyan -> lavender.
const DIVINE_FAVOR_POINT_LAYER: OneShotLayer = at_knobs(
    OneShotLayer {
        on: DIVINE_FAVOR_POINTS,
        emitter: emitter(
            "innerfocus_impact_chest/blue points",
            EmitterSprite::Glow,
            280.0,
            Some((0.0, IMPACT_SEQUENCE_SECS)),
            None,
            0.8,
            0.56,
            Some((0.72, 0.72)),
            [[16, 29, 126], [44, 155, 225], [185, 172, 223]],
            [1.0, 1.0, 0.0],
            [0.12, mid_of(0.12, 0.05, 0.5), 0.05],
            0.5,
        ),
        height: FOCUS_CHEST,
        launch: OneShotLaunch::Sphere,
        drag: 0.0,
    },
    DIVINE_FAVOR_KNOBS,
);

/// Divine Favor's world-space layers, in the order its rig emits them.
pub static DIVINE_FAVOR_LAYERS: [OneShotLayer; 3] = [
    DIVINE_FAVOR_FLARE_LAYER,
    DIVINE_FAVOR_STREAK_LAYER,
    DIVINE_FAVOR_POINT_LAYER,
];

// ── The looks ────────────────────────────────────────────────────────────────

/// How P1, the centre's `gradient64flipa` emitter, is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CentreStreaks {
    /// The Priest bench's `pop`: [`POP_STARS`] stars riding the chest
    /// ([`FlashPiece::Pop`]).
    Riding,
    /// A world-space emitter layer: the Paladin bench's `streak`.
    World(OneShotLayer),
}

/// How a bench draws `innerfocus_impact_chest.m2`, one field per client
/// layer (module docs, *Two signed-off looks*). `None` (or `false`) is a
/// layer that look does not draw.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ImpactLook {
    /// The bones and their ribbons, as four comets riding the chest.
    pub comets: bool,
    /// The bones' `flare` emitters, as a world-space layer round the chest.
    pub bone_flares: Option<OneShotLayer>,
    /// P1, the centre's `gradient64flipa`.
    pub centre_streaks: Option<CentreStreaks>,
    /// P0, the centre's `flare` burst, as a world-space layer.
    pub centre_flare: Option<OneShotLayer>,
    /// The look's multipliers over its bench: every world layer is built at
    /// them, and the riding pieces read `size` and `opacity`.
    pub knobs: OneShotKnobs,
    /// Whether the landing flashes the arcane hands (`magic_cast_hand.m2`,
    /// kit 425) on the bearer.
    pub cast_hands: bool,
}

/// Inner Focus's look: the Priest bench's.
pub const INNER_FOCUS_LOOK: ImpactLook = ImpactLook {
    comets: INNER_FOCUS_COMETS,
    bone_flares: None,
    centre_streaks: if INNER_FOCUS_SPARK_POP {
        Some(CentreStreaks::Riding)
    } else {
        None
    },
    centre_flare: None,
    knobs: OneShotKnobs {
        size: INNER_FOCUS_SIZE_MUL,
        opacity: INNER_FOCUS_OPACITY_MUL,
        ..CLIENT_KNOBS
    },
    // The bench's cast row: Moonfire's shipped arcane hands.
    cast_hands: true,
};

/// Divine Favor's look: the Paladin bench's.
pub const DIVINE_FAVOR_LOOK: ImpactLook = ImpactLook {
    comets: false,
    bone_flares: Some(DIVINE_FAVOR_POINT_LAYER),
    centre_streaks: Some(CentreStreaks::World(DIVINE_FAVOR_STREAK_LAYER)),
    centre_flare: Some(DIVINE_FAVOR_FLARE_LAYER),
    knobs: DIVINE_FAVOR_KNOBS,
    cast_hands: DIVINE_FAVOR_CAST_HANDS,
};

impl ImpactLook {
    /// The pieces that ride the chest, by the look's layers.
    pub fn pieces(&self) -> Vec<FlashPiece> {
        let mut pieces = Vec::new();
        if self.comets {
            for comet in 0..COMET_CORNERS.len() as u8 {
                pieces.push(FlashPiece::CometHead { comet });
                for dot in 1..=COMET_TRAIL_DOTS {
                    pieces.push(FlashPiece::CometTrail { comet, dot });
                }
            }
        }
        if self.centre_streaks == Some(CentreStreaks::Riding) {
            pieces.extend((0..POP_STARS).map(|star| FlashPiece::Pop { star }));
        }
        pieces
    }

    /// The world-space layers, in the order they emit: P0, P1, the bones'.
    pub fn world_layers(&self) -> impl Iterator<Item = &OneShotLayer> {
        let streaks = match &self.centre_streaks {
            Some(CentreStreaks::World(layer)) => Some(layer),
            _ => None,
        };
        self.centre_flare
            .as_ref()
            .into_iter()
            .chain(streaks)
            .chain(self.bone_flares.as_ref())
    }

    /// How long the rig lives: the model's sequence (its world layers emit
    /// inside it), or until its last riding piece has played out.
    pub fn secs(&self) -> f32 {
        let pieces = self
            .pieces()
            .into_iter()
            .map(piece_secs)
            .fold(0.0, f32::max);
        (IMPACT_SEQUENCE_SECS * self.knobs.duration).max(pieces)
    }
}

/// Which look an impact plays: the ability whose landing raised it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum InnerFocusImpactKind {
    InnerFocus,
    DivineFavor,
}

impl InnerFocusImpactKind {
    pub const ALL: [InnerFocusImpactKind; 2] = [
        InnerFocusImpactKind::InnerFocus,
        InnerFocusImpactKind::DivineFavor,
    ];

    /// The impact a landing plays on its bearer, or `None` for another
    /// renderer's.
    pub fn for_landing(kind: AuraLandingKind) -> Option<Self> {
        match kind {
            AuraLandingKind::InnerFocusFlash => Some(InnerFocusImpactKind::InnerFocus),
            AuraLandingKind::DivineFavorBurst => Some(InnerFocusImpactKind::DivineFavor),
            _ => None,
        }
    }

    /// The look its ability's bench signed off.
    pub fn look(self) -> &'static ImpactLook {
        match self {
            InnerFocusImpactKind::InnerFocus => &INNER_FOCUS_LOOK,
            InnerFocusImpactKind::DivineFavor => &DIVINE_FAVOR_LOOK,
        }
    }
}

/// What the lands-silently audit names as each ability's landing visual.
pub fn innerfocus_impact_visual(kind: InnerFocusImpactKind) -> &'static str {
    match kind {
        InnerFocusImpactKind::InnerFocus => {
            "arcane hand flash + comets converging on the chest (innerfocus_impact.rs), then \
             the palm glow until spent (inner_focus.rs)"
        }
        InnerFocusImpactKind::DivineFavor => {
            "arcane hands + innerfocus burst at the chest (innerfocus_impact.rs)"
        }
    }
}

// ── The riding pieces ────────────────────────────────────────────────────────

/// One piece of the impact that rides the chest.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum FlashPiece {
    /// Comet `comet`'s head ([`COMET_CORNERS`] order).
    CometHead { comet: u8 },
    /// Glow `dot` (1..=5) of its trail.
    CometTrail { comet: u8, dot: u8 },
    /// The pop's star `star` (0..18).
    Pop { star: u8 },
}

impl FlashPiece {
    pub fn sprite(self) -> FocusSprite {
        match self {
            FlashPiece::CometHead { .. } | FlashPiece::Pop { .. } => FocusSprite::Star,
            FlashPiece::CometTrail { .. } => FocusSprite::Glow,
        }
    }

    /// How the bench composites it: `customDraw`'s `sprite()` calls are
    /// `source-over`, its emitter `lighter`.
    pub fn alpha_mode(self) -> AlphaMode {
        match self {
            FlashPiece::CometHead { .. } | FlashPiece::CometTrail { .. } => AlphaMode::Blend,
            FlashPiece::Pop { .. } => AlphaMode::Add,
        }
    }
}

/// The pop's star `i` (0-based): its birth, seconds after the cast.
pub fn pop_birth(i: u8) -> Option<f32> {
    track_births(&POP_RATE).get(i as usize).copied()
}

/// How long a piece draws: a comet until its fade ends, a star until its life
/// does.
fn piece_secs(piece: FlashPiece) -> f32 {
    match piece {
        FlashPiece::CometHead { .. } | FlashPiece::CometTrail { .. } => {
            COMET_FLIGHT_SECS + COMET_FADE_SECS
        }
        FlashPiece::Pop { star } => pop_birth(star).unwrap_or(0.0) + POP_LIFE,
    }
}

/// How far through its flight a comet is `age` seconds in.
pub fn comet_progress(age: f32) -> f32 {
    (age / COMET_FLIGHT_SECS).clamp(0.0, 1.0)
}

/// The comets' weight `age` seconds in: full through the flight, fading out
/// over the half second after, nothing from 900 ms on.
pub fn comet_weight(age: f32) -> f32 {
    if !(0.0..COMET_FLIGHT_SECS + COMET_FADE_SECS).contains(&age) {
        0.0
    } else if age < COMET_FLIGHT_SECS {
        1.0
    } else {
        (1.0 - (age - COMET_FLIGHT_SECS) / COMET_FADE_SECS).max(0.0)
    }
}

/// Where comet `comet` is `u` of the way through its flight, in its plane:
/// `(across, up)` yards from the chest.
pub fn comet_point(comet: u8, u: f32) -> Vec2 {
    let (sx, sy) = COMET_CORNERS[comet as usize];
    let lerp = |s: f32| COMET_START * s + (-COMET_END * s - COMET_START * s) * u;
    Vec2::new(lerp(sx), lerp(sy))
}

/// A riding piece's pose `age` seconds after the landing, from the chest, for
/// a bearer whose level facing is `forward` and whose right is `right`, at a
/// look's `knobs` (`size` and `opacity`). `None` when it draws nothing. Pure:
/// the probes and the placement read one definition.
pub fn flash_piece_pose(
    piece: FlashPiece,
    age: f32,
    right: Vec3,
    forward: Vec3,
    knobs: OneShotKnobs,
) -> Option<FocusPose> {
    let size_mul = knobs.size;
    let op = knobs.opacity;
    let in_plane = |p: Vec2| right * p.x + Vec3::Y * p.y + forward * COMET_FORWARD;
    match piece {
        FlashPiece::CometHead { comet } => {
            let a = comet_weight(age);
            if a <= 0.0 {
                return None;
            }
            let u = comet_progress(age);
            Some(FocusPose {
                at: in_plane(comet_point(comet, u)),
                size: COMET_HEAD_WIDTH * (1.0 - u * COMET_HEAD_SHRINK) * size_mul,
                rgb: COMET_HEAD_RGB,
                alpha: a * op,
                roll: 0.0,
            })
        }
        FlashPiece::CometTrail { comet, dot } => {
            let a = comet_weight(age);
            if a <= 0.0 {
                return None;
            }
            let u = (comet_progress(age) - dot as f32 * COMET_TRAIL_STEP).max(0.0);
            Some(FocusPose {
                at: in_plane(comet_point(comet, u)),
                size: COMET_TRAIL_WIDTH * size_mul,
                rgb: COMET_TRAIL_RGB,
                alpha: a * op * (1.0 - dot as f32 / (COMET_TRAIL_DOTS + 1) as f32),
                roll: 0.0,
            })
        }
        FlashPiece::Pop { star } => {
            let page = age - pop_birth(star)?;
            if !(0.0..POP_LIFE).contains(&page) {
                return None;
            }
            let t = page / POP_LIFE;
            let j = star as u32;
            Some(FocusPose {
                at: sphere_dir(0, j) * POP_SPEED * page,
                size: 2.0 * keyed(&POP_RADIUS, t) * size_mul,
                rgb: focus_track_rgb(&POP_RGB, t),
                alpha: keyed(&POP_ALPHA, t) * op,
                // The canvas turns a sprite clockwise on screen.
                roll: -scatter(0, j, 7) * TAU,
            })
        }
    }
}

/// The drawn body's level facing and right: its root's turn composed with its
/// `VisualBody`'s (a Cyclone's spin, the swing's turn). Its right is read
/// off the composed rotation, so a lean about it, or a pet's lay-down tilt,
/// leaves both as they are.
pub fn drawn_axes(body: &RenderedBody) -> (Vec3, Vec3) {
    let turned = body.unit.rotation * body.local.rotation;
    let right = Vec3::new((turned * Vec3::X).x, 0.0, (turned * Vec3::X).z)
        .try_normalize()
        .unwrap_or(Vec3::X);
    (right.cross(Vec3::Y), right)
}

// ── Components ───────────────────────────────────────────────────────────────

/// One `innerfocus_impact_chest.m2` playing at a unit's chest, parent of its
/// riding pieces. Its world-space particles are not its children: they are
/// `ClientParticle`s held on the bearer (`BodyHeldParticle`).
#[derive(Component, Debug)]
pub struct InnerFocusImpact {
    pub kind: InnerFocusImpactKind,
    /// The unit it plays on.
    pub bearer: Entity,
    /// Whether the unit is a pet (a smaller body, lower centre).
    pub is_pet: bool,
    /// Seconds since the landing.
    pub age: f32,
    /// Particles owed per world-space layer (fractional carry).
    pub carry: [f32; 3],
    /// Particles emitted so far — the scatter seed.
    pub emitted: u32,
}

/// One riding piece of an [`InnerFocusImpact`].
#[derive(Component, Debug)]
pub struct InnerFocusImpactPiece {
    pub piece: FlashPiece,
}

// ── Systems ──────────────────────────────────────────────────────────────────

/// Update (graphical-only): for every Inner Focus or Divine Favor the sim
/// landed, flash the bearer's arcane hands (as its look asks) and raise the
/// impact at its chest. Only these landings' markers are consumed; a bearer
/// that is gone gets nothing.
#[allow(clippy::too_many_arguments)]
pub fn spawn_innerfocus_impacts(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut assets: Local<Option<InnerFocusAssets>>,
    mut hand_assets: Local<Option<HealCastAssets>>,
    landings: Query<(Entity, &AuraLanding)>,
    bearers: Query<Has<Pet>, With<Combatant>>,
    casters: Query<&Children>,
    bodies: Query<(), With<VisualBody>>,
) {
    for (marker, landing) in landings.iter() {
        let Some(kind) = InnerFocusImpactKind::for_landing(landing.kind) else {
            continue;
        };
        commands.entity(marker).despawn();
        let Ok(is_pet) = bearers.get(landing.target) else {
            continue;
        };
        let look = kind.look();
        if let (true, Some(ability)) = (look.cast_hands, landing.kind.cast_ability()) {
            flash_instant_hands(
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
                &mut hand_assets,
                &casters,
                &bodies,
                landing.target,
                ability,
            );
        }
        let assets =
            assets.get_or_insert_with(|| InnerFocusAssets::build(&mut meshes, &mut images));
        let rig = commands
            .spawn((
                InnerFocusImpact {
                    kind,
                    bearer: landing.target,
                    is_pet,
                    age: 0.0,
                    carry: [0.0; 3],
                    emitted: 0,
                },
                Transform::default(),
                // Hidden on a sheep by its update, which runs this frame.
                Visibility::default(),
                PlayMatchEntity,
            ))
            .id();
        for piece in look.pieces() {
            let material = piece_material(
                &mut materials,
                assets.texture(piece.sprite()),
                piece.alpha_mode(),
            );
            let child = commands
                .spawn((
                    InnerFocusImpactPiece { piece },
                    Mesh3d(assets.quad()),
                    MeshMaterial3d(material),
                    Transform::from_scale(Vec3::splat(1e-3)),
                    NotShadowCaster,
                ))
                .id();
            commands.entity(rig).add_child(child);
        }
    }
}

/// Update (graphical-only), before the client particles age: age each impact,
/// emit its world-space layers' particles over this frame (born at its bearer
/// as it stands now, measured from the sim root, and moved onto the drawn
/// body by their first hold), hide its riding pieces while its bearer is a
/// sheep, and retire it after its life — or at once when its bearer is gone,
/// its particles flying on.
#[allow(clippy::too_many_arguments)]
pub fn update_innerfocus_impacts(
    mut commands: Commands,
    time: Res<Time>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut emitters: Local<Option<EmitterAssets>>,
    mut rigs: Query<(Entity, &mut InnerFocusImpact, &mut Visibility)>,
    bearers: Query<(&Transform, Has<PolymorphedVisual>), With<Combatant>>,
) {
    let dt = time.delta_secs();
    for (entity, mut rig, mut visibility) in rigs.iter_mut() {
        let Ok((unit, sheep)) = bearers.get(rig.bearer) else {
            commands.entity(entity).despawn();
            continue;
        };
        let (from, to) = (rig.age, rig.age + dt);
        rig.age = to;
        let look = rig.kind.look();
        if look.world_layers().next().is_some() {
            let assets =
                emitters.get_or_insert_with(|| EmitterAssets::build(&mut meshes, &mut images));
            let rig = &mut *rig;
            emit_oneshot_layers(
                &mut commands,
                &mut materials,
                assets,
                OneShotEmission {
                    rig: entity,
                    bearer: rig.bearer,
                    root: unit.translation,
                    is_pet: rig.is_pet,
                    window: (from, to),
                    knobs: look.knobs,
                },
                look.world_layers(),
                &mut rig.carry,
                &mut rig.emitted,
            );
        }
        if to >= look.secs() {
            commands.entity(entity).despawn();
            continue;
        }
        visibility.set_if_neq(hidden(sheep));
    }
}

/// `BodyPlacement` (PostUpdate): stand each impact at its bearer's RENDERED
/// chest, and pose, hold, turn and colour every riding piece in the drawn
/// body's upright plane. The rig is unrotated, so a piece's local pose is its
/// world offset.
#[allow(clippy::type_complexity)]
pub fn place_innerfocus_impacts(
    hold: BodyHold,
    mut rigs: Query<
        (&InnerFocusImpact, &mut Transform, Option<&Children>),
        (Without<InnerFocusImpactPiece>, HoldDisjoint),
    >,
    mut pieces: Query<
        (
            &InnerFocusImpactPiece,
            &mut Transform,
            &MeshMaterial3d<StandardMaterial>,
        ),
        (Without<InnerFocusImpact>, HoldDisjoint),
    >,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let view = hold.view();
    for (rig, mut rig_transform, children) in rigs.iter_mut() {
        let Some(body) = hold.body(rig.bearer) else {
            continue;
        };
        let chest = body.point(FOCUS_CHEST);
        rig_transform.translation = chest;
        let capsule = body.capsule();
        let (forward, right) = drawn_axes(&body);
        let s = stature(body.is_pet);
        let knobs = rig.kind.look().knobs;
        for child in children.into_iter().flat_map(|c| c.iter()) {
            let Ok((piece, mut transform, material)) = pieces.get_mut(child) else {
                continue;
            };
            let pose =
                flash_piece_pose(piece.piece, rig.age, right, forward, knobs).map(|p| FocusPose {
                    at: p.at * s,
                    size: p.size * s,
                    ..p
                });
            write_piece(
                pose,
                chest,
                chest,
                capsule,
                view,
                &mut transform,
                &material.0,
                &mut materials,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each landing names its own look, and nothing else plays the model.
    #[test]
    fn each_landing_plays_its_benchs_look() {
        assert_eq!(
            InnerFocusImpactKind::for_landing(AuraLandingKind::InnerFocusFlash).map(|k| k.look()),
            Some(&INNER_FOCUS_LOOK)
        );
        assert_eq!(
            InnerFocusImpactKind::for_landing(AuraLandingKind::DivineFavorBurst).map(|k| k.look()),
            Some(&DIVINE_FAVOR_LOOK)
        );
        assert_eq!(
            InnerFocusImpactKind::for_landing(AuraLandingKind::BlessedRecoveryRings),
            None
        );
    }

    /// Inner Focus: four comets of a head and five trail glows, and the
    /// eighteen riding stars; nothing in the world; the rig lives until the
    /// last star has lived its life, 1.0 s.
    #[test]
    fn inner_focus_rides_the_chest_and_emits_nothing() {
        let look = INNER_FOCUS_LOOK;
        assert_eq!(look.pieces().len(), 4 * 6 + 18);
        assert_eq!(look.world_layers().count(), 0);
        assert!((look.secs() - 1.0).abs() < 1e-5);
        assert_eq!(look.knobs.size, INNER_FOCUS_SIZE_MUL);
        assert_eq!(look.knobs.opacity, INNER_FOCUS_OPACITY_MUL);
        assert!(look.cast_hands);
    }

    /// Divine Favor: no riding pieces; its three emitters in the order its
    /// rig emits them (P0, P1, the bones'), all inside the model's 400 ms; the
    /// rig lives the sequence.
    #[test]
    fn divine_favor_emits_its_three_layers_inside_the_sequence() {
        let look = DIVINE_FAVOR_LOOK;
        assert!(look.pieces().is_empty());
        let names: Vec<&str> = look.world_layers().map(|l| l.emitter.name).collect();
        assert_eq!(
            names,
            DIVINE_FAVOR_LAYERS
                .iter()
                .map(|l| l.emitter.name)
                .collect::<Vec<_>>()
        );
        assert_eq!(look.secs(), IMPACT_SEQUENCE_SECS);
        for layer in look.world_layers() {
            assert!(layer.count_between(0.0, look.secs(), look.knobs) >= 6.0);
            assert_eq!(
                layer.count_between(look.secs(), 60.0, look.knobs),
                0.0,
                "{}",
                layer.emitter.name
            );
        }
        assert_eq!(look.cast_hands, DIVINE_FAVOR_CAST_HANDS);
    }

    /// The pop's track integrates to 18.03: 18 stars, six over the ramp (at
    /// `sqrt(k / 150)`), twelve over the plateau, the last at 400 ms.
    #[test]
    fn the_pop_bears_eighteen_stars_on_the_benchs_track() {
        let births = track_births(&POP_RATE);
        assert_eq!(births.len(), POP_STARS as usize);
        for (i, b) in births.iter().enumerate() {
            let k = (i + 1) as f32;
            let want = if k <= 6.0 {
                (k / 150.0).sqrt()
            } else {
                0.2 + (k - 6.0) / 60.0
            };
            assert!((b - want).abs() < 1e-5, "star {i}: {b} vs {want}");
        }
        assert_eq!(FOCUS_CHEST, 1.45);
    }

    /// A riding piece takes its look's `size` and `opacity`: every shipped
    /// knob is 1.0, so only a constructed one shows they are read.
    #[test]
    fn the_riding_pieces_take_the_looks_size_and_opacity() {
        let (right, forward) = (Vec3::X, Vec3::Z);
        let half = OneShotKnobs {
            size: 0.5,
            opacity: 0.25,
            ..CLIENT_KNOBS
        };
        for piece in INNER_FOCUS_LOOK.pieces() {
            let age = 0.25;
            let (Some(full), Some(knobbed)) = (
                flash_piece_pose(piece, age, right, forward, CLIENT_KNOBS),
                flash_piece_pose(piece, age, right, forward, half),
            ) else {
                continue;
            };
            assert!((knobbed.size - full.size * 0.5).abs() < 1e-6, "{piece:?}");
            assert!(
                (knobbed.alpha - full.alpha * 0.25).abs() < 1e-6,
                "{piece:?}"
            );
            assert_eq!(
                knobbed.at, full.at,
                "{piece:?}: size scales the sprite only"
            );
        }
    }

    /// The comets' plane turns with the drawn body's facing, its spin
    /// included, and stays upright under a lean or a pet's tilt.
    #[test]
    fn the_plane_turns_with_the_drawn_body_and_stays_upright() {
        let body = |unit: Quat, local: Quat| RenderedBody {
            root: Vec3::ZERO,
            rotation: unit,
            is_pet: false,
            unit: Transform::from_rotation(unit),
            local: Transform::from_rotation(local),
        };
        let yaw = |a: f32| Quat::from_rotation_y(a);
        for (unit, local, want) in [
            (yaw(0.7), Quat::IDENTITY, 0.7),
            (yaw(0.7), yaw(1.1), 1.8),
            (yaw(-0.4), Quat::from_rotation_x(0.5), -0.4),
            (
                yaw(2.0),
                Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                2.0,
            ),
        ] {
            let (forward, right) = drawn_axes(&body(unit, local));
            assert!((forward - yaw(want) * Vec3::Z).length() < 1e-5, "{forward}");
            assert!((right - yaw(want) * Vec3::X).length() < 1e-5, "{right}");
        }
    }
}
