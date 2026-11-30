//! What can be played in the sandbox, and the transport that plays it.
//!
//! ## Entries are abilities, not animation subsystems
//!
//! The user picks "Frostbolt", not "casting orb" — that matches how the game is
//! thought about, and playing a whole ability shows how its effects COMPOSE
//! (orb grows, flash, projectile travels, impact) rather than showing one
//! subsystem in isolation. Body motion that no ability drives (walk bob, death
//! sink, victory bounce) has no home under an ability-only list, so it forms a
//! second category rather than being dropped.
//!
//! ## Families decide how an entry starts
//!
//! A hard cast is started by inserting a [`CastingState`]; the match's own
//! `process_casting` then resolves it, which is what keeps the preview faithful.
//! Instant abilities are applied inline inside each class AI's `try_*`
//! functions with no shared entry point, so they are **not yet playable** — the
//! extraction that makes them playable is Phase B of the plan. They are listed
//! rather than hidden so the gap is visible instead of looking like full
//! coverage.

use bevy::prelude::*;

use super::super::match_config::CharacterClass;
use super::super::play_match::abilities::AbilityType;
use super::super::play_match::ability_config::{AbilityConfig, AbilityDefinitions};
use super::super::play_match::class_ai::hunter::{spawn_flare, spawn_trap};
use super::super::play_match::class_ai::pet_ai::{
    execute_boar_charge, execute_masters_call, execute_spell_lock, execute_spider_web,
};
use super::super::play_match::class_ai::shaman::{totem_spacing_offset, totem_spec};
use super::super::play_match::components::{
    ActiveAuras, AuraPending, AuraType, BerserkerRagePending, CastingState, Celebrating,
    ChannelingState, ChargingState, Combatant, DRTracker, DeathAnimation, DisengagingState,
    DispelPending, DispelScope, DivineShieldPending, HealImpact, HitFlinch, HolyShockDamagePending,
    HolyShockHealPending, InstantAbilityFired, InterruptPending, MatchResults, Pet, PetType,
    PlayMatchEntity, SchoolImpact, ScreamBurst, Totem, TotemElement, TrapType, VictoryCelebration,
    VisualBody, WalkAnim,
};
use super::super::play_match::spawn_pet;
use super::super::play_match::talents::ResolvedBuild;
use super::super::play_match::{
    heal_style, landing_style, DISENGAGE_SPEED, MELEE_RANGE, TOTEM_DURATION, TOTEM_RADIUS,
};
use super::{SandboxEntity, SandboxStage};
use crate::combat::log::CombatLog;

/// Seconds the match's victory clock is seeded with when the sandbox plays the
/// winner bounce, and the floor it is never allowed to fall below.
///
/// `update_victory_celebration` is the ONLY thing that animates `Celebrating`,
/// and it early-returns unless a [`VictoryCelebration`] resource exists — so the
/// sandbox has to supply one or the entry plays nothing at all. But that same
/// system transitions to `GameState::Results` the moment the clock reaches zero,
/// which would eject the user from the sandbox. The clock is therefore REWOUND
/// to the top whenever it falls to the floor, so it drives the bounce forever
/// and can never fire the transition.
///
/// Rewinding rather than clamping matters: `update_victory_celebration` derives
/// its bounce phase from `CELEBRATION_SECS - time_remaining`, so a clamped clock
/// stops advancing and the bounce FREEZES at whatever height it held. The rewind
/// distance is `CELEBRATION_SECS - CELEBRATION_FLOOR_SECS` = 4.0s, an exact
/// multiple of the 0.5s bounce period, so the wrap is phase-continuous and the
/// bounce shows no seam.
const CELEBRATION_SECS: f32 = 5.0;
const CELEBRATION_FLOOR_SECS: f32 = 1.0;
/// Period of the celebration bounce (`update_victory_celebration` runs it at
/// 2 Hz). The rewind distance must be a whole number of these; the invariant is
/// enforced by test rather than computed from, so this is test-only.
#[cfg(test)]
const CELEBRATION_BOUNCE_PERIOD_SECS: f32 = 0.5;

/// Body motion that no ability triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyAnimation {
    WalkBob,
    /// Weapon swings driven by the real attack timer. Its own entry because the
    /// sandbox never sets a target, and `combat_auto_attack` needs one — so
    /// without this there was no way to preview the swing animations at all,
    /// which matters most now that weapons are visible.
    AutoAttack,
    DeathSink,
    VictoryBounce,
}

impl BodyAnimation {
    pub const ALL: [BodyAnimation; 4] = [
        BodyAnimation::WalkBob,
        BodyAnimation::AutoAttack,
        BodyAnimation::DeathSink,
        BodyAnimation::VictoryBounce,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BodyAnimation::WalkBob => "Walk bob",
            BodyAnimation::AutoAttack => "Auto attack",
            BodyAnimation::DeathSink => "Death sink",
            BodyAnimation::VictoryBounce => "Victory bounce",
        }
    }

    /// How long one pass reads for. Death has a real animation duration; the
    /// other two are continuous, so these are display windows before a loop
    /// restarts rather than intrinsic lengths.
    pub fn duration(self) -> f32 {
        match self {
            BodyAnimation::WalkBob => 3.0,
            // Long enough for several swings at any weapon speed.
            BodyAnimation::AutoAttack => 6.0,
            BodyAnimation::DeathSink => DeathAnimation::DURATION,
            BodyAnimation::VictoryBounce => 3.0,
        }
    }
}

/// One thing the user can select and play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxEntry {
    Ability(AbilityType),
    Body(BodyAnimation),
}

/// How an entry is started — the *application mechanism*, not `cast_time`. This
/// is the keystone classification (KTD1): it decides which start path an entry
/// takes and whether it is playable yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryFamily {
    /// Routed through `process_casting` by inserting a `CastingState` with the
    /// ability's own `cast_time` (0.0 for instants). Covers hard casts AND
    /// single-target damage/aura/projectile instants (M1) — the same code path.
    Cast,
    /// Channeled — inserts a `ChannelingState` (M2). Drain Life.
    Channel,
    /// Inserts a bespoke `*Pending` or movement component whose resolver / a
    /// sandbox-owned driver produces the visual (M3).
    Component,
    /// Spawns a world entity (totem, trap) or issues a `PetCommand` (M4).
    Entity,
    /// M1 for the outcome — a zero-duration `CastingState`, so `process_casting`
    /// applies damage, floating text and the aura from the same functions a
    /// match uses — PLUS the caster cosmetic that path cannot produce, spawned
    /// directly by [`spawn_sandbox_cosmetic`] (KTD3).
    ///
    /// Covers every ability whose visual is emitted inline by code the sandbox
    /// does not run: the class AIs (gated `in_state(GameState::PlayMatch)`) and
    /// `instant_landings.rs`'s `QueuedInstantAttack` drain. Leaving one of these on the
    /// `Cast` default fails SILENTLY — the preview still shows damage, so it
    /// looks fine, right up until the ability's signature never fires.
    ///
    /// This absorbed the former `InstantMelee` family, which was the identical
    /// mechanism under a name that had stopped being true: Hammer of Justice is
    /// a 10yd Holy stun and Frost Nova a caster-centred PBAoE, neither of them
    /// melee.
    Residue,
    /// Body motion started by inserting the driving component.
    Body,
    /// Defined as data (`abilities.ron`) but with no application code, or with
    /// no distinct visual of its own, so it has nothing to preview. No ability
    /// is here today — Wind Shear and Heroic Strike, the last two, gained
    /// visuals in AS-157 — and `every_ability_classifies_and_none_is_unsupported`
    /// keeps it that way; the variant is held, like the panel's `soon` tag,
    /// for the next ability defined before its visual.
    Unsupported,
}

impl EntryFamily {
    /// Whether this mechanism's start path is wired yet. Every mechanism is
    /// wired today, so this is true for every family except `Unsupported` —
    /// the property that makes the panel's `soon` tag unreachable scaffolding
    /// (see `ui.rs`). A future family joins this list when its start path
    /// lands, and renders as `soon` until it does.
    pub fn is_playable(self) -> bool {
        matches!(
            self,
            EntryFamily::Cast
                | EntryFamily::Channel
                | EntryFamily::Component
                | EntryFamily::Entity
                | EntryFamily::Residue
                | EntryFamily::Body
        )
    }
}

/// Whether a Cast/Channel entry should aim at the dummy (offensive/relational)
/// rather than the caster (self/friendly buff). Damage (base or scaled, as
/// [`AbilityConfig::is_damage`] reads it: Crusader Strike has only a weapon
/// coefficient), mana burn, an interrupt, or a hostile aura mark it offensive
/// (the target rule, KTD5).
///
/// The aura half delegates to [`AuraType::is_hostile_effect`], the match's own
/// exhaustive classifier. It used to be a private `matches!` over a hand-listed
/// subset of `AuraType` here, and it drifted exactly the way such a list always
/// does: it never listed `DamageReduction`, so once Curse of Weakness grew a
/// visual (AS-19) the preview played it over the CASTER. It also listed
/// `WeakenedSoul`, which a Priest hangs on the ALLY it shielded. Both are fixed
/// by not having a second list — a new `AuraType` variant now has to be
/// classified before the crate compiles.
pub fn entry_targets_dummy(config: &AbilityConfig) -> bool {
    if config.is_damage() || config.mana_burn_amount > 0.0 || config.is_interrupt {
        return true;
    }
    match config.applies_aura.as_ref() {
        Some(aura) => aura.aura_type.is_hostile_effect(),
        None => false,
    }
}

/// Whether an entry's visual REQUIRES a staged dummy — a relational entry that
/// would otherwise play an empty or self-targeted pass. Drives the UI's
/// dummy-off disable (AE3). Totems / traps (a fixed ground drop), self-buffs,
/// and Master's Call (cleanses the caster) do NOT need one; the four
/// dummy-targeting pet commands have no self fallback (no dummy → no pet), and
/// every other offensive/relational entry aims at the dummy.
pub(crate) fn entry_needs_dummy(entry: SandboxEntry, defs: &AbilityDefinitions) -> bool {
    let SandboxEntry::Ability(ability) = entry else {
        return false;
    };
    use AbilityType::*;
    match ability {
        SpiderWeb | BoarCharge | SpellLock | DevourMagic => true,
        // The empowered swing needs a victim to swing at.
        HeroicStrike => true,
        AirTotem | WaterTotem | EarthTotem | FireTotem | FreezingTrap | FrostTrap | Flare
        | MastersCall => false,
        _ => defs.get(&ability).map(entry_targets_dummy).unwrap_or(false),
    }
}

/// Classifies an ability by its application mechanism (KTD1). Config fields
/// resolve channels and the Cast default; a small explicit table handles the
/// component/entity/residue/unsupported cases config alone can't distinguish.
fn mechanism_for(ability: AbilityType, config: &AbilityConfig) -> EntryFamily {
    use AbilityType::*;
    match ability {
        // M3 — bespoke `*Pending` (resolvers run in the sandbox) and the two
        // movement instants (sandbox-owned dash driver, KTD6).
        DivineShield | BerserkerRage | HolyShock | DispelMagic | PaladinCleanse | Purge
        | Charge | Disengage => EntryFamily::Component,
        // A next-swing bonus: the sandbox queues it on the caster and lets the
        // real auto-attack swing it at the dummy (`drive_playback`).
        HeroicStrike => EntryFamily::Component,
        // M4 — world-entity drops and pet-dispatched abilities (Hunter pets +
        // the Warlock's Felhunter), all driven by drive_sandbox_pet.
        AirTotem | WaterTotem | EarthTotem | FireTotem | FreezingTrap | FrostTrap | Flare
        | SpiderWeb | BoarCharge | MastersCall | SpellLock | DevourMagic => EntryFamily::Entity,
        // M1 for the outcome plus a directly-spawned caster cosmetic. Psychic
        // Scream's burst predates the shared marker (bespoke `ScreamBurst`),
        // but its mechanism is the same shape.
        PsychicScream => EntryFamily::Residue,
        // Every ability whose combat path spawns an `InstantAbilityFired` —
        // a visual emitted by code the sandbox does not run, so the sandbox
        // must spawn the marker itself; one classified as `Cast` would
        // silently fail to fire its gesture (KTD1). DERIVED from the same
        // predicate combat code is audited against, so a new marker ability
        // can never forget this arm — but keep this guard arm BELOW the
        // explicit Component/Entity arms, which win by position for any
        // ability that ever appears in both (the classification test walks
        // every marker ability to catch exactly that shadowing).
        // (An interrupt's gesture fires at the interrupt lead, into a cast
        // the dummy is staged with — see `drive_sandbox_interrupt`.)
        a if InstantAbilityFired::is_spawned_for(a) => EntryFamily::Residue,
        // Wind Shear fires through `combat_ai.rs`'s interrupt dispatch with no
        // caster gesture: its whole visual is the landing on the victim, which
        // the sandbox's interrupt preview produces (`drive_sandbox_interrupt`).
        WindShear => EntryFamily::Residue,
        // Config-derived default: channels, else Cast (hard casts and every
        // single-target damage/aura/projectile instant resolve through a
        // `CastingState`).
        _ => {
            if config.channel_duration.is_some() {
                EntryFamily::Channel
            } else {
                EntryFamily::Cast
            }
        }
    }
}

/// A selectable row in the entry list.
pub struct EntryListing {
    pub entry: SandboxEntry,
    pub family: EntryFamily,
    pub label: String,
}

/// Builds the entry list for one caster class.
///
/// Ability rows are DERIVED from [`AbilityDefinitions`] via the `class`
/// attribution on each `abilities.ron` entry, so a newly defined ability is
/// previewable the moment it exists — there is no list to keep in sync. Pet
/// abilities (the Hunter's three pet commands, the Felhunter's two) come back
/// from the same call and preview via the staged pet.
pub fn entries_for_class(class: CharacterClass, defs: &AbilityDefinitions) -> Vec<EntryListing> {
    let abilities = defs.abilities_for_class(class);
    let mut listings: Vec<EntryListing> = abilities
        .into_iter()
        .filter_map(|ability| {
            let config = defs.get(&ability)?;
            let family = mechanism_for(ability, config);
            Some(EntryListing {
                entry: SandboxEntry::Ability(ability),
                family,
                label: config.name.clone(),
            })
        })
        .collect();

    listings.extend(BodyAnimation::ALL.into_iter().map(|body| EntryListing {
        entry: SandboxEntry::Body(body),
        family: EntryFamily::Body,
        label: body.label().to_string(),
    }));

    listings
}

/// Transport state: what is selected, whether it is running, and where it is.
#[derive(Resource)]
pub struct SandboxPlayback {
    pub selected: Option<SandboxEntry>,
    pub family: Option<EntryFamily>,
    pub looping: bool,
    pub playing: bool,
    /// Seconds elapsed within the current pass.
    pub elapsed: f32,
    /// Length of one pass, for the position readout.
    pub duration: f32,
    /// Set by the UI to (re)start the selected entry on the next tick.
    pub restart_requested: bool,
    /// Set by the UI to stop the current entry and return the caster to rest on
    /// the next tick.
    pub stop_requested: bool,
    /// Set by the UI to advance exactly one fixed tick while paused.
    pub step_requested: bool,
    /// Speed to return to when the transport unpauses.
    ///
    /// Held so Resume and Play restore the rung actually being watched. Assuming
    /// 1x would silently throw away a 0.1x setting the moment the user paused to
    /// look at something.
    pub resume_speed: f32,
}

impl Default for SandboxPlayback {
    fn default() -> Self {
        Self {
            selected: None,
            family: None,
            looping: false,
            playing: false,
            elapsed: 0.0,
            duration: 0.0,
            restart_requested: false,
            stop_requested: false,
            step_requested: false,
            resume_speed: 1.0,
        }
    }
}

impl SandboxPlayback {
    /// Selects an entry without starting it.
    pub fn select(&mut self, entry: SandboxEntry, family: EntryFamily) {
        self.selected = Some(entry);
        self.family = Some(family);
        self.elapsed = 0.0;
        self.playing = false;
    }

    /// Stops the current entry and asks the driver to tear its body state down.
    ///
    /// Clearing `playing` alone is NOT enough: [`drive_playback`] returns early
    /// when it is false, so a `Celebrating` / `DeathAnimation` / `CastingState`
    /// left on the caster would never be removed — and the victory clock the
    /// bounce needs would keep running toward its Results transition.
    pub fn stop(&mut self) {
        self.playing = false;
        self.restart_requested = false;
        self.stop_requested = true;
    }

    /// Stops playback AND drops the selection.
    ///
    /// Used when the caster class changes: entries are per-class, so a
    /// selection made against the previous class would otherwise stay live in
    /// the transport and let `Play` cast, say, a Mage's Frostbolt on a Warrior.
    pub fn clear_selection(&mut self) {
        self.stop();
        self.selected = None;
        self.family = None;
        self.elapsed = 0.0;
        self.duration = 0.0;
    }
}

/// Tail held after a pass finishes before a loop restarts, so the last frames
/// of an effect are seen rather than being cut off by the next pass.
pub const LOOP_TAIL_SECS: f32 = 0.6;

/// What the last pass left behind, swept by [`sweep_sandbox_leftovers`] once
/// every `Update` system has run.
///
/// The sweep takes the effect rigs a pass leaves (a DoT's state rig, a
/// shroud, a spirit) while the effect systems that emit onto them still run
/// this frame. Despawned from `drive_playback`, its despawn could flush ahead
/// of an emitter's `add_child` onto the same rig, and the client panicked on a
/// restart mid-effect (AS-507). Collected here, the rigs go in `Last`, after
/// every `Update` command has been applied, children and all.
#[derive(Resource, Default)]
pub struct SandboxSweep(pub Vec<Entity>);

/// Despawn what [`SandboxSweep`] collected. Registered in `Last`; a no-op on
/// any frame nothing was swept. An entity already gone (its own cleanup took
/// it this frame) is passed over.
pub fn sweep_sandbox_leftovers(mut commands: Commands, mut sweep: ResMut<SandboxSweep>) {
    for entity in sweep.0.drain(..) {
        if let Ok(mut e) = commands.get_entity(entity) {
            e.try_despawn();
        }
    }
}

/// Starts, advances, and loops the selected entry.
pub fn drive_playback(
    mut commands: Commands,
    time: Res<Time>,
    mut playback: ResMut<SandboxPlayback>,
    stage: Res<SandboxStage>,
    defs: Res<AbilityDefinitions>,
    mut bodies: Query<(&mut Transform, &VisualBody)>,
    mut gaits: Query<&mut WalkAnim>,
    children: Query<&Children>,
    celebration: Option<ResMut<VictoryCelebration>>,
    mut auras: Query<&mut ActiveAuras>,
    mut combatants: Query<&mut Combatant>,
    leftovers: Query<Entity, (With<PlayMatchEntity>, Without<SandboxEntity>)>,
    mut sweep: ResMut<SandboxSweep>,
) {
    let Some(caster) = stage.caster else { return };

    // Floor the victory clock BEFORE anything can return early. Every path out
    // of this system leaves the resource in place for at least a frame, and a
    // clock that reaches zero transitions to `GameState::Results`.
    if let Some(mut celebration) = celebration {
        if celebration.time_remaining < CELEBRATION_FLOOR_SECS {
            celebration.time_remaining = CELEBRATION_SECS;
        }
    }

    if playback.stop_requested {
        playback.stop_requested = false;
        playback.playing = false;
        clear_body_state(
            &mut commands,
            &stage,
            &children,
            &mut bodies,
            &mut gaits,
            &mut auras,
            &mut combatants,
            &leftovers,
            &mut sweep,
        );
        return;
    }

    if playback.restart_requested {
        playback.restart_requested = false;
        clear_body_state(
            &mut commands,
            &stage,
            &children,
            &mut bodies,
            &mut gaits,
            &mut auras,
            &mut combatants,
            &leftovers,
            &mut sweep,
        );
        // Snapshot the caster's identity/stats for component-mechanism entries
        // whose `*Pending` carries them to its resolver (Holy Shock scales off
        // spell power / crit; Divine Shield / Berserker Rage / dispels need
        // team/slot/class).
        let caster_info = combatants.get(caster).ok().map(|c| CasterInfo {
            team: c.team,
            slot: c.slot,
            class: c.class,
            spell_power: c.spell_power,
            crit_chance: c.crit_chance,
        });
        if start_entry(
            &mut commands,
            &playback,
            caster,
            stage.caster_home,
            stage.dummy,
            &defs,
            caster_info,
        ) {
            playback.playing = true;
            playback.elapsed = 0.0;
            playback.duration = entry_duration(&playback, &defs);
            // Auto-attack is the ONLY entry that wants a live target:
            // `combat_auto_attack` skips any combatant without one. Every other
            // entry leaves it cleared so nothing swings under the animation
            // being judged.
            if playback.selected == Some(SandboxEntry::Body(BodyAnimation::AutoAttack)) {
                if let (Some(dummy), Ok(mut combatant)) = (stage.dummy, combatants.get_mut(caster))
                {
                    combatant.target = Some(dummy);
                }
            }
            // Heroic Strike is the same live swing with the bonus queued, as
            // `try_heroic_strike` queues it — so it is the real empowered
            // swing that plays. The timer is primed so that swing is the
            // first one, the moment the caster is in range.
            if playback.selected == Some(SandboxEntry::Ability(AbilityType::HeroicStrike)) {
                if let (Some(dummy), Ok(mut combatant)) = (stage.dummy, combatants.get_mut(caster))
                {
                    combatant.target = Some(dummy);
                    combatant.next_attack_bonus_damage = combatant.attack_damage * 0.5;
                    combatant.attack_timer = HEROIC_STRIKE_PRIMED_TIMER;
                }
            }
            // An interrupt preview needs a cast to cut. The dummy starts one
            // at the caster; `drive_sandbox_interrupt` cuts it at
            // `INTERRUPT_LEAD_SECS`, through the match's own
            // `process_interrupts`.
            if let (Some(SandboxEntry::Ability(ab)), Some(dummy)) = (playback.selected, stage.dummy)
            {
                if defs.get(&ab).is_some_and(|c| c.is_interrupt) {
                    // A unit casts only what is in its book: whatever the
                    // dummy's class, the victim cast is granted to it.
                    if let Ok(mut victim) = combatants.get_mut(dummy) {
                        if !victim.book().contains(&INTERRUPT_VICTIM_CAST) {
                            let book = victim.book().clone().granting(&defs, INTERRUPT_VICTIM_CAST);
                            let staged = victim.clone().with_book(book);
                            *victim = staged;
                        }
                    }
                    commands.entity(dummy).insert(CastingState::new(
                        INTERRUPT_VICTIM_CAST,
                        caster,
                        INTERRUPT_VICTIM_CAST_SECS,
                    ));
                }
            }
            // A dispel needs a dispellable aura present BEFORE process_dispels
            // runs, or nothing is stripped and no ribbon spawns. Stage it
            // directly into the dummy's ActiveAuras (immediate — an AuraPending
            // would resolve AFTER process_dispels in the Phase-1 order and be
            // missed). Cleared between passes by clear_body_state.
            //
            // Two auras, because the two halves of the family strip different
            // things and `Aura::can_be_dispelled` is strict about it: Dispel
            // Magic, Cleanse and Devour Magic remove magic DEBUFFS (a slow, a
            // root, a fear...), while Purge removes BUFFS through a pinned
            // filter. The first build staged only Arcane Intellect, which
            // `can_be_dispelled` rejects, so every dispel entry stripped
            // nothing and previewed nothing — pinned by
            // `every_dispel_entry_strips_something_in_the_sandbox`.
            if let (Some(SandboxEntry::Ability(ab)), Some(dummy)) = (playback.selected, stage.dummy)
            {
                if matches!(
                    ab,
                    AbilityType::DispelMagic
                        | AbilityType::PaladinCleanse
                        | AbilityType::Purge
                        | AbilityType::DevourMagic
                ) {
                    let staged: Vec<_> = [AbilityType::Frostbolt, AbilityType::ArcaneIntellect]
                        .into_iter()
                        .filter_map(|ability| defs.get(&ability))
                        .filter_map(|def| AuraPending::from_ability(dummy, caster, def))
                        .map(|pending| pending.aura)
                        .collect();
                    // `spawn_combatant` only gives a unit an `ActiveAuras` up
                    // front for a Rogue's weapon poison; everyone else gets
                    // one lazily when a first aura lands. The dummy has none,
                    // so a push into a missing component was a silent no-op —
                    // and `process_dispels` skips a target without one anyway.
                    // The insert is deferred but lands before the next
                    // FixedUpdate, which is when the pending resolves.
                    if let Ok(mut active) = auras.get_mut(dummy) {
                        active.auras.extend(staged);
                    } else {
                        commands.entity(dummy).insert(ActiveAuras { auras: staged });
                    }
                }
            }
        }
        return;
    }

    if !playback.playing {
        return;
    }

    playback.elapsed += time.delta_secs();

    if playback.elapsed >= playback.duration + LOOP_TAIL_SECS {
        if playback.looping {
            playback.restart_requested = true;
        } else {
            playback.playing = false;
            clear_body_state(
                &mut commands,
                &stage,
                &children,
                &mut bodies,
                &mut gaits,
                &mut auras,
                &mut combatants,
                &leftovers,
                &mut sweep,
            );
        }
    }
}

/// Extra pass time held after an aura-applying cast resolves, so the applied
/// state is actually watchable. A CC's/DoT's/buff's subject only EXISTS after
/// the cast lands: at `cast_time` alone the pass ends one loop tail (0.6s) after
/// the aura applies, far too short to read (e.g. a sheep's hop, a fear panic
/// run, a shield bubble). Generalizes the old per-ability Polymorph/Fear holds
/// to every aura entry (KTD5); non-aura casts (pure damage) need no hold.
const AURA_HOLD_SECS: f32 = 4.0;

/// Slack left after a projectile lands, so its impact burst plays out inside
/// the preview window rather than being cut off at the moment of contact.
/// Comfortably longer than the longest bolt burst.
const IMPACT_TAIL_SECS: f32 = 0.8;

/// Length of one pass of the selected entry.
///
/// `pub` so the snapshot fixture can DERIVE the transport panel's duration
/// readout through the same call the driver makes, instead of restating a
/// number. Every other link in that chain — [`SandboxPlayback`], its fields,
/// [`SandboxPlayback::select`], [`entries_for_class`] — was already public;
/// this was the last private one, and while it stayed private the fixture's
/// only option was a literal, which is how the blessed baseline came to show a
/// Frostbolt pass 5.26s shorter than the one the screen actually plays.
pub fn entry_duration(playback: &SandboxPlayback, defs: &AbilityDefinitions) -> f32 {
    match playback.selected {
        Some(SandboxEntry::Ability(ability)) => {
            let Some(config) = defs.get(&ability) else {
                return 1.0;
            };
            // Channels run for their channel duration; aura entries and the
            // component/residue mechanisms (bubble, dash, holy flash, scream
            // burst) hold past cast_time so the applied state reads; a pure
            // damage cast is just cast_time.
            let holds = config.applies_aura.is_some()
                || matches!(
                    playback.family,
                    Some(EntryFamily::Component)
                        | Some(EntryFamily::Residue)
                        | Some(EntryFamily::Entity)
                );
            // A projectile is not finished when its CAST is. The missile still
            // has to cross the stage and land, and both of those are most of
            // what a projectile animation is.
            //
            // Without this the window closed at `cast_time` for any projectile
            // carrying no aura, so Shadow Bolt got 2.0s — its cast and nothing
            // else — while Frostbolt got 5.5s purely because its slow aura
            // bought it the hold below. Two abilities that are the same shape
            // read as completely different lengths, and the newer half of the
            // animation (flight, then impact) was never on screen at all.
            let travel = config
                .projectile_speed
                .map(|speed| super::STAGE_SEPARATION * 2.0 / speed.max(0.1) + IMPACT_TAIL_SECS)
                .unwrap_or(0.0);
            // A direct-effect cast that lands through the shared school impact
            // (Mind Blast) has its landing to show too, and it lingers longer
            // than a bolt burst — without this its window closed at the
            // moment of release, exactly the projectile bug in another shape.
            let landing = if config.projectile_speed.is_none() {
                match SchoolImpact::anchor_for(ability) {
                    Some(_) => {
                        landing_style(ability, config.spell_school).life() + IMPACT_TAIL_SECS
                    }
                    None => 0.0,
                }
            } else {
                0.0
            };
            // A heal's landing (rendering/effects/heal_impact.rs) spawns at
            // cast completion and plays for its style's full life — emit
            // window plus the longest mote's own life. Without this term a
            // heal window closed at `cast_time` (Flash Heal: 1.50s), so the
            // impact the entry exists to preview was cut off at the exact
            // frame it began. Derived from the same `heal_style` table the
            // renderer plays, so a retuned landing can never outlive its
            // preview window. Routed via `HealImpact::kind_for` — the single
            // routing table the spawn sites use.
            let heal_landing = HealImpact::kind_for(ability)
                .map(|kind| heal_style(kind).life() + IMPACT_TAIL_SECS)
                .unwrap_or(0.0);

            if let Some(channel) = config.channel_duration {
                channel
            } else if holds {
                // The hold and a heal landing run CONCURRENTLY after the cast
                // resolves, so the window needs the longer of them, not their
                // sum (Holy Shock: the 4.0s hold already covers its 3.05s
                // heal-stream tail).
                config.cast_time + AURA_HOLD_SECS.max(heal_landing) + travel + landing
            } else {
                config.cast_time + travel + landing + heal_landing
            }
        }
        Some(SandboxEntry::Body(body)) => body.duration(),
        None => 0.0,
    }
}

/// Spawns the cosmetic marker this ability's combat path emits inline, which no
/// `process_casting` route can produce.
///
/// The sandbox runs neither the class AIs (gated `in_state(GameState::PlayMatch)`)
/// nor `instant_landings.rs`'s `QueuedInstantAttack` drain, so for a `Residue` entry it
/// has to emit the marker itself. Spawning the marker ALONE is not enough — an
/// ability with no signature yet has nothing listening, and the preview would
/// lose its damage number — so the caller pairs this with the zero-duration
/// `CastingState` that lets `process_casting` produce the real outcome.
///
/// The `InstantAbilityFired` arm is driven by
/// [`InstantAbilityFired::is_spawned_for`], the same predicate combat code is
/// audited against, so the sandbox cannot drift from what a match spawns.
fn spawn_sandbox_cosmetic(
    commands: &mut Commands,
    ability: AbilityType,
    caster: Entity,
    target: Entity,
) {
    // Psychic Scream's burst predates the shared marker and keys on
    // `Added<ScreamBurst>` rather than on the ability, so it stays bespoke.
    if ability == AbilityType::PsychicScream {
        commands.spawn((
            ScreamBurst {
                caster,
                lifetime: 0.6,
                initial_lifetime: 0.6,
            },
            PlayMatchEntity,
        ));
        return;
    }
    if InstantAbilityFired::is_spawned_for(ability) {
        commands.spawn((
            InstantAbilityFired {
                caster,
                target: if InstantAbilityFired::is_caster_centred(ability) {
                    None
                } else {
                    Some(target)
                },
                ability,
                is_crit: false,
            },
            PlayMatchEntity,
        ));
    }
}

/// Caster stat snapshot for component-mechanism entries whose `*Pending`
/// carries the caster's identity/stats to its resolver.
#[derive(Clone, Copy)]
struct CasterInfo {
    team: u8,
    slot: u8,
    class: CharacterClass,
    spell_power: f32,
    crit_chance: f32,
}

/// Starts an M3 (component-insert) entry. `*Pending` components are spawned as
/// standalone `PlayMatchEntity` entities whose existing resolvers (all NON
/// decide-gated) produce the visual; the two movement instants insert their dash
/// component for the sandbox-owned `drive_sandbox_dash` to advance, because
/// their real driver `move_to_target` is AI-decision-gated off here (KTD6).
fn start_component_entry(
    commands: &mut Commands,
    ability: AbilityType,
    caster: Entity,
    dummy: Option<Entity>,
    caster_info: Option<CasterInfo>,
) -> bool {
    let Some(info) = caster_info else {
        return false;
    };
    match ability {
        AbilityType::DivineShield => {
            commands.spawn((
                DivineShieldPending {
                    caster,
                    caster_team: info.team,
                    caster_slot: info.slot,
                    caster_class: info.class,
                },
                PlayMatchEntity,
            ));
        }
        AbilityType::BerserkerRage => {
            commands.spawn((
                BerserkerRagePending {
                    caster,
                    caster_team: info.team,
                    caster_slot: info.slot,
                    caster_class: info.class,
                },
                PlayMatchEntity,
            ));
        }
        AbilityType::HolyShock => {
            // Damage on the dummy is the more legible preview; heal self if the
            // dummy is off.
            if let Some(dummy) = dummy {
                commands.spawn((
                    HolyShockDamagePending {
                        caster,
                        caster_book: crate::states::play_match::ability_book::AbilityBook::shipped(
                            info.class,
                        ),
                        caster_spell_power: info.spell_power,
                        caster_crit_chance: info.crit_chance,
                        caster_team: info.team,
                        caster_slot: info.slot,
                        caster_class: info.class,
                        target: dummy,
                        // The caster stands at -X and the dummy at +X.
                        impact_from: Vec3::NEG_X,
                    },
                    PlayMatchEntity,
                ));
            } else {
                commands.spawn((
                    HolyShockHealPending {
                        caster,
                        caster_book: crate::states::play_match::ability_book::AbilityBook::shipped(
                            info.class,
                        ),
                        caster_spell_power: info.spell_power,
                        caster_crit_chance: info.crit_chance,
                        caster_team: info.team,
                        caster_slot: info.slot,
                        caster_class: info.class,
                        target: caster,
                    },
                    PlayMatchEntity,
                ));
            }
        }
        AbilityType::DispelMagic | AbilityType::PaladinCleanse | AbilityType::Purge => {
            let target = dummy.unwrap_or(caster);
            // Purge strips BUFFS — any purgeable one, picked at random,
            // exactly as the Shaman AI spawns it (`class_ai/mod.rs`,
            // `[PURGE]`); the staged Arcane Intellect is one. Under the
            // dispel scope it would match only debuffs, and a Purge would
            // preview nothing.
            let (log_prefix, scope): (&'static str, DispelScope) = match ability {
                AbilityType::PaladinCleanse => ("[CLEANSE]", DispelScope::MagicOrPoison),
                AbilityType::Purge => ("[PURGE]", DispelScope::Purge),
                _ => ("[DISPEL]", DispelScope::Magic),
            };
            commands.spawn((
                DispelPending {
                    target,
                    dispeller: caster,
                    log_prefix,
                    caster_class: info.class,
                    heal_on_success: None,
                    scope,
                },
                PlayMatchEntity,
            ));
        }
        AbilityType::Charge => {
            commands.entity(caster).insert(ChargingState {
                target: dummy.unwrap_or(caster),
            });
        }
        // Queued on the caster by `drive_playback`, which owns the mutable
        // `Combatant`; the real auto-attack swings it.
        AbilityType::HeroicStrike => {}
        AbilityType::Disengage => {
            // The caster stages at -x with the dummy at +x, so the retreat leap
            // is in -x.
            commands.entity(caster).insert(DisengagingState {
                direction: Vec3::new(-1.0, 0.0, 0.0),
                distance_remaining: 12.0,
            });
        }
        _ => return false,
    }
    true
}

/// Starts an M4 (entity-spawn) entry. Totems (and traps, U5b) are world-entity
/// drops whose existing resolvers / visual systems run in the sandbox; they are
/// tagged `PlayMatchEntity` so `clear_body_state`'s leftover sweep reclaims them
/// between passes. Spawned from the SAME data gameplay uses (`shaman::totem_spec`)
/// so the preview can never drift from the real totem.
fn start_entity_entry(
    commands: &mut Commands,
    ability: AbilityType,
    caster: Entity,
    caster_home: Vec3,
    caster_info: Option<CasterInfo>,
) -> bool {
    let Some(info) = caster_info else {
        return false;
    };
    use AbilityType::*;
    let element = match ability {
        AirTotem => Some(TotemElement::Air),
        WaterTotem => Some(TotemElement::Water),
        EarthTotem => Some(TotemElement::Earth),
        FireTotem => Some(TotemElement::Fire),
        _ => None,
    };
    if let Some(element) = element {
        let (_, aura_type, magnitude, spell_school) = totem_spec(element);
        let drop = caster_home + totem_spacing_offset(element);
        commands.spawn((
            Transform::from_translation(Vec3::new(drop.x, 0.0, drop.z)),
            Totem {
                owner_team: info.team,
                owner: caster,
                element,
                radius: TOTEM_RADIUS,
                duration_remaining: TOTEM_DURATION,
                aura_type,
                magnitude,
                spell_school,
            },
            PlayMatchEntity,
        ));
        return true;
    }

    // Traps — thrown toward the dummy's staged spot (mirror across origin), so
    // the launch arc reads. Reuses hunter::spawn_trap (same code gameplay uses).
    let trap_type = match ability {
        FreezingTrap => Some(TrapType::Freezing),
        FrostTrap => Some(TrapType::Frost),
        _ => None,
    };
    if let Some(trap_type) = trap_type {
        let landing = Vec3::new(-caster_home.x, 0.0, 0.0);
        spawn_trap(commands, caster, info.team, caster_home, landing, trap_type);
        return true;
    }

    // Flare — lit on the dummy's staged spot (mirror across origin), from the
    // same spawn gameplay uses.
    if ability == Flare {
        spawn_flare(
            commands,
            caster,
            info.team,
            Vec3::new(-caster_home.x, 0.0, 0.0),
        );
        return true;
    }

    // Pet commands are driven by `drive_sandbox_pet` (it needs `CombatLog` + the
    // spawned pet, unavailable here) — just mark the entry started so the
    // transport plays and that system takes over.
    if matches!(
        ability,
        SpiderWeb | BoarCharge | MastersCall | SpellLock | DevourMagic
    ) {
        return true;
    }

    false
}

/// Starts the entry. Returns false when it could not start (no target for an
/// ability that needs one, or a mechanism whose start path is not wired yet).
fn start_entry(
    commands: &mut Commands,
    playback: &SandboxPlayback,
    caster: Entity,
    caster_home: Vec3,
    dummy: Option<Entity>,
    defs: &AbilityDefinitions,
    caster_info: Option<CasterInfo>,
) -> bool {
    match playback.selected {
        Some(SandboxEntry::Ability(ability)) => {
            let Some(config) = defs.get(&ability) else {
                return false;
            };
            // Target rule (KTD5): offensive/relational entries aim at the dummy
            // (self is the honest fallback when none is staged); self/friendly
            // buffs aim at the caster, so the buff visual lands on the right unit.
            // NOTE: relational entries are NOT yet greyed out when the dummy is
            // off — that gate (AE3) is deferred. A Cast relational entry then
            // self-targets and still renders; a pet-command entry (Entity) has
            // no target and no-ops until a dummy is staged.
            let target = if entry_targets_dummy(config) {
                dummy.unwrap_or(caster)
            } else {
                caster
            };
            match playback.family {
                // M1 / hard casts — resolve through process_casting.
                Some(EntryFamily::Cast) => {
                    commands.entity(caster).insert(CastingState::new(
                        ability,
                        target,
                        config.cast_time,
                    ));
                    true
                }
                // M2 channels — shared entry point (`ChannelingState::new`,
                // as the Warlock starts one);
                // process_channeling resolves the ticks and drives the beam.
                Some(EntryFamily::Channel) => {
                    commands
                        .entity(caster)
                        .insert(ChannelingState::new(ability, target, config));
                    true
                }
                // M3 — bespoke `*Pending` / movement components.
                Some(EntryFamily::Component) => {
                    start_component_entry(commands, ability, caster, dummy, caster_info)
                }
                // M4 — world-entity drops (totems, traps) and pet commands.
                Some(EntryFamily::Entity) => {
                    start_entity_entry(commands, ability, caster, caster_home, caster_info)
                }
                // An interrupt needs a cast to cut: `drive_playback` stages
                // one on the dummy now, and `drive_sandbox_interrupt` fires
                // the interrupt into it once it has visibly grown.
                Some(EntryFamily::Residue) if config.is_interrupt => true,
                Some(EntryFamily::Residue) => {
                    commands.entity(caster).insert(CastingState::new(
                        ability,
                        target,
                        config.cast_time,
                    ));
                    spawn_sandbox_cosmetic(commands, ability, caster, target);
                    true
                }
                _ => false,
            }
        }
        Some(SandboxEntry::Body(body)) => {
            match body {
                BodyAnimation::DeathSink => {
                    commands.entity(caster).insert(DeathAnimation {
                        progress: 0.0,
                        fall_direction: Vec3::X,
                    });
                }
                BodyAnimation::VictoryBounce => {
                    commands
                        .entity(caster)
                        .insert(Celebrating { bounce_offset: 0.0 });
                    // `Celebrating` is inert on its own: the bounce is written
                    // by `update_victory_celebration`, which bails without this
                    // resource — and `update_walk_animation` explicitly cedes
                    // the Y axis to it, so the caster would stand frozen.
                    commands.insert_resource(VictoryCelebration {
                        winner: None,
                        time_remaining: CELEBRATION_SECS,
                        match_results: MatchResults {
                            winner: None,
                            duration_secs: 0.0,
                            team1_combatants: Vec::new(),
                            team2_combatants: Vec::new(),
                            pet_damage_links: Default::default(),
                            ai_profiles: Default::default(),
                        },
                        match_metadata: Default::default(),
                        choreography: Default::default(),
                    });
                }
                // Both of these are driven from `position_caster`, which owns
                // the combatant transform: the bob needs real movement, and the
                // swing needs the caster inside its own weapon's range.
                BodyAnimation::WalkBob | BodyAnimation::AutoAttack => {}
            }
            true
        }
        None => false,
    }
}

/// Removes body-animation state and returns the visual body to rest.
///
/// `animate_death` writes the `VisualBody` child's transform, so removing the
/// component alone would leave the caster lying on the floor for the next pass.
///
/// **Resetting that transform is only half the job.** The body's local Y is
/// composed — `rest_y + WalkAnim::body_offset + flinch` (`gait.rs`) — and the
/// gait recovers its own contribution from `body_offset`, never from what is
/// on the transform. A write from out here therefore no longer reaches the
/// gait, so both live contributors have to be cleared in their own terms:
///
/// * `HitFlinch` survives outright. A pass cut short between the victim's
///   auto-attack and the dip's 0.35s expiry leaves the dip composed into the
///   next take.
/// * `body_offset` survives whenever the gait is in its settle-to-idle ease —
///   the ~0.17s at `GAIT_SETTLE_RATE` after a walked take stops moving. The
///   ease used to read the transform back, which made it a no-op against a
///   reset; now it writes the stale offset over the height just zeroed and
///   eases THAT out. (Outside that window the gait is not idle and rewrites
///   its offset from `phase` anyway, as it always did.)
///
/// This function is a WRITER of that channel, and is named as one in
/// `apply_gait_offset`'s doc.
fn clear_body_state(
    commands: &mut Commands,
    stage: &SandboxStage,
    children: &Query<&Children>,
    bodies: &mut Query<(&mut Transform, &VisualBody)>,
    gaits: &mut Query<&mut WalkAnim>,
    auras: &mut Query<&mut ActiveAuras>,
    combatants: &mut Query<&mut Combatant>,
    leftovers: &Query<Entity, (With<PlayMatchEntity>, Without<SandboxEntity>)>,
    sweep: &mut SandboxSweep,
) {
    let Some(caster) = stage.caster else { return };

    if let Ok(mut e) = commands.get_entity(caster) {
        e.remove::<DeathAnimation>();
        e.remove::<Celebrating>();
        e.remove::<CastingState>();
        e.remove::<ChannelingState>();
        e.remove::<ChargingState>();
        e.remove::<DisengagingState>();
    }
    // Paired with the insert in `start_entry`: left behind, the match's victory
    // clock keeps ticking down to its `GameState::Results` transition.
    commands.remove_resource::<VictoryCelebration>();

    // Auras are the real state carrier, and clearing them is what returns the
    // units to a PRISTINE look rather than just an idle one. Several visuals are
    // driven by aura presence and only revert when the aura goes: the Polymorph
    // mesh swap (`update_polymorph_visuals` restores the capsule when the aura
    // is gone — otherwise you get a sheep holding an axe, because the weapon
    // sockets are unaffected by the swap), the Unstable Affliction glow, DoT
    // drips, shield bubbles, and ice blocks. Without this, previewing Polymorph
    // and then switching entries left the dummy transformed indefinitely.
    for unit in stage.caster.into_iter().chain(stage.dummy) {
        if let Ok(mut active) = auras.get_mut(unit) {
            // Revert the MaxHealth/MaxMana stat bakes BEFORE the blunt clear.
            // `auras.clear()` drops the aura without running the `-= magnitude`
            // revert that normal expiry does (auras.rs), so a looping stat buff
            // (PW: Fortitude, Arcane Intellect) would otherwise accumulate its
            // bonus every pass — the staged unit's max HP/mana climbing without
            // bound. Mirrors the expiry revert; other buffs (AP/crit/SP) are
            // computed from active auras at use-time and need no revert here.
            if let Ok(mut combatant) = combatants.get_mut(unit) {
                for aura in active.auras.iter() {
                    match aura.effect_type {
                        AuraType::MaxHealthIncrease => combatant.max_health -= aura.magnitude,
                        AuraType::MaxManaIncrease => combatant.max_mana -= aura.magnitude,
                        _ => {}
                    }
                }
            }
            active.auras.clear();
        }
        if let Ok(mut combatant) = combatants.get_mut(unit) {
            combatant.target = None;
            // A Heroic Strike pass cut short before its swing.
            combatant.next_attack_bonus_damage = 0.0;
        }
        // The other two contributors to the composed body Y. A `HitFlinch` is
        // left on the auto-attack entry's victim when a pass is cut short, and
        // the gait's own channel survives the transform reset below.
        if let Ok(mut e) = commands.get_entity(unit) {
            e.remove::<HitFlinch>();
            // An interrupt preview's victim cast, if the pass ended before it
            // was cut.
            e.remove::<CastingState>();
        }
        if let Ok(mut walk) = gaits.get_mut(unit) {
            walk.body_offset = 0.0;
        }
    }

    // Effects spawned by the shared resolution systems are tagged
    // `PlayMatchEntity`, not `SandboxEntity` — projectiles still in flight,
    // impact bursts, casting orbs, floating text. The staged units carry BOTH
    // markers, so excluding `SandboxEntity` is what keeps this from despawning
    // the caster and dummy along with the debris. Swept in `Last`, not here:
    // the effect systems still emit onto these rigs this frame
    // ([`SandboxSweep`]).
    sweep.0.extend(leftovers.iter());

    if let Ok(kids) = children.get(caster) {
        for child in kids.iter() {
            if let Ok((mut transform, body)) = bodies.get_mut(child) {
                *transform = Transform::from_xyz(0.0, body.rest_y, 0.0);
            }
        }
    }
}

/// Distance a melee caster stands from the dummy for the auto-attack entry.
/// Comfortably inside `MELEE_RANGE` (2.5) so no swing is dropped for being a
/// hair out of range.
const MELEE_STANDOFF: f32 = 2.0;

/// The Heroic Strike entry's primed attack timer: past any weapon's interval,
/// so the first swing — the empowered one — lands the moment the caster is in
/// range instead of up to a whole interval into a 4s pass.
const HEROIC_STRIKE_PRIMED_TIMER: f32 = 10.0;

/// The cast an interrupt preview cuts. Immolate's orange orb shares a hue with
/// none of the four interrupt landings, so the landing and the orb's sputter
/// read apart.
const INTERRUPT_VICTIM_CAST: AbilityType = AbilityType::Immolate;
/// Long enough that the interrupt always lands mid-cast.
const INTERRUPT_VICTIM_CAST_SECS: f32 = 3.0;
/// When an interrupt preview fires into the victim's cast: late enough that
/// the casting orb has visibly grown, so its sputter reads.
pub const INTERRUPT_LEAD_SECS: f32 = 1.0;

/// Whether `elapsed` has just crossed the interrupt lead, given where it was
/// last frame. A restart rewinds `elapsed` to zero, so every pass crosses it
/// once.
fn crosses_interrupt_lead(last: f32, elapsed: f32) -> bool {
    last < INTERRUPT_LEAD_SECS && elapsed >= INTERRUPT_LEAD_SECS
}

/// Fires the interrupt of an interrupt preview into the dummy's staged cast.
///
/// A match queues Kick, Pummel and Wind Shear from `combat_ai.rs`, which the
/// sandbox does not run, so this queues the same `InterruptPending` and lets
/// the match's `process_interrupts` resolve it — the cast is cut, the orb
/// sputters, and the landing plays, all from the code a match uses. Kick's and
/// Pummel's weapon strokes come with it (`spawn_sandbox_cosmetic`). Spell
/// Lock is the Felhunter's, so `drive_sandbox_pet` fires it at the same lead.
pub fn drive_sandbox_interrupt(
    mut commands: Commands,
    playback: Res<SandboxPlayback>,
    stage: Res<SandboxStage>,
    defs: Res<AbilityDefinitions>,
    mut last: Local<f32>,
) {
    let elapsed = if playback.playing {
        playback.elapsed
    } else {
        0.0
    };
    let crossed = crosses_interrupt_lead(*last, elapsed);
    *last = elapsed;
    if !crossed {
        return;
    }
    let Some(SandboxEntry::Ability(ability)) = playback.selected else {
        return;
    };
    if ability == AbilityType::SpellLock {
        return;
    }
    let (Some(caster), Some(dummy), Some(config)) = (stage.caster, stage.dummy, defs.get(&ability))
    else {
        return;
    };
    if !config.is_interrupt {
        return;
    }
    commands.spawn((
        InterruptPending {
            caster,
            target: dummy,
            ability,
            lockout_duration: config.lockout_duration,
        },
        PlayMatchEntity,
    ));
    spawn_sandbox_cosmetic(&mut commands, ability, caster, dummy);
}

/// How far from the caster the dummy stands to preview Frost Nova, in yards.
///
/// The staged separation puts the pair 16yd apart, but Frost Nova is
/// caster-centred with a 10yd wavefront — so at home the dummy sits OUTSIDE the
/// nova entirely. The sandbox's zero-duration `CastingState` re-checks only
/// alive and line-of-sight, never range, so the dummy still took the Root and
/// froze INSTANTLY while the rings visibly stopped 6yd short of it: a preview
/// showing a wave that never reaches a unit it just froze, which is precisely
/// the propagation this ability exists to display. Inside the radius, and far
/// enough out that the arrival delay is a visible fraction of the wave's
/// 0.867s travel.
const NOVA_PREVIEW_DISTANCE: f32 = 7.5;

/// Radius and angular speed of the circle a staged unit walks for the
/// position-driven entries. The radius is deliberately small: at 3yd the unit
/// walked clean out of the camera presets' shot, which made the entries whose
/// whole subject is locomotion the hardest ones to actually watch.
const WALK_RADIUS: f32 = 1.4;
const WALK_ANGULAR_SPEED: f32 = 1.4;

/// The sheep's circle. Slower than the caster's walk because the hop is what is
/// being judged, and in a match the polymorph wander runs at 20% movement speed
/// — a sheep sprinting a circle would misrepresent the gait it drives.
const SHEEP_RADIUS: f32 = 1.0;
const SHEEP_ANGULAR_SPEED: f32 = 0.9;

/// Walks a unit around a circle centred one radius BEHIND `home`, so the walk
/// starts exactly at `home` and eases away from it.
///
/// Phase comes from the pass clock, not absolute elapsed time. Keying the angle
/// off `time.elapsed_secs()` put the unit at an arbitrary point on the circle on
/// its first frame, teleporting it up to 2 * radius and driving the gait
/// systems' per-frame XZ delta into their `WALK_MAX_PHASE_STEP` clamp.
fn circle_walk(home: Vec3, elapsed: f32, radius: f32, angular_speed: f32) -> Vec3 {
    let angle = elapsed * angular_speed;
    Vec3::new(
        home.x - radius + angle.cos() * radius,
        home.y,
        home.z + angle.sin() * radius,
    )
}

/// Places the staged units for whichever entry is playing.
///
/// Owns the combatant transforms so the position-driven entries share a single
/// writer:
///
/// - **Walk bob** — `update_walk_animation` keys the bob off real per-tick XZ
///   movement (gating it on "moved since last frame" strobed the body at render
///   rates above the tick rate), so showing the bob means actually moving the
///   unit rather than faking component state.
/// - **Auto attack** — `combat_auto_attack` only swings inside the attacker's
///   own range, so a melee caster left at the staged 16yd separation would
///   never swing at all.
/// - **Polymorph** — `update_sheep_hop` is distance-driven for the same reason,
///   so the DUMMY (the unit that turns into a sheep) is what walks here.
///
/// Every other entry returns both units to their staged positions, so the next
/// one plays centred and the camera presets keep framing it.
pub fn position_caster(
    playback: Res<SandboxPlayback>,
    stage: Res<SandboxStage>,
    config: Res<super::SandboxConfig>,
    defs: Res<AbilityDefinitions>,
    mut movers: Query<&mut Transform, With<Combatant>>,
    dashing: Query<(), Or<(With<ChargingState>, With<DisengagingState>)>>,
) {
    let Some(caster) = stage.caster else { return };
    let entry = playback.playing.then_some(playback.selected).flatten();

    // The dummy is staged mirrored across the origin from the caster; both the
    // auto-attack approach and the dummy's own staging below key off this.
    let dummy_home = Vec3::new(-stage.caster_home.x, stage.caster_home.y, 0.0);

    let target = match entry {
        Some(SandboxEntry::Body(BodyAnimation::WalkBob)) => circle_walk(
            stage.caster_home,
            playback.elapsed,
            WALK_RADIUS,
            WALK_ANGULAR_SPEED,
        ),
        Some(SandboxEntry::Body(BodyAnimation::AutoAttack))
        | Some(SandboxEntry::Ability(AbilityType::HeroicStrike)) => {
            // Melee must close. Ranged is already in range at the staged
            // separation and must NOT close: the Hunter's Auto Shot is
            // cancelled inside its dead zone, so walking it in would silence
            // the very animation being previewed.
            if config.caster_class.is_melee() {
                dummy_home - Vec3::X * MELEE_STANDOFF
            } else {
                stage.caster_home
            }
        }
        _ => stage.caster_home,
    };

    if let Ok(mut transform) = movers.get_mut(caster) {
        // While the caster is mid-dash (Charge/Disengage), `drive_sandbox_dash`
        // owns its transform — resetting it to home here would zero the dash's
        // per-frame progress (KTD6).
        let is_dashing = dashing.get(caster).is_ok();
        if !is_dashing && transform.translation != target {
            transform.translation = target;
        }
    }

    let Some(dummy) = stage.dummy else { return };
    let dummy_target = match entry {
        // CC entries: the dummy is the VICTIM, and its distance-driven gait
        // (sheep hop / panic run) needs it to actually move or the gait shows
        // nothing. Hold it still until the cast lands: driving the circle by
        // (elapsed - cast_time) keeps the dummy at home (circle angle 0 = home)
        // through the cast, then walks it out from home once the aura applies —
        // so the sandbox no longer shows the victim fleeing before it is hit.
        Some(SandboxEntry::Ability(
            ability @ (AbilityType::Polymorph | AbilityType::Fear | AbilityType::PsychicScream),
        )) => {
            let cast_time = defs.get(&ability).map(|c| c.cast_time).unwrap_or(1.5);
            let walk_elapsed = (playback.elapsed - cast_time).max(0.0);
            // The panic run reads faster / more erratic than the sheep hop, so
            // Fear / Psychic Scream circle at the caster's brisker walk pace,
            // Polymorph at the sheep's deliberately slow one.
            let (radius, speed) = match ability {
                AbilityType::Polymorph => (SHEEP_RADIUS, SHEEP_ANGULAR_SPEED),
                _ => (WALK_RADIUS, WALK_ANGULAR_SPEED),
            };
            circle_walk(dummy_home, walk_elapsed, radius, speed)
        }
        // Keyed on SELECTION rather than on `entry` (which is gated on
        // `playing`): the wave spawns on the same tick playback starts, and a
        // dummy still walking in from home would be outside the radius at the
        // instant the victim list is taken.
        _ if playback.selected == Some(SandboxEntry::Ability(AbilityType::FrostNova)) => {
            stage.caster_home + Vec3::X * NOVA_PREVIEW_DISTANCE
        }
        _ => dummy_home,
    };

    if let Ok(mut transform) = movers.get_mut(dummy) {
        if transform.translation != dummy_target {
            transform.translation = dummy_target;
        }
    }
}

/// Sandbox-owned dash driver for the two movement instants (KTD6).
///
/// In a match, `move_to_target` advances `ChargingState` / `DisengagingState` —
/// but that system is AI-decision-gated (`in_state(PlayMatch)`) and does NOT run
/// in the sandbox, so a Charge/Disengage entry would insert its component and
/// then sit still. This mirrors the charge/disengage motion from
/// `combat_core/movement.rs` (minus the obstacle resolve — the sandbox floor has
/// none) so the two dashes animate. `position_caster` cedes the caster transform
/// while a dash component is present, so this is the sole writer during a dash.
pub fn drive_sandbox_dash(
    mut commands: Commands,
    time: Res<Time>,
    stage: Res<SandboxStage>,
    mut movers: Query<(
        &mut Transform,
        &Combatant,
        Option<&ChargingState>,
        Option<&DisengagingState>,
    )>,
) {
    // Copy the charge target's position out before the mutable borrows below.
    let charge_target_pos = stage
        .dummy
        .and_then(|d| movers.get(d).ok())
        .map(|(t, ..)| t.translation);
    let dt = time.delta_secs();

    // Both the caster (Charge / Disengage) and the Hunter pet (Boar Charge) can
    // carry a dash component whose real driver (`move_to_target`) is gated off
    // here, so this drives whichever of the two has one this frame.
    for who in [stage.caster, stage.pet].into_iter().flatten() {
        let Ok((mut transform, combatant, charging, disengaging)) = movers.get_mut(who) else {
            continue;
        };

        if charging.is_some() {
            let Some(target_pos) = charge_target_pos else {
                commands.entity(who).remove::<ChargingState>();
                continue;
            };
            let from = transform.translation;
            let flat = Vec3::new(target_pos.x - from.x, 0.0, target_pos.z - from.z);
            if flat.length() <= MELEE_RANGE {
                commands.entity(who).remove::<ChargingState>();
                continue;
            }
            let dir = flat.normalize_or_zero();
            if dir != Vec3::ZERO {
                let speed = combatant.base_movement_speed * 4.0; // CHARGE_SPEED_MULTIPLIER
                transform.translation = from + dir * speed * dt;
                transform.rotation = Quat::from_rotation_y(dir.x.atan2(dir.z));
            }
        } else if let Some(dis) = disengaging {
            if dis.distance_remaining > 0.0 {
                let amount = DISENGAGE_SPEED * dt;
                transform.translation += dis.direction * amount;
                let remaining = dis.distance_remaining - amount;
                if remaining <= 0.0 {
                    commands.entity(who).remove::<DisengagingState>();
                } else {
                    commands.entity(who).try_insert(DisengagingState {
                        direction: dis.direction,
                        distance_remaining: remaining,
                    });
                }
            } else {
                commands.entity(who).remove::<DisengagingState>();
            }
        }
    }
}

/// Sandbox-owned pet driver for the three pet-command abilities (KTD6): Spider
/// Web, Boar Charge, Master's Call. Their consumer `pet_ai_system` is
/// AI-decision-gated off here, so this spawns the matching pet on demand, fires
/// the SAME `execute_*` helper gameplay uses (single source of truth), and lets
/// `drive_sandbox_dash` drive Boar Charge's dash. The pet is tagged
/// `PlayMatchEntity`, so `clear_body_state`'s leftover sweep reclaims it between
/// passes; this rebinds/respawns it each pass.
#[allow(clippy::too_many_arguments)]
pub fn drive_sandbox_pet(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut combat_log: ResMut<CombatLog>,
    playback: Res<SandboxPlayback>,
    mut stage: ResMut<SandboxStage>,
    defs: Res<AbilityDefinitions>,
    mut combatants: Query<&mut Combatant>,
    positions: Query<&Transform>,
    pets: Query<(Entity, &Pet)>,
) {
    let Some(caster) = stage.caster else { return };

    // A bound pet may have been swept between passes — drop the stale handle.
    if let Some(pet) = stage.pet {
        if pets.get(pet).is_err() {
            stage.pet = None;
        }
    }

    // Which pet-command ability is playing, and the pet type + target it needs.
    let desired: Option<(PetType, AbilityType, Entity)> = playback
        .playing
        .then_some(playback.selected)
        .flatten()
        .and_then(|entry| match entry {
            SandboxEntry::Ability(a @ AbilityType::SpiderWeb) => {
                stage.dummy.map(|d| (PetType::Spider, a, d))
            }
            SandboxEntry::Ability(a @ AbilityType::BoarCharge) => {
                stage.dummy.map(|d| (PetType::Boar, a, d))
            }
            // Master's Call cleanses the owner (freedom), so it targets the caster.
            SandboxEntry::Ability(a @ AbilityType::MastersCall) => Some((PetType::Bird, a, caster)),
            // The Warlock's Felhunter interrupts / devours the enemy.
            SandboxEntry::Ability(a @ (AbilityType::SpellLock | AbilityType::DevourMagic)) => {
                stage.dummy.map(|d| (PetType::Felhunter, a, d))
            }
            _ => None,
        });

    let Some((pet_type, ability, target)) = desired else {
        // Not a pet-command entry — just drop the handle. clear_body_state's
        // leftover sweep (and restage_on_config_change) already owns the pet
        // despawn on every transition that ends a pet entry — select, stop,
        // completion, loop restart, and class change all run one of them — so
        // despawning here too would double-despawn the just-swept entity and log
        // a spurious "entity does not exist" warning. The top-of-system staleness
        // check keeps stage.pet consistent if a sweep already fired.
        stage.pet = None;
        return;
    };

    // Already spawned + fired; drive_sandbox_dash owns any Boar Charge dash.
    if stage.pet.is_some() {
        return;
    }
    // Spell Lock cuts the dummy's staged cast, so it waits until the cast
    // has grown (the same lead the other interrupts fire at). The Felhunter
    // is summoned meanwhile and bound on the first frame past the lead.
    let waiting = ability == AbilityType::SpellLock && playback.elapsed < INTERRUPT_LEAD_SECS;

    if let Some((pet, _)) = pets.iter().find(|(_, p)| p.owner == caster) {
        if waiting {
            return;
        }
        // The spawn resolved — bind it and fire the ability ONCE from the same
        // code gameplay uses.
        let Some(def) = defs.get(&ability) else {
            return;
        };
        let pet_pos = positions
            .get(pet)
            .map(|t| t.translation)
            .unwrap_or(stage.caster_home);
        if let Ok(mut pet_combatant) = combatants.get_mut(pet) {
            match ability {
                AbilityType::SpiderWeb => execute_spider_web(
                    &mut commands,
                    &mut combat_log,
                    def,
                    pet,
                    &mut pet_combatant,
                    pet_pos,
                    target,
                ),
                AbilityType::BoarCharge => execute_boar_charge(
                    &mut commands,
                    &mut combat_log,
                    def,
                    pet,
                    &mut pet_combatant,
                    target,
                ),
                AbilityType::MastersCall => execute_masters_call(
                    &mut commands,
                    &mut combat_log,
                    def,
                    pet,
                    &mut pet_combatant,
                    target,
                ),
                AbilityType::SpellLock => execute_spell_lock(
                    &mut commands,
                    &mut combat_log,
                    pet,
                    &mut pet_combatant,
                    target,
                    &def.name,
                ),
                // Devour Magic has no extracted executor (its logic is embedded
                // in the AI's try_devour_magic), but its effect is a DispelPending
                // with the Felhunter as dispeller — the same contract the other
                // dispels spawn. The dummy's dispellable aura is staged in
                // drive_playback (shared with the Warlock/Priest/Paladin dispels).
                AbilityType::DevourMagic => {
                    commands.spawn(DispelPending {
                        target,
                        dispeller: pet,
                        log_prefix: "[DEVOUR]",
                        caster_class: pet_combatant.class,
                        heal_on_success: Some((pet, 20.0)),
                        scope: DispelScope::Magic,
                    });
                }
                _ => {}
            }
            stage.pet = Some(pet);
        }
    } else if let Ok(caster_combatant) = combatants.get(caster) {
        // Spawn the matching pet at the caster; bound + fired next frame (the
        // spawn is not queryable this frame).
        spawn_pet(
            &mut commands,
            &mut meshes,
            &mut materials,
            &mut combat_log,
            caster,
            caster_combatant,
            stage.caster_home,
            pet_type,
            &defs,
            // The sandbox stages the untalented kit.
            &ResolvedBuild::untalented(&defs, caster_combatant.class),
        );
    }
}

/// Keeps the staged units alive and castable across repeated plays.
///
/// Deliberately a sandbox-only restore rather than an immunity aura: a new
/// `DamageImmunity`-style mechanic would be simulation-visible and could leak
/// into matches. Restoring health here leaves the damage path itself untouched.
pub fn sustain_staged_units(
    stage: Res<SandboxStage>,
    mut combatants: Query<(&mut Combatant, Option<&mut DRTracker>)>,
) {
    for entity in stage.caster.into_iter().chain(stage.dummy) {
        if let Ok((mut combatant, dr)) = combatants.get_mut(entity) {
            combatant.current_health = combatant.max_health;
            // Full for every resource, rage included — unlike a match, where
            // rage starts empty (`Combatant::pre_combat_resource`). The sandbox
            // previews a kit, not a rage economy, so a Warrior's rage abilities
            // stay castable on every pass.
            combatant.current_mana = combatant.max_mana;
            // Diminishing returns escalate per CC application and the reset
            // timer re-arms each time — a looping CC entry (Polymorph, Fear)
            // re-applies every ~6s, so by the third pass the dummy is IMMUNE and
            // the effect silently stops. Resetting every staged unit's tracker
            // here covers any such entry without per-ability wiring. Same sustain
            // rationale as the health restore above: keep the entry replayable,
            // leave sim code alone.
            if let Some(mut dr) = dr {
                dr.reset();
            }
            // Rogues spawn stealthed (`Combatant::new`), and in a match the
            // class AI breaks stealth on its opener. No class AI runs here, so
            // a staged Rogue would stay stealthed forever — and stealth fades
            // both the body and the weapon materials, so every animation it
            // plays, the auto-attack swing most visibly, renders invisible.
            //
            // If a stealth preview is ever added as its own entry, this has to
            // become conditional on that entry rather than unconditional.
            combatant.stealthed = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A projectile's preview window has to cover its FLIGHT and its impact,
    /// not just its cast.
    ///
    /// This was wrong for every projectile that applies no aura. `holds` keyed
    /// only on `applies_aura`, so Frostbolt's slow bought it `cast_time + 4s`
    /// while Shadow Bolt — the same shape of ability — got its bare 2.0s
    /// `cast_time` and stopped at the instant of release. The missile crossed
    /// the stage and burst after the preview had already ended.
    #[test]
    fn a_projectile_preview_outlasts_its_own_cast() {
        let defs = AbilityDefinitions::default();
        let window = |ability: AbilityType| {
            let playback = SandboxPlayback {
                selected: Some(SandboxEntry::Ability(ability)),
                family: defs.get(&ability).map(|c| mechanism_for(ability, c)),
                ..Default::default()
            };
            entry_duration(&playback, &defs)
        };

        for ability in [AbilityType::Frostbolt, AbilityType::Shadowbolt] {
            let config = defs.get(&ability).expect("configured");
            let speed = config.projectile_speed.expect("both bolts fly");
            let flight = super::super::STAGE_SEPARATION * 2.0 / speed;
            assert!(
                window(ability) >= config.cast_time + flight,
                "{ability:?}'s window ({:.2}s) ends before its missile lands \
                 (cast {:.2}s + {:.2}s of flight)",
                window(ability),
                config.cast_time,
                flight,
            );
        }

        // A direct-effect cast that lands through the shared school impact has
        // the same problem in another shape: Mind Blast's head smoulder lasts
        // well over a second after the cast resolves, and a window that ends at
        // `cast_time` would never show it.
        let mind_blast = defs.get(&AbilityType::MindBlast).expect("configured");
        let smoulder = landing_style(AbilityType::MindBlast, mind_blast.spell_school).life();
        assert!(
            window(AbilityType::MindBlast) >= mind_blast.cast_time + smoulder,
            "Mind Blast's window ({:.2}s) ends before its landing finishes \
             (cast {:.2}s + {:.2}s of smoulder)",
            window(AbilityType::MindBlast),
            mind_blast.cast_time,
            smoulder,
        );

        // And the two must not differ wildly, since they are the same shape of
        // ability. The remaining gap is Frostbolt's slow aura, which genuinely
        // has something extra to show.
        let frost = window(AbilityType::Frostbolt);
        let shadow = window(AbilityType::Shadowbolt);
        assert!(
            shadow > frost - AURA_HOLD_SECS - 0.5,
            "Shadow Bolt ({shadow:.2}s) is far shorter than Frostbolt ({frost:.2}s) \
             for reasons beyond Frostbolt's aura hold"
        );
    }

    #[test]
    fn wired_mechanisms_are_playable_and_unsupported_never_is() {
        // Every mechanism is wired now — Component, Entity and Residue landed
        // with their units. `Unsupported` alone never plays, which is what
        // makes the panel's `soon` tag unreachable (see ui.rs).
        assert!(EntryFamily::Cast.is_playable());
        assert!(EntryFamily::Channel.is_playable());
        assert!(EntryFamily::Component.is_playable());
        assert!(EntryFamily::Entity.is_playable());
        assert!(EntryFamily::Residue.is_playable());
        assert!(EntryFamily::Body.is_playable());
        assert!(!EntryFamily::Unsupported.is_playable());
    }

    #[test]
    fn mechanism_classification_matches_application_shape() {
        use AbilityType::*;
        let defs = AbilityDefinitions::default();
        let mech = |a: AbilityType| mechanism_for(a, defs.get(&a).unwrap());
        // Channel, not a not-playable "instant" — regression on the cast_time
        // classifier bug (KTD1).
        assert_eq!(mech(DrainLife), EntryFamily::Channel);
        // Frost Shock is cast_time 0 but Cast-routable, so it is playable.
        assert_eq!(mech(FrostShock), EntryFamily::Cast);
        assert!(mech(FrostShock).is_playable());
        // Representative mechanism buckets.
        assert_eq!(mech(FrostArmor), EntryFamily::Cast); // self buff
                                                         // Ice Barrier's hands play off its marker, as Power Word: Shield's do.
        assert_eq!(mech(IceBarrier), EntryFamily::Residue);
        // Corruption's Shadow hands play off its marker too (AS-512).
        assert_eq!(mech(Corruption), EntryFamily::Residue);
        assert_eq!(mech(UnstableAffliction), EntryFamily::Cast); // offensive aura
        assert_eq!(mech(EarthTotem), EntryFamily::Entity); // drop
        assert_eq!(mech(FreezingTrap), EntryFamily::Entity); // drop
        assert_eq!(mech(SpiderWeb), EntryFamily::Entity); // pet command
        assert_eq!(mech(DivineShield), EntryFamily::Component);
        assert_eq!(mech(Charge), EntryFamily::Component); // movement
        assert_eq!(mech(PsychicScream), EntryFamily::Residue);
        // Wind Shear has no caster gesture; its preview is the interrupt
        // landing, fired at the lead like Kick's and Pummel's.
        assert_eq!(mech(WindShear), EntryFamily::Residue);
        // The empowered swing: the bonus queued, the real auto swings it.
        assert_eq!(mech(HeroicStrike), EntryFamily::Component);
        // Every ability whose combat path spawns an `InstantAbilityFired` — a
        // marker emitted by code the sandbox does not run. `mechanism_for`
        // now DERIVES its Residue arm from this predicate, so membership can
        // no longer drift; what this loop still catches is SHADOWING — a
        // marker ability later added to one of the explicit Component/Entity
        // arms above the guard arm, which wins by match position and silently
        // stops the gesture previewing.
        let defs = AbilityDefinitions::default();
        let mut checked = 0;
        for (&ability, config) in defs.iter() {
            if !InstantAbilityFired::is_spawned_for(ability) {
                continue;
            }
            checked += 1;
            assert_eq!(
                mechanism_for(ability, config),
                EntryFamily::Residue,
                "{ability:?} spawns InstantAbilityFired but an earlier match \
                 arm shadows the derived Residue arm — see mechanism_for"
            );
            assert!(mechanism_for(ability, config).is_playable());
        }
        // Guard against the predicate silently emptying and the loop above
        // passing vacuously.
        assert!(checked > 0, "is_spawned_for matched no ability at all");
    }

    #[test]
    fn every_ability_classifies_and_none_is_unsupported() {
        // Wind Shear and Heroic Strike were the last two: Wind Shear fires
        // through the interrupt dispatch and lands its ring on the victim,
        // and Heroic Strike's empowered swing lays its trail and ring. Every
        // ability now maps to a real, previewable mechanism.
        let defs = AbilityDefinitions::default();
        let unsupported: Vec<AbilityType> = defs
            .iter()
            .filter(|(a, c)| mechanism_for(**a, c) == EntryFamily::Unsupported)
            .map(|(a, _)| *a)
            .collect();
        assert_eq!(unsupported, vec![], "unexpected Unsupported set");
    }

    #[test]
    fn every_interrupt_previews_against_a_staged_cast() {
        // An interrupt is only visible against a cast, so each one must be a
        // playable entry that needs the dummy (the victim it cuts).
        let defs = AbilityDefinitions::default();
        let interrupts: Vec<AbilityType> = defs
            .iter()
            .filter(|(_, c)| c.is_interrupt)
            .map(|(a, _)| *a)
            .collect();
        assert_eq!(
            interrupts.len(),
            4,
            "Kick, Pummel, Spell Lock, Wind Shear: {interrupts:?}"
        );
        for a in interrupts {
            let family = mechanism_for(a, defs.get(&a).unwrap());
            assert!(family.is_playable(), "{a:?} is {family:?}");
            assert!(entry_needs_dummy(SandboxEntry::Ability(a), &defs), "{a:?}");
        }
        // The lead fires once per pass, on the frame it is crossed.
        assert!(crosses_interrupt_lead(0.98, 1.01));
        assert!(!crosses_interrupt_lead(1.01, 1.03));
        assert!(!crosses_interrupt_lead(0.5, 0.9));
        const {
            assert!(
                INTERRUPT_LEAD_SECS < INTERRUPT_VICTIM_CAST_SECS,
                "the victim's cast would complete before it is interrupted"
            )
        };
    }

    #[test]
    fn entry_needs_dummy_classifies_the_sandbox_rows() {
        // `entry_needs_dummy` is `pub(crate)`, so this module is the only place
        // it can be asserted per-ability — and this test runs in the DEFAULT
        // `cargo test`. That is the whole reason it is worth keeping now that
        // the animation-sandbox snapshot fixture DERIVES its `needs_dummy`
        // flags (via `ui::entry_rows`) instead of restating them: the fixture
        // can no longer hold a stale copy, but it also can no longer ANNOUNCE a
        // change, because the render that would show the greying is `#[ignore]`d
        // and only a human ever runs it. A predicate change announces itself
        // here instead, immediately and without a GPU.
        //
        // Each pair below is the RULE stated — damage or a hostile aura aims at
        // the dummy, a self buff does not — not a value read back off the
        // implementation. The set is the sandbox's staged class plus Heroic
        // Strike, and the exhaustiveness assertion underneath keeps a newly
        // defined Mage spell from slipping past unclassified.
        let defs = AbilityDefinitions::default();
        let needs = |a: AbilityType| entry_needs_dummy(SandboxEntry::Ability(a), &defs);
        let pinned = [
            // Offensive: direct damage or a hostile aura aims at the dummy.
            (AbilityType::Frostbolt, true),
            (AbilityType::FrostNova, true),
            (AbilityType::Polymorph, true),
            // Self buffs play complete against nothing — including the three
            // armors and the shield, which the fixture used to omit entirely.
            (AbilityType::ArcaneIntellect, false),
            (AbilityType::IceBarrier, false),
            (AbilityType::FrostArmor, false),
            (AbilityType::MageArmorSpell, false),
            (AbilityType::MoltenArmor, false),
            // A next-swing bonus with no damage fields of its own, which the
            // config rule alone would call self-targeted: it needs the dummy
            // as the victim of the swing.
            (AbilityType::HeroicStrike, true),
        ];
        for (ability, expected) in pinned {
            assert_eq!(
                needs(ability),
                expected,
                "{ability:?} changed its dummy requirement — the sandbox's \
                 `needs dummy` greying moves with it, so re-bless the animation \
                 sandbox snapshots in the same commit"
            );
        }

        // Exhaustive over the staged class: a new Mage ability must be
        // classified here rather than quietly joining the panel unpinned.
        // Compared against `abilities_for_class` — the exact call
        // `entries_for_class` makes — so a pet ability would count too.
        let mut pinned_mage: Vec<AbilityType> = pinned
            .iter()
            .map(|(a, _)| *a)
            .filter(|a| *a != AbilityType::HeroicStrike)
            .collect();
        pinned_mage.sort_unstable();
        let mut panel_abilities = defs.abilities_for_class(CharacterClass::Mage);
        panel_abilities.sort_unstable();
        assert_eq!(
            pinned_mage, panel_abilities,
            "the Mage's ability list changed; pin the new ability's dummy \
             requirement above (the sandbox fixture draws her whole kit)"
        );

        // Body entries never need one, and the fixture relies on that.
        assert!(!entry_needs_dummy(
            SandboxEntry::Body(BodyAnimation::WalkBob),
            &defs
        ));
    }

    #[test]
    fn every_ability_is_a_sandbox_entry_in_some_class() {
        // Every defined ability must be previewable under some class. Class
        // attribution now makes that structural (the sandbox iterates
        // `abilities_for_class`, and `class` is a required RON field), so this
        // is a backstop rather than the load-bearing check it used to be: if it
        // fails, the ability's `class` in abilities.ron names a class that
        // never renders it.
        let defs = AbilityDefinitions::default();
        for (&ability, _) in defs.iter() {
            let listed = CharacterClass::all().iter().any(|&class| {
                entries_for_class(class, &defs)
                    .iter()
                    .any(|l| l.entry == SandboxEntry::Ability(ability))
            });
            assert!(
                listed,
                "{ability:?} is not a sandbox entry for any class — check its \
                 `class` attribution in abilities.ron"
            );
        }
    }

    #[test]
    fn pet_owning_classes_list_their_pet_abilities() {
        // Pet abilities carry their owning class plus a `pet` marker, so they
        // come back from `abilities_for_class` alongside the class's own kit —
        // selectable here, and previewed via a staged pet (drive_sandbox_pet).
        let defs = AbilityDefinitions::default();
        let cases = [
            (
                CharacterClass::Hunter,
                &[
                    AbilityType::SpiderWeb,
                    AbilityType::BoarCharge,
                    AbilityType::MastersCall,
                ][..],
            ),
            (
                CharacterClass::Warlock,
                &[AbilityType::SpellLock, AbilityType::DevourMagic][..],
            ),
        ];
        for (class, pet_abilities) in cases {
            let entries = entries_for_class(class, &defs);
            for &ab in pet_abilities {
                assert!(
                    entries
                        .iter()
                        .any(|l| l.entry == SandboxEntry::Ability(ab)
                            && l.family == EntryFamily::Entity),
                    "{class:?} entries missing playable {ab:?}"
                );
            }
        }
    }

    #[test]
    fn relational_entries_need_a_dummy_but_self_and_drops_do_not() {
        // AE3: only entries whose visual requires a second unit are gated
        // dummy-off. Pet commands that target the enemy + offensive casts need
        // one; drops, self-buffs, and Master's Call (self-cleanse) do not.
        let defs = AbilityDefinitions::default();
        let needs = |a: AbilityType| entry_needs_dummy(SandboxEntry::Ability(a), &defs);
        assert!(needs(AbilityType::SpiderWeb)); // pet command -> dummy
        assert!(needs(AbilityType::DevourMagic)); // Felhunter -> dummy
        assert!(needs(AbilityType::Frostbolt)); // projectile at enemy
        assert!(needs(AbilityType::DrainLife)); // beam at enemy
        assert!(needs(AbilityType::Corruption)); // DoT on enemy
        assert!(!needs(AbilityType::EarthTotem)); // ground drop
        assert!(!needs(AbilityType::FreezingTrap)); // ground drop
        assert!(!needs(AbilityType::MastersCall)); // cleanses the caster
        assert!(!needs(AbilityType::IceBarrier)); // self buff
        assert!(!needs(AbilityType::DivineShield)); // self component
        assert!(!entry_needs_dummy(
            SandboxEntry::Body(BodyAnimation::WalkBob),
            &defs
        ));
    }

    #[test]
    fn target_rule_sends_buffs_to_caster_and_offense_to_dummy() {
        let defs = AbilityDefinitions::default();
        let cfg = |a: AbilityType| defs.get(&a).unwrap();
        assert!(!entry_targets_dummy(cfg(AbilityType::IceBarrier))); // self buff
        assert!(!entry_targets_dummy(cfg(AbilityType::ArcaneIntellect))); // ally buff
        assert!(entry_targets_dummy(cfg(AbilityType::Corruption))); // DoT
        assert!(entry_targets_dummy(cfg(AbilityType::MortalStrike))); // damage

        // Weapon damage with no base: aimed by its coefficient (AS-509).
        assert_eq!(cfg(AbilityType::CrusaderStrike).damage_base_max, 0.0);
        assert!(entry_targets_dummy(cfg(AbilityType::CrusaderStrike)));

        // The whole curse family, which is the aura branch's hardest case:
        // three dealt-to-an-enemy abilities carrying NO damage, so each is
        // decided purely by its aura's classification. Curse of Weakness
        // (`DamageReduction`) previewed on the caster until the local hostile
        // list was retired in favour of `AuraType::is_hostile_effect`.
        for curse in [
            AbilityType::CurseOfAgony,
            AbilityType::CurseOfWeakness,
            AbilityType::CurseOfTongues,
        ] {
            let config = cfg(curse);
            assert_eq!(
                config.damage_base_max, 0.0,
                "{curse:?} deals damage, so this case no longer exercises the aura branch"
            );
            assert!(
                entry_targets_dummy(config),
                "{curse:?} must preview on the dummy, not the caster"
            );
        }
    }

    /// Every ability that deals damage previews on the dummy, however its
    /// damage is written: a base range, a coefficient alone, or both.
    #[test]
    fn every_damaging_entry_previews_on_the_dummy() {
        let defs = AbilityDefinitions::default();
        let damaging: Vec<AbilityType> = defs
            .iter()
            .filter(|(_, c)| c.is_damage())
            .map(|(a, _)| *a)
            .collect();
        let on_caster: Vec<&AbilityType> = damaging
            .iter()
            .filter(|a| !entry_targets_dummy(defs.get(a).unwrap()))
            .collect();
        assert!(
            on_caster.is_empty(),
            "previewed on the caster: {on_caster:?}"
        );
        // Not vacuous: a coefficient-only damage ability is among them.
        assert!(damaging.iter().any(|a| {
            let c = defs.get(a).unwrap();
            c.damage_base_max == 0.0 && c.damage_coefficient > 0.0
        }));
    }

    /// A cross-check on the target rule that does NOT go through the classifier
    /// the rule itself uses, so it can still catch that classifier drifting.
    ///
    /// An aura-only ability may preview on the CASTER only when the aura it
    /// applies is a beneficial buff — and `can_be_purged` decides that from a
    /// separate list, written for the Shaman's Purge. `DamageReduction` is
    /// exactly what this catches: a debuff that no beneficial list contains,
    /// which the sandbox's own (now retired) hostile list nonetheless sent to
    /// the caster, putting Curse of Weakness over the Warlock's own head.
    ///
    /// The exceptions are the self buffs that are UNPURGEABLE by design, so
    /// the beneficial list cannot vouch for them: `DamageImmunity` (Divine
    /// Shield), `FearImmunity` (Berserker Rage — a physical enrage, not
    /// magic), `SilenceInterruptImmunity` (Aura Mastery, a cooldown like the
    /// other two), `ShadowDance` (a cooldown too) and `TravelForm` (a
    /// shapeshift, not a spell on the Druid).
    /// Anything else appearing here is a debuff previewing on the wrong
    /// unit, and adding to this list is how that gets waved through.
    #[test]
    fn an_entry_previews_on_the_caster_only_for_a_beneficial_aura() {
        use super::super::super::play_match::components::Aura;

        let defs = AbilityDefinitions::default();
        let mut checked = 0;
        for (ability, config) in defs.iter() {
            let Some(applied) = config.applies_aura.as_ref() else {
                continue;
            };
            if config.is_damage() || config.mana_burn_amount > 0.0 || config.is_interrupt {
                continue; // decided before the aura is ever consulted
            }
            if entry_targets_dummy(config) {
                continue;
            }
            checked += 1;
            let sample = Aura {
                effect_type: applied.aura_type,
                ..Default::default()
            };
            let unpurgeable_self_buff = matches!(
                applied.aura_type,
                AuraType::DamageImmunity
                    | AuraType::FearImmunity
                    | AuraType::SilenceInterruptImmunity
                    | AuraType::ShadowDance
                    | AuraType::TravelForm
            );
            assert!(
                sample.can_be_purged() || unpurgeable_self_buff,
                "{ability:?} previews on the CASTER, but its {:?} aura is not a \
                 beneficial buff — a debuff belongs on the dummy",
                applied.aura_type
            );
        }
        assert!(checked > 0, "no caster-targeted aura entries left to check");
    }

    /// The other half of the target rule, and the reason it is worth writing:
    /// the test above only catches a debuff wrongly sent to the CASTER. The
    /// mirror failure — a beneficial buff wrongly classified HOSTILE, staging
    /// itself over the dummy — had nothing watching it at all.
    ///
    /// The invariant is that the purgeable set and the hostile set are
    /// DISJOINT: Purge strips enemy buffs, `is_hostile_effect` marks what a
    /// Divine Shield clears, and no aura can honestly be both. That
    /// intersection is empty today, so pinning it costs nothing and the day it
    /// stops being empty is the day one of the two classifiers has drifted.
    #[test]
    fn an_entry_previews_on_the_dummy_only_for_a_non_beneficial_aura() {
        use super::super::super::play_match::components::Aura;

        let defs = AbilityDefinitions::default();
        let mut checked = 0;
        for (ability, config) in defs.iter() {
            let Some(applied) = config.applies_aura.as_ref() else {
                continue;
            };
            // Mirror the sibling test's skips: these entries are sent to the
            // dummy by damage / mana burn / interrupt, before the aura is ever
            // consulted, so they say nothing about the classifier.
            if config.is_damage() || config.mana_burn_amount > 0.0 || config.is_interrupt {
                continue;
            }
            if !entry_targets_dummy(config) {
                continue;
            }
            checked += 1;
            let sample = Aura {
                effect_type: applied.aura_type,
                ..Default::default()
            };
            assert!(
                !sample.can_be_purged(),
                "{ability:?} previews on the DUMMY, but its {:?} aura is a \
                 beneficial buff the Shaman can purge — a buff belongs on the \
                 caster",
                applied.aura_type
            );
        }
        assert!(checked > 0, "no dummy-targeted aura entries left to check");
    }

    #[test]
    fn every_class_lists_its_abilities_plus_the_body_animations() {
        let defs = AbilityDefinitions::default();
        for &class in CharacterClass::all() {
            let listings = entries_for_class(class, &defs);
            let bodies = listings
                .iter()
                .filter(|l| l.family == EntryFamily::Body)
                .count();
            assert_eq!(bodies, BodyAnimation::ALL.len(), "{class:?} body entries");
            assert!(
                listings.len() > bodies,
                "{class:?} listed no abilities at all"
            );
        }
    }

    #[test]
    fn a_class_with_hard_casts_has_at_least_one_playable_ability() {
        // Phase A's usefulness depends on this: a caster class must offer
        // something that actually plays.
        let defs = AbilityDefinitions::default();
        let mage = entries_for_class(CharacterClass::Mage, &defs);
        assert!(mage.iter().any(|l| l.family == EntryFamily::Cast));
    }

    #[test]
    // Pinning a relationship between constants IS this test; const-folding is the point.
    #[allow(clippy::assertions_on_constants)]
    fn the_victory_clock_outlasts_a_bounce_pass_without_reaching_its_floor() {
        // `update_victory_celebration` derives the bounce phase from
        // `CELEBRATION_SECS - time_remaining`, and the floor freezes that phase.
        // If a pass could outlive the unfloored part of the clock, the bounce
        // would stall visibly partway through — and if the floor were removed,
        // the clock would hit zero and eject the user to the Results screen.
        let pass = BodyAnimation::VictoryBounce.duration() + LOOP_TAIL_SECS;
        assert!(pass < CELEBRATION_SECS - CELEBRATION_FLOOR_SECS);
        assert!(CELEBRATION_FLOOR_SECS > 0.0);
    }

    #[test]
    fn the_victory_clock_rewind_is_phase_continuous() {
        // The clock is REWOUND at the floor rather than clamped there, because a
        // clamped clock stops advancing and freezes the bounce mid-air. The
        // rewind distance must be a whole number of bounce periods, or the wrap
        // shows as a visible hitch every few seconds.
        let rewind = CELEBRATION_SECS - CELEBRATION_FLOOR_SECS;
        let periods = rewind / CELEBRATION_BOUNCE_PERIOD_SECS;
        assert!(
            (periods - periods.round()).abs() < 1e-5,
            "rewind of {rewind}s is {periods} bounce periods, not a whole number"
        );
    }

    #[test]
    fn clearing_the_selection_stops_playback_and_drops_the_entry() {
        // Entries are per-class, so a stale selection surviving a caster change
        // would let `Play` cast an ability the staged class does not have.
        let mut playback = SandboxPlayback::default();
        playback.select(
            SandboxEntry::Ability(AbilityType::Frostbolt),
            EntryFamily::Cast,
        );
        playback.playing = true;
        playback.restart_requested = true;

        playback.clear_selection();

        assert_eq!(playback.selected, None);
        assert_eq!(playback.family, None);
        assert!(!playback.playing);
        assert!(!playback.restart_requested);
        assert!(
            playback.stop_requested,
            "the driver must tear body state down"
        );
    }
}
