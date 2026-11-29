//! Hand of Justice's extra swing (AS-434) — graphical only.
//!
//! The client draws Hand of Justice's extra attack (15601, SpellVisual 6624)
//! with Sword Specialization's caster kit 411: an `Attack1H` swing and
//! `sap_cast_base.m2`, the model Cheap Shot's crescents are built from
//! (`rogue_crescents.rs`). It is NOT Windfury: Windfury Attack is
//! `cyclone_state.m2`, the grey tornado `windfury.rs` draws, and a tornado on a
//! trinket's swing reads as a Windfury Totem proc — a Shaman-team signal. The
//! client also lays a 10-yd blue floor ripple (`slowingstrike_impact_base.m2`)
//! under both units; the user ruled it out
//! (`docs/design/2026-10-29-trinket-effects-client-data.md` §7, on branch
//! `card/AS-338-trinket-visuals`).
//!
//! The Trinket Effects Bench's "Signed off" preset, Hand of Justice tab
//! ([`HAND_OF_JUSTICE_BENCH`], version id [`HAND_OF_JUSTICE_BENCH_VERSION`]):
//! the crescents alone, alpha-blended; no ripple, no tornado. The crescents
//! are Cheap Shot's shipped [`CrescentSpec`] ([`HAND_OF_JUSTICE_CRESCENTS`]),
//! drawn at the level every crescent shares, `SAND_CRESCENT_LEVEL` (1.0): the
//! AS-435 ruling on the Sand Legibility Bench
//! (<https://claude.ai/artifact/8qLsKmuRQTVwa5Kzdimkgo>, version id
//! 1793335026-f991) postdates this bench's 0.6, measured on a stand-in
//! texture, and supersedes it. The stroke's gain is the bench's 2.0
//! (`SAND_CRESCENT_GAIN`).
//!
//! **Departure from the bench (the layout).** The bench draws the client's
//! arrangement: four untinted white crescents about 0.7 yd long, in front of
//! the wearer at head height, gone by 300 ms. This draws the engine's Cheap
//! Shot halo instead, by the card's "use the shipped spec": four 1.75 yd
//! crescents on a ring of radius 1.05 standing 1.55 yd over the body centre,
//! on Cheap Shot's pale pink colour track, the last gone at 0.57 s. Which
//! layout Hand of Justice (and Cheap Shot) should wear is left to the 0.9
//! milestone review.
//!
//! **Where.** The halo stands over the WEARER (the unit that swung), on its
//! DRAWN body: each crescent carries a [`CrescentAnchor`], and
//! [`place_anchored_crescents`] stands it at its place relative to the body's
//! rendered root every frame, held in front of the body (`body_hold.rs`), so
//! a running or bobbing wearer keeps its halo.
//!
//! **When.** On the extra swing that LANDED: the sim marks that swing's
//! `AutoAttackSwing` with [`ExtraSwingLanded`] in its apply loop, which only a
//! swing reaching a living target enters. An avoided extra swing, or one whose
//! target the swing before it killed, draws nothing, though the trinket's
//! `procs` line is logged. [`ExtraSwingDraw::of`] routes by source: an item's
//! swing draws the crescents, Windfury Totem's draws its tornado (spawned by
//! the sim where the swing is queued) and never the crescents.
//!
//! No `game_rng` draw, no sim component written: headless stays
//! byte-identical by construction.

use bevy::prelude::*;

use super::body_hold::{held_in, BodyHold, HoldDisjoint};
use super::rogue_crescents::{spawn_crescent_fan, CrescentSpec, CHEAP_SHOT_CRESCENTS};
use crate::states::play_match::combat_core::ExtraSwingSource;
use crate::states::play_match::components::*;

/// The bench the Hand of Justice crescents were signed off on (AS-338).
pub const HAND_OF_JUSTICE_BENCH: &str = "https://claude.ai/artifact/1FRTwgEeJZWYK1iFcHPkY2";
/// Its signed-off version id.
pub const HAND_OF_JUSTICE_BENCH_VERSION: &str = "1793333359-b46c";

/// The crescents: Cheap Shot's, unchanged. The client plays the one model for
/// both, so the two cannot drift apart.
pub const HAND_OF_JUSTICE_CRESCENTS: CrescentSpec = CHEAP_SHOT_CRESCENTS;

/// What an extra swing draws when it lands, by what granted it. The one
/// routing for [`spawn_extra_swing_crescents`] and the lands-silently audit's
/// extra-swing family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtraSwingDraw {
    /// Windfury Totem's grey tornado, which the sim spawns where the swing is
    /// queued (`ExtraSwingSource::spawns_windfury_tornado`, `windfury.rs`).
    WindfuryTornado,
    /// Hand of Justice's crescents over the wearer (this module). In this sim
    /// every item extra swing carries Hand of Justice's proc (Gressil's by
    /// design; Classic's Gressil procs no extra attack), so it draws Hand of
    /// Justice's visual.
    Crescents,
}

impl ExtraSwingDraw {
    /// What a swing granted by `source` draws.
    pub fn of(source: ExtraSwingSource) -> Self {
        match source {
            ExtraSwingSource::WindfuryTotem => ExtraSwingDraw::WindfuryTornado,
            ExtraSwingSource::Trinket(_) => ExtraSwingDraw::Crescents,
        }
    }

    /// The visual, as the lands-silently audit names it.
    pub fn describe(self) -> &'static str {
        match self {
            ExtraSwingDraw::WindfuryTornado => "Windfury Totem's tornado (windfury.rs)",
            ExtraSwingDraw::Crescents => {
                "Cheap Shot's crescents over the wearer's drawn body (hand_of_justice.rs)"
            }
        }
    }
}

/// `FixedUpdate`, after the swings land and before `consume_swing_signals`
/// despawns their markers: Cheap Shot's crescents over the wearer of every
/// extra swing that landed and draws them.
#[allow(clippy::too_many_arguments)]
pub fn spawn_extra_swing_crescents(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    // Built once and reused: the stroke's opacity ladder is the same for
    // every crescent.
    mut ladder: Local<Option<CrescentLadder>>,
    swings: Query<(&AutoAttackSwing, &ExtraSwingLanded)>,
    wearers: Query<&Transform, With<Combatant>>,
) {
    for (swing, landed) in swings.iter() {
        if ExtraSwingDraw::of(landed.0) != ExtraSwingDraw::Crescents {
            continue;
        }
        let Ok(wearer) = wearers.get(swing.attacker) else {
            continue;
        };
        // Planted round the sim root; `place_anchored_crescents` stands each
        // on the drawn body before the frame is drawn. With no target the halo
        // stands over its "caster", the wearer.
        let root = wearer.translation;
        for (crescent, at) in spawn_crescent_fan(
            &mut commands,
            &mut meshes,
            &mut materials,
            &mut images,
            &mut ladder,
            HAND_OF_JUSTICE_CRESCENTS,
            root,
            None,
        ) {
            commands.entity(crescent).insert(CrescentAnchor {
                unit: swing.attacker,
                offset: at - root,
            });
        }
    }
}

/// `BodyPlacement`: every anchored crescent stands at its place relative to
/// its unit's rendered root, held in front of the body. Its scale is the
/// animator's this frame (`update_crescent_flares`, in `Update`), times the
/// hold's. A crescent whose unit is gone stays where it last stood.
pub fn place_anchored_crescents(
    hold: BodyHold,
    mut crescents: Query<(&CrescentAnchor, &mut Transform), HoldDisjoint>,
) {
    let view = hold.view();
    for (anchor, mut transform) in crescents.iter_mut() {
        let Some(body) = hold.body(anchor.unit) else {
            continue;
        };
        let (at, k) = held_in(view, body.root + anchor.offset, body.capsule());
        transform.translation = at;
        transform.scale *= k;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::states::play_match::equipment::ItemId;

    #[test]
    fn only_an_item_swing_draws_the_crescents() {
        assert_eq!(
            ExtraSwingDraw::of(ExtraSwingSource::Trinket(ItemId::HandOfJustice)),
            ExtraSwingDraw::Crescents
        );
        assert_eq!(
            ExtraSwingDraw::of(ExtraSwingSource::WindfuryTotem),
            ExtraSwingDraw::WindfuryTornado
        );
    }
}
