//! Dispel Effect Processing
//!
//! Processes dispel effects from Priest's Dispel Magic, Paladin's Cleanse,
//! Felhunter's Devour Magic, Shaman's Purge and the Bird's Master's Call.

use bevy::prelude::*;
use smallvec::SmallVec;

use crate::combat::log::{CombatLog, CombatLogEventType};
use crate::states::play_match::combat_core::{apply_healing, credit_healing_done};
use crate::states::play_match::components::*;
use crate::states::play_match::effects::backlash::{
    BacklashPending, DISPEL_BACKLASH_SILENCE_DURATION,
};
use crate::states::play_match::effects::bloom::BloomPending;
use crate::states::play_match::heal_numbers;
use crate::states::play_match::utils::combat_log_id_for;

/// Process pending dispels from Dispel Magic, Cleanse, Devour Magic, Purge or
/// Master's Call.
///
/// When a dispel is queued, a DispelPending component is spawned. This system
/// finds the target's auras its [`DispelScope`] takes and removes a random one.
pub fn process_dispels(
    mut commands: Commands,
    mut combat_log: ResMut<CombatLog>,
    pending_dispels: Query<(Entity, &DispelPending)>,
    mut combatants: Query<(&mut Combatant, &mut ActiveAuras)>,
    pet_query: Query<&Pet>,
    // Separate read-only Combatant query for the backlash team-comparison guard.
    // The mutable `combatants` query requires `&mut ActiveAuras`, which excludes
    // any combatant without an ActiveAuras component (e.g., a Warlock UA-caster
    // with no debuffs on themselves). The Without<ActiveAuras> filter makes this
    // disjoint from the mutable query, satisfying Bevy's borrow checker.
    teams_no_auras: Query<&Combatant, Without<ActiveAuras>>,
    mut game_rng: ResMut<GameRng>,
    dampening: Res<ArenaDampening>,
    transforms: Query<&Transform>,
    mut fct_states: Query<&mut FloatingTextState>,
) {
    // Deferred heals to apply after aura processing (avoids borrow conflicts)
    let mut deferred_heals: Vec<(Entity, f32)> = Vec::new();
    // Deferred UA backlash spawns. We collect (dispeller, caster, damage) from
    // each removed Unstable Affliction aura inside the dispel-target borrow scope,
    // then resolve the dispeller's team and spawn `BacklashPending` after the
    // borrow is released — avoids `&mut Combatant` aliasing on `combatants`.
    let mut deferred_backlashes: Vec<(Entity, Entity, f32)> = Vec::new();

    for (pending_entity, pending) in pending_dispels.iter() {
        // Get target's auras
        if let Ok((mut combatant, mut active_auras)) = combatants.get_mut(pending.target) {
            // Find all dispellable aura indices (SmallVec avoids heap allocation for typical aura counts)
            let dispellable_indices: SmallVec<[usize; 8]> = active_auras
                .auras
                .iter()
                .enumerate()
                .filter(|(_, a)| pending.scope.takes(a))
                .map(|(i, _)| i)
                .collect();

            if !dispellable_indices.is_empty() {
                // Randomly select one to remove (WoW Classic behavior), uniform
                // over the qualifying AURAS — a stacked aura is one candidate,
                // whatever its stacks. This randomness is INTENTIONAL design,
                // not a rough edge, and it is the only pick there is: no
                // remover chooses the aura it takes (a Purge's scope is every
                // purgeable buff). Keeping dispels and purges probabilistic
                // adds matchup variance and forces heavier purge investment to
                // reliably strip the buff you want. Do NOT change this to a
                // deterministic highest-value pick.
                let random_idx =
                    (game_rng.random_f32() * dispellable_indices.len() as f32) as usize;
                let idx_to_remove =
                    dispellable_indices[random_idx.min(dispellable_indices.len() - 1)];

                // ONE application comes off: a stacked aura (three stacks of
                // Lifebloom) loses one stack and stays; anything else goes
                // whole — and a whole DEBUFF, not one effect: a compound
                // debuff's riders come off with its face (see
                // `CompoundDebuff`). Only the face was ever a dispel candidate
                // above, so this changes nothing about WHICH debuff is rolled —
                // only how much of it actually leaves.
                let (removed_aura, stacks_left) = active_auras.take_one_at(idx_to_remove);

                // A buff that raised a stat when it landed gives it back when
                // it is taken, exactly as it does when it runs out — a purged
                // Mark of the Wild takes its health with it.
                if stacks_left == 0 {
                    combatant.reverse_stat_mutation(&removed_aura);
                }

                // A blooming aura blooms when it is taken, not only when it
                // runs out (TBC Lifebloom): the bearer is healed, whoever
                // removed it — for the stacks taken, so one stack's bloom when
                // one of several stacks comes off.
                if let Some(bloom) = BloomPending::for_ending(pending.target, &removed_aura) {
                    commands.spawn(bloom);
                }

                // Log the dispel using the provided log prefix; a stack taken
                // off a stacked aura says how many remain.
                let target_id = combat_log_id_for(&combatant, pet_query.get(pending.target).ok());
                let left = if stacks_left > 0 {
                    format!(" (one stack; {stacks_left} left)")
                } else {
                    String::new()
                };
                let line = format!(
                    "{} {} removed from {}{}",
                    pending.log_prefix, removed_aura.ability_name, target_id, left
                );
                combat_log.log(CombatLogEventType::Buff, line.clone());
                info!("{line}");

                // Spawn dispel visual effect — the ribbon that coils around the
                // dispelled combatant, climbs it and plays out (distinct from
                // the DispelBurst sphere, which Master's Call still uses). The
                // lifetime covers the climb AND the play-out; the split is
                // `PLAYOUT_FRACTION` in `rendering/effects/dispel_ribbon.rs`.
                // Cosmetic marker, both modes, never read by sim code.
                commands.spawn((
                    DispelRibbon {
                        target: pending.target,
                        source: RibbonSource::Dispel(pending.caster_class),
                        lifetime: 1.15,
                        initial_lifetime: 1.15,
                        spin: 0.0,
                    },
                    PlayMatchEntity,
                ));

                // Queue heal on successful dispel (Felhunter's Devour Magic)
                if let Some((heal_entity, heal_amount)) = pending.heal_on_success {
                    deferred_heals.push((heal_entity, heal_amount));
                }

                // Detect Unstable Affliction backlash. Match by ability name string
                // to mirror the pattern used elsewhere (e.g., Corruption / try_corruption).
                // The ability_name field is the canonical source of truth for which
                // ability spawned the aura, even if the same AuraType is reused.
                if removed_aura.ability_name == "Unstable Affliction" {
                    if let Some(caster) = removed_aura.caster {
                        // Snapshot data needed after the borrow is released.
                        deferred_backlashes.push((
                            pending.dispeller,
                            caster,
                            removed_aura.backlash_damage.unwrap_or(0.0),
                        ));
                    }
                }
            }
        }

        // Remove the pending dispel entity
        commands.entity(pending_entity).despawn();
    }

    // Apply deferred heals (Devour Magic self-heal)
    for (heal_entity, heal_amount) in deferred_heals {
        if let Ok((mut heal_combatant, heal_auras)) = combatants.get_mut(heal_entity) {
            if !heal_combatant.is_alive() {
                continue;
            }
            let actual_heal = apply_healing(
                &mut commands,
                heal_entity,
                &mut heal_combatant,
                Some(&heal_auras),
                &dampening,
                heal_amount,
            );
            // Its green number, by the one rule (`heal_numbers`): a heal that
            // landed nothing floats nothing. Devour Magic never crits.
            if let Ok(transform) = transforms.get(heal_entity) {
                let mut pattern = fct_states.get_mut(heal_entity).ok();
                heal_numbers::spawn_heal_number(
                    &mut commands,
                    heal_numbers::HealNumberAt {
                        position: transform.translation,
                        pattern: pattern.as_deref_mut(),
                    },
                    actual_heal,
                    false,
                );
            }
            if actual_heal > 0.0 {
                // Devour Magic is a Felhunter (pet) self-heal — resolve pet-aware.
                let healer_id = combat_log_id_for(&heal_combatant, pet_query.get(heal_entity).ok());
                credit_healing_done(&mut heal_combatant, actual_heal);
                let message = format!(
                    "[DEVOUR] {} heals for {:.0} from Devour Magic",
                    healer_id, actual_heal
                );
                combat_log.log_healing(
                    healer_id.clone(),
                    healer_id,
                    "Devour Magic".to_string(),
                    actual_heal,
                    false,
                    message,
                );
            }
        }
    }

    // Apply deferred Unstable Affliction backlash spawns. Resolved here (after
    // the dispel-target borrow scope) so we can read the dispeller and caster
    // teams via the same `combatants` query without aliasing conflicts.
    //
    // Team-comparison guard: only fire backlash when the dispeller is on a
    // DIFFERENT team than the original UA caster. If a Warlock's own team
    // dispels their UA (e.g., a friendly Priest cleanses to remove a misclick),
    // backlash should NOT fire — UA's penalty exists to deter ENEMY dispels.
    // Helper: read team from either query. The mutable `combatants` query covers
    // entities WITH ActiveAuras; the disjoint `teams_no_auras` query covers
    // entities WITHOUT ActiveAuras. Together they cover every combatant.
    let team_of = |entity: Entity| -> Option<u8> {
        combatants
            .get(entity)
            .map(|(c, _)| c.team)
            .ok()
            .or_else(|| teams_no_auras.get(entity).map(|c| c.team).ok())
    };

    for (dispeller, caster, damage) in deferred_backlashes {
        let Some(dispeller_team) = team_of(dispeller) else {
            continue;
        };
        let Some(caster_team) = team_of(caster) else {
            continue;
        };
        if dispeller_team == caster_team {
            continue;
        }

        commands.spawn(BacklashPending {
            dispeller,
            damage,
            // One value for every UA backlash. A future iteration can source
            // this from the ability's DispelBacklashConfig if per-ability
            // tuning is needed.
            silence_duration: DISPEL_BACKLASH_SILENCE_DURATION,
            caster,
        });
    }
}
