//! Priest AI Module
//!
//! Handles AI decision-making for the Priest class.
//!
//! ## Priority Order
//! (Numbered as the `Priority N` comments in [`decide_priest_action`]; the
//! Peel play's Psychic Scream heads the chain under `TeamPlan`, and the
//! Discipline talents' saves follow it — Pain Suppression, Power Infusion —
//! in a book that holds them: `priest_discipline`; the Holy capstone,
//! Guardian Spirit, between the two: `priest_holy`.)
//! 1. Power Word: Fortitude (buff all allies pre-combat)
//! 2. Dispel Magic - Urgent (Polymorph, Freezing Trap, a magic stun, UA Silence, Fear)
//!    2.5. The `Legacy` dip's Psychic Scream
//! 3. Psychic Scream (defensive, while pressured)
//! 4. Power Word: Shield (shield low-health allies)
//!    4.5. Mana Burn on the enemy healer (surplus GCDs only)
//!    4.8. Inner Focus ahead of a Flash Heal on a dying teammate (talent)
//!    4.9. Holy Nova in place of a Flash Heal an interrupt or a walk would
//!    stop (talent)
//! 5. Flash Heal (heal injured allies)
//! 6. Dispel Magic - Maintenance (Roots, DoTs when team HP is stable)
//!    6.5. Mind Flay to slow an enemy melee or pet off a ranged teammate, and
//!    6.8. Vampiric Embrace on the target, once nothing is owed (Shadow
//!    talents: `priest_shadow`)
//! 7. Mind Blast (damage when allies are healthy)
//! 8. Shadow Word: Pain on the kill target, when no heal or dispel is owed
//!    (`TeamPlan` only)
//!
//! ## Shadowform
//! A Priest whose Form choice is Shadowform (AS-413) is a ranged damage
//! dealer: it heals no one (`talents.ron`'s choice rules lock Flash Heal), so
//! it runs [`decide_shadow_priest_action`] instead of the chain above, and a
//! damage dealer's movement (the Warlock's pursuit, `combat_ai`) instead of
//! the healer posture machine. Its order, under the play pipeline's steps
//! (the Peel step, then the Discipline talents' saves, as above):
//! 1. Shadowform, until it holds the form (before the gates)
//! 2. Power Word: Fortitude (buff all allies pre-combat)
//! 3. Dispel Magic - Urgent
//! 4. Psychic Scream (defensive, while pressured)
//! 5. Power Word: Shield (shield low-health allies)
//!    5.5. Silence on an enemy mid-cast, a healer first (talent)
//! 6. Shadow Word: Pain on the kill target, kept up: a core DoT here (user
//!    ruling 2026-10-29)
//!    6.5. Vampiric Embrace on the kill target (talent)
//! 7. Mind Blast on the kill target
//!    7.5. Mind Flay, the filler, on the kill target (talent)
//! 8. Mana Burn on the enemy healer
#![allow(clippy::too_many_arguments)]

use bevy::prelude::*;
use std::collections::HashSet;

use crate::combat::log::CombatLog;
use crate::states::match_config::{CharacterClass, PriestForm};
use crate::states::play_match::abilities::AbilityType;
use crate::states::play_match::ability_book::AbilityBook;
use crate::states::play_match::ability_config::AbilityConfig;
use crate::states::play_match::combat_core::{
    calculate_cast_time, clamp_to_arena, get_spell_power_bonus,
};
use crate::states::play_match::components::*;
use crate::states::play_match::constants::{GCD, WEAKENED_SOUL_DURATION};
use crate::states::play_match::decision_trace::{
    DecisionEventBuilder, DecisionTrace, MovementGoalKind, MovementTrigger, PlayStep,
    Posture as TracePosture, RejectionReason,
};
use crate::states::play_match::movement_config::{MovementConfig, SharedMovementConfig};
use crate::states::play_match::utils::{combatant_id, log_ability_use};

use super::cast_guard::{cast_gate, pre_cast_ok, unreached_reason, Cleared, PreCastOpts};
use super::healer_postures::{
    compound_held_attacker, compound_pressure_onset, compound_pressure_trigger,
    dispel_chase_override, dispel_walk_tick, escape_entry_window, escape_tick,
    healer_pressured_tick_shared, hunt_station_tick, medic_chase_override, medic_chase_tick,
    release_ally_walk, start_movement_event, start_movement_event_with_target, HealerDispel,
};

use super::{CombatContext, CombatantInfo};

/// Per-tick output of [`evaluate_priest_posture`], threaded into
/// [`decide_priest_action`] (mirrors the Paladin's `PaladinMovementPlan`):
/// the escape-defer urgency input plus the Psychic Scream dip gate.
pub struct PriestMovementPlan {
    /// `Some(urgency_hp_threshold)` while an ESCAPE window, a DIP, a dispel
    /// walk or a medic walk is live: the heal ladder defers non-critical
    /// movement-locking casts (R7) — a cast mid-walk would hold the Priest out
    /// of Dispel Magic's reach while its teammate's CC runs, or short of the
    /// dying teammate the medic walk is rounding a pillar to see.
    pub escape_defer: Option<f32>,
    /// Psychic Scream gate for this tick (no dip / dip cast).
    pub scream_dip: ScreamDipPlan,
    /// The live PRESSURED trigger this tick (`compound_pressure_trigger`),
    /// computed once in `evaluate_priest_posture` and reused by the defensive
    /// scream gate so it isn't recomputed (a full combatants scan) per tick.
    pub pressured: bool,
}

impl Default for PriestMovementPlan {
    fn default() -> Self {
        Self {
            escape_defer: None,
            scream_dip: ScreamDipPlan::Rotation,
            pressured: false,
        }
    }
}

/// How this tick uses Psychic Scream. Unlike the Paladin's `HojPlan` there is
/// no `Reserved` state: Psychic Scream has no rotational use, so the defensive
/// self-peel (PRESSURED) and the offensive dip (FREE / not pressured) are
/// mutually exclusive by posture — the pressured gate IS the reservation (R14).
///
/// The offensive dip is `Legacy`'s: `TeamPlan` retired it (AS-388), so under
/// `TeamPlan` the plan is always `Rotation`.
pub enum ScreamDipPlan {
    /// No dip this tick — the defensive self-peel governs (gated on pressure).
    Rotation,
    /// Mid-dip and within scream radius of the dip target: cast Psychic
    /// Scream now. On a successful cast the caller installs `completed_state`
    /// (posture back to FREE — DipComplete) and removes the walk directive.
    DipCast {
        target: Entity,
        completed_state: Box<HealerPosture>,
    },
}

/// Priest AI: Decides and executes abilities for a Priest combatant.
///
/// `escape_defer` is the cast-vs-move urgency input (R7/AE1), returned by
/// `evaluate_priest_posture`: `Some(urgency_hp_threshold)` while an ESCAPE
/// window is live. While set, NON-critical movement-locking casts are
/// deferred — Flash Heal is skipped when the would-be heal target's HP
/// fraction is above the threshold (movement wins), and Mind Blast (a damage
/// cast, never critical) is skipped outright. At or below the threshold the
/// heal fires normally: critical heals always win. Instants (PW: Shield,
/// PW: Fortitude, Dispel Magic) are NOT deferred — they trigger the GCD but
/// never insert `CastingState`, so they don't lock movement (the directive
/// keeps executing through the GCD). R12 holds structurally: an in-progress
/// cast is never reached by this function, let alone canceled.
///
/// Returns `true` if an action was taken this frame (caller should skip to next combatant).
pub fn decide_priest_action(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    game_rng: &mut GameRng,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    shielded_this_frame: &mut HashSet<Entity>,
    fortified_this_frame: &mut HashSet<Entity>,
    plan: &PriestMovementPlan,
    movement: &MovementConfig,
    same_frame_cc_queue: &mut Vec<(Entity, Aura)>,
    area: &mut super::AreaQueues<'_>,
    decision_trace: &mut DecisionTrace,
) -> bool {
    let escape_defer = plan.escape_defer;
    // GCD short-circuit — no event (emission gate).
    if combatant.global_cooldown > 0.0 {
        return false;
    }

    let Some(mut builder) = ctx.start_ability_decision(decision_trace, combatant.target, my_pos)
    else {
        return false;
    };

    // The Peel play (TeamPlan): a teammate is in danger, so Psychic Scream
    // heads the chain when one of its attackers stands inside the scream.
    if let Some(call) = super::peel::peel_call(ctx, combatant.role()) {
        if try_peel_psychic_scream(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            ctx,
            &call.attackers,
            same_frame_cc_queue,
            &mut builder,
        ) {
            builder.play_step(PlayStep::Peel);
            builder.finish();
            return true;
        }
    }

    // The talents' saves, each only in a book that holds it: Pain
    // Suppression on the teammate in danger (Discipline, AS-414), Guardian
    // Spirit (Holy, AS-415; no global cooldown) on the most endangered one,
    // then Power Infusion (no global cooldown) on a damage dealer's burst or
    // the Priest's own heals.
    if try_talent_saves(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 1: Power Word: Fortitude (buff allies)
    if try_fortitude(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        fortified_this_frame,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 2: Dispel Magic - Urgent (Polymorph, Freezing Trap, a magic stun, UA Silence, Fear)
    if try_dispel_magic(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        super::URGENT_DISPEL_PRIORITY,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 2.5: DIP Psychic Scream (U4 offensive dip). The dip walked up to
    // dip_budget seconds for exactly this AoE fear on the enemy healer — it
    // outranks everything below the urgent dispel. On success the posture
    // returns to FREE (DipComplete) and the walk directive dies with it; the
    // return to backline happens naturally via FREE formation.
    if let ScreamDipPlan::DipCast {
        target,
        completed_state,
    } = &plan.scream_dip
    {
        // The dip may walk to a healer its team holds; the fear waits for the
        // hold to end (`CombatContext::held_in_hard_cc`) and the dip with it.
        if let Some(cc_type) = ctx.held_in_hard_cc(*target) {
            builder.reject(
                AbilityType::PsychicScream,
                RejectionReason::TargetAlreadyCCd { cc_type },
            );
        } else if try_dip_psychic_scream(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            ctx,
            &movement.shared,
            same_frame_cc_queue,
            &mut builder,
        ) {
            // `builder` exclusively borrows the trace; finish it before
            // emitting the DipComplete movement event.
            builder.finish();
            commands.entity(entity).try_insert(**completed_state);
            commands.entity(entity).remove::<MovementDirective>();
            if let Some(mut mbuilder) =
                start_movement_event_with_target(decision_trace, ctx, *target, my_pos)
            {
                mbuilder.transition(
                    TracePosture::Dip,
                    TracePosture::Free,
                    MovementTrigger::DipComplete,
                    MovementGoalKind::Entity,
                );
                mbuilder.finish();
            }
            return true;
        }
    }

    // Priority 3: Psychic Scream (defensive AoE fear peel / escape opener).
    // The defensive use only fires under pressure; a dip runs only when NOT
    // pressured, so the two are mutually exclusive — the pressured gate is the
    // scream's reservation (no explicit Reserved state needed, R14).
    if try_psychic_scream(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        plan.pressured,
        true,
        &movement.shared,
        same_frame_cc_queue,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 4: Power Word: Shield
    if try_power_word_shield(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        shielded_this_frame,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 4.5: Mana Burn on the enemy healer, with surplus GCDs only.
    // Sits ABOVE Flash Heal because it requires a topped team (its 0.90
    // floor is Flash Heal's own trigger), so ordering is safe. Safety gates
    // (escape/pressured/focus/stealth) live inside and are traced.
    if try_mana_burn(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        escape_defer,
        plan.pressured,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 4.8 (Discipline talent, AS-414): Inner Focus just ahead of a
    // Flash Heal on a dying teammate, which goes out free on the next frame.
    if super::priest_discipline::try_inner_focus(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        FLASH_HEAL_HP,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 4.9 (Holy talent, AS-415): Holy Nova in place of a Flash Heal
    // an enemy's interrupt or a walk would stop, when its target stands inside
    // the nova.
    if super::priest_holy::try_holy_nova(
        commands,
        combat_log,
        game_rng,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        escape_defer,
        FLASH_HEAL_HP,
        abilities.get_unchecked(&AbilityType::FlashHeal).range,
        area,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 5: Flash Heal
    if try_flash_heal(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        escape_defer,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 6: Dispel Magic - Maintenance (only when team healthy)
    if ctx.is_team_healthy(0.70, my_pos)
        && try_dispel_magic(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            ctx,
            MAINTENANCE_DISPEL_PRIORITY,
            &mut builder,
        )
    {
        builder.finish();
        return true;
    }

    // Priority 6.5 and 6.8 (Shadow talents, AS-416), once nothing is owed:
    // Mind Flay to slow an enemy melee or pet off a ranged teammate, then
    // Vampiric Embrace on the target ahead of the Priest's Shadow damage.
    let shadow_held = if abilities.get(&AbilityType::MindFlay).is_some()
        || abilities.get(&AbilityType::VampiricEmbrace).is_some()
    {
        shadow_word_pain_held(ctx, abilities, combatant.team, my_pos)
    } else {
        None
    };
    if super::priest_shadow::try_mind_flay_peel(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        escape_defer,
        shadow_held,
        &mut builder,
    ) || super::priest_shadow::try_vampiric_embrace(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        shadow_held,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 7: Mind Blast
    let target = combatant.target;
    if try_mind_blast(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        escape_defer,
        target,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 8 (TeamPlan): Shadow Word: Pain on the kill target, in the
    // idle slot the wand fills — only when no heal or dispel is owed.
    if try_shadow_word_pain(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    builder.finish();
    false
}

/// A Shadowform Priest's decision: a ranged damage dealer's chain (see the
/// module docs). Its Peel step is the healing Priest's Psychic Scream; its
/// Burst step is Mind Blast on the kill window's enemy. The Shadow talents
/// (AS-416, `priest_shadow`) take their slots: Silence on an enemy's cast
/// (castable only in the form), Vampiric Embrace on the kill target, and Mind
/// Flay as the filler.
///
/// Returns `true` if an action was taken this frame.
pub fn decide_shadow_priest_action(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    shielded_this_frame: &mut HashSet<Entity>,
    fortified_this_frame: &mut HashSet<Entity>,
    movement: &MovementConfig,
    same_frame_cc_queue: &mut Vec<(Entity, Aura)>,
    decision_trace: &mut DecisionTrace,
) -> bool {
    if combatant.global_cooldown > 0.0 {
        return false;
    }
    let Some(mut builder) = ctx.start_ability_decision(decision_trace, combatant.target, my_pos)
    else {
        return false;
    };

    // Priority 1: the form itself, before anything else it changes.
    if try_shadowform(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // The Peel play (TeamPlan): as a damage dealer the Priest peels with the
    // same Psychic Scream.
    if let Some(call) = super::peel::peel_call(ctx, combatant.role()) {
        if try_peel_psychic_scream(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            ctx,
            &call.attackers,
            same_frame_cc_queue,
            &mut builder,
        ) {
            builder.play_step(PlayStep::Peel);
            builder.finish();
            return true;
        }
    }

    // The talents' saves (AS-414, AS-415), as in the healing chain.
    if try_talent_saves(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // The Burst play (TeamPlan): Mind Blast on the kill window's enemy heads
    // the chain, if it lands before the window ends (the cast gate's fit).
    if let Some(call) = super::burst::burst_call(ctx) {
        if try_mind_blast(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            ctx,
            None,
            Some(call.subject),
            &mut builder,
        ) {
            builder.play_step(PlayStep::Burst);
            builder.finish();
            return true;
        }
    }

    // Priority 2: Power Word: Fortitude — castable in the form.
    if try_fortitude(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        fortified_this_frame,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 3: Dispel Magic - Urgent — castable in the form.
    if try_dispel_magic(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        super::URGENT_DISPEL_PRIORITY,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 4: Psychic Scream, defensively, while pressured. There is no
    // heal to hold it for.
    let pressured = super::healer_postures::compound_pressure_trigger(entity, ctx);
    if try_psychic_scream(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        pressured,
        false,
        &movement.shared,
        same_frame_cc_queue,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 5: Power Word: Shield — castable in the form.
    if try_power_word_shield(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        shielded_this_frame,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 5.5 (Shadow capstone, AS-416): Silence on an enemy mid-cast,
    // a healer first. Castable only in the form.
    if super::priest_shadow::try_silence(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        same_frame_cc_queue,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 6: Shadow Word: Pain on the kill target, kept up — a core DoT
    // in the form, never waiting on a heal it cannot cast.
    if cast_shadow_word_pain(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 6.5 (Shadow talent, AS-416): Vampiric Embrace on the kill
    // target, ahead of the Shadow damage that feeds it.
    if super::priest_shadow::try_vampiric_embrace(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        None,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 7: Mind Blast on the kill target.
    let target = combatant.target;
    if try_mind_blast(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        None,
        target,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 7.5 (Shadow talent, AS-416): Mind Flay, the filler, on the
    // kill target.
    if super::priest_shadow::try_mind_flay_filler(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 8: Mana Burn on the enemy healer — once the Priest stands in
    // its damage spells' reach of its target. Its 40 yards outreach Mind
    // Blast's and Shadow Word: Pain's 30, and a hard cast plants the Priest:
    // burned back to back from beyond 30, they would hold it out of its own
    // rotation's range.
    if let Some(note) = shadow_burn_held(abilities, combatant, my_pos, ctx) {
        builder.reject(
            AbilityType::ManaBurn,
            RejectionReason::PreconditionUnmet {
                note: note.to_string(),
            },
        );
    } else if cast_mana_burn(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    builder.finish();
    false
}

/// Why a Shadowform Priest holds its Mana Burn, if it does: its target stands
/// beyond Mind Blast's reach, so the Priest closes first.
fn shadow_burn_held(
    abilities: &AbilityBook,
    combatant: &Combatant,
    my_pos: Vec3,
    ctx: &CombatContext,
) -> Option<&'static str> {
    let reach = abilities.get_unchecked(&AbilityType::MindBlast).range;
    let in_reach = combatant
        .target
        .and_then(|t| ctx.combatants.get(&t))
        .is_some_and(|info| my_pos.distance(info.position) <= reach);
    (!in_reach).then_some("closing on the target: beyond Mind Blast's reach")
}

/// The talents' saves, shared by both chains: Pain Suppression on the
/// teammate in danger (Discipline, AS-414), Guardian Spirit on the most
/// endangered teammate (Holy, AS-415), then Power Infusion (Discipline). Each
/// does nothing, and traces nothing, without its talent; no build holds both
/// capstones.
fn try_talent_saves(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    super::priest_discipline::try_pain_suppression(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, builder,
    ) || super::priest_holy::try_guardian_spirit(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, builder,
    ) || super::priest_discipline::try_power_infusion(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, builder,
    )
}

/// Take Shadowform: the Priest's chosen form, cast once before the gates and
/// held all match (nothing removes it, and it lasts past the match cap).
/// Considered only by a Priest whose Form choice is Shadowform and whose book
/// holds the spell (the Shadowform talent grants it); every other Priest never
/// sees it.
fn try_shadowform(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::Shadowform;
    if combatant.priest_form != PriestForm::Shadowform {
        return false;
    }
    let Some(def) = abilities.get(&ability) else {
        return false;
    };
    let in_form = auras.is_some_and(|a| {
        a.auras
            .iter()
            .any(|aura| aura.compound == Some(CompoundDebuff::Shadowform))
    });
    if in_form {
        builder.reject(ability, RejectionReason::AlreadyApplied);
        return false;
    }
    let cleared = match cast_gate(
        ability,
        def,
        combatant,
        my_pos,
        auras,
        None,
        ctx,
        PreCastOpts::default(),
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ability, reason);
            return false;
        }
    };
    builder.choose(cleared, Some(entity), true);

    combatant.current_mana -= def.mana_cost;
    combatant.global_cooldown = GCD;
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        None,
        "casts",
    );
    if let Some(pending) = AuraPending::from_ability(entity, entity, def) {
        commands.spawn(pending);
    }
    true
}

/// Try to cast Psychic Scream — instant self-centered AoE Fear (R1/R2/R5/R9/R10).
///
/// Defensive self-peel / escape opener: fires only when the Priest is genuinely
/// pressured (`compound_pressure_trigger`) AND at least one fear-eligible enemy
/// is inside the scream's radius. Because the radius (~8yd) is point-blank for a
/// cloth healer, this single gate covers both the surrounded case and the
/// chased-into-melee escape-opener case — the fear sends chasers running away,
/// compounding the escape. Mirrors the Frost Nova self-AoE shape
/// (`mage.rs::try_frost_nova`) minus the damage half. The not-pressured
/// (offensive dip) use is owned by the posture machine (U4), not this function.
///
/// AoE target filtering is the caller's responsibility: `pre_cast_ok` guards a
/// single target, so per-target immunity / Fear-DR filtering happens here.
fn try_psychic_scream(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    pressured: bool,
    can_heal: bool,
    shared: &SharedMovementConfig,
    same_frame_cc_queue: &mut Vec<(Entity, Aura)>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let scream = AbilityType::PsychicScream;
    let scream_def = abilities.get_unchecked(&scream);

    let opts = PreCastOpts::default();
    let cleared = match cast_gate(
        scream, scream_def, combatant, my_pos, auras, None, ctx, opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(scream, reason);
            return false;
        }
    };

    // Defensive gate (R9/R10): only fire under genuine pressure, so the panic
    // button is never burned on incidental proximity. `pressured` is the live
    // `compound_pressure_trigger`, computed once in evaluate_priest_posture.
    if !pressured {
        builder.reject(
            scream,
            RejectionReason::PreconditionUnmet {
                note: "not pressured".into(),
            },
        );
        return false;
    }

    // A Priest that cannot heal (Shadowform) has no heal to hold the scream
    // for.
    if can_heal && held_for_critical_heal(ctx, shared, my_pos, builder) {
        return false;
    }

    let targets = scream_targets(ctx, entity, my_pos, scream_def.range);
    // Require a real (non-pet) threat in radius before spending the 30s CD: a
    // lone enemy pet trips the pressure gate but isn't worth the panic button
    // (mirrors Frost Nova's non-pet entry requirement). Pets caught alongside a
    // real threat are still feared — this only blocks a pet-only cast.
    let has_real_threat = targets
        .iter()
        .any(|e| ctx.combatants.get(e).is_some_and(|i| !i.is_pet));
    if !has_real_threat {
        builder.reject(scream, RejectionReason::NoValidTarget);
        return false;
    }

    fire_psychic_scream(
        commands,
        combat_log,
        scream_def,
        entity,
        combatant,
        my_pos,
        cleared,
        same_frame_cc_queue,
        ctx,
        builder,
    );
    true
}

/// The Peel play's Psychic Scream: one of `attackers` (a teammate in danger's,
/// already free of its team's holds) is fear-eligible and inside the scream
/// ([`scream_targets`]). Unlike the defensive scream it needs no pressure on
/// the Priest and does not wait for a heal: the scream IS the answer to the
/// teammate's danger.
#[allow(clippy::too_many_arguments)]
fn try_peel_psychic_scream(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    attackers: &[Entity],
    same_frame_cc_queue: &mut Vec<(Entity, Aura)>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let scream = AbilityType::PsychicScream;
    let scream_def = abilities.get_unchecked(&scream);
    let cleared = match cast_gate(
        scream,
        scream_def,
        combatant,
        my_pos,
        auras,
        None,
        ctx,
        PreCastOpts::default(),
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(scream, reason);
            return false;
        }
    };
    let in_scream = scream_targets(ctx, entity, my_pos, scream_def.range);
    if !attackers.iter().any(|a| in_scream.contains(a)) {
        builder.reject(
            scream,
            RejectionReason::PreconditionUnmet {
                note: "peel: no attacker of the teammate in danger inside the scream".into(),
            },
        );
        return false;
    }
    fire_psychic_scream(
        commands,
        combat_log,
        scream_def,
        entity,
        combatant,
        my_pos,
        cleared,
        same_frame_cc_queue,
        ctx,
        builder,
    );
    true
}

/// Fear-eligible enemies within `radius` of `my_pos` that the Priest can SEE:
/// visible + alive (helper), not immune, not Fear-DR-immune. What the scream is
/// DECIDED on — shared by the defensive predicate and the offensive dip cast.
/// Who it lands on is [`scream_victims`]. AoE filtering is the caller's job (R5).
fn scream_targets(ctx: &CombatContext, entity: Entity, my_pos: Vec3, radius: f32) -> Vec<Entity> {
    // Returns just entities (Copy) — this is a per-tick *predicate* helper whose
    // result is usually discarded, so it must not allocate. The pet-aware id is
    // resolved lazily in `fire_psychic_scream`, which only runs on the committed
    // cast.
    ctx.visible_enemies_within(entity, my_pos, radius)
        .into_iter()
        .filter(|info| {
            !ctx.entity_is_immune(info.entity) && !ctx.is_dr_immune(info.entity, DRCategory::Fears)
        })
        .map(|info| info.entity)
        .collect()
}

/// Every fear-eligible enemy the scream LANDS on: within `radius` of `my_pos`,
/// seen or not (`area_victims` — an area does not aim, so a stealthed Rogue in
/// it is feared, and the Fear reveals it), not immune, not Fear-DR-immune.
fn scream_victims<'c>(
    ctx: &'c CombatContext,
    team: u8,
    my_pos: Vec3,
    radius: f32,
) -> Vec<&'c CombatantInfo> {
    ctx.area_victims(team, my_pos, radius)
        .into_iter()
        .filter(|info| {
            !ctx.entity_is_immune(info.entity) && !ctx.is_dr_immune(info.entity, DRCategory::Fears)
        })
        .collect()
}

/// Apply Psychic Scream: record the choice, spend GCD/mana/cooldown, queue Fear
/// on each of its [`scream_victims`] (same-frame CC visible), and log. The
/// caller decided it on a non-empty `scream_targets` and checked readiness.
#[allow(clippy::too_many_arguments)]
fn fire_psychic_scream(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    scream_def: &AbilityConfig,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    cleared: Cleared,
    same_frame_cc_queue: &mut Vec<(Entity, Aura)>,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) {
    builder.choose(cleared, None, true);

    // Self-centered AoE burst visual. The marker is spawned in both modes (like
    // DispelBurst); the mesh + animation are attached only by the
    // graphical-only systems in states/mod.rs, so headless is unaffected.
    commands.spawn((
        ScreamBurst {
            caster: entity,
            lifetime: 0.6,
            initial_lifetime: 0.6,
        },
        PlayMatchEntity,
    ));
    combatant.current_mana -= scream_def.mana_cost;
    combatant.start_cooldown(AbilityType::PsychicScream);
    combatant.global_cooldown = GCD;

    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Psychic Scream",
        None,
        "casts",
    );

    let fear_duration = scream_def
        .applies_aura
        .as_ref()
        .map(|a| a.duration)
        .unwrap_or(0.0);
    let caster_id = combatant_id(combatant.team, combatant.slot, combatant.class);
    let victims = scream_victims(ctx, combatant.team, my_pos, scream_def.range);
    for victim in &victims {
        // Resolve the pet-aware id here (committed cast only, not per predicate
        // tick).
        let target_id = victim.log_id();
        if let Some(aura_pending) = AuraPending::from_ability(victim.entity, entity, scream_def) {
            same_frame_cc_queue.push((victim.entity, aura_pending.aura.clone()));
            commands.spawn(aura_pending);
        }

        let message = format!(
            "{}'s Psychic Scream fears {} ({:.1}s)",
            caster_id, target_id, fear_duration
        );
        combat_log.log_crowd_control(
            caster_id.clone(),
            target_id,
            "Fear".to_string(),
            fear_duration,
            message,
        );
    }

    info!(
        "Team {} {} casts Psychic Scream! (AOE fear) - {} enemies feared",
        combatant.team,
        combatant.class.name(),
        victims.len()
    );
}

/// Whether a critical heal holds Psychic Scream this tick, traced
/// `"critical heal pending"` when it does. Both screams sit above Flash Heal
/// (the defensive one at priority 3, the dip's at 2.5), so without this hold
/// either would burn a GCD and delay a life-saving heal, breaking the
/// critical-heal-wins invariant (see `try_flash_heal`); the scream still fires
/// next GCD. Only a dying ally (the Priest included) the heal REACHES — range,
/// then sight — holds it: one behind cover is the medic walk's to reach, and no
/// heal can land on it yet.
fn held_for_critical_heal(
    ctx: &CombatContext,
    shared: &SharedMovementConfig,
    my_pos: Vec3,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let pending = ctx
        .lowest_health_ally_in_reach(shared.urgency_hp_threshold, shared.heal_range, my_pos)
        .is_ok();
    if pending {
        builder.reject(
            AbilityType::PsychicScream,
            RejectionReason::PreconditionUnmet {
                note: "critical heal pending".into(),
            },
        );
    }
    pending
}

/// Offensive dip cast (U4): on dip arrival, fire Psychic Scream as a
/// self-centered AoE. The dip target only drove the walk — the cast fears every
/// fear-eligible enemy in radius (the enemy healer plus anyone else caught).
/// Readiness is re-checked (mana/cooldown can shift across the walk); the
/// pressured gate is intentionally absent (a dip runs only when NOT pressured).
/// A critical heal the Priest can land holds it, as it holds the defensive
/// scream ([`held_for_critical_heal`]). A dying TEAMMATE never gets that far
/// in practice: the dip aborts for one, in reach or not
/// (`scream_dip_should_abort`), the same tick, before this runs. So the hold
/// is what keeps the Priest's OWN critical heal ahead of the scream. Returns
/// true iff the scream fired (≥1 enemy in radius).
fn try_dip_psychic_scream(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    shared: &SharedMovementConfig,
    same_frame_cc_queue: &mut Vec<(Entity, Aura)>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let scream = AbilityType::PsychicScream;
    let scream_def = abilities.get_unchecked(&scream);

    let opts = PreCastOpts::default();
    let cleared = match cast_gate(
        scream, scream_def, combatant, my_pos, auras, None, ctx, opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(scream, reason);
            return false;
        }
    };

    if held_for_critical_heal(ctx, shared, my_pos, builder) {
        return false;
    }

    let targets = scream_targets(ctx, entity, my_pos, scream_def.range);
    if targets.is_empty() {
        builder.reject(scream, RejectionReason::NoValidTarget);
        return false;
    }

    fire_psychic_scream(
        commands,
        combat_log,
        scream_def,
        entity,
        combatant,
        my_pos,
        cleared,
        same_frame_cc_queue,
        ctx,
        builder,
    );
    true
}

/// Try to cast Power Word: Fortitude on an unbuffed ally.
fn try_fortitude(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    fortified_this_frame: &mut HashSet<Entity>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::PowerWordFortitude;
    let def = abilities.get_unchecked(&ability);

    let mut unbuffed_ally: Option<(Entity, Vec3)> = None;
    let mut occluded = false;

    for (ally_entity, info) in ctx.combatants.iter() {
        // A cycloned ally takes no buff (`CombatContext::is_cycloned`).
        if info.team != combatant.team
            || info.current_health <= 0.0
            || info.is_pet
            || ctx.is_cycloned(*ally_entity)
        {
            continue;
        }
        let has_fortitude = ctx
            .active_auras
            .get(ally_entity)
            .map(|auras| {
                auras
                    .iter()
                    .any(|a| a.holds_type_slot(AuraType::MaxHealthIncrease))
            })
            .unwrap_or(false);
        if has_fortitude {
            continue;
        }
        if fortified_this_frame.contains(ally_entity) {
            continue;
        }
        // An ally in range but out of sight yields to the next one in sight.
        if super::sight_blocks(ctx, def.range, my_pos, info.position) {
            occluded = true;
            continue;
        }
        unbuffed_ally = Some((*ally_entity, info.position));
        break;
    }

    let Some((buff_target, target_pos)) = unbuffed_ally else {
        let reason = if occluded {
            RejectionReason::LosBlocked
        } else {
            RejectionReason::NoValidTarget
        };
        builder.reject(
            ability,
            unreached_reason(
                reason,
                ability,
                def,
                combatant,
                my_pos,
                auras,
                ctx,
                PreCastOpts::default(),
            ),
        );
        return false;
    };

    let opts = PreCastOpts::default();
    let cleared = match cast_gate(
        ability,
        def,
        combatant,
        my_pos,
        auras,
        Some((buff_target, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ability, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(buff_target), true);

    combatant.current_mana -= def.mana_cost;
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&buff_target).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Power Word: Fortitude",
        target_tuple,
        "casts",
    );

    if let Some(aura_pending) = AuraPending::from_ability(buff_target, entity, def) {
        commands.spawn(aura_pending);
    }

    fortified_this_frame.insert(buff_target);

    info!(
        "Team {} {} casts Power Word: Fortitude on ally",
        combatant.team,
        combatant.class.name()
    );

    true
}

/// Try to cast Power Word: Shield on an ally.
fn try_power_word_shield(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    shielded_this_frame: &mut HashSet<Entity>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let pw_shield = AbilityType::PowerWordShield;
    let pw_shield_def = abilities.get_unchecked(&pw_shield);

    if combatant.current_mana < pw_shield_def.mana_cost {
        builder.reject(
            pw_shield,
            RejectionReason::InsufficientMana {
                have: combatant.current_mana,
                need: pw_shield_def.mana_cost,
            },
        );
        return false;
    }

    let mut best_candidate: Option<(Entity, Vec3, f32)> = None;
    let mut occluded = false;

    for (ally_entity, info) in ctx.combatants.iter() {
        if info.team != combatant.team || info.current_health <= 0.0 || info.is_pet {
            continue;
        }
        // A cycloned ally takes no shield (`CombatContext::is_cycloned`).
        if ctx.is_cycloned(*ally_entity) {
            continue;
        }
        let ally_auras = ctx.active_auras.get(ally_entity);
        let has_weakened_soul = ally_auras.is_some_and(|auras| {
            auras
                .iter()
                .any(|a| a.effect_type == AuraType::WeakenedSoul)
        });
        let has_pw_shield = ally_auras.is_some_and(|auras| {
            auras.iter().any(|a| {
                a.effect_type == AuraType::Absorb && a.ability_name == "Power Word: Shield"
            })
        });
        let shielded_this_frame_check = shielded_this_frame.contains(ally_entity);

        if has_weakened_soul || has_pw_shield || shielded_this_frame_check {
            continue;
        }

        let hp_percent = info.current_health / info.max_health;
        let is_full_hp = hp_percent >= 1.0;
        let is_below_threshold = hp_percent < 0.7;

        // An ally in range but out of sight is dropped before ranking, so it
        // yields to the best candidate in sight.
        if (is_full_hp || is_below_threshold)
            && super::sight_blocks(ctx, pw_shield_def.range, my_pos, info.position)
        {
            occluded = true;
            continue;
        }

        if is_full_hp || is_below_threshold {
            match best_candidate {
                None => best_candidate = Some((*ally_entity, info.position, hp_percent)),
                Some((_, _, best_percent)) if hp_percent < best_percent => {
                    best_candidate = Some((*ally_entity, info.position, hp_percent));
                }
                _ => {}
            }
        }
    }

    let Some((shield_entity, target_pos, _)) = best_candidate else {
        let reason = if occluded {
            RejectionReason::LosBlocked
        } else {
            RejectionReason::NoValidTarget
        };
        builder.reject(
            pw_shield,
            unreached_reason(
                reason,
                pw_shield,
                pw_shield_def,
                combatant,
                my_pos,
                auras,
                ctx,
                PreCastOpts::default(),
            ),
        );
        return false;
    };

    let opts = PreCastOpts::default();
    let cleared = match cast_gate(
        pw_shield,
        pw_shield_def,
        combatant,
        my_pos,
        auras,
        Some((shield_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(pw_shield, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(shield_entity), true);

    combatant.current_mana -= pw_shield_def.mana_cost;
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&shield_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Power Word: Shield",
        target_tuple,
        "casts",
    );

    // Absorb scales with the Priest's effective spell power (base + gear +
    // aura bonuses) via magnitude_coefficient — same stat the heals use.
    let effective_sp = combatant.spell_power + get_spell_power_bonus(auras);
    if let Some(aura_pending) =
        AuraPending::from_ability_scaled(shield_entity, entity, pw_shield_def, effective_sp)
    {
        commands.spawn(aura_pending);
    }

    commands.spawn(AuraPending {
        target: shield_entity,
        aura: Aura {
            effect_type: AuraType::WeakenedSoul,
            duration: WEAKENED_SOUL_DURATION,
            magnitude: 0.0,
            break_on_damage_threshold: -1.0,
            accumulated_damage: 0.0,
            tick_interval: 0.0,
            time_until_next_tick: 0.0,
            caster: Some(entity),
            damage_mods: Default::default(),
            ability_name: "Weakened Soul".to_string(),
            fear_direction: (0.0, 0.0),
            fear_direction_timer: 0.0,
            spell_school: None,
            applied_this_frame: false,
            backlash_damage: None,
            dr_category_override: None,
            dispel_type: DispelType::Auto,
            compound: None,
            source_item: None,
            source_talent: None,
            next_cast: None,
            leech: None,
            stacks: None,
            bloom: None,
        },
    });

    // The Holy launch on the Priest's hands (client kit 270). PW:S never has a
    // `CastingState`, so the marker is its only route to a caster gesture.
    // Spawned on the committed-use branch in BOTH modes (headless never reads
    // it; the match-exit `PlayMatchEntity` sweep reclaims it), per
    // `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: Some(shield_entity),
            ability: pw_shield,
            is_crit: false,
        },
        PlayMatchEntity,
    ));

    shielded_this_frame.insert(shield_entity);

    true
}

/// Try to cast Dispel Magic on an ally with a dispellable debuff.
/// Delegates to the shared `try_dispel_ally()` in `class_ai/mod.rs`, which
/// emits its own reject/choose events to the builder.
fn try_dispel_magic(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    min_priority: i32,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    super::try_dispel_ally(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        min_priority,
        AbilityType::DispelMagic,
        "[DISPEL]",
        "Dispel Magic",
        CharacterClass::Priest,
        builder,
    )
}

/// Flash Heal's trigger: the lowest ally in reach below this health fraction
/// is healed before Mind Blast or a maintenance dispel.
pub const FLASH_HEAL_HP: f32 = 0.9;

/// Try to cast Flash Heal on the lowest HP ally.
///
/// Cast-vs-move urgency (R7/AE1): while `escape_defer` is `Some(threshold)`
/// (a live ESCAPE window) and the would-be heal target's HP fraction is
/// ABOVE the threshold, the heal is deferred — Flash Heal locks movement for
/// its whole cast, which would freeze the Priest mid-escape and waste the
/// window. At or below the threshold the heal fires normally (critical heals
/// always win, even at the cost of the window).
fn try_flash_heal(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    escape_defer: Option<f32>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::FlashHeal;
    let def = abilities.get_unchecked(&ability);

    // Reach (range, then sight) filters before health ranks: an occluded
    // lowest ally yields to the lowest one in sight.
    let target_info = match ctx.lowest_health_ally_in_reach(FLASH_HEAL_HP, def.range, my_pos) {
        Ok(info) => info,
        Err(reason) => {
            builder.reject(
                ability,
                unreached_reason(
                    reason,
                    ability,
                    def,
                    combatant,
                    my_pos,
                    auras,
                    ctx,
                    PreCastOpts::default(),
                ),
            );
            return false;
        }
    };
    let heal_target = target_info.entity;
    let target_pos = target_info.position;

    if let Some(threshold) = escape_defer {
        if target_info.health_pct() > threshold {
            builder.reject(
                ability,
                RejectionReason::PreconditionUnmet {
                    note: "dip/escape/dispel/medic walk live: non-critical heal deferred"
                        .to_string(),
                },
            );
            return false;
        }
    }

    let opts = PreCastOpts::default();
    let cleared = match cast_gate(
        ability,
        def,
        combatant,
        my_pos,
        auras,
        Some((heal_target, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ability, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(heal_target), false);

    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(ability, heal_target, cast_time));

    let target_tuple = ctx.combatants.get(&heal_target).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} starts casting {} on ally",
        combatant.team,
        combatant.class.name(),
        def.name
    );

    true
}

/// Try to cast Mind Blast on the current target.
///
/// Deferred outright while an ESCAPE window is live (`escape_defer` is
/// `Some`): Mind Blast is a movement-locking cast and is never critical, so
/// letting it fire after a deferred Flash Heal would freeze the Priest
/// mid-escape anyway — defeating the deferral one priority rung above it.
fn try_mind_blast(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    escape_defer: Option<f32>,
    target: Option<Entity>,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::MindBlast;
    let def = abilities.get_unchecked(&ability);

    if escape_defer.is_some() {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: "dip/escape/dispel/medic walk live: movement-locking cast deferred"
                    .to_string(),
            },
        );
        return false;
    }

    let Some(target_entity) = target else {
        builder.reject(ability, RejectionReason::NoValidTarget);
        return false;
    };

    let Some(target_info) = ctx.combatants.get(&target_entity) else {
        builder.reject(ability, RejectionReason::NoValidTarget);
        return false;
    };

    let target_pos = target_info.position;

    let opts = PreCastOpts {
        check_friendly_cc: true,
        check_target_immune: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        ability,
        def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ability, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), false);

    combatant.start_cooldown(ability);
    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(ability, target_entity, cast_time));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} starts casting {} on enemy",
        combatant.team,
        combatant.class.name(),
        def.name
    );

    true
}

/// The bar for a maintenance Dispel Magic (roots, DoTs and the like) — the
/// rung below Flash Heal. A debuff worth this much on a teammate is a dispel
/// the Priest owes.
const MAINTENANCE_DISPEL_PRIORITY: i32 = 50;

/// What a healing Priest still owes its team before Shadow Word: Pain, if
/// anything: the reason the DoT waits, or `None` when the Priest is idle.
///
/// - **A heal**: a living teammate (the Priest included) below Flash Heal's
///   trigger, [`FLASH_HEAL_HP`], wherever it stands. One out of reach is owed
///   all the same — the medic walk is rounding cover to reach it.
/// - **A dispel**: a teammate carrying a debuff Dispel Magic takes at the
///   maintenance bar or above, in reach or not (the dispel walk's).
///
/// Crowd control is not asked here: the defensive Scream and the Peel step sit
/// above Shadow Word: Pain in the chain, so whenever one can go it has.
fn shadow_word_pain_held(
    ctx: &CombatContext,
    abilities: &AbilityBook,
    my_team: u8,
    my_pos: Vec3,
) -> Option<&'static str> {
    if !ctx.is_team_healthy(FLASH_HEAL_HP, my_pos) {
        return Some("a heal is owed: a teammate is below Flash Heal's trigger");
    }
    let dispel = AbilityType::DispelMagic;
    let scan = super::scan_ally_dispel(
        ctx,
        dispel,
        my_team,
        my_pos,
        abilities.get_unchecked(&dispel).range,
        MAINTENANCE_DISPEL_PRIORITY,
    );
    if scan.target.is_some() || scan.nearest_out_of_range.is_some() || scan.los_blocked {
        return Some("a dispel is owed: a teammate carries a debuff Dispel Magic takes");
    }
    None
}

/// Shadow Word: Pain on the kill target — a healing Priest's idle cast, the
/// slot its wand fills (user ruling, 2026-10-29). It sits at the foot of the
/// chain, so every heal, dispel and crowd control the Priest can cast goes
/// first, and [`shadow_word_pain_held`] holds it while one is owed but cannot
/// be cast yet. It keeps the DoT up: never recast while its own is ticking.
///
/// `TeamPlan` only: under `Legacy` it is not in the Priest's chain at all, not
/// even as a rejected candidate, so `Legacy` matches and their traces are
/// unchanged. (A Shadowform Priest's damage rotation, AS-413, uses it as a
/// core DoT instead.)
fn try_shadow_word_pain(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    if !ctx.ai_profile.is_team_plan() {
        return false;
    }
    let ability = AbilityType::ShadowWordPain;

    if let Some(note) = shadow_word_pain_held(ctx, abilities, combatant.team, my_pos) {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: note.to_string(),
            },
        );
        return false;
    }

    cast_shadow_word_pain(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, builder,
    )
}

/// Shadow Word: Pain on the unit's target, kept up: never recast while its own
/// is ticking. The cast itself, behind whichever rule decides it is time — a
/// healing Priest's idle slot ([`try_shadow_word_pain`]), or a Shadowform
/// Priest's core DoT ([`decide_shadow_priest_action`]).
fn cast_shadow_word_pain(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::ShadowWordPain;
    let def = abilities.get_unchecked(&ability);

    let Some((target, target_pos)) = combatant
        .target
        .and_then(|t| ctx.combatants.get(&t))
        .filter(|info| info.is_alive)
        .map(|info| (info.entity, info.position))
    else {
        builder.reject(ability, RejectionReason::NoValidTarget);
        return false;
    };

    let own_ticking = ctx.active_auras.get(&target).is_some_and(|target_auras| {
        target_auras
            .iter()
            .any(|a| a.ability_name == def.name && a.caster == Some(entity))
    });
    if own_ticking {
        builder.reject(ability, RejectionReason::AlreadyApplied);
        return false;
    }

    let opts = PreCastOpts {
        check_friendly_cc: true,
        check_target_immune: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        ability,
        def,
        combatant,
        my_pos,
        auras,
        Some((target, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ability, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target), true);

    combatant.current_mana -= def.mana_cost;
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&target).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        target_tuple,
        "casts",
    );

    if let Some(pending) = AuraPending::from_ability(target, entity, def) {
        commands.spawn(pending);
    }

    // The Shadow hands on the Priest (client kit 218, AS-449). Shadow Word: Pain
    // has no `CastingState`, so the marker is its only route to a caster
    // gesture. Spawned on the committed-use branch in BOTH modes (headless
    // never reads it; the match-exit `PlayMatchEntity` sweep reclaims it),
    // per `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: Some(target),
            ability,
            is_crit: false,
        },
        PlayMatchEntity,
    ));

    true
}

/// Minimum enemy-healer mana for a Mana Burn cast to be worth the GCDs.
/// Deliberately BELOW the cheapest enemy heal cost (~18-25): keeping a
/// near-broke healer under one heal's cost is the lockout win condition —
/// pressured healers live near-zero on the 1.0/s trickle, so waiting for a
/// "full bar worth burning" means never burning at all.
const MANA_BURN_MIN_TARGET_MANA: f32 = 10.0;

/// Stand this far inside Mana Burn's max range so drift between decide ticks
/// doesn't flicker the cast in and out of OutOfRange.
const MANA_BURN_RANGE_BUFFER: f32 = 2.0;

/// Health floor for a burn: only surplus GCDs — 0.90 is Flash Heal's own
/// trigger threshold, so this rung sitting above Flash Heal cannot steal a
/// needed heal. The same whether or not the enemy healer is locked: a burn
/// can never break crowd control, and burned mana stays burned after the
/// lock ends, so a lock adds nothing a burn could spend.
const MANA_BURN_HEALTH_FLOOR: f32 = 0.90;

/// Cast/attack-preventing CC on an entity: crowd control that HOLDS it
/// ([`holds`](super::holds) — a stun, a fear, a polymorph, an incapacitate, a
/// cyclone; never a root, since a rooted caster still casts). The same set
/// `situation::locks_healer` is, read from the same predicate, so a cycloned
/// attacker is as harmless here as a feared one.
fn attack_prevented_by_cc(ctx: &CombatContext, entity: Entity) -> bool {
    ctx.active_auras
        .get(&entity)
        .is_some_and(|auras| auras.iter().any(|a| super::holds(a.effect_type)))
}

/// Any living, visible enemy currently targeting `entity` AND able to act on
/// it — the ranged-train detection the PRESSURED proximity trigger cannot see
/// (a Shaman chain-casting from 30yd never enters danger_radius). An enemy in
/// attack-preventing CC is exempt: a feared Warrior still nominally targets
/// the Priest, but the burn window his fear creates is exactly when to cast.
fn any_enemy_focusing(entity: Entity, my_team: u8, ctx: &CombatContext) -> bool {
    ctx.combatants.iter().any(|(e, info)| {
        info.team != my_team
            && info.is_alive
            && info.target == Some(entity)
            && !attack_prevented_by_cc(ctx, *e)
    })
}

/// The Mana Burn positioning window: `Some(enemy healer position)` when the
/// cheap burn preconditions hold — enemy healer alive with mana worth
/// burning, no stealthed enemy, nobody focusing us, team healthy. Shared by
/// the FREE formation burn-pull (position toward the window) and mirrored by
/// `try_mana_burn`'s authoritative cast gates.
fn mana_burn_pull_target(
    entity: Entity,
    combatant: &Combatant,
    ctx: &CombatContext,
) -> Option<Vec3> {
    let healer = ctx.enemy_healer()?;
    let info = ctx.combatants.get(&healer)?;
    if info.current_mana < MANA_BURN_MIN_TARGET_MANA {
        return None;
    }
    if ctx.enemy_hidden() {
        return None;
    }
    if any_enemy_focusing(entity, combatant.team, ctx) {
        return None;
    }
    Some(info.position)
}

/// Try to cast Mana Burn — a Shadow spell that destroys mana on the enemy
/// healer (mana pressure win condition; see priest-mana-burn design notes).
///
/// Targets `ctx.enemy_healer()` directly, NOT `combatant.target`: the kill
/// target is usually a DPS, but mana pressure only converts against the class
/// whose mana gates the enemy team's survival. Deliberately does NOT check
/// friendly CC on the target — Mana Burn deals no damage, so burning a feared
/// or screamed healer cannot break the CC.
///
/// Spends surplus GCDs only: it holds while any ally is below
/// `MANA_BURN_HEALTH_FLOOR`, Flash Heal's own trigger, so the heal rung
/// below it keeps every GCD a heal needs.
///
/// The escape/pressured/focus/stealth gates protect the STANDSTILL of a
/// hard cast (sweeps proved a Priest rooted mid-burn dies to ranged trains
/// and stealth openers), so they apply only when `cast_time > 0` — an
/// instant burn locks nothing and weaves safely between heals.
fn try_mana_burn(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    escape_defer: Option<f32>,
    pressured: bool,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::ManaBurn;
    let def = abilities.get_unchecked(&ability);

    // Movement-lock protections — hard casts only (see doc comment).
    if def.cast_time > 0.0 {
        if escape_defer.is_some() {
            builder.reject(
                ability,
                RejectionReason::PreconditionUnmet {
                    note: "dip/escape/dispel/medic walk live: movement-locking cast deferred"
                        .to_string(),
                },
            );
            return false;
        }

        // Under PRESSURED the posture machine needs the legs. Burn only from
        // comfortable (FREE) windows.
        if pressured {
            builder.reject(
                ability,
                RejectionReason::PreconditionUnmet {
                    note: "pressured: movement-locking cast deferred".to_string(),
                },
            );
            return false;
        }

        // Focus gate: PRESSURED only sees proximity threats (danger_radius),
        // so a ranged train — a Shaman chain-casting Lightning Bolt from 30yd
        // — leaves the Priest nominally FREE while standing still for a long
        // cast is lethal exposure. If any living enemy has us as their
        // target, don't hard-cast.
        if any_enemy_focusing(entity, combatant.team, ctx) {
            builder.reject(
                ability,
                RejectionReason::PreconditionUnmet {
                    note: "enemy focus on self: movement-locking cast deferred".to_string(),
                },
            );
            return false;
        }
    }

    // Stealth gate: a stealthed enemy has no visible target, so the focus
    // gate can't see the opener coming — and a Priest standing still in a
    // long cast is the ideal Cheap Shot victim. Don't hard-cast while an
    // enemy is unaccounted for. (Hard casts only, like the gates above.)
    if def.cast_time > 0.0 && ctx.enemy_hidden() {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: "stealthed enemy unaccounted for: movement-locking cast deferred".to_string(),
            },
        );
        return false;
    }

    // Surplus GCDs only (the rung sits ABOVE Flash Heal): a team below
    // Flash Heal's own trigger gets the heal.
    if !ctx.is_team_healthy(MANA_BURN_HEALTH_FLOOR, my_pos) {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: "no surplus GCD: team not topped".to_string(),
            },
        );
        return false;
    }

    cast_mana_burn(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, builder,
    )
}

/// Mana Burn on the enemy healer (`ctx.enemy_healer()`, a ROLE: never an
/// enemy Shadowform Priest), when it has mana worth burning. The cast itself,
/// behind whichever rule decides it is time — a healing Priest's surplus GCD
/// ([`try_mana_burn`]) or a Shadowform Priest's rotation.
fn cast_mana_burn(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::ManaBurn;
    let def = abilities.get_unchecked(&ability);

    let Some(target_entity) = ctx.enemy_healer() else {
        builder.reject(ability, RejectionReason::NoValidTarget);
        return false;
    };

    let Some(target_info) = ctx.combatants.get(&target_entity) else {
        builder.reject(ability, RejectionReason::NoValidTarget);
        return false;
    };

    if target_info.current_mana < MANA_BURN_MIN_TARGET_MANA {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: "enemy healer mana too low to burn".to_string(),
            },
        );
        return false;
    }

    let target_pos = target_info.position;

    let opts = PreCastOpts {
        check_friendly_cc: false, // no damage — cannot break friendly CC
        check_target_immune: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        ability,
        def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ability, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), false);

    combatant.start_cooldown(ability);
    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(ability, target_entity, cast_time));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} starts casting {} on enemy healer",
        combatant.team,
        combatant.class.name(),
        def.name
    );

    true
}

// ============================================================================
// Posture evaluation (healer movement AI — U6: FREE/PRESSURED, U7: ESCAPE)
// ============================================================================

/// ESCAPE window math (R7) lives in [`super::healer_postures`] (shared with
/// the Paladin). Re-exported here so the public `class_ai::priest::` path —
/// and the `escape_window_math` probe suite that imports it — keeps working.
pub use super::healer_postures::{escape_distance_gained, escape_window};

// FREE-directive tuning (formation_shift_threshold / formation_deadzone /
// directive_refresh_margin) is data-driven via `movement.priest` — see
// `PriestMovementConfig` in movement_config.rs and the priest block in
// assets/config/movement.ron (RON-first policy).

/// Per-target Psychic Scream dip eligibility (mirrors `hoj_target_eligible`,
/// keyed to Fear-DR): alive enemy non-pet, not immune, not Fear-DR-immune —
/// and seen, which `ctx.combatants` guarantees for any entry it holds.
fn scream_dip_target_eligible(ctx: &CombatContext, my_team: u8, target: Entity) -> bool {
    let Some(info) = ctx.combatants.get(&target) else {
        return false;
    };
    info.team != my_team
        && info.current_health > 0.0
        && !info.is_pet
        && !ctx.entity_is_immune(target)
        && !ctx.is_dr_immune(target, DRCategory::Fears)
}

/// Enemies the Priest's team is actively attacking — the `target` of every
/// living non-pet ally (excluding self), i.e. the team's kill target(s). The
/// offensive dip must NOT fear one of these: the team's own damage on a feared
/// enemy breaks the ~100-damage Fear instantly, so dipping to fear the target
/// the team is killing is self-defeating (it scatters the kill and pulls the
/// Priest out of position for nothing). Respecting this is the team
/// coordination the dip needs — fear the enemy healer only when the team is
/// committing elsewhere (e.g. kill_target is a DPS), so the fear actually buys
/// a kill window. `BTreeSet` keeps iteration deterministic.
fn team_focus(ctx: &CombatContext, entity: Entity) -> std::collections::BTreeSet<Entity> {
    ctx.alive_allies()
        .into_iter()
        .filter(|a| a.entity != entity && !a.is_pet)
        .filter_map(|a| a.target)
        .collect()
}

/// Nearest fear-eligible enemy healer within `reach` that the team is NOT
/// killing (mirrors `dip_target_candidate`, plus the kill-target guard). Drives
/// only the dip walk goal; the self-centered AoE cast on arrival fears every
/// enemy in radius, not just this target.
fn scream_dip_target_candidate(
    ctx: &CombatContext,
    my_team: u8,
    my_pos: Vec3,
    reach: f32,
    focused: &std::collections::BTreeSet<Entity>,
) -> Option<Entity> {
    ctx.alive_enemies()
        .into_iter()
        .filter(|e| e.is_healer())
        .filter(|e| !focused.contains(&e.entity)) // respect the kill target
        .filter(|e| scream_dip_target_eligible(ctx, my_team, e.entity))
        .filter(|e| my_pos.distance(e.position) <= reach)
        .min_by(|a, b| {
            my_pos
                .distance(a.position)
                .partial_cmp(&my_pos.distance(b.position))
                .unwrap()
        })
        .map(|e| e.entity)
}

/// DIP entry predicate (U4, mirrors `evaluate_dip_entry`): scream ready (the
/// rotation `pre_cast_ok` gate), no teammate in trouble (deferral — any living
/// non-pet teammate below `healing_heavy_hp` blocks the dip so the Priest heals
/// instead), the anchor teammate not CC'd, and an eligible enemy healer within
/// `scream radius + dip_budget × effective speed`. Returns the dip target.
fn evaluate_scream_dip_entry(
    entity: Entity,
    combatant: &Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    movement: &MovementConfig,
    abilities: &AbilityBook,
) -> Option<Entity> {
    let def = abilities.get_unchecked(&AbilityType::PsychicScream);

    if !pre_cast_ok(
        AbilityType::PsychicScream,
        def,
        combatant,
        my_pos,
        auras,
        None,
        ctx,
        PreCastOpts::default(),
    ) {
        return None;
    }

    // Deferral (R12): aggressive by default, but if any living non-pet team
    // member (self included) is in trouble (below healing_heavy_hp), stay back
    // and heal rather than dip — a low Priest must not walk into the enemy.
    if ctx
        .alive_allies()
        .iter()
        .any(|a| a.health_pct() < movement.priest.healing_heavy_hp)
    {
        return None;
    }
    // The anchor teammate (most-injured ally, excluding self) must not be CC'd
    // mid-walk — it may need us back, and a CC'd anchor can't reposition.
    if let Some(t) = ctx
        .alive_allies()
        .into_iter()
        .filter(|a| a.entity != entity)
        .min_by(|a, b| a.health_pct().partial_cmp(&b.health_pct()).unwrap())
    {
        if ctx.is_ccd(t.entity) {
            return None;
        }
    }

    let reach = def.range
        + movement.priest.dip_budget
            * combatant.base_movement_speed
            * ctx.movement_slow_multiplier(entity);
    // Respect the kill target: never dip to fear an enemy the team is already
    // attacking (the team's damage would break the fear instantly).
    let focused = team_focus(ctx, entity);
    scream_dip_target_candidate(ctx, combatant.team, my_pos, reach, &focused)
}

/// Mid-dip abort (U4, mirrors `dip_should_abort`): budget exceeded, the dip
/// target no longer fear-eligible (dead / immune / DR-immune / stealthed), or a
/// teammate's HP at/below the urgency threshold (abort WITHOUT casting — the
/// heal fires un-deferred the same tick because the abort clears `cast_defer`).
fn scream_dip_should_abort(
    state: &HealerPosture,
    combatant: &Combatant,
    ctx: &CombatContext,
    shared: &SharedMovementConfig,
    now: f32,
) -> bool {
    let Some(target) = state.dip_target else {
        return true; // defensive — DIP always carries a target
    };
    if now >= state.dip_until {
        return true; // budget exceeded
    }
    if !scream_dip_target_eligible(ctx, combatant.team, target) {
        return true; // target dead / immune / DR-immune / unseen
    }
    ctx.alive_allies()
        .into_iter()
        .filter(|a| a.entity != ctx.self_entity)
        .any(|a| a.health_pct() <= shared.urgency_hp_threshold)
}

/// DIP tick (U4, mirrors `paladin_dip_tick`): keep the Entity-goal walk alive
/// for the whole budget; on arrival (dip target within scream radius of me)
/// hand the cast to the ability pass via [`ScreamDipPlan::DipCast`]. The
/// directive expires at the budget deadline, so a CC'd Priest's stale dip walk
/// dies with it (executor-side expiry).
#[allow(clippy::too_many_arguments)]
fn priest_dip_tick(
    commands: &mut Commands,
    abilities: &AbilityBook,
    entity: Entity,
    my_pos: Vec3,
    ctx: &CombatContext,
    state: &mut HealerPosture,
    directive: Option<&MovementDirective>,
    now: f32,
    decision_trace: &mut DecisionTrace,
    transitioned: bool,
    prev: Posture,
) -> ScreamDipPlan {
    let Some(target) = state.dip_target else {
        return ScreamDipPlan::Rotation; // defensive — DIP always carries a target
    };

    let issue = |commands: &mut Commands| {
        commands.entity(entity).try_insert(MovementDirective {
            goal: MovementGoal::Entity(target),
            expires: state.dip_until,
            committed_until: state.dip_until,
        });
    };

    if transitioned {
        issue(commands);
        // DipEnter carries the goal entity (enemy healer) via the target view.
        if let Some(mut builder) =
            start_movement_event_with_target(decision_trace, ctx, target, my_pos)
        {
            builder.transition(
                prev.into(),
                TracePosture::Dip,
                MovementTrigger::DipEnter,
                MovementGoalKind::Entity,
            );
            builder.finish();
        }
    } else if directive.is_none() {
        // Defensive re-issue (directive died across a short CC) — not a decision.
        issue(commands);
    }

    // Arrival: dip target within scream radius → command the AoE cast. The
    // ability pass re-checks readiness (try_dip_psychic_scream) and on success
    // installs `completed_state` (DipComplete → FREE).
    let def = abilities.get_unchecked(&AbilityType::PsychicScream);
    let in_range = ctx
        .combatants
        .get(&target)
        .is_some_and(|t| my_pos.distance(t.position) <= def.range);
    if in_range {
        let mut completed = *state;
        completed.posture = Posture::Free;
        completed.since = now;
        completed.hold_until = 0.0;
        completed.anchor = None;
        completed.dip_target = None;
        completed.dip_until = 0.0;
        completed.last_direction = None;
        completed.last_point = None;
        completed.formation.forget();
        ScreamDipPlan::DipCast {
            target,
            completed_state: Box::new(completed),
        }
    } else {
        ScreamDipPlan::Rotation
    }
}

/// Evaluate the Priest's movement posture (FREE/PRESSURED/ESCAPE) and
/// issue/refresh a [`MovementDirective`] accordingly. Runs at the top of the
/// Priest's decide tick, BEFORE the GCD short-circuit (the GCD locks casts,
/// not legs), and only after gates open (the caller gates on
/// `countdown.gates_opened` — no pre-match directives or trace events).
///
/// R12 is structural: casting Priests never reach this function
/// (`decide_abilities` excludes `CastingState`/`ChannelingState` entities)
/// and `move_to_target` blocks directive execution while casting — posture
/// movement happens in cast gaps and never cancels an in-progress cast.
///
/// Trace emission (R3): posture transitions and committed direction /
/// formation re-commit changes only — never per-tick.
///
/// The plan's `escape_defer` is `Some(urgency_hp_threshold)` while an ESCAPE
/// window, a DIP, a dispel walk or a medic walk is live — the caller threads it into
/// `decide_priest_action`, whose heal priority defers non-critical
/// movement-locking casts meanwhile (R7 cast-vs-move urgency; AE1). `None`
/// otherwise.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_priest_posture(
    commands: &mut Commands,
    entity: Entity,
    combatant: &Combatant,
    my_pos: Vec3,
    ctx: &CombatContext,
    // `abilities` / `auras` are wired for the U4 offensive dip (the dip-entry
    // predicate needs the Psychic Scream def for reach/eligibility and auras
    // for pre_cast_ok). Inert in U3 — the posture machine returns Rotation.
    abilities: &AbilityBook,
    auras: Option<&ActiveAuras>,
    posture: Option<&mut HealerPosture>,
    directive: Option<&MovementDirective>,
    movement: &MovementConfig,
    now: f32,
    decision_trace: &mut DecisionTrace,
) -> PriestMovementPlan {
    // First evaluation inserts the persistent component via Commands
    // (visible to this tick's executor through the existing apply_deferred,
    // and to next tick's query).
    let mut local = HealerPosture::new(now);
    let needs_insert = posture.is_none();
    let state: &mut HealerPosture = match posture {
        Some(p) => p,
        None => &mut local,
    };

    let shared = &movement.shared;

    // --- PRESSURED compound trigger (R6) --- see
    // `healer_postures::compound_pressure_trigger` (shared with the Paladin).
    let trigger = compound_pressure_trigger(entity, ctx);
    // Its onset half: FREE (and a dip) enter PRESSURED only on the onset test,
    // which under `Legacy` gives a closing caster's band width, so a caster at
    // its edge cannot strobe the posture (AS-249).
    let onset = compound_pressure_onset(entity, ctx);

    let prev = state.posture;

    // --- ESCAPE entry window (R7) --- evaluated only while currently
    // PRESSURED with the trigger still live, or with an attacker held in
    // crowd control (no pressure, but a window — AS-496): every visible
    // threat within the danger radius must be movement-impaired
    // (Root/Stun/Incapacitate — Fear excluded by `attacker_escape_window`: a
    // feared attacker self-solves, and a Fear-only window must NOT trigger
    // ESCAPE). One unimpaired proximate threat voids the window; sub-cutoff
    // windows (slow-adjusted) are ignored. See `escape_window` for the full
    // rule set.
    let escape_window_secs = escape_entry_window(
        prev,
        trigger,
        compound_held_attacker(entity, ctx),
        entity,
        my_pos,
        ctx,
        shared,
    );

    // --- DIP abort check (only while mid-dip) --- independent of pressure:
    // the `onset` preemption below outranks it, and under `Legacy` a closing
    // caster can hold the trigger without the onset, so gating on the trigger
    // left the dip running with no budget and no dying-teammate exit (AS-371).
    let dip_aborts =
        prev == Posture::Dip && scream_dip_should_abort(state, combatant, ctx, shared, now);

    // --- DIP entry (FREE only, no pressure): the offensive scream dip ---
    // `Legacy` only: under `TeamPlan` the dip is retired (AS-388). The
    // offensive Scream is the Peel play's step, on an attacker already in
    // range; the defensive Scream and the dip's abort are unchanged.
    let dip_entry = if prev == Posture::Free && !trigger && !ctx.ai_profile.is_team_plan() {
        evaluate_scream_dip_entry(entity, combatant, my_pos, auras, ctx, movement, abilities)
    } else {
        None
    };

    let next = match prev {
        // ESCAPE is committed for the whole window (no re-evaluation churn
        // mid-escape); the window end is an absolute sim-time deadline.
        Posture::Escape if now < state.escape_until => Posture::Escape,
        // Window expired: → PRESSURED if still threatened, else FREE.
        Posture::Escape if trigger => Posture::Pressured,
        Posture::Escape => Posture::Free,
        // An escape window comes first: a held attacker opens one with the
        // trigger down (AS-496).
        Posture::Pressured if escape_window_secs.is_some() => Posture::Escape,
        // Hysteresis: PRESSURED may not relax before `hold_until` even when
        // the trigger momentarily drops (threat hovering at the radius must
        // not strobe the posture). Exiting requires the trigger false.
        Posture::Pressured if !trigger && now >= state.hold_until => Posture::Free,
        Posture::Pressured => Posture::Pressured,
        // DIP (U4): becoming focused preempts UNCONDITIONALLY (→ PRESSURED,
        // never DipAbort — the defensive self-peel takes over). Otherwise the
        // abort conditions apply; else hold the dip.
        Posture::Dip if onset => Posture::Pressured,
        Posture::Dip if dip_aborts => Posture::Free,
        Posture::Dip => Posture::Dip,
        // FREE: pressure first, then the offensive dip opportunity.
        _ if onset => Posture::Pressured,
        _ if dip_entry.is_some() => Posture::Dip,
        _ => Posture::Free,
    };

    let transitioned = next != prev;
    if transitioned {
        state.posture = next;
        state.since = now;
        // A walk out of crowd-control reach belongs to the PRESSURED spell it
        // began in: the next one is a new walk, traced again (AS-362).
        state.cc_walk = false;
        state.last_direction = None;
        state.last_point = None;
        state.formation.forget();
        match next {
            Posture::Pressured => {
                state.hold_until = now + shared.pressured_hold;
                state.dip_target = None;
                state.dip_until = 0.0;
            }
            Posture::Escape => {
                // Hold ESCAPE (and the committed directive, and the heal
                // deferral) until the first impaired attacker breaks free.
                // The anchor and hysteresis floor survive — exiting back to
                // PRESSURED must not restart from scratch.
                state.escape_until = now + escape_window_secs.unwrap_or(0.0);
            }
            Posture::Dip => {
                state.dip_target = dip_entry;
                state.dip_until = now + movement.priest.dip_budget;
                state.hold_until = 0.0;
                state.anchor = None;
            }
            _ => {
                state.hold_until = 0.0;
                state.anchor = None;
                state.dip_target = None;
                state.dip_until = 0.0;
            }
        }

        // Dip → Free is always an abort (DipComplete exits go through the
        // dip-cast path in decide_priest_action). Stop the walk and trace it;
        // free_tick re-commits the formation directive below.
        if prev == Posture::Dip && next == Posture::Free {
            commands.entity(entity).remove::<MovementDirective>();
            if let Some(mut b) = start_movement_event(decision_trace, ctx) {
                b.transition(
                    TracePosture::Dip,
                    TracePosture::Free,
                    MovementTrigger::DipAbort,
                    MovementGoalKind::Entity,
                );
                b.finish();
            }
        }
    }

    let mut scream_dip = ScreamDipPlan::Rotation;
    // Set by a movement that a movement-locking cast would stall: the dispel
    // walk, or a team-solve walk to a teammate owed a dispel.
    let mut cast_defer = false;
    // Medic chase (shared) overrides FREE formation / PRESSURED denial when a
    // dying teammate is occluded — walk around cover to regain sight and heal.
    // The walk wins over a movement-locking cast that is not itself critical:
    // a Flash Heal on a less-hurt ally in sight would root the Priest short of
    // the dying one, so it defers, while a heal on a dying ally in sight fires.
    if let Some(walking) = hunt_station_tick(
        commands,
        entity,
        my_pos,
        next,
        ctx,
        state,
        directive,
        shared,
        now,
        decision_trace,
    ) {
        // A healer holding a station in its team's hunt (`TeamPlan`'s Hunt
        // play): the one positioning authority while it lasts, and casts that
        // would root it short of the station wait until it is there.
        if walking {
            cast_defer = true;
        }
    } else if let Some(ally) =
        medic_chase_override(entity, my_pos, next, ctx, shared, state, directive, now)
    {
        medic_chase_tick(
            commands,
            entity,
            my_pos,
            ally,
            state,
            directive,
            shared,
            now,
            decision_trace,
            ctx,
        );
        cast_defer = true;
    } else if let Some(step) = dispel_chase_override(
        abilities,
        entity,
        my_pos,
        combatant.current_mana,
        next,
        ctx,
        AbilityType::DispelMagic,
        state,
    ) {
        // Dispel walk (AS-187, the Paladin's AS-180 walk): a teammate held in
        // urgent crowd control Dispel Magic removes is beyond its range or out
        // of sight — walk until the rotation's urgent Dispel Magic reaches it,
        // then hold there until it lands. Not while silenced or Holy-locked,
        // nor while another teammate is dying. Non-critical casts defer
        // meanwhile, exactly as during a dip: a Flash Heal roots the Priest for
        // its whole cast, and back-to-back casts would hold it out of reach
        // while its teammate's CC runs.
        dispel_walk_tick(
            commands,
            entity,
            my_pos,
            step,
            state,
            directive,
            shared,
            now,
            decision_trace,
            ctx,
        );
        cast_defer = true;
    } else {
        // Sight regained / ally in Dispel Magic's reach and dispelled (or the
        // ally recovered, was freed, or died): drop the walk so the normal
        // tick re-anchors.
        release_ally_walk(commands, entity, state);
        match next {
            Posture::Escape => escape_tick(
                commands,
                entity,
                my_pos,
                ctx,
                state,
                directive,
                shared,
                &movement.priest.weights,
                decision_trace,
                transitioned,
                prev,
                MovementTrigger::EscapeWindowOpen,
                shared.danger_radius,
                false,
            ),
            Posture::Pressured => {
                cast_defer = pressured_tick(
                    commands,
                    abilities,
                    entity,
                    combatant,
                    my_pos,
                    ctx,
                    state,
                    directive,
                    movement,
                    now,
                    decision_trace,
                    transitioned,
                    prev,
                );
            }
            Posture::Dip => {
                scream_dip = priest_dip_tick(
                    commands,
                    abilities,
                    entity,
                    my_pos,
                    ctx,
                    state,
                    directive,
                    now,
                    decision_trace,
                    transitioned,
                    prev,
                );
            }
            _ => free_tick(
                commands,
                abilities,
                entity,
                combatant,
                my_pos,
                ctx,
                state,
                directive,
                movement,
                now,
                decision_trace,
                transitioned,
                prev,
            ),
        }
    }

    if needs_insert {
        commands.entity(entity).try_insert(*state);
    }

    // Cast-vs-move urgency: a live ESCAPE window, a DIP, a dispel walk or a
    // medic walk defers non-critical movement-locking casts (an undeferred heal mid-walk would
    // stall it).
    let escape_defer = if cast_defer || matches!(state.posture, Posture::Escape | Posture::Dip) {
        Some(shared.urgency_hp_threshold)
    } else {
        None
    };

    PriestMovementPlan {
        escape_defer,
        scream_dip,
        pressured: trigger,
    }
}

/// PRESSURED tick: thin wrapper over [`healer_pressured_tick_shared`] with the
/// Priest's scorer weights, the kill target as the wand-pull source, and no
/// retreat band (`fallback_range = None` — the Priest scores a repulsion step
/// every re-evaluation rather than parking at a band like the Paladin).
/// Returns whether a team-solve walk toward a teammate owed a Dispel Magic
/// drives the position this tick (`TeamPlan` only).
#[allow(clippy::too_many_arguments)]
fn pressured_tick(
    commands: &mut Commands,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &Combatant,
    my_pos: Vec3,
    ctx: &CombatContext,
    state: &mut HealerPosture,
    directive: Option<&MovementDirective>,
    movement: &MovementConfig,
    now: f32,
    decision_trace: &mut DecisionTrace,
    transitioned: bool,
    prev: Posture,
) -> bool {
    healer_pressured_tick_shared(
        commands,
        entity,
        my_pos,
        ctx,
        state,
        directive,
        combatant.base_movement_speed,
        &movement.shared,
        &movement.priest.weights,
        combatant.target,
        None,
        Some(HealerDispel {
            abilities,
            ability: AbilityType::DispelMagic,
            current_mana: combatant.current_mana,
        }),
        now,
        decision_trace,
        transitioned,
        prev,
    )
}

/// FREE tick: formation-point anchoring (R5). Degenerate case (no living
/// non-pet ally): NO directive — the legacy preferred_range pursuit governs
/// (AE4 — 1v1 behavior preserved).
#[allow(clippy::too_many_arguments)]
fn free_tick(
    commands: &mut Commands,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &Combatant,
    my_pos: Vec3,
    ctx: &CombatContext,
    state: &mut HealerPosture,
    directive: Option<&MovementDirective>,
    movement: &MovementConfig,
    now: f32,
    decision_trace: &mut DecisionTrace,
    transitioned: bool,
    prev: Posture,
) {
    let shared = &movement.shared;

    // ESCAPE → FREE is the window-expiry exit with no remaining threat —
    // trace it as EscapeWindowClosed, not PressuredExit.
    let exit_trigger = if prev == Posture::Escape {
        MovementTrigger::EscapeWindowClosed
    } else {
        MovementTrigger::PressuredExit
    };
    // DIP → FREE is always an abort, and the posture evaluation has already
    // traced it as `DipAbort`: tracing the same transition again here would
    // record it twice, the second time as a `PressuredExit` it is not.
    let trace_exit = transitioned && prev != Posture::Dip;

    // Clear any directive committed under the prior posture on entry to FREE
    // (mirrors `paladin_free_tick`). A PRESSURED Direction walk carries a
    // ~1s TTL; without this it survives the transition and keeps driving the
    // Priest along the stale vector — the executor lets a live directive own
    // the frame — corrupting formation positioning and the commit-window
    // anti-zigzag guarantee. The normal path below re-issues a fresh Point
    // directive when the Priest is not already at the formation point; the
    // degenerate (no-ally) path leaves none so legacy pursuit governs.
    if transitioned {
        commands.entity(entity).remove::<MovementDirective>();
    }

    let repairing = state.formation.reach.is_some();
    // Hugging a pillar (AS-373): the ring point replaces the formation point.
    let hug = super::pillar_mode::update(
        ctx,
        entity,
        combatant.base_movement_speed,
        my_pos,
        state,
        shared,
        now,
        decision_trace,
        TracePosture::Free,
    );
    let point = match hug {
        Some(h) => Some(h.goal),
        None => compute_formation_point(
            abilities,
            entity,
            combatant,
            my_pos,
            ctx,
            movement,
            &mut state.formation,
            now,
        ),
    };
    let Some(point) = point else {
        // DEGENERATE (R5/AE4): no formation directive; fall through to the
        // legacy ladder. Exit transitions still emit — goal_kind
        // Entity records "legacy target pursuit governs".
        if trace_exit {
            if let Some(mut builder) = start_movement_event(decision_trace, ctx) {
                builder.transition(
                    prev.into(),
                    TracePosture::Free,
                    exit_trigger,
                    MovementGoalKind::Entity,
                );
                builder.finish();
            }
        }
        return;
    };

    // The reach repair took the point out of crowd-control reach (AS-362):
    // traced as the repair begins.
    if !repairing && state.formation.reach.is_some() {
        if let Some(mut builder) = start_movement_event(decision_trace, ctx) {
            builder.direction_change(
                TracePosture::Free,
                MovementTrigger::OutOfCcReach,
                MovementGoalKind::Point,
            );
            builder.finish();
        }
    }
    let point_xz = Vec2::new(point.x, point.z);
    let my_xz = Vec2::new(my_pos.x, my_pos.z);
    let moved = state
        .last_point
        .is_none_or(|lp| lp.distance(point_xz) > movement.priest.formation_shift_threshold);
    let near = my_xz.distance(point_xz) <= movement.priest.formation_deadzone;
    let stale = super::formation::continuous(ctx)
        && super::formation::walk_is_stale(
            directive,
            point_xz,
            movement.priest.formation_shift_threshold,
        );

    let issue = |commands: &mut Commands| {
        commands.entity(entity).try_insert(MovementDirective {
            goal: MovementGoal::Point(point),
            expires: now + shared.directive_ttl,
            committed_until: now + shared.commit_window,
        });
    };

    if transitioned {
        // PRESSURED/ESCAPE → FREE: re-anchor to the formation point. Issue
        // unconditionally (even when already near it): the stale prior-posture
        // directive was just removed above, so when near, a Point directive's
        // arrival-hold is what parks the Priest at the backline — without it
        // legacy pursuit would drag the Priest forward into fresh pressure.
        issue(commands);
        state.last_point = Some(point_xz);
        if trace_exit {
            if let Some(mut builder) = start_movement_event(decision_trace, ctx) {
                builder.transition(
                    prev.into(),
                    TracePosture::Free,
                    exit_trigger,
                    MovementGoalKind::Point,
                );
                builder.finish();
            }
        }
    } else if (moved && !near) || stale {
        // Formation goal moved enough to re-commit (engaged-ally centroid
        // shifted) — FormationShift, within the same posture. Under
        // `TeamPlan`, also when the Priest already stands near the new point
        // but the walk it is on aims more than the shift threshold away
        // (AS-370): that walk would carry it off, where the new directive's
        // arrival-hold parks it.
        issue(commands);
        state.last_point = Some(point_xz);
        if let Some(mut builder) = start_movement_event(decision_trace, ctx) {
            builder.direction_change(
                TracePosture::Free,
                MovementTrigger::FormationShift,
                MovementGoalKind::Point,
            );
            builder.finish();
        }
    } else if (!near || super::formation::continuous(ctx))
        && directive.is_none_or(|d| d.expires - now < movement.priest.directive_refresh_margin)
    {
        // Keep the standing walk alive (post-cast gaps, TTL expiry) without
        // re-scoring or emitting — refreshes are not decisions. Under
        // `TeamPlan`, the parked one too (`formation::continuous`).
        issue(commands);
    }
    // `near` with no meaningful point move: the executor's Point-arrival
    // hold keeps us parked; the directive's TTL cleans it up.
}

/// FREE formation point (R5): centroid of living non-pet ENGAGED allies
/// (allies with an enemy target), excluding self; pre-contact (no ally
/// engaged) falls back to all living non-pet allies. Offset
/// `formation_offset` away from the nearest visible enemy ("behind the
/// line"), direction-blended toward arena center by `center_bias`, clamped
/// into wand range of the kill target (the FREE wand pull — an idle Priest
/// still drifts into wand range) and into arena bounds. `None` when no
/// living non-pet ally exists (degenerate case R5/AE4).
fn compute_formation_point(
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &Combatant,
    my_pos: Vec3,
    ctx: &CombatContext,
    movement: &MovementConfig,
    memory: &mut FormationMemory,
    now: f32,
) -> Option<Vec3> {
    let shared = &movement.shared;
    // Single pass over living non-pet allies (excluding self): accumulate the
    // all-ally and engaged-ally position sums + counts together, instead of
    // collecting two `Vec<&CombatantInfo>`. The formation anchors on engaged
    // allies (those with an enemy target) when any are engaged, else on all
    // allies (pre-contact). Bit-identical to the prior two-Vec version: the
    // centroid is the same group's mean, summed in `alive_allies()` order.
    let mut all_sum = Vec3::ZERO;
    let mut all_count = 0u32;
    let mut engaged_sum = Vec3::ZERO;
    let mut engaged_count = 0u32;
    for a in ctx.alive_allies() {
        if a.entity == entity {
            continue;
        }
        all_sum += a.position;
        all_count += 1;
        if a.target.is_some() {
            engaged_sum += a.position;
            engaged_count += 1;
        }
    }
    if all_count == 0 {
        return None;
    }
    let centroid = if engaged_count > 0 {
        engaged_sum / engaged_count as f32
    } else {
        all_sum / all_count as f32
    };

    // "Behind the line": offset away from the nearest visible enemy; with no
    // visible enemy (stealth pre-contact), away from arena center — trailing
    // the allies as they advance.
    let nearest_enemy = ctx
        .visible_enemies_within(entity, centroid, f32::MAX)
        .into_iter()
        .min_by(|a, b| {
            centroid
                .distance(a.position)
                .partial_cmp(&centroid.distance(b.position))
                .unwrap()
        });
    let away = match nearest_enemy {
        Some(e) => {
            Vec2::new(centroid.x - e.position.x, centroid.z - e.position.z).normalize_or_zero()
        }
        None => Vec2::new(centroid.x, centroid.z).normalize_or_zero(),
    };
    let to_center = Vec2::new(-centroid.x, -centroid.z).normalize_or_zero();
    let mut dir =
        (away * (1.0 - shared.center_bias) + to_center * shared.center_bias).normalize_or_zero();
    if dir == Vec2::ZERO {
        dir = away;
    }
    let wand_target = (movement.priest.weights.wand_pull > 0.0)
        .then(|| {
            combatant
                .target
                .and_then(|t| ctx.combatants.get(&t))
                .filter(|i| i.is_alive)
                .map(|i| i.position)
        })
        .flatten();
    let burn_target = (movement.priest.weights.burn_pull > 0.0)
        .then(|| mana_burn_pull_target(entity, combatant, ctx))
        .flatten();
    // The raw point for a heading: the offset off the centroid, the pulls,
    // the arena clamp.
    let point_at = |dir: Vec2| -> Vec3 {
        let mut point = Vec3::new(
            centroid.x + dir.x * shared.formation_offset,
            my_pos.y,
            centroid.z + dir.y * shared.formation_offset,
        );

        // Wand-range pull: clamp the point to the wand-range boundary of the
        // kill target when it would sit outside it (weight 0 disables — the
        // Paladin has no wand).
        if let Some(target) = wand_target {
            let offset = Vec2::new(point.x - target.x, point.z - target.z);
            let dist = offset.length();
            if dist > shared.wand_range {
                let clamped = offset / dist * shared.wand_range;
                point.x = target.x + clamped.x;
                point.z = target.z + clamped.y;
            }
        }

        // Burn-range pull: while the Mana Burn window is open (see
        // `mana_burn_pull_target`), spending the FREE window in cast range is
        // worth more than the backline point — the enemy healer typically sits
        // ~70yd away and no static cast range reaches it from formation. Clamp
        // the point toward the healer's burn range, but never beyond heal range
        // of the ally centroid (healer duty anchors the excursion). Applied
        // after the wand clamp: when the burn window is open, burning outranks
        // wanding.
        if let Some(healer_pos) = burn_target {
            let burn_range =
                abilities.get_unchecked(&AbilityType::ManaBurn).range - MANA_BURN_RANGE_BUFFER;
            let offset = Vec2::new(point.x - healer_pos.x, point.z - healer_pos.z);
            let dist = offset.length();
            if dist > burn_range {
                let pulled = offset / dist * burn_range;
                let candidate =
                    Vec3::new(healer_pos.x + pulled.x, my_pos.y, healer_pos.z + pulled.y);
                let anchor_dist =
                    Vec2::new(candidate.x - centroid.x, candidate.z - centroid.z).length();
                if anchor_dist <= shared.heal_range {
                    point = candidate;
                }
            }
        }
        clamp_to_arena(&ctx.bounds, point)
    };

    // Under `TeamPlan`, turned from the last heading at no more than the
    // healer's walk round the centroid (AS-370): the nearest enemy crossing
    // the centroid swings the point round instead of flipping it to the far
    // side. With the pillar modes on, the turn also keeps out of the headings
    // whose point the anchor's shadow holds (AS-373, the open mode).
    let dir = if super::formation::continuous(ctx) {
        super::formation::seed_heading(memory, centroid, my_pos, now);
        let rate = combatant.base_movement_speed / shared.formation_offset;
        if super::formation::open_constrained(ctx) {
            super::formation::open_heading(
                ctx,
                entity,
                dir,
                &mut memory.heading,
                now,
                rate,
                |d| {
                    let p = point_at(d);
                    Vec2::new(p.x, p.z)
                },
                false,
            )
        } else {
            super::formation::turn_limited(dir, &mut memory.heading, now, rate)
        }
    } else {
        dir
    };
    let point = point_at(dir);
    // Under the open heading (AS-373) the heading keeps the point out of the
    // anchor's shadow; this repair still answers for the other teammates'
    // shadows, and for the point when every heading was forbidden.
    let point = if super::formation::sight_constrained(ctx) {
        super::formation::sighted_formation_point(ctx, entity, point, &mut memory.exit)
    } else {
        super::healer_postures::standable_formation_point(ctx, point)
    };
    // Under `TeamPlan`, held out of the reach of the enemy crowd control
    // ready to land on the healer (AS-362), on whatever point the heading and
    // the sight repair produced.
    Some(if super::formation::reach_constrained(ctx) {
        let field = super::cc_reach::CcField::for_healer(
            ctx,
            entity,
            shared.cc_ready_horizon,
            shared.cc_reach_margin,
        );
        super::formation::reach_repaired_point(
            ctx,
            entity,
            my_pos,
            point,
            &field,
            shared.heal_range - crate::states::play_match::team_solve::HEAL_REACH_MARGIN,
            now,
            &mut memory.reach,
        )
    } else {
        point
    })
}

// ----------------------------------------------------------------------------
// AS-202: the Priest's ally picks choose among allies in sight
// ----------------------------------------------------------------------------

#[cfg(test)]
mod reach_tests {
    use super::*;
    use crate::states::play_match::class_ai::reach_fixture::*;
    use crate::states::play_match::map_geometry::ObstacleVolume;
    use CharacterClass::{Mage, Priest, Warrior};

    /// The Priest with a Warrior `BEHIND` the pillar and a Mage `IN_SIGHT`.
    fn scene(warrior_hp: f32, mage_hp: f32) -> ReachScene {
        ReachScene::new(
            Priest,
            &[
                (1, Warrior, BEHIND, warrior_hp),
                (1, Mage, IN_SIGHT, mage_hp),
            ],
        )
    }

    fn flash_heal(s: &mut ReachScene, obstacles: &[ObstacleVolume]) -> DecisionTrace {
        let abilities = AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
        let me = s.units[0];
        s.run(obstacles, |commands, ctx, combatant, builder| {
            try_flash_heal(
                commands,
                &mut CombatLog::default(),
                &abilities,
                me,
                combatant,
                CASTER,
                None,
                ctx,
                None,
                builder,
            )
        })
    }

    fn shield(s: &mut ReachScene, obstacles: &[ObstacleVolume]) -> DecisionTrace {
        let abilities = AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
        let me = s.units[0];
        s.run(obstacles, |commands, ctx, combatant, builder| {
            try_power_word_shield(
                commands,
                &mut CombatLog::default(),
                &abilities,
                me,
                combatant,
                CASTER,
                None,
                ctx,
                &mut HashSet::new(),
                builder,
            )
        })
    }

    fn fortitude(s: &mut ReachScene, obstacles: &[ObstacleVolume]) -> DecisionTrace {
        let abilities = AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
        let me = s.units[0];
        s.run(obstacles, |commands, ctx, combatant, builder| {
            try_fortitude(
                commands,
                &mut CombatLog::default(),
                &abilities,
                me,
                combatant,
                CASTER,
                None,
                ctx,
                &mut HashSet::new(),
                builder,
            )
        })
    }

    fn weakened_soul() -> Aura {
        Aura {
            effect_type: AuraType::WeakenedSoul,
            ability_name: "Weakened Soul".to_string(),
            ..Default::default()
        }
    }

    fn fortitude_buff() -> Aura {
        Aura {
            effect_type: AuraType::MaxHealthIncrease,
            ability_name: "Power Word: Fortitude".to_string(),
            ..Default::default()
        }
    }

    /// Flash Heal heals the lowest ally it can SEE: an occluded lowest ally
    /// yields to the next one in sight, a sighted lowest ally is healed with
    /// the pillar standing, and with nobody else hurt the heal is refused
    /// `LosBlocked`.
    #[test]
    fn flash_heal_falls_back_to_the_lowest_ally_in_sight() {
        let mut s = scene(0.3, 0.6);
        let (warrior, mage) = (s.units[1], s.units[2]);
        assert_eq!(
            outcome(&flash_heal(&mut s, &[])),
            chose("FlashHeal", warrior),
            "no pillar: the lowest ally"
        );
        assert_eq!(
            outcome(&flash_heal(&mut s, &pillar())),
            chose("FlashHeal", mage),
            "the occluded Warrior yields to the Mage in sight"
        );

        let mut s = scene(0.6, 0.3);
        let mage = s.units[2];
        assert_eq!(
            outcome(&flash_heal(&mut s, &pillar())),
            chose("FlashHeal", mage),
            "a lowest ally in sight is healed with the pillar standing"
        );

        let mut s = scene(0.3, 1.0);
        let trace = flash_heal(&mut s, &pillar());
        assert_eq!(outcome(&trace), None, "no Flash Heal through the pillar");
        assert_eq!(candidate(&trace, "FlashHeal")["reason"], "LosBlocked");
    }

    /// Power Word: Shield ranks only the allies it can see.
    #[test]
    fn power_word_shield_falls_back_to_the_best_ally_in_sight() {
        let mut s = scene(0.3, 0.5);
        let (warrior, mage) = (s.units[1], s.units[2]);
        assert_eq!(
            outcome(&shield(&mut s, &[])),
            chose("PowerWordShield", warrior),
            "no pillar: the lowest candidate"
        );
        assert_eq!(
            outcome(&shield(&mut s, &pillar())),
            chose("PowerWordShield", mage),
            "the occluded Warrior yields to the Mage in sight"
        );

        let mut s = scene(0.5, 0.3);
        let mage = s.units[2];
        assert_eq!(
            outcome(&shield(&mut s, &pillar())),
            chose("PowerWordShield", mage),
            "a best candidate in sight is shielded with the pillar standing"
        );

        // The Priest itself is full health (a candidate) unless it carries
        // Weakened Soul, and the Mage is no candidate between 70% and full.
        let mut s = scene(0.3, 0.8);
        let me = s.units[0];
        s.auras.insert(me, vec![weakened_soul()]);
        let trace = shield(&mut s, &pillar());
        assert_eq!(outcome(&trace), None, "no shield through the pillar");
        assert_eq!(candidate(&trace, "PowerWordShield")["reason"], "LosBlocked");
    }

    /// Power Word: Fortitude buffs the first unbuffed ally it can see.
    #[test]
    fn fortitude_falls_back_to_the_next_unbuffed_ally_in_sight() {
        let fortified = || vec![fortitude_buff()];
        let mut s = scene(1.0, 1.0);
        let (me, warrior, mage) = (s.units[0], s.units[1], s.units[2]);
        s.auras.insert(me, fortified());
        assert_eq!(
            outcome(&fortitude(&mut s, &[])),
            chose("PowerWordFortitude", warrior),
            "no pillar: the first unbuffed ally"
        );
        assert_eq!(
            outcome(&fortitude(&mut s, &pillar())),
            chose("PowerWordFortitude", mage),
            "the occluded Warrior yields to the Mage in sight"
        );

        s.auras.insert(warrior, fortified());
        assert_eq!(
            outcome(&fortitude(&mut s, &pillar())),
            chose("PowerWordFortitude", mage),
            "a first unbuffed ally in sight is buffed with the pillar standing"
        );

        s.auras.remove(&warrior);
        s.auras.insert(mage, fortified());
        let trace = fortitude(&mut s, &pillar());
        assert_eq!(outcome(&trace), None, "no Fortitude through the pillar");
        assert_eq!(
            candidate(&trace, "PowerWordFortitude")["reason"],
            "LosBlocked"
        );
    }

    // ------------------------------------------------------------------------
    // AS-204: the Psychic Scream holds only for a heal that can land
    // ------------------------------------------------------------------------

    /// [`scene`], plus an enemy Rogue inside the scream's radius.
    fn screamable(warrior_hp: f32, mage_hp: f32) -> ReachScene {
        ReachScene::new(
            Priest,
            &[
                (1, Warrior, BEHIND, warrior_hp),
                (1, Mage, IN_SIGHT, mage_hp),
                (2, CharacterClass::Rogue, Vec3::new(2.0, 1.0, 2.0), 1.0),
            ],
        )
    }

    /// A pressured Priest's defensive scream.
    fn scream(s: &mut ReachScene, obstacles: &[ObstacleVolume]) -> DecisionTrace {
        let abilities = AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
        let movement = crate::states::play_match::movement_config::MovementConfig::default();
        let me = s.units[0];
        s.run(obstacles, |commands, ctx, combatant, builder| {
            try_psychic_scream(
                commands,
                &mut CombatLog::default(),
                &abilities,
                me,
                combatant,
                CASTER,
                None,
                ctx,
                true,
                true,
                &movement.shared,
                &mut Vec::new(),
                builder,
            )
        })
    }

    fn screamed(trace: &DecisionTrace) -> bool {
        outcome(trace).is_some_and(|(ability, _)| ability == "PsychicScream")
    }

    fn held_for_a_heal(trace: &DecisionTrace) -> bool {
        candidate(trace, "PsychicScream")["reason"]["PreconditionUnmet"]["note"]
            == "critical heal pending"
    }

    /// A dying ally behind the pillar no longer holds the scream: no heal can
    /// land on it until the medic walk brings it into sight.
    #[test]
    fn an_occluded_dying_ally_does_not_hold_the_scream() {
        let mut s = screamable(0.3, 1.0);
        let trace = scream(&mut s, &[]);
        assert!(
            !screamed(&trace) && held_for_a_heal(&trace),
            "no pillar: held"
        );
        let trace = scream(&mut s, &pillar());
        assert!(screamed(&trace), "the occluded dying Warrior holds nothing");
    }

    // ------------------------------------------------------------------------
    // AS-208: the dip's Psychic Scream holds for a critical heal too
    // ------------------------------------------------------------------------

    /// The offensive dip's scream, on arrival, by a Priest on `priest_hp`.
    fn dip_scream(
        s: &mut ReachScene,
        obstacles: &[ObstacleVolume],
        priest_hp: f32,
    ) -> DecisionTrace {
        let abilities = AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
        let movement = crate::states::play_match::movement_config::MovementConfig::default();
        let me = s.units[0];
        s.roster.get_mut(&me).unwrap().current_health = 100.0 * priest_hp;
        s.run(obstacles, |commands, ctx, combatant, builder| {
            try_dip_psychic_scream(
                commands,
                &mut CombatLog::default(),
                &abilities,
                me,
                combatant,
                CASTER,
                None,
                ctx,
                &movement.shared,
                &mut Vec::new(),
                builder,
            )
        })
    }

    /// The Priest dying at the enemy healer's feet heals before it screams;
    /// the control, the same dip on a healthy Priest, screams.
    #[test]
    fn the_dip_scream_holds_for_the_priests_own_critical_heal() {
        let mut s = screamable(1.0, 1.0);
        assert!(screamed(&dip_scream(&mut s, &[], 1.0)), "healthy: screams");
        let trace = dip_scream(&mut s, &[], 0.3);
        assert!(
            !screamed(&trace) && held_for_a_heal(&trace),
            "dying: held for the heal"
        );
    }

    /// The hold is reach-gated, as the defensive scream's is: a dying ally in
    /// sight holds the dip's scream, one behind the pillar does not.
    #[test]
    fn an_occluded_dying_ally_does_not_hold_the_dip_scream() {
        let mut s = screamable(0.3, 1.0);
        let trace = dip_scream(&mut s, &[], 1.0);
        assert!(
            !screamed(&trace) && held_for_a_heal(&trace),
            "no pillar: held"
        );
        let trace = dip_scream(&mut s, &pillar(), 1.0);
        assert!(screamed(&trace), "the occluded dying Warrior holds nothing");
    }

    /// A dying ally beyond heal range never held the scream, and still does
    /// not: range is unchanged.
    #[test]
    fn a_dying_ally_beyond_heal_range_does_not_hold_the_scream() {
        let mut s = ReachScene::new(
            Priest,
            &[
                (1, Mage, Vec3::new(0.0, 1.0, 45.0), 0.3),
                (2, CharacterClass::Rogue, Vec3::new(2.0, 1.0, 2.0), 1.0),
            ],
        );
        assert!(screamed(&scream(&mut s, &[])));
    }

    /// An out-of-mana Priest is refused Flash Heal for mana, whether its only
    /// hurt ally is in sight or behind the pillar: sight cannot hide the
    /// caster's own state.
    #[test]
    fn an_occluded_heal_still_reports_the_priest_out_of_mana() {
        let reason = |obstacles: &[ObstacleVolume]| {
            let abilities =
                AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
            let mut s = scene(0.3, 1.0);
            let me = s.units[0];
            let trace = s.run(obstacles, |commands, ctx, combatant, builder| {
                combatant.current_mana = 0.0;
                try_flash_heal(
                    commands,
                    &mut CombatLog::default(),
                    &abilities,
                    me,
                    combatant,
                    CASTER,
                    None,
                    ctx,
                    None,
                    builder,
                )
            });
            candidate(&trace, "FlashHeal")["reason"].clone()
        };
        let open = reason(&[]);
        assert!(open.get("InsufficientMana").is_some(), "{open}");
        assert_eq!(reason(&pillar()), open, "behind the pillar");
    }

    /// A silenced Priest is refused Power Word: Shield for the silence,
    /// whether its only candidate is in sight or behind the pillar. (The
    /// Priest carries Weakened Soul and the Mage sits between 70% and full, so
    /// only the Warrior is a candidate. Silence, not mana: the shield checks
    /// mana before it picks.)
    #[test]
    fn an_occluded_shield_still_reports_the_priest_silenced() {
        let silenced = silenced();
        let reason = |obstacles: &[ObstacleVolume]| {
            let abilities =
                AbilityBook::shipped(crate::states::match_config::CharacterClass::Priest);
            let mut s = scene(0.3, 0.8);
            let me = s.units[0];
            s.auras.insert(me, vec![weakened_soul()]);
            let trace = s.run(obstacles, |commands, ctx, combatant, builder| {
                try_power_word_shield(
                    commands,
                    &mut CombatLog::default(),
                    &abilities,
                    me,
                    combatant,
                    CASTER,
                    Some(&silenced),
                    ctx,
                    &mut HashSet::new(),
                    builder,
                )
            });
            candidate(&trace, "PowerWordShield")["reason"].clone()
        };
        let open = reason(&[]);
        assert!(open.get("SilencedOrLocked").is_some(), "{open}");
        assert_eq!(reason(&pillar()), open, "behind the pillar");
    }

    /// An out-of-mana Priest is refused Power Word: Fortitude for mana,
    /// whether its only unbuffed ally is in sight or behind the pillar.
    #[test]
    fn an_occluded_fortitude_still_reports_the_priest_out_of_mana() {
        let reason = |obstacles: &[ObstacleVolume]| {
            let mut s = scene(1.0, 1.0);
            let (me, mage) = (s.units[0], s.units[2]);
            s.auras.insert(me, vec![fortitude_buff()]);
            s.auras.insert(mage, vec![fortitude_buff()]);
            s.prep = Some(|c| c.current_mana = 0.0);
            candidate(&fortitude(&mut s, obstacles), "PowerWordFortitude")["reason"].clone()
        };
        let open = reason(&[]);
        assert!(open.get("InsufficientMana").is_some(), "{open}");
        assert_eq!(reason(&pillar()), open, "behind the pillar");
    }

    /// A dying ally the heal reaches still holds it, pillar or not.
    #[test]
    fn a_reachable_dying_ally_still_holds_the_scream() {
        let mut s = screamable(1.0, 0.3);
        let trace = scream(&mut s, &pillar());
        assert!(!screamed(&trace) && held_for_a_heal(&trace));

        // A Warrior dying behind the pillar does not lift the hold the Mage
        // in sight places.
        let mut s = screamable(0.2, 0.3);
        let trace = scream(&mut s, &pillar());
        assert!(!screamed(&trace) && held_for_a_heal(&trace));
    }
}
