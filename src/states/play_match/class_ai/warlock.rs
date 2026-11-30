//! Warlock AI Module
//!
//! Handles AI decision-making for the Warlock class.
//!
//! ## Priority Order
//! After the plays and the Death Coil peel, the Fear window
//! ([`fear_window_step`]): while its own Fear holds its target, Shadow Bolt is
//! timed to land as the Fear ends and the globals before then go on what does
//! not break it. Then:
//! 0. Shadow Bolt while Shadow Trance (Nightfall) makes it instant: see
//!    [`shadow_trance_up`]
//! 0. Life Tap (health into mana) — when short of mana and healthy: see
//!    [`life_tap_hold`]
//! 1. Corruption (instant Shadow DoT), then Siphon Life (a talent's draining
//!    DoT) on the same target
//! 2. Spread curses to enemies (per-target preferences); Amplify Curse (a
//!    talent, off the global cooldown) first, when the curse due is one it
//!    amplifies
//! 3. Immolate (2s cast Fire DoT) - skipped when being kited; then
//!    Conflagrate (a talent) consumes the Warlock's own Immolate for its burst
//! 4. Fear (CC on non-CC'd target), only at full length: never into
//!    diminishing returns ([`fear_lands_full`])
//! 5. Drain Life (when HP < 80% and target has DoTs)
//! 6. Shadow Bolt (main damage spell) - skipped when being kited
//!
//! Shadowburn (a talent's instant) is a finisher: after Life Tap and ahead of
//! the DoTs, on a target below `kill_hp_threshold` (see
//! [`shadowburn_finishes`]). Being kited is no moment for it: the kiter is
//! beyond the Warlock's preferred range, and Shadowburn reaches only 20
//! yards. Under the Burst play both instants are burst tools
//! (`burst::burst_tools`): after Death Coil and ahead of Shadow Bolt, on the
//! kill window's enemy.
//!
//! ## Kiting Detection
//! When being kited (slowed and out of range), the Warlock prioritizes instant-cast
//! abilities over cast-time spells that would be interrupted by movement.
#![allow(clippy::too_many_arguments)]

use bevy::prelude::*;

use crate::combat::log::{CombatLog, CombatLogEventType};
use crate::states::match_config::{CharacterClass, WarlockCurse};
use crate::states::play_match::abilities::AbilityType;
use crate::states::play_match::ability_book::AbilityBook;
use crate::states::play_match::combat_core::calculate_cast_time;
use crate::states::play_match::components::{
    ActiveAuras, AuraPending, AuraType, CastingState, ChannelingState, Combatant, DRCategory,
    InstantAbilityFired, PlayMatchEntity, Projectile,
};
use crate::states::play_match::constants::GCD;
use crate::states::play_match::decision_trace::{
    DecisionEventBuilder, DecisionTrace, PlayStep, RejectionReason, TapHold,
};
use crate::states::play_match::movement_config::MovementConfig;
use crate::states::play_match::next_cast;
use crate::states::play_match::situation::Role;

use super::cast_guard::{cast_gate, PreCastOpts};

use crate::states::play_match::utils::{combatant_id, log_ability_use};

use super::CombatContext;

/// Check if the Warlock is being kited (slowed and out of preferred range).
fn is_being_kited(
    combatant: &Combatant,
    my_pos: Vec3,
    target_pos: Vec3,
    auras: Option<&ActiveAuras>,
) -> bool {
    let is_slowed = auras
        .map(|a| {
            a.auras
                .iter()
                .any(|aura| aura.effect_type == AuraType::MovementSpeedSlow)
        })
        .unwrap_or(false);

    let distance_to_target = my_pos.distance(target_pos);
    let preferred_range = combatant.class.preferred_range();
    let out_of_range = distance_to_target > preferred_range;

    is_slowed && out_of_range
}

/// Pick an enemy healer to lock down with Fear, or `None` if no useful target.
///
/// Returns a living enemy healer that is NOT the current kill target (we Fear the
/// healer to stop it saving the target we're killing), is castable-on (not immune,
/// not already CC'd), and is not yet Fear-DR-immune. DR on the Fears category is
/// the natural rate limiter — once the healer is DR-immune this returns `None` and
/// the Warlock resumes its damage rotation until the window reopens.
fn pick_healer_to_fear(kill_target: Entity, ctx: &CombatContext) -> Option<Entity> {
    ctx.alive_enemies()
        .into_iter()
        .filter(|info| info.is_healer())
        .map(|info| info.entity)
        // Don't Fear the target we're actively trying to kill.
        .filter(|&healer| healer != kill_target)
        .find(|&healer| {
            // Already held (a teammate's Polymorph, a stun)? No value in
            // re-CCing. A rooted healer still heals, so a root does not count.
            !ctx.entity_is_immune(healer)
                && !ctx.is_dr_immune(healer, DRCategory::Fears)
                // Fear breaks on damage.
                && ctx.held_in_hard_cc(healer).is_none()
        })
}

/// Distance (yards) within which an enemy is treated as "training" the Warlock
/// and worth a Death Coil peel.
const DEATH_COIL_PEEL_RADIUS: f32 = 8.0;

/// Pick an enemy to peel off the Warlock with Death Coil, or `None`.
///
/// A threat is an alive enemy within [`DEATH_COIL_PEEL_RADIUS`] of the Warlock
/// that is either explicitly targeting it or is a melee class (Warrior/Rogue) —
/// i.e. something that pins the cloth caster. Excludes targets that are immune,
/// Fear-DR-immune, already held or rooted (no value in re-CCing). Returns the
/// nearest such enemy. The caller still range/cooldown/mana-gates via
/// `try_death_coil`, so this only answers "is there someone to peel?".
fn pick_death_coil_peel(me: Entity, my_pos: Vec3, ctx: &CombatContext) -> Option<Entity> {
    let mut threats: Vec<(Entity, f32)> = ctx
        .alive_enemies()
        .into_iter()
        .filter(|info| {
            let dist = info.position.distance(my_pos);
            if dist > DEATH_COIL_PEEL_RADIUS {
                return false;
            }
            let is_training_me = info.target == Some(me);
            let is_melee = matches!(info.class, CharacterClass::Warrior | CharacterClass::Rogue);
            if !is_training_me && !is_melee {
                return false;
            }
            // Death Coil diminishes on the Horror bucket (not Fears), so gate on
            // Horror DR — a target that is Fear-DR-immune can still be horrified.
            if ctx.entity_is_immune(info.entity)
                || ctx.is_dr_immune(info.entity, DRCategory::Horror)
            {
                return false;
            }
            // Already held — no value in re-CCing it (the horror never breaks
            // on damage) — or rooted, which already peels a melee off the
            // Warlock.
            ctx.held_in_hard_cc(info.entity).is_none()
                && !ctx
                    .active_auras
                    .get(&info.entity)
                    .is_some_and(|auras| auras.iter().any(|a| a.effect_type == AuraType::Root))
        })
        .map(|info| (info.entity, info.position.distance(my_pos)))
        .collect();
    threats.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    threats.first().map(|(e, _)| *e)
}

/// Warlock AI: Decides and executes abilities for a Warlock combatant.
pub fn decide_warlock_action(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    movement: &MovementConfig,
    decision_trace: &mut DecisionTrace,
) -> bool {
    // No target — no decision (emission gate).
    let Some(target_entity) = combatant.target else {
        return false;
    };

    let Some(target_info) = ctx.combatants.get(&target_entity) else {
        return false;
    };
    let target_pos = target_info.position;

    // GCD short-circuit — no event.
    if combatant.global_cooldown > 0.0 {
        return false;
    }

    let target_immune = ctx.entity_is_immune(target_entity);
    let being_kited = is_being_kited(combatant, my_pos, target_pos, auras);

    let Some(mut builder) = ctx.start_ability_decision(decision_trace, Some(target_entity), my_pos)
    else {
        return false;
    };

    // The Peel play (TeamPlan): a teammate is in danger, so crowd control on
    // its attacker heads the chain — Death Coil (an instant horror that never
    // breaks), else Fear on one the Warlock is not damaging itself.
    if let Some(call) = super::peel::peel_call(ctx, Role::RangedDps) {
        let peeled = call.attackers.iter().any(|&attacker| {
            let Some(info) = ctx.combatants.get(&attacker) else {
                return false;
            };
            let pos = info.position;
            let coil = if ctx.entity_is_immune(attacker) {
                builder.reject(AbilityType::DeathCoil, RejectionReason::TargetImmune);
                false
            } else if ctx.is_dr_immune(attacker, DRCategory::Horror) {
                builder.reject(
                    AbilityType::DeathCoil,
                    RejectionReason::DRImmune {
                        category: DRCategory::Horror,
                    },
                );
                false
            } else {
                try_death_coil(
                    commands,
                    combat_log,
                    abilities,
                    entity,
                    combatant,
                    my_pos,
                    auras,
                    attacker,
                    pos,
                    ctx,
                    &mut builder,
                )
            };
            coil || try_peel_fear(
                commands,
                combat_log,
                abilities,
                entity,
                combatant,
                my_pos,
                auras,
                attacker,
                pos,
                ctx,
                &mut builder,
            )
        });
        if peeled {
            builder.play_step(PlayStep::Peel);
            builder.finish();
            return true;
        }
    }

    // Priority 0: Death Coil peel. A melee attacker on the cloth Warlock is its
    // worst case (the kit otherwise has no instant CC that survives damage — Fear
    // breaks). Death Coil's horror never breaks on damage, so it guarantees a 3s
    // peel and heals the Warlock for the hit. Reactive defensive cooldown, so it
    // outranks the damage rotation.
    if let Some(peel_target) = pick_death_coil_peel(entity, my_pos, ctx) {
        if let Some(peel_info) = ctx.combatants.get(&peel_target) {
            let peel_pos = peel_info.position;
            if try_death_coil(
                commands,
                combat_log,
                abilities,
                entity,
                combatant,
                my_pos,
                auras,
                peel_target,
                peel_pos,
                ctx,
                &mut builder,
            ) {
                builder.finish();
                return true;
            }
        }
    }

    // The Chain play (TeamPlan): a lock the team holds on an enemy is about to
    // end, so Fear (else Death Coil) hands off onto it, landing in its last
    // moments — or the global cooldown is held for that moment.
    if let Some(call) = super::chain::chain_call(ctx) {
        let plan = super::chain::plan(
            ctx,
            abilities,
            combatant,
            my_pos,
            auras,
            &call,
            &mut builder,
        );
        let pos = ctx.combatants.get(&call.subject).map(|i| i.position);
        let handed = pos.is_some_and(|pos| {
            plan.due.iter().any(|&tool| match tool {
                AbilityType::Fear if being_kited => {
                    builder.reject(
                        tool,
                        RejectionReason::PreconditionUnmet {
                            note: "being kited — cast would be interrupted".into(),
                        },
                    );
                    false
                }
                AbilityType::Fear => try_peel_fear(
                    commands,
                    combat_log,
                    abilities,
                    entity,
                    combatant,
                    my_pos,
                    auras,
                    call.subject,
                    pos,
                    ctx,
                    &mut builder,
                ),
                AbilityType::DeathCoil => try_death_coil(
                    commands,
                    combat_log,
                    abilities,
                    entity,
                    combatant,
                    my_pos,
                    auras,
                    call.subject,
                    pos,
                    ctx,
                    &mut builder,
                ),
                _ => false,
            })
        });
        if handed || plan.hold {
            builder.play_step(PlayStep::Chain);
            builder.finish();
            return handed;
        }
    }

    // The Burst play (TeamPlan): a kill window is open, so its enemy takes
    // Death Coil (damage, and a horror that never breaks), then the
    // Destruction talents' instants — Conflagrate on the Warlock's own
    // Immolate, then Shadowburn — and then Shadow Bolt, in
    // `burst::burst_tools` order; each only if it lands before the window's
    // `until` (the cast gate's fit). A Warlock without a talent's grant does
    // not consider it. No Shadow Bolt while being kited: the cast would be
    // interrupted. The instants are not held for it.
    if let Some(call) = super::burst::burst_call(ctx) {
        if let Some(pos) = ctx.combatants.get(&call.subject).map(|i| i.position) {
            let burst = if ctx.entity_is_immune(call.subject) {
                for &tool in super::burst::burst_tools(CharacterClass::Warlock) {
                    if abilities.get(&tool).is_some() {
                        builder.reject(tool, RejectionReason::TargetImmune);
                    }
                }
                false
            } else {
                let coil = if ctx.is_dr_immune(call.subject, DRCategory::Horror) {
                    builder.reject(
                        AbilityType::DeathCoil,
                        RejectionReason::DRImmune {
                            category: DRCategory::Horror,
                        },
                    );
                    false
                } else {
                    try_death_coil(
                        commands,
                        combat_log,
                        abilities,
                        entity,
                        combatant,
                        my_pos,
                        auras,
                        call.subject,
                        pos,
                        ctx,
                        &mut builder,
                    )
                };
                coil || try_conflagrate(
                    commands,
                    combat_log,
                    abilities,
                    entity,
                    combatant,
                    my_pos,
                    auras,
                    call.subject,
                    pos,
                    false,
                    ctx,
                    &mut builder,
                ) || try_shadowburn(
                    commands,
                    combat_log,
                    abilities,
                    entity,
                    combatant,
                    my_pos,
                    auras,
                    call.subject,
                    pos,
                    false,
                    ctx,
                    &mut builder,
                ) || if being_kited {
                    builder.reject(
                        AbilityType::Shadowbolt,
                        RejectionReason::PreconditionUnmet {
                            note: "being kited — cast would be interrupted".into(),
                        },
                    );
                    false
                } else {
                    try_shadowbolt(
                        commands,
                        combat_log,
                        abilities,
                        entity,
                        combatant,
                        my_pos,
                        auras,
                        call.subject,
                        pos,
                        ctx,
                        &mut builder,
                    )
                }
            };
            if burst {
                builder.play_step(PlayStep::Burst);
                builder.finish();
                return true;
            }
        }
    }

    // The Fear window (AS-495): the Warlock's own Fear holds its target.
    // Shadow Bolt is timed to land as it ends; the globals before that moment
    // go on what does not break the Fear.
    match fear_window_step(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        being_kited,
        ctx,
        movement,
        &mut builder,
    ) {
        WindowStep::Acted => {
            builder.finish();
            return true;
        }
        WindowStep::Held => {
            builder.finish();
            return false;
        }
        WindowStep::Open => {}
    }

    // Shadow Trance (Nightfall): a primed instant Shadow Bolt goes next, ahead
    // of the rotation. It is instant, so being kited does not hold it.
    if shadow_trance_up(auras) {
        if target_immune {
            builder.reject(AbilityType::Shadowbolt, RejectionReason::TargetImmune);
        } else if try_shadowbolt(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            target_entity,
            target_pos,
            ctx,
            &mut builder,
        ) {
            builder.finish();
            return true;
        }
    }

    // Life Tap: short of mana and healthy enough to pay for it, the Warlock
    // converts health into mana before its rotation asks for any.
    if try_life_tap(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        ctx,
        movement,
        false,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Shadowburn (Destruction talent) as a finisher: a target below the
    // line the team calls an enemy low takes the instant now, ahead of the
    // DoTs that would land too late to matter.
    if shadowburn_finishes(target_info, movement)
        && try_shadowburn(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            target_entity,
            target_pos,
            target_immune,
            ctx,
            &mut builder,
        )
    {
        builder.finish();
        return true;
    }

    let enemy_has_dispeller = ctx
        .alive_enemies()
        .iter()
        .any(|e| matches!(e.class, CharacterClass::Priest | CharacterClass::Paladin));

    let mut ua_attempted = false;

    // Dispeller-priority: try UA before Corruption when enemy can dispel.
    if enemy_has_dispeller && !target_immune {
        if try_unstable_affliction(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            target_entity,
            target_pos,
            ctx,
            &mut builder,
        ) {
            builder.finish();
            return true;
        }
        ua_attempted = true;
    }

    // Priority 1: Corruption (instant Shadow DoT) — skip if target immune.
    if target_immune {
        builder.reject(AbilityType::Corruption, RejectionReason::TargetImmune);
    } else if try_corruption(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 1.5: Unstable Affliction (only if not already attempted in the
    // dispeller-priority gate above).
    if target_immune {
        if !ua_attempted {
            builder.reject(
                AbilityType::UnstableAffliction,
                RejectionReason::TargetImmune,
            );
        }
    } else if !ua_attempted
        && try_unstable_affliction(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            target_entity,
            target_pos,
            ctx,
            &mut builder,
        )
    {
        builder.finish();
        return true;
    }

    // Priority 1.6: Siphon Life (Affliction talent) — a third DoT on the kill
    // target, every tick of it healing the Warlock. Not considered without
    // the talent.
    if try_siphon_life(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        target_immune,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 1.75: Lock the enemy healer with Fear to open a kill window.
    //
    // The Warlock's pressure is pure DoT/Shadow Bolt — trivially out-healed in a
    // healer comp. Its answer (long present in the kit, never used) is an 8s Fear
    // on the *healer* while the team burns the kill target. Fear targets the
    // healer, not the focused kill target (where a DoT tick would instantly break
    // it). Diminishing Returns on the Fears category self-limits the chain, so
    // this can't perma-lock; between DR windows the Warlock falls through to its
    // normal rotation below.
    if let Some(healer_entity) = pick_healer_to_fear(target_entity, ctx) {
        if let Some(healer_info) = ctx.combatants.get(&healer_entity) {
            let healer_pos = healer_info.position;
            if try_fear(
                commands,
                combat_log,
                abilities,
                entity,
                combatant,
                my_pos,
                auras,
                healer_entity,
                healer_pos,
                ctx,
                &mut builder,
            ) {
                builder.finish();
                return true;
            }
        }
    }

    // Priority 2: Spread curses to all enemies.
    if try_spread_curses(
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

    // Priority 3: Immolate.
    if target_immune {
        builder.reject(AbilityType::Immolate, RejectionReason::TargetImmune);
    } else if being_kited {
        builder.reject(
            AbilityType::Immolate,
            RejectionReason::PreconditionUnmet {
                note: "being kited — cast would be interrupted".into(),
            },
        );
    } else if try_immolate(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 3.5: Conflagrate (Destruction talent) consumes the Warlock's
    // own Immolate for its burst as soon as one is on the target. Instant, so
    // being kited does not hold it.
    if try_conflagrate(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        target_immune,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 4: Fear (cc_target or kill target).
    let fear_target = combatant.cc_target.or(combatant.target);
    if let Some(fear_target_entity) = fear_target {
        if ctx.entity_is_immune(fear_target_entity) {
            builder.reject(AbilityType::Fear, RejectionReason::TargetImmune);
        } else if ctx.is_dr_immune(fear_target_entity, DRCategory::Fears) {
            builder.reject(
                AbilityType::Fear,
                RejectionReason::DRImmune {
                    category: DRCategory::Fears,
                },
            );
        } else if let Some(cc_type) = ctx.combatants.get(&fear_target_entity).and_then(|info| {
            // The cast gate's own hold rule, asked first so a Fear on a held
            // target is traced as the hold it meets.
            ctx.held_in_hard_cc_at(
                fear_target_entity,
                super::cast_guard::hold_lands_after(
                    abilities.get_unchecked(&AbilityType::Fear),
                    my_pos,
                    auras,
                    Some((fear_target_entity, info.position)),
                    ctx,
                ),
            )
        }) {
            builder.reject(
                AbilityType::Fear,
                RejectionReason::TargetAlreadyCCd { cc_type },
            );
        } else if combatant.target == Some(fear_target_entity)
            && !fear_lands_full(ctx, fear_target_entity)
        {
            builder.reject(
                AbilityType::Fear,
                RejectionReason::PreconditionUnmet {
                    note: FEAR_DIMINISHED_NOTE.into(),
                },
            );
        } else if let Some(fear_target_info) = ctx.combatants.get(&fear_target_entity) {
            let fear_target_pos = fear_target_info.position;
            if try_fear(
                commands,
                combat_log,
                abilities,
                entity,
                combatant,
                my_pos,
                auras,
                fear_target_entity,
                fear_target_pos,
                ctx,
                &mut builder,
            ) {
                builder.finish();
                return true;
            }
        }
    } else {
        builder.reject(AbilityType::Fear, RejectionReason::NoValidTarget);
    }

    // Priority 5: Drain Life.
    if target_immune {
        builder.reject(AbilityType::DrainLife, RejectionReason::TargetImmune);
    } else if being_kited {
        builder.reject(
            AbilityType::DrainLife,
            RejectionReason::PreconditionUnmet {
                note: "being kited — channel would be interrupted".into(),
            },
        );
    } else if try_drain_life(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        ctx,
        &mut builder,
    ) {
        builder.finish();
        return true;
    }

    // Priority 6: Shadow Bolt — skipped when being kited or target immune.
    if target_immune {
        builder.reject(AbilityType::Shadowbolt, RejectionReason::TargetImmune);
        builder.finish();
        return false;
    }
    if being_kited {
        builder.reject(
            AbilityType::Shadowbolt,
            RejectionReason::PreconditionUnmet {
                note: "being kited — cast would be interrupted".into(),
            },
        );
        builder.finish();
        return false;
    }

    let acted = try_shadowbolt(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        ctx,
        &mut builder,
    );
    builder.finish();
    acted
}

/// The rotation's Fear on a target whose diminishing returns would shorten
/// it ([`fear_lands_full`]).
pub const FEAR_DIMINISHED_NOTE: &str =
    "Fear only at full length: diminishing returns would shorten it";

/// A global cooldown held so the Shadow Bolt it would delay lands as the
/// Warlock's own Fear ends ([`fear_window_step`]).
pub const FEAR_WINDOW_HOLD_NOTE: &str =
    "Fear window: holding the global cooldown for the Fear's end";

/// Would a Fear on `target` land at full length — its diminishing returns on
/// Fears fresh? The rotation Fears only then (AS-495, user ruling: "full 8
/// second fears"). A diminished Fear costs its 1.5s cast and the Shadow Bolt
/// timed to its end for half the denial or less: measured, one 4s Fear
/// chained at 50% cost the Warlock 2.6pt of 1v1 against full-length only, and
/// chaining down to 25% cost 10pt.
pub fn fear_lands_full(ctx: &CombatContext, target: Entity) -> bool {
    ctx.dr_level(target, DRCategory::Fears) == 0
}

/// What the Fear window step did this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowStep {
    /// It cast something.
    Acted,
    /// It holds the global cooldown for the Fear's end.
    Held,
    /// No window, or nothing for the step: the rotation decides, its damage
    /// on the feared target timed by the cast gate (`time_own_fear`).
    Open,
}

/// The Fear window (AS-495): while the Warlock's OWN Fear holds its target,
/// the moment that matters is the Fear's end. A Fear only lands at full length
/// ([`fear_lands_full`]), so the target's diminishing returns rule out a
/// re-Fear onto it; the step fills the window instead:
///
/// 1. **The damage.** Shadow Bolt is begun to land in the Fear's last
///    [`super::FEAR_WINDOW_LEAD`] (the Chain play's hand-off lead), aimed at
///    its middle ([`super::FEAR_WINDOW_AIM`]) so a landing the prediction
///    gets wrong still tends to fall inside it. Never before: the cast gate's
///    `time_own_fear` lets every damage cast on the target through only in
///    that last lead. Inside the last global cooldown before the bolt is due
///    the Warlock holds, so nothing it casts delays it — when the bolt could
///    go but for the Fear (in range and sight, affordable, not locked out,
///    not being kited); a bolt it cannot cast holds nothing up.
/// 2. **The free globals.** Until then it spends what does not break the
///    Fear: Life Tap (the pool topped up, not only when starved), its curses
///    (a curse that deals no damage goes on the feared target itself), and
///    Corruption, or a Shadow Bolt that finishes in time, on another enemy.
#[allow(clippy::too_many_arguments)]
fn fear_window_step(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    being_kited: bool,
    ctx: &CombatContext,
    movement: &MovementConfig,
    builder: &mut DecisionEventBuilder<'_>,
) -> WindowStep {
    use super::cast_guard::{lands_on_feared, pre_cast_ok};
    use super::FEAR_WINDOW_AIM;

    let Some(fear) = ctx.own_fear_on(target_entity) else {
        return WindowStep::Open;
    };
    let bolt_def = abilities.get_unchecked(&AbilityType::Shadowbolt);

    // 1. The damage: seconds until Shadow Bolt is due, aimed at the middle of
    // the Fear's last lead — when the Warlock could cast it but for the Fear.
    let wait = fear.duration
        - FEAR_WINDOW_AIM
        - lands_on_feared(bolt_def, my_pos, auras, target_entity, target_pos, ctx);
    let bolt_castable = !being_kited
        && pre_cast_ok(
            AbilityType::Shadowbolt,
            bolt_def,
            combatant,
            my_pos,
            auras,
            Some((target_entity, target_pos)),
            ctx,
            PreCastOpts::default(),
        );
    if bolt_castable && wait <= 0.0 {
        if try_shadowbolt(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            target_entity,
            target_pos,
            ctx,
            builder,
        ) {
            return WindowStep::Acted;
        }
        return WindowStep::Open;
    }
    if bolt_castable && wait <= GCD {
        builder.reject(
            AbilityType::Shadowbolt,
            RejectionReason::PreconditionUnmet {
                note: FEAR_WINDOW_HOLD_NOTE.into(),
            },
        );
        return WindowStep::Held;
    }

    // 2. The free globals.
    if try_life_tap(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, movement, true,
        builder,
    ) || try_spread_curses(
        commands, combat_log, abilities, entity, combatant, my_pos, auras, ctx, builder,
    ) {
        return WindowStep::Acted;
    }
    let bolt_cast = calculate_cast_time(bolt_def.cast_time, auras);
    let mut others: Vec<&super::CombatantInfo> = ctx
        .alive_enemies()
        .into_iter()
        .filter(|e| e.entity != target_entity && !e.is_pet && !ctx.entity_is_immune(e.entity))
        .collect();
    others.sort_by(|a, b| {
        (a.current_health / a.max_health.max(1.0))
            .total_cmp(&(b.current_health / b.max_health.max(1.0)))
            .then(a.entity.cmp(&b.entity))
    });
    for other in &others {
        if try_corruption(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            other.entity,
            other.position,
            ctx,
            builder,
        ) {
            return WindowStep::Acted;
        }
    }
    if !being_kited && (!bolt_castable || bolt_cast.max(GCD) <= wait) {
        for other in &others {
            if try_shadowbolt(
                commands,
                combat_log,
                abilities,
                entity,
                combatant,
                my_pos,
                auras,
                other.entity,
                other.position,
                ctx,
                builder,
            ) {
                return WindowStep::Acted;
            }
        }
    }
    WindowStep::Open
}

/// Whether Shadow Trance (Nightfall's proc) is up: a live next-cast modifier
/// makes the Warlock's next Shadow Bolt instant. Shadow Bolt goes next.
pub fn shadow_trance_up(auras: Option<&ActiveAuras>) -> bool {
    next_cast::primed(auras, AbilityType::Shadowbolt).is_some_and(|m| m.instant)
}

/// Siphon Life (Affliction talent) on the kill target, unless this Warlock's
/// is already on it. A Warlock without the talent does not consider it.
fn try_siphon_life(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    target_immune: bool,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::SiphonLife;
    let Some(def) = abilities.get(&ability) else {
        return false;
    };
    if target_immune {
        builder.reject(ability, RejectionReason::TargetImmune);
        return false;
    }
    let mine_on_target = ctx.active_auras.get(&target_entity).is_some_and(|list| {
        list.iter()
            .any(|a| a.caster == Some(entity) && a.ability_name == def.name)
    });
    if mine_on_target {
        builder.reject(ability, RejectionReason::AlreadyApplied);
        return false;
    }
    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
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

    builder.choose(cleared, Some(target_entity), true);
    combatant.current_mana -= def.mana_cost;
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        target_tuple,
        "casts",
    );
    if let Some(pending) = AuraPending::from_ability(target_entity, entity, def) {
        commands.spawn(pending);
    }
    // The Shadow hands on the Warlock (client kits 114/118, AS-512). It has
    // no `CastingState`, so the marker is its only route to a caster gesture.
    // Spawned on the committed-use branch in BOTH modes (headless never reads
    // it; the match-exit `PlayMatchEntity` sweep reclaims it), per
    // `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: Some(target_entity),
            ability,
            is_crit: false,
        },
        PlayMatchEntity,
    ));
    if let Some(aura) = def.applies_aura.as_ref() {
        combat_log.log(
            CombatLogEventType::Buff,
            format!(
                "{} applies {} to enemy ({:.0} damage per {:.0}s for {:.0}s, drained to the caster)",
                combatant_id(combatant.team, combatant.slot, combatant.class),
                def.name,
                aura.magnitude,
                aura.tick_interval,
                aura.duration,
            ),
        );
    }
    true
}

/// Whether Shadowburn finishes `target`: it is below `kill_hp_threshold`,
/// the line at which the team calls an enemy low (`movement.ron`'s
/// `shared:` block).
pub fn shadowburn_finishes(target: &super::CombatantInfo, movement: &MovementConfig) -> bool {
    target.is_alive && target.health_pct() < movement.shared.kill_hp_threshold
}

/// Shadowburn (Destruction talent): instant Shadow damage on the kill target,
/// asked as a finisher ([`shadowburn_finishes`]). A Warlock without the
/// talent does not consider it.
fn try_shadowburn(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    target_immune: bool,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::Shadowburn;
    if abilities.get(&ability).is_none() {
        return false;
    }
    if target_immune {
        builder.reject(ability, RejectionReason::TargetImmune);
        return false;
    }
    cast_instant_hit(
        commands,
        combat_log,
        abilities,
        ability,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        ctx,
        builder,
    )
}

/// Whether the Warlock's own Immolate burns on `target`: Conflagrate's
/// precondition (it consumes that one, never another Warlock's).
pub fn own_immolate_on(ctx: &CombatContext, me: Entity, target: Entity) -> bool {
    ctx.has_own_dot(me, target, "Immolate")
}

/// Conflagrate (Destruction capstone): instant Fire damage on the kill
/// target that consumes the Warlock's own Immolate on it, cast as soon as
/// one burns there. A Warlock without the talent does not consider it.
fn try_conflagrate(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    target_immune: bool,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::Conflagrate;
    if abilities.get(&ability).is_none() {
        return false;
    }
    if target_immune {
        builder.reject(ability, RejectionReason::TargetImmune);
        return false;
    }
    if !own_immolate_on(ctx, entity, target_entity) {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: "no Immolate of its own on the target to consume".into(),
            },
        );
        return false;
    }
    cast_instant_hit(
        commands,
        combat_log,
        abilities,
        ability,
        entity,
        combatant,
        my_pos,
        auras,
        target_entity,
        target_pos,
        ctx,
        builder,
    )
}

/// An instant direct-damage cast on the target, through the cast gate (and
/// its friendly crowd-control guard: the hit would break it) and a
/// zero-length cast: `process_casting` lands it, charges its mana as it lands
/// and fires its `SpellHit`. On the global cooldown, and on its own.
fn cast_instant_hit(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    ability: AbilityType,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let def = abilities.get_unchecked(&ability);
    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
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

    builder.choose(cleared, Some(target_entity), true);
    combatant.start_cooldown(ability);
    combatant.global_cooldown = GCD;
    commands
        .entity(entity)
        .insert(CastingState::new(ability, target_entity, 0.0));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        &def.name,
        target_tuple,
        "casts",
    );
    true
}

/// Amplify Curse (Affliction talent) ahead of a `curse` it amplifies, cast on
/// `target`: when the curse would go out now (its own cast gate clears it)
/// and is not already primed. Off the global cooldown (TBC 18288 has no
/// global-cooldown category), so the curse follows on the next decision,
/// amplified. A Warlock without the talent does not consider it.
fn try_amplify_curse(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    curse: AbilityType,
    target: (Entity, Vec3),
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability = AbilityType::AmplifyCurse;
    let Some(def) = abilities.get(&ability) else {
        return false;
    };
    let amplifies = def
        .applies_aura
        .as_ref()
        .and_then(|a| a.next_cast.as_ref())
        .is_some_and(|m| m.covers(curse));
    if !amplifies {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: format!("{curse:?} is not a curse it amplifies"),
            },
        );
        return false;
    }
    if next_cast::primed(auras, curse).is_some() {
        builder.reject(ability, RejectionReason::AlreadyApplied);
        return false;
    }
    // Only for a curse that would go out now: an Amplify Curse spent ahead of
    // a curse that cannot be cast waits out its 30s for nothing.
    let curse_def = abilities.get_unchecked(&curse);
    if cast_gate(
        curse,
        curse_def,
        combatant,
        my_pos,
        auras,
        Some(target),
        ctx,
        curse_gate_opts(curse_def),
    )
    .is_err()
    {
        builder.reject(
            ability,
            RejectionReason::PreconditionUnmet {
                note: format!("{curse:?} cannot be cast now"),
            },
        );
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

    builder.choose(cleared, None, true);
    combatant.current_mana -= def.mana_cost;
    combatant.start_cooldown(ability);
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

/// Below this fraction of its mana pool the Warlock is MANA-STARVED, and a
/// Life Tap is worth its health. A tap at the shipped spell power gives back
/// about two fifths of the pool, so a tap from here never overflows it.
pub const LIFE_TAP_STARVED_FRACTION: f32 = 0.3;

/// Whether the Warlock should hold its Life Tap, which would convert `amount`
/// of its health into mana: `Err` names the first gate that holds it, in this
/// order. Asked under both AI profiles, whoever is on its team.
///
/// 1. **Not starved** — mana at or above [`LIFE_TAP_STARVED_FRACTION`] of
///    the pool: it does not need the mana.
/// 2. **Death range** — the tap would leave it dying: below
///    `urgency_hp_threshold` of its maximum health, the line the situation
///    calls a teammate dying at. At or above it, it is healthy enough to pay.
pub fn life_tap_hold(
    combatant: &Combatant,
    amount: f32,
    movement: &MovementConfig,
) -> Result<(), TapHold> {
    life_tap_hold_in(combatant, amount, None, movement)
}

/// [`life_tap_hold`], or — inside the Fear window (AS-495), `window_mana`
/// the mana the tap gives — with the starved line raised to every pool the
/// tap would not overfill: a global cooldown the Warlock would otherwise
/// idle is spent topping the pool up.
pub fn life_tap_hold_in(
    combatant: &Combatant,
    amount: f32,
    window_mana: Option<f32>,
    movement: &MovementConfig,
) -> Result<(), TapHold> {
    let starved_below = match window_mana {
        Some(mana) => {
            (combatant.max_mana - mana).max(combatant.max_mana * LIFE_TAP_STARVED_FRACTION)
        }
        None => combatant.max_mana * LIFE_TAP_STARVED_FRACTION,
    };
    if combatant.current_mana >= starved_below {
        return Err(TapHold::NotStarved {
            mana: combatant.current_mana,
            starved_below,
        });
    }
    let floor = combatant.max_health * movement.shared.urgency_hp_threshold;
    let health_after = combatant.current_health - amount;
    if health_after < floor {
        return Err(TapHold::DeathRange {
            health_after,
            floor,
        });
    }
    Ok(())
}

/// Life Tap's conversion, its one site: `health` off `combatant` and
/// `mana` on (as much as the health, or more under Improved Life Tap),
/// capped at the pool. The health is taken outright
/// (not damage) and the mana given outright (not healing).
///
/// Never kills: the death-range gate keeps the AI well clear, and a floor of
/// 1 health is the backstop. Neither half ever moves the wrong way — a
/// caster already below 1 health keeps what it has, and one already above
/// its pool keeps its mana.
pub fn convert_health_to_mana(combatant: &mut Combatant, health: f32, mana: f32) {
    let had = combatant.current_health;
    combatant.current_health = (had - health).max(had.min(1.0));
    let pool = combatant.current_mana;
    combatant.current_mana = (pool + mana).min(combatant.max_mana.max(pool));
}

/// Life Tap, when [`life_tap_hold`] lets it go and the cast gate clears it:
/// instant, on the global cooldown, no target. The conversion is
/// [`convert_health_to_mana`]: nothing absorbs, breaks, reveals or enrages on
/// the health, and arena dampening does not cut the mana.
fn try_life_tap(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    ctx: &CombatContext,
    movement: &MovementConfig,
    in_window: bool,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let life_tap = AbilityType::LifeTap;
    let def = abilities.get_unchecked(&life_tap);
    let Some(conversion) = def.health_to_mana else {
        return false;
    };
    let amount = conversion.amount(combatant.spell_power);
    let mana = conversion.mana_for(amount);

    if let Err(hold) = life_tap_hold_in(combatant, amount, in_window.then_some(mana), movement) {
        builder.reject(life_tap, RejectionReason::TapHeld { hold });
        return false;
    }
    let cleared = match cast_gate(
        life_tap,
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
            builder.reject(life_tap, reason);
            return false;
        }
    };

    builder.choose(cleared, None, true);

    convert_health_to_mana(combatant, amount, mana);
    combatant.global_cooldown = GCD;

    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Life Tap",
        None,
        "casts",
    );
    let msg = format!(
        "[LIFE TAP] {} converts {:.0} health into {:.0} mana ({:.0}/{:.0} health, {:.0}/{:.0} mana)",
        combatant_id(combatant.team, combatant.slot, combatant.class),
        amount,
        mana,
        combatant.current_health,
        combatant.max_health,
        combatant.current_mana,
        combatant.max_mana,
    );
    combat_log.log(CombatLogEventType::Buff, msg.clone());
    info!("{}", msg);

    // Cosmetic marker for the graphical router: Life Tap's landing plays on
    // the Warlock's own chest. Spawned in BOTH modes (headless never reads it;
    // the match-exit `PlayMatchEntity` sweep reclaims it), per
    // `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: None,
            ability: life_tap,
            is_crit: false,
        },
        PlayMatchEntity,
    ));

    true
}

/// Try to apply Corruption DoT to target.
fn try_corruption(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let corruption = AbilityType::Corruption;
    let corruption_def = abilities.get_unchecked(&corruption);

    // Only this Warlock's own Corruption stops a reapply: another Warlock's
    // ticks beside it.
    if ctx.has_own_dot(entity, target_entity, &corruption_def.name) {
        builder.reject(corruption, RejectionReason::AlreadyApplied);
        return false;
    }

    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        corruption,
        corruption_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(corruption, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), true);

    combatant.current_mana -= corruption_def.mana_cost;
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Corruption",
        target_tuple,
        "casts",
    );

    if let Some(aura_pending) = AuraPending::from_ability(target_entity, entity, corruption_def) {
        commands.spawn(aura_pending);
    }
    // The Shadow hands on the Warlock (client kits 114/118, AS-512). It has
    // no `CastingState`, so the marker is its only route to a caster gesture.
    // Spawned on the committed-use branch in BOTH modes (headless never reads
    // it; the match-exit `PlayMatchEntity` sweep reclaims it), per
    // `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: Some(target_entity),
            ability: corruption,
            is_crit: false,
        },
        PlayMatchEntity,
    ));

    combat_log.log(
        CombatLogEventType::Buff,
        format!(
            "{} applies Corruption to enemy (10 damage per 3s for 18s)",
            combatant_id(combatant.team, combatant.slot, combatant.class)
        ),
    );

    info!(
        "{} applies Corruption to enemy (10 damage per 3s for 18s)",
        combatant_id(combatant.team, combatant.slot, combatant.class)
    );

    true
}

/// Try to cast Unstable Affliction on target.
fn try_unstable_affliction(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ua = AbilityType::UnstableAffliction;
    let ua_def = abilities.get_unchecked(&ua);

    // Only this Warlock's own Unstable Affliction stops a reapply.
    if ctx.has_own_dot(entity, target_entity, &ua_def.name) {
        builder.reject(ua, RejectionReason::AlreadyApplied);
        return false;
    }

    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        ua,
        ua_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(ua, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), false);

    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(ua_def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(ua, target_entity, cast_time));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Unstable Affliction",
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} begins casting Unstable Affliction on enemy",
        combatant.team,
        combatant.class.name()
    );

    true
}

/// Try to cast Immolate on target.
fn try_immolate(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let immolate = AbilityType::Immolate;
    let immolate_def = abilities.get_unchecked(&immolate);

    // Only this Warlock's own Immolate stops a reapply.
    if ctx.has_own_dot(entity, target_entity, &immolate_def.name) {
        builder.reject(immolate, RejectionReason::AlreadyApplied);
        return false;
    }

    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        immolate,
        immolate_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(immolate, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), false);

    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(immolate_def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(immolate, target_entity, cast_time));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Immolate",
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} starts casting Immolate on enemy",
        combatant.team,
        combatant.class.name()
    );

    true
}

/// The Peel play's Fear on `attacker`: not on the Warlock's own target (its
/// damage would break the Fear at once), nor on one immune to damage or to
/// Fear by diminishing returns; then [`try_fear`].
#[allow(clippy::too_many_arguments)]
fn try_peel_fear(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    attacker: Entity,
    attacker_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let fear = AbilityType::Fear;
    if combatant.target == Some(attacker) {
        builder.reject(
            fear,
            RejectionReason::PreconditionUnmet {
                note: "peel: the attacker is the Warlock's own target — its damage breaks the \
                       Fear"
                    .into(),
            },
        );
        return false;
    }
    if ctx.entity_is_immune(attacker) {
        builder.reject(fear, RejectionReason::TargetImmune);
        return false;
    }
    if ctx.is_dr_immune(attacker, DRCategory::Fears) {
        builder.reject(
            fear,
            RejectionReason::DRImmune {
                category: DRCategory::Fears,
            },
        );
        return false;
    }
    try_fear(
        commands,
        combat_log,
        abilities,
        entity,
        combatant,
        my_pos,
        auras,
        attacker,
        attacker_pos,
        ctx,
        builder,
    )
}

/// Try to cast Fear on target.
fn try_fear(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let fear = AbilityType::Fear;
    let fear_def = abilities.get_unchecked(&fear);

    let opts = PreCastOpts::default();
    let cleared = match cast_gate(
        fear,
        fear_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(fear, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), false);

    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(fear_def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(fear, target_entity, cast_time));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Fear",
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} starts casting Fear on enemy",
        combatant.team,
        combatant.class.name()
    );

    true
}

/// Try to fire Death Coil at a peel target: instant Shadow projectile that, on
/// impact, deals damage, heals the Warlock for that damage (see
/// `projectiles.rs`), and applies a 3s never-breaking horror via the def's Fear
/// aura. Gated through `pre_cast_ok` (range/mana/cooldown/school-lock, a held
/// target, and a friendly CC its damage would break).
fn try_death_coil(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let death_coil = AbilityType::DeathCoil;
    let def = abilities.get_unchecked(&death_coil);

    // Its damage would break a friendly Polymorph, Freezing Trap or Fear,
    // even one inside the chain window that no longer counts as a hold.
    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        death_coil,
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
            builder.reject(death_coil, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), true);

    let projectile_speed = def.projectile_speed.unwrap_or(40.0);
    commands.spawn((
        Projectile {
            caster: entity,
            target: target_entity,
            ability: death_coil,
            speed: projectile_speed,
            caster_team: combatant.team,
            caster_slot: combatant.slot,
            caster_class: combatant.class,
            caster_pet_type: None,
            // A next-cast modifier Death Coil spent rides to its impact.
            next_cast: abilities.spent_modifier(death_coil),
        },
        Transform::from_translation(my_pos + Vec3::new(0.0, 1.5, 0.0)),
        PlayMatchEntity,
    ));
    // The Shadow hands on the Warlock (client kits 114/118, AS-512). It has
    // no `CastingState`, so the marker is its only route to a caster gesture.
    // Spawned on the committed-use branch in BOTH modes (headless never reads
    // it; the match-exit `PlayMatchEntity` sweep reclaims it), per
    // `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: Some(target_entity),
            ability: death_coil,
            is_crit: false,
        },
        PlayMatchEntity,
    ));

    combatant.current_mana -= def.mana_cost;
    combatant.start_cooldown(death_coil);
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Death Coil",
        target_tuple,
        "fires",
    );

    info!(
        "Team {} {} fires Death Coil (peel + lifesteal)",
        combatant.team,
        combatant.class.name()
    );

    true
}

/// Try to cast Shadow Bolt on target.
fn try_shadowbolt(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let shadowbolt = AbilityType::Shadowbolt;
    let shadowbolt_def = abilities.get_unchecked(&shadowbolt);

    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        shadowbolt,
        shadowbolt_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(shadowbolt, reason);
            return false;
        }
    };

    // Instant only while Shadow Trance primes it.
    builder.choose(
        cleared,
        Some(target_entity),
        shadowbolt_def.cast_time <= 0.0,
    );

    combatant.global_cooldown = GCD;
    let cast_time = calculate_cast_time(shadowbolt_def.cast_time, auras);

    commands
        .entity(entity)
        .insert(CastingState::new(shadowbolt, target_entity, cast_time));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Shadow Bolt",
        target_tuple,
        "begins casting",
    );

    info!(
        "Team {} {} starts casting {} on enemy",
        combatant.team,
        combatant.class.name(),
        shadowbolt_def.name
    );

    true
}

/// Try to channel Drain Life on target.
fn try_drain_life(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let drain_life = AbilityType::DrainLife;
    let drain_life_def = abilities.get_unchecked(&drain_life);

    let hp_percent = combatant.current_health / combatant.max_health;
    if hp_percent >= 0.8 {
        builder.reject(
            drain_life,
            RejectionReason::PreconditionUnmet {
                note: "HP above 80% — Drain Life is healing-gated".into(),
            },
        );
        return false;
    }

    let target_has_dot = ctx
        .active_auras
        .get(&target_entity)
        .map(|auras| {
            auras
                .iter()
                .any(|a| a.effect_type == AuraType::DamageOverTime)
        })
        .unwrap_or(false);

    if !target_has_dot {
        builder.reject(
            drain_life,
            RejectionReason::PreconditionUnmet {
                note: "no DoT on target — Drain Life maintains pressure".into(),
            },
        );
        return false;
    }

    let opts = PreCastOpts {
        check_friendly_cc: true,
        time_own_fear: true,
        ..Default::default()
    };
    let cleared = match cast_gate(
        drain_life,
        drain_life_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        opts,
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(drain_life, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), false);

    combatant.current_mana -= drain_life_def.mana_cost;
    combatant.global_cooldown = GCD;

    commands.entity(entity).insert(ChannelingState::new(
        drain_life,
        target_entity,
        drain_life_def,
    ));

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        "Drain Life",
        target_tuple,
        "begins channeling",
    );

    info!(
        "Team {} {} starts channeling Drain Life on enemy (HP: {:.0}%)",
        combatant.team,
        combatant.class.name(),
        hp_percent * 100.0
    );

    true
}

/// Try to spread curses to all enemies based on per-target preferences.
fn try_spread_curses(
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
    if combatant.warlock_curse_prefs.is_empty() {
        // No curse preferences configured — silently skip (don't litter the trace
        // with NoValidTarget for a feature this Warlock isn't using).
        return false;
    }

    let mut enemies: Vec<(Entity, Vec3, u8)> = ctx
        .combatants
        .iter()
        .filter_map(|(&enemy_entity, info)| {
            if info.team != combatant.team && info.current_health > 0.0 && !info.is_pet {
                Some((enemy_entity, info.position, info.slot))
            } else {
                None
            }
        })
        .collect();

    enemies.sort_by_key(|(_, _, slot)| *slot);

    for (enemy_entity, enemy_pos, enemy_slot) in enemies {
        if ctx.entity_is_immune(enemy_entity) {
            continue;
        }

        let curse_pref = combatant
            .warlock_curse_prefs
            .get(enemy_slot as usize)
            .copied()
            .unwrap_or(WarlockCurse::Agony);

        let has_our_curse = ctx
            .active_auras
            .get(&enemy_entity)
            .map(|auras| {
                auras.iter().any(|a| {
                    a.caster == Some(entity)
                        && (a.ability_name == "Curse of Agony"
                            || a.ability_name == "Curse of Weakness"
                            || a.ability_name == "Curse of Tongues"
                            || a.ability_name == "Curse of Exhaustion")
                })
            })
            .unwrap_or(false);

        if has_our_curse {
            continue;
        }

        let (ability, ability_name) = match curse_pref {
            WarlockCurse::Agony => (AbilityType::CurseOfAgony, "Curse of Agony"),
            WarlockCurse::Weakness => (AbilityType::CurseOfWeakness, "Curse of Weakness"),
            WarlockCurse::Tongues => (AbilityType::CurseOfTongues, "Curse of Tongues"),
            WarlockCurse::Exhaustion => (AbilityType::CurseOfExhaustion, "Curse of Exhaustion"),
        };

        if try_amplify_curse(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            ability,
            (enemy_entity, enemy_pos),
            ctx,
            builder,
        ) {
            return true;
        }

        if try_cast_curse(
            commands,
            combat_log,
            abilities,
            entity,
            combatant,
            my_pos,
            auras,
            enemy_entity,
            enemy_pos,
            ctx,
            ability,
            ability_name,
            builder,
        ) {
            return true;
        }
    }

    false
}

/// A curse's effect as the log states it, read off the config the cast
/// spends (an Amplify Curse's included): "14 damage per 4s for 24s".
fn curse_effect(
    ability: AbilityType,
    def: &crate::states::play_match::ability_config::AbilityConfig,
) -> String {
    let Some(aura) = def.applies_aura.as_ref() else {
        return String::new();
    };
    let lasts = if aura.duration >= 60.0 && aura.duration % 60.0 == 0.0 {
        format!("{:.0} min", aura.duration / 60.0)
    } else {
        format!("{:.0}s", aura.duration)
    };
    match ability {
        AbilityType::CurseOfAgony => format!(
            "{:.0} damage per {:.0}s for {lasts}",
            aura.magnitude, aura.tick_interval
        ),
        AbilityType::CurseOfWeakness => {
            format!(
                "-{:.0}% physical damage for {lasts}",
                aura.magnitude * 100.0
            )
        }
        AbilityType::CurseOfTongues => {
            format!("+{:.0}% cast time for {lasts}", aura.magnitude * 100.0)
        }
        AbilityType::CurseOfExhaustion => format!(
            "-{:.0}% movement speed for {lasts}",
            (1.0 - aura.magnitude) * 100.0
        ),
        _ => String::new(),
    }
}

/// The cast gate's options for a curse. A curse that deals damage (Agony)
/// would break a hold the team waits out, so it asks the friendly-CC gate,
/// timed to the Warlock's own Fear (`time_own_fear`). A curse that deals none
/// (Tongues, Weakness, Exhaustion) breaks no hold: only damage breaks a
/// Polymorph, a Freezing Trap or a Fear, so it goes on an enemy the team
/// holds (AS-495) — the window's free global on the Warlock's own feared
/// target, and as much on a teammate's Polymorph or Fear.
pub fn curse_gate_opts(
    def: &crate::states::play_match::ability_config::AbilityConfig,
) -> PreCastOpts {
    PreCastOpts {
        check_friendly_cc: def
            .applies_aura
            .as_ref()
            .is_some_and(|a| a.aura_type == AuraType::DamageOverTime),
        time_own_fear: true,
        ..Default::default()
    }
}

/// Cast a specific curse on a target.
fn try_cast_curse(
    commands: &mut Commands,
    combat_log: &mut CombatLog,
    abilities: &AbilityBook,
    entity: Entity,
    combatant: &mut Combatant,
    my_pos: Vec3,
    auras: Option<&ActiveAuras>,
    target_entity: Entity,
    target_pos: Vec3,
    ctx: &CombatContext,
    curse: AbilityType,
    ability_name: &str,
    builder: &mut DecisionEventBuilder<'_>,
) -> bool {
    let ability_def = abilities.get_unchecked(&curse);

    // A curse whose effect diminishes (Curse of Exhaustion's slow) is held off
    // a target immune to it: it would land nothing, and the Warlock would
    // recast it every global cooldown.
    let diminishes = ability_def.applies_aura.as_ref().and_then(|a| {
        a.dr_category
            .or_else(|| DRCategory::from_aura_type(&a.aura_type))
    });
    if let Some(category) = diminishes {
        if ctx.is_dr_immune(target_entity, category) {
            builder.reject(curse, RejectionReason::DRImmune { category });
            return false;
        }
    }

    let cleared = match cast_gate(
        curse,
        ability_def,
        combatant,
        my_pos,
        auras,
        Some((target_entity, target_pos)),
        ctx,
        curse_gate_opts(ability_def),
    ) {
        Ok(cleared) => cleared,
        Err(reason) => {
            builder.reject(curse, reason);
            return false;
        }
    };

    builder.choose(cleared, Some(target_entity), true);

    combatant.current_mana -= ability_def.mana_cost;
    combatant.global_cooldown = GCD;

    let target_tuple = ctx.combatants.get(&target_entity).map(|info| info.log_id());
    log_ability_use(
        combat_log,
        combatant.team,
        combatant.slot,
        combatant.class,
        ability_name,
        target_tuple,
        "casts",
    );

    if let Some(aura_pending) = AuraPending::from_ability(target_entity, entity, ability_def) {
        commands.spawn(aura_pending);
    }
    // The Shadow hands on the Warlock (client kits 114/118; Weakness's
    // 217/218, AS-512). A curse has no `CastingState`, so the marker is its
    // only route to a caster gesture.
    // Spawned on the committed-use branch in BOTH modes (headless never reads
    // it; the match-exit `PlayMatchEntity` sweep reclaims it), per
    // `cosmetic-marker-cross-mode-spawn-parity.md`.
    commands.spawn((
        InstantAbilityFired {
            caster: entity,
            target: Some(target_entity),
            ability: curse,
            is_crit: false,
        },
        PlayMatchEntity,
    ));

    let effect_description = curse_effect(curse, ability_def);

    combat_log.log(
        CombatLogEventType::Buff,
        format!(
            "{} applies {} to enemy ({})",
            combatant_id(combatant.team, combatant.slot, combatant.class),
            ability_name,
            effect_description
        ),
    );

    info!(
        "{} applies {} to enemy ({})",
        combatant_id(combatant.team, combatant.slot, combatant.class),
        ability_name,
        effect_description
    );

    true
}
