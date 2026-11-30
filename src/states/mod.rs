//! Game state management
//!
//! Defines the core game states and transitions between them.

use bevy::app::RunFixedMainLoopSystem;
use bevy::asset::AssetEvents;
use bevy::prelude::*;
use bevy::transform::TransformSystem;
use bevy_egui::EguiPostUpdateSet;

pub mod ability_text;
pub mod animation_sandbox;
pub mod arena_layout_debug;
pub mod chrome;
pub mod configure_match_ui;
pub mod encyclopedia;
pub mod keybindings_ui;
pub mod main_menu;
pub mod match_config;
pub mod options_ui;
pub mod play_match;
pub mod results_ui;
pub mod talent_panel;
pub mod talent_text;
pub mod view_combatant_ui;

pub use match_config::MatchConfig;

/// The core game states representing the main screens/modes of the game.
#[derive(States, Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GameState {
    /// Main menu - entry point, navigate to other states
    #[default]
    MainMenu,
    /// Options menu - video/audio settings
    Options,
    /// Keybindings menu - control remapping
    Keybindings,
    /// Match configuration - team setup, map selection
    ConfigureMatch,
    /// View combatant details - stats, abilities, gear, talents
    ViewCombatant,
    /// Active match - the autobattle simulation
    PlayMatch,
    /// Post-match results - statistics and breakdown
    Results,
    /// Encyclopedia - browsable reference for classes, abilities, auras and items
    Encyclopedia,
    /// Animation sandbox - play combat animations on demand on an inert caster
    AnimationSandbox,
}

impl GameState {
    /// Human-readable name of the screen this state shows.
    ///
    /// Used where one screen has to NAME another in its own chrome: every
    /// exit button says where it will put you, because a screen's exit returns
    /// to whatever opened it (see [`chrome::ScreenContext`]).
    pub fn screen_name(&self) -> &'static str {
        match self {
            GameState::MainMenu => "Main Menu",
            GameState::Options => "Options",
            GameState::Keybindings => "Keybindings",
            GameState::ConfigureMatch => "Match Setup",
            GameState::ViewCombatant => "Combatant",
            GameState::PlayMatch => "Match",
            GameState::Results => "Results",
            GameState::Encyclopedia => "Encyclopedia",
            GameState::AnimationSandbox => "Animations",
        }
    }
}

use play_match::systems::{
    add_core_combat_systems, configure_combat_system_ordering, CombatSystemPhase,
};

/// Run condition for the shared combat VISUAL layer.
///
/// The world-space visual-effect systems in this file are not specific to a
/// match — they render whatever the combat resolution systems produce. Both
/// [`GameState::PlayMatch`] and [`GameState::AnimationSandbox`] produce that,
/// so both need the effect layer, and gating them from one definition keeps the
/// two states from drifting apart the way headless and graphical registration
/// historically did (see `tests/registration_audit.rs`).
///
/// This deliberately does NOT cover match chrome — HUD, team frames, the combat
/// panel, speech-bubble rendering, banter, gate bars, selection, countdown, or
/// `update_play_match`. Those stay on the narrow `PlayMatch` gate because the
/// sandbox is required to render none of them (plan R13, R14).
/// Written as a plain `-> bool` system rather than a combinator expression so
/// it is a `Copy` fn item usable directly at every `run_if` site.
fn in_combat_scene(state: Res<State<GameState>>) -> bool {
    matches!(
        state.get(),
        GameState::PlayMatch | GameState::AnimationSandbox
    )
}

/// Run condition for the combat SIM's resolution layer: the combat scenes,
/// except a match that has been decided.
///
/// Once `check_match_end` inserts [`VictoryCelebration`] the match is over and
/// nothing in the sim may advance. The celebration is presentation: it counts
/// its five seconds on the FRAME clock, so it lasts a different number of sim
/// ticks at 60Hz than at 120Hz, and anything still stepping during it —
/// survivors walking, aura timers, regen, fear wander drawing from `GameRng` —
/// ended the same seed in a different state on a different display (AS-170).
/// Many sim systems carried their own celebration early-return; this stops all
/// of them at once, including any added later. The Animation Sandbox inserts
/// the same resource to preview the winner bounce, so it is exempt: the gate
/// is about a decided MATCH, not the resource. Headless never registers these
/// conditions, so no baseline moves.
fn combat_sim_runs(
    state: Res<State<GameState>>,
    celebration: Option<Res<play_match::VictoryCelebration>>,
) -> bool {
    match state.get() {
        GameState::PlayMatch => celebration.is_none(),
        GameState::AnimationSandbox => true,
        _ => false,
    }
}

/// Run condition for the combat SIM's decision layer (AI and match clock):
/// a match that has not been decided. See [`combat_sim_runs`].
fn match_sim_runs(
    state: Res<State<GameState>>,
    celebration: Option<Res<play_match::VictoryCelebration>>,
) -> bool {
    *state.get() == GameState::PlayMatch && celebration.is_none()
}

/// Plugin for managing game states and transitions
pub struct StatesPlugin;

impl Plugin for StatesPlugin {
    fn build(&self, app: &mut App) {
        app
            // Initialize match config resource
            .init_resource::<MatchConfig>()
            // Who opened each screen: every contextual exit reads it
            .init_resource::<chrome::ScreenContext>()
            // Initialize class icon resources
            .init_resource::<configure_match_ui::ClassIcons>()
            .init_resource::<configure_match_ui::ClassIconHandles>()
            // Initialize ability icon resources for view combatant screen
            .init_resource::<view_combatant_ui::AbilityIcons>()
            .init_resource::<view_combatant_ui::AbilityIconHandles>()
            // Initialize item icon resources for view combatant screen
            .init_resource::<view_combatant_ui::ItemIcons>()
            .init_resource::<view_combatant_ui::ItemIconHandles>()
            // Initialize hunter pet icon resources for view combatant screen
            .init_resource::<view_combatant_ui::HunterPetIcons>()
            .init_resource::<view_combatant_ui::HunterPetIconHandles>()
            // Encyclopedia navigation/search/filter state. Owned for the app
            // lifetime so the nav stack and filters survive a round-trip to the
            // main menu, the way the Armory's filters used to.
            .init_resource::<encyclopedia::EncyclopediaState>()
            // Player selection (click-to-select) — graphical-only
            .init_resource::<play_match::Selection>()
            // Kill-target call watcher (banter) — graphical-only. Owned for the
            // app lifetime and reset at the PlayMatch state boundary, the same
            // lifecycle `Selection` uses, so `play_match/mod.rs` needs no
            // per-match insert/remove pair for it.
            .init_resource::<play_match::CallWatcher>()
            // Banter beat queues (graphical-only), same app-lifetime-plus-
            // state-boundary-reset lifecycle as the watcher above.
            .init_resource::<play_match::BanterScheduler>()
            // Main menu systems (defined in main_menu module): ambient 3D
            // arena backdrop (setup/orbit/cleanup) + the egui menu overlay
            .add_systems(OnEnter(GameState::MainMenu), main_menu::setup_menu_scene)
            .add_systems(OnExit(GameState::MainMenu), main_menu::cleanup_menu_scene)
            .add_systems(
                Update,
                (main_menu::orbit_menu_camera, main_menu::main_menu_ui)
                    .run_if(in_state(GameState::MainMenu)),
            )
            // A screen opened forward starts its body at the top; a return
            // finds it where it was (`chrome::GameState::show_body`). Runs
            // after the frame's screens, so an open made this frame reaches
            // egui before the opened screen's first draw.
            .add_systems(PostUpdate, chrome::open_fresh_bodies_system)
            // Options menu systems (now using egui)
            .add_systems(
                Update,
                options_ui::options_ui.run_if(in_state(GameState::Options)),
            )
            .add_systems(
                Update,
                keybindings_ui::keybindings_ui.run_if(in_state(GameState::Keybindings)),
            )
            // Configure match systems (defined in configure_match_ui module).
            // The live arena preview is a render-to-texture scene set up/torn
            // down with the state; `update_map_preview` rebuilds it on map
            // change. Graphical-only (no headless registration).
            .add_systems(
                OnEnter(GameState::ConfigureMatch),
                configure_match_ui::setup_map_preview,
            )
            .add_systems(
                OnExit(GameState::ConfigureMatch),
                configure_match_ui::cleanup_map_preview,
            )
            .add_systems(
                Update,
                (
                    configure_match_ui::load_class_icons,
                    configure_match_ui::update_map_preview,
                    configure_match_ui::configure_match_ui,
                )
                    .chain()
                    .run_if(in_state(GameState::ConfigureMatch)),
            )
            // View combatant systems (defined in view_combatant_ui module)
            .add_systems(
                Update,
                (
                    view_combatant_ui::load_ability_icons,
                    view_combatant_ui::load_item_icons,
                    view_combatant_ui::load_hunter_pet_icons,
                    // `view_combatant_ui` takes `Res<ClassIcons>` too. It only
                    // ever drew icons because ConfigureMatch — its sole
                    // entrance — happens to have filled them first. Registering
                    // the loader here makes the screen self-sufficient instead
                    // of dependent on its predecessor.
                    configure_match_ui::load_class_icons,
                    view_combatant_ui::view_combatant_ui,
                )
                    .chain()
                    .run_if(in_state(GameState::ViewCombatant)),
            )
            // Encyclopedia systems (defined in the encyclopedia module).
            // Reuses the item, class and ability icon loaders — each has an
            // internal `loaded: bool` guard, so re-registering them here is
            // idempotent (the same trick the retired Armory screen used).
            // The ability loader feeds the aura catalog too: a named aura
            // borrows the icon of the ability that applies it.
            .add_systems(
                Update,
                (
                    view_combatant_ui::load_item_icons,
                    view_combatant_ui::load_ability_icons,
                    configure_match_ui::load_class_icons,
                    encyclopedia::encyclopedia_ui,
                )
                    .chain()
                    .run_if(in_state(GameState::Encyclopedia)),
            )
            // Animation sandbox systems (defined in animation_sandbox module).
            // Graphical-only: no headless registration, and it reaches no
            // simulation registration of its own — see add_sandbox_combat_systems.
            // Spell icons are normally inserted by `setup_play_match`, which
            // never runs in the sandbox. `init_resource` only fills a gap, so
            // the per-match `insert_resource` still wins and match behaviour is
            // unchanged — this just stops the sandbox reading a resource that
            // does not exist yet.
            .init_resource::<play_match::SpellIcons>()
            .init_resource::<play_match::SpellIconHandles>()
            .init_resource::<animation_sandbox::SandboxConfig>()
            .init_resource::<animation_sandbox::SandboxStage>()
            .init_resource::<animation_sandbox::playback::SandboxPlayback>()
            .init_resource::<animation_sandbox::playback::SandboxSweep>()
            .init_resource::<animation_sandbox::ui::PendingCameraPreset>()
            .add_systems(
                OnEnter(GameState::AnimationSandbox),
                animation_sandbox::setup_sandbox,
            )
            .add_systems(
                OnExit(GameState::AnimationSandbox),
                (
                    animation_sandbox::cleanup_sandbox,
                    animation_sandbox::ui::reset_time_on_exit,
                ),
            )
            .add_systems(
                Update,
                (
                    // Both loaders self-guard on an internal `loaded` flag, so
                    // registering them here as well as in their own states is
                    // idempotent — the same trick the Encyclopedia uses for its
                    // item and class icons.
                    play_match::load_spell_icons,
                    configure_match_ui::load_class_icons,
                    animation_sandbox::restage_on_config_change,
                    animation_sandbox::restage_caster_for_entry,
                    animation_sandbox::playback::sustain_staged_units,
                    animation_sandbox::playback::drive_playback,
                    animation_sandbox::playback::position_caster,
                    animation_sandbox::playback::drive_sandbox_dash,
                    animation_sandbox::playback::drive_sandbox_pet,
                    animation_sandbox::playback::drive_sandbox_interrupt,
                    animation_sandbox::ui::sandbox_ui,
                    animation_sandbox::ui::apply_camera_preset,
                )
                    .chain()
                    .run_if(in_state(GameState::AnimationSandbox)),
            )
            // A pass's leftovers go once every `Update` system has run, so no
            // effect emitter can parent a particle onto a rig the sweep is
            // despawning in the same flush (AS-507). Drains an empty list on
            // every other frame and in every other state.
            .add_systems(Last, animation_sandbox::playback::sweep_sandbox_leftovers)
            // Single-stepping injects a virtual-time delta, so it MUST land in
            // `First` (after `TimeSystem` overwrites delta, before
            // `RunFixedMainLoop` spends it on the fixed accumulator). In
            // `Update` it was both too late for this frame's fixed loop and
            // overwritten before the next one — a Step that advanced nothing.
            .add_systems(
                First,
                animation_sandbox::ui::apply_step_request
                    .after(bevy::time::TimeSystem)
                    .run_if(in_state(GameState::AnimationSandbox)),
            )
            // Play match systems (defined in play_match module)
            .add_systems(OnEnter(GameState::PlayMatch), play_match::setup_play_match);

        // Configure combat system phase ordering and add core combat systems
        // These are shared between graphical and headless modes
        configure_combat_system_ordering(app);
        // Resolution runs in both combat scenes; the AI and match clock only in
        // a real match; neither once that match is decided. One registration,
        // so no system's `SystemTypeSet` becomes ambiguous and the
        // `spawn_projectile_visuals` ordering below stays legal.
        add_core_combat_systems(app, combat_sim_runs, match_sim_runs);

        // SCHEDULES: the sim runs in `FixedUpdate`, visuals in `Update`.
        //
        // Bevy's `Main` order is First -> PreUpdate -> StateTransition ->
        // RunFixedMainLoop -> Update -> PostUpdate -> Last, so `FixedUpdate`
        // runs BEFORE `Update` within a frame, zero or more times. Two
        // consequences, both of which this file previously got wrong:
        //
        // 1. An ordering constraint in `Update` that names a `CombatSystemPhase`
        //    is CROSS-SCHEDULE and therefore silently VOID — the set has no
        //    members in `Update`, so no edge is created and Bevy does not
        //    complain. The `.after(CombatSystemPhase::*)` constraints further
        //    down are left in place as documentation of intent, and they happen
        //    to be satisfied structurally (the sim already ran this frame), but
        //    they are NOT enforced. Do not rely on one.
        // 2. `.before(CombatSystemPhase::*)` in `Update` is void AND inverted —
        //    it asks for something the schedule order makes impossible. The
        //    camera/input block below used to carry
        //    `.before(ResourcesAndAuras)`; it has been dropped rather than left
        //    to imply an ordering that never held.
        //
        // The rule: anything that affects the SIMULATION belongs in
        // `FixedUpdate` with a real phase constraint. `Update` is for systems
        // that should run once per rendered frame.
        // Camera drag/zoom/pan is split out of the match-chrome block below and
        // widened, so the Animation Sandbox gets real camera control rather than
        // only its framing presets — you cannot judge an animation from four
        // fixed angles. One registration, widened, so no `SystemTypeSet` becomes
        // ambiguous (see `add_core_combat_systems`).
        app.add_systems(
            Update,
            (
                play_match::handle_camera_input,
                play_match::update_camera_position,
            )
                .chain()
                .run_if(in_combat_scene),
        )
        .add_systems(
            Update,
            (
                play_match::handle_time_controls,
                // pick_selected_combatant consumes the pending_pick flag set
                // by handle_camera_input on click-release; must run after it.
                play_match::pick_selected_combatant,
                // sync_selection_ring spawns/despawns the ring when the
                // Selection resource changes — runs after picking.
                play_match::sync_selection_ring,
                play_match::animate_gate_bars,
                play_match::update_play_match,
            )
                .chain()
                .after(play_match::handle_camera_input)
                .run_if(in_state(GameState::PlayMatch)),
        )
        // Graphical-only, but it must run IN the sim schedule: it attaches
        // meshes to projectiles the same tick `process_casting` spawns them,
        // before `move_projectiles` moves them and `process_projectile_hits`
        // can despawn them. Registered in `Update` it was ordered against a
        // set with no members there, so a projectile that spawned and hit
        // inside one rendered frame was never drawn at all. Draws no RNG, so
        // moving it into `FixedUpdate` cannot shift the sim's draw order.
        .add_systems(
            FixedUpdate,
            play_match::spawn_projectile_visuals
                .in_set(CombatSystemPhase::CombatAndMovement)
                .after(play_match::process_channeling)
                .before(play_match::move_projectiles)
                .run_if(in_combat_scene),
        )
        // The Web's spinning disc: the same slot, for the same reason, as the
        // generic projectile visuals it replaces for that one missile.
        .add_systems(
            FixedUpdate,
            play_match::spawn_web_missile_visuals
                .in_set(CombatSystemPhase::CombatAndMovement)
                .after(play_match::process_channeling)
                .before(play_match::move_projectiles)
                .run_if(in_combat_scene),
        )
        .add_systems(
            Update,
            play_match::spin_web_discs
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Match end is a SIM decision, so it belongs on the sim clock. In
        // `Update` it was evaluated once per rendered frame — coarser than a
        // tick, and at a cadence that varied with frame rate — while headless
        // has always run its equivalent (`headless_check_match_end`) in
        // `FixedUpdate`. Same class of bug as the match-clock fix in 3a16a46.
        // Headless never registers this system, so no baseline moves.
        .add_systems(
            FixedUpdate,
            play_match::check_match_end
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_state(GameState::PlayMatch)),
        )
        // The victory choreography: the only thing that moves a combatant once
        // the match is decided and the sim is frozen. On the sim clock, so it
        // plays out the same at any display rate (`play_match::celebration`).
        // `distributive_run_if` gives each system its own copy of the gate,
        // exactly as two separately registered systems would have.
        .add_systems(
            FixedUpdate,
            (
                play_match::plan_celebration.after(play_match::check_match_end),
                play_match::step_celebration,
            )
                .chain()
                .distributive_run_if(in_state(GameState::PlayMatch)),
        )
        // Weapon-swing signal consumption is graphical-only but must run IN
        // the sim schedule (same rationale as `spawn_projectile_visuals`
        // above): `FixedUpdate` can tick several times per rendered frame,
        // and a landed-attack marker consumed one tick late would desync
        // the release stroke from its hit. Runs after CombatResolution so
        // it sees the markers `combat_auto_attack` spawned this tick.
        .add_systems(
            FixedUpdate,
            play_match::consume_swing_signals
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Victim hit reactions (flinch + melee impact burst + wand missile).
        // Reads the SAME `AutoAttackSwing` markers as `consume_swing_signals`
        // — which DESPAWNS them — so `.before` it is a real dependency, not a
        // preference. Same FixedUpdate rationale as its sibling: several sim
        // ticks can fall inside one rendered frame, and a focus-fire flurry
        // consumed at render rate would collapse into a single reaction.
        .add_systems(
            FixedUpdate,
            play_match::consume_hit_reactions
                .after(CombatSystemPhase::CombatResolution)
                .before(play_match::consume_swing_signals)
                .run_if(in_combat_scene),
        )
        // Heroic Strike's trail and landing, read off the empowered swing's
        // `HeroicStrikeSwing` — on the SAME marker `consume_swing_signals`
        // despawns, so `.before` it is a real dependency.
        .add_systems(
            FixedUpdate,
            play_match::spawn_heroic_strike_flourish
                .after(CombatSystemPhase::CombatResolution)
                .before(play_match::consume_swing_signals)
                .run_if(in_combat_scene),
        )
        // Hand of Justice's crescents (AS-434, `hand_of_justice.rs`), read
        // off a landed extra swing's `ExtraSwingLanded` — on the SAME marker
        // `consume_swing_signals` despawns, so `.before` it is a real
        // dependency.
        .add_systems(
            FixedUpdate,
            play_match::spawn_extra_swing_crescents
                .after(CombatSystemPhase::CombatResolution)
                .before(play_match::consume_swing_signals)
                .run_if(in_combat_scene),
        )
        // A ranged auto's held hit reaction, played the frame its projectile
        // arrives. `.after` both projectile updaters — `update_cosmetic_arrows`
        // (Shot) and `update_wand_missiles` (wand) — which leave the arrival
        // marker behind (Bevy's auto-inserted sync point makes it visible
        // here the same frame); `.before(tick_hit_flinch)`, so the dip renders
        // on the arrival frame, exactly as a FixedUpdate-inserted melee dip
        // does.
        .add_systems(
            Update,
            play_match::consume_ranged_hit_arrivals
                .after(CombatSystemPhase::CombatResolution)
                .after(play_match::update_cosmetic_arrows)
                .after(play_match::update_wand_missiles)
                .before(play_match::tick_hit_flinch)
                .run_if(in_combat_scene),
        )
        // Hit-reaction debris and the cosmetic wand bolt: per-rendered-frame
        // cosmetic transforms, ordinary Update visual group. The FLINCH is
        // not here — it is composed into the gait writer below, which owns
        // the body's local Y.
        .add_systems(
            Update,
            (
                play_match::update_hit_sparks,
                play_match::update_hit_flashes,
                play_match::update_wand_missiles,
                play_match::cleanup_hit_reactions,
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The aura-application band: the shared cue for every aura whose
        // application no bespoke effect draws (`AuraApplyRoute::for_aura`).
        // Detected off `ActiveAuras` transitions, so it reads LEVEL state and
        // belongs at render rate — an aura that lands on any sim tick is still
        // in the list when this frame looks. Graphical-only; never registered
        // in `add_core_combat_systems`, so headless is untouched.
        .add_systems(
            Update,
            (
                play_match::detect_aura_applications,
                play_match::update_aura_bands,
                play_match::cleanup_aura_bands,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Landed instant-melee signals (Mortal Strike's signature stroke +
        // flourish). Same FixedUpdate rationale as `consume_swing_signals`
        // above. `.after` it so that when an ordinary auto and a Mortal
        // Strike land on the same tick, the SIGNATURE wins the socket —
        // otherwise the auto's `swing_style = Auto` reset could land last
        // and silently downgrade the special to a normal swing.
        .add_systems(
            FixedUpdate,
            play_match::consume_instant_ability_signals
                .after(CombatSystemPhase::CombatResolution)
                .after(play_match::consume_swing_signals)
                .run_if(in_combat_scene),
        )
        // A dodged or parried Crusader Strike still swings (AS-379). The sim
        // spawns no `InstantAbilityFired` for an avoided strike, so its
        // `MeleeAvoided` is noted BETWEEN the phase that spawns it (the class
        // AI, Phase 2) and the one that retires it (`resolve_melee_avoidances`,
        // Phase 3) — a real window, not a preference. The stroke then starts
        // after `consume_swing_signals`, as the landed strikes' does, so a
        // same-tick auto cannot reset the socket over it.
        .add_systems(
            FixedUpdate,
            play_match::note_avoided_strikes
                .after(CombatSystemPhase::CombatAndMovement)
                .before(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        .add_systems(
            FixedUpdate,
            play_match::consume_avoided_strike_signals
                .after(CombatSystemPhase::CombatResolution)
                .after(play_match::consume_swing_signals)
                .run_if(in_combat_scene),
        )
        // Mortal Wounds heal fracture: also a core-spawned marker consumer,
        // so it takes the same FixedUpdate slot as its siblings above
        // rather than Update. Several heals can resolve in one rendered
        // frame, and the ash burst reads the target's LIVE transform — a
        // consumer running at render rate would site every burst in that
        // frame at one position instead of each at its own.
        .add_systems(
            FixedUpdate,
            play_match::spawn_heal_fracture
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Weapon swing animation: per-rendered-frame cosmetic transforms,
        // ordinary Update visual group. (The Auto Shot arrow flies with the
        // Hunter shots, below, because it lays the same ribbon.)
        .add_systems(
            Update,
            (
                play_match::animate_weapon_swings,
                play_match::update_weapon_stealth_fade,
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Body lean into the swing. Its own registration rather than a
        // nested tuple: the ordering constraint is a real dependency (it
        // consumes the `last_s` the swing publishes, and would trail the
        // weapon by a frame otherwise), so it reads better stated than
        // implied by position — and `registration_audit`'s scanner cannot
        // see through a nested `.chain()` sub-tuple.
        .add_systems(
            Update,
            play_match::animate_body_lean
                .after(play_match::animate_weapon_swings)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The finisher hand flash (`finisher_flash.rs`) rides the striking
        // hand, and the backhand's trail (`backhand_trail.rs`) follows its
        // path: both placed from the sockets' local transforms after the swing
        // and the lean have written them, so they sit on the hand this frame.
        .add_systems(
            Update,
            (
                play_match::update_finisher_hand_flashes,
                play_match::update_backhand_trails,
            )
                .after(play_match::animate_body_lean)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Expose Armor's crest (`expose_armor.rs`, AS-366): held for the
        // backhand's contact, fired only on a landing, then the crest, its
        // glow and three particle layers over the victim's head. Chained: the
        // emitter sees the rig `fire` just built. Posed — held in front of
        // the rendered body and turned to the camera — by
        // `pose_expose_armor_crests`, a `BodyPlacement` system (below).
        .add_systems(
            Update,
            (
                play_match::fire_expose_armor_crests,
                play_match::animate_expose_armor_crests,
                play_match::age_expose_armor_particles,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The bleed spray (`bleed_spray.rs`): held for the stroke's contact,
        // fired only on a landing, its droplets emitted before
        // `animate_client_particles` flies them. They are held in front of
        // the victim's body and turned to the camera by
        // `place_bleed_droplets`, a `BodyPlacement` system (below): after the
        // animator (the hold scales the size it writes) and after
        // `billboard_hunter_shots`, so the bleed pass's facing is the one
        // drawn.
        .add_systems(
            Update,
            (
                play_match::fire_bleed_sprays,
                play_match::update_bleed_sprays,
            )
                .chain()
                .before(play_match::animate_client_particles)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Cast-ending signal consumption: same rationale as
        // `consume_swing_signals` above — FixedUpdate can tick several
        // times per rendered frame, and a CastEnding marker consumed one
        // tick late would let cleanup_casting_orbs mistake a landed/
        // fizzled cast for a silent-vanish removal. Runs after
        // CombatResolution so it sees markers spawned this tick.
        .add_systems(
            FixedUpdate,
            play_match::consume_cast_ending_signals
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // A prevented killing blow (`KillingBlowPrevented`): the save's heal
        // landing, the shared "Saved" cue (`guardian_spirit.rs`) and Cheat
        // Death's rig (`cheat_death.rs`). Same
        // FixedUpdate rationale as `consume_cast_ending_signals`.
        .add_systems(
            FixedUpdate,
            play_match::consume_killing_blow_signals
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Interrupt landings: the mark an interrupt ability lands on its
        // victim, read off the `InterruptedBy` riding the `CastEnding` marker
        // — which `consume_cast_ending_signals` despawns, so `.before` it.
        .add_systems(
            FixedUpdate,
            play_match::spawn_interrupt_landings
                .after(CombatSystemPhase::CombatResolution)
                .before(play_match::consume_cast_ending_signals)
                .run_if(in_combat_scene),
        )
        // Weapon poison landings: every poison application seen off the
        // victim's `ActiveAuras`, once per sim tick after its last phase.
        // Gated on the sim running as belt and braces: a duration that stops
        // falling (a decided match) already never reads as a refresh, since
        // the ledger lands only on a duration that strictly ROSE.
        .add_systems(
            FixedUpdate,
            play_match::detect_poison_landings
                .after(CombatSystemPhase::CombatResolution)
                .run_if(combat_sim_runs),
        )
        // Casting orb (gathering-orb cast animation): spawn/animate/motes/
        // cleanup — separate group to avoid tuple size limits. `.chain()`
        // enforces spawn->update->motes->cleanup ordering within the
        // frame, so a just-spawned orb is positioned before motes stream
        // toward it (otherwise motes could target the default-ZERO
        // translation for a frame).
        .add_systems(
            Update,
            (
                play_match::spawn_casting_orbs,
                play_match::update_casting_orbs,
                play_match::spawn_casting_orb_motes,
                play_match::update_casting_orb_motes,
                play_match::cleanup_casting_orbs,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Cast-side heal visuals (`rendering/effects/heal_cast.rs`): the
        // per-hand glow-and-wisp rigs that replace the casting orb FOR
        // HARD-CAST HEALS ONLY. Same chained spawn -> update -> cleanup ->
        // billboard contract as the orb group above; its own group so the
        // tuple stays small and the hunk disjoint.
        .add_systems(
            Update,
            (
                play_match::spawn_heal_cast_glows,
                play_match::update_heal_cast_glows,
                play_match::cleanup_heal_cast_glows,
                play_match::billboard_heal_cast_glows,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The heal-cast body posture (ReadySpellOmni/SpellCastOmni on the
        // capsule). Registered alone for the same reason animate_body_lean
        // is: the ordering is a real dependency — it must overwrite the
        // lean's absolute rotation while a heal cast owns the torso, and
        // it derives its target from the rigs the group above manages.
        .add_systems(
            Update,
            play_match::update_heal_cast_posture
                .after(play_match::animate_body_lean)
                .after(play_match::cleanup_heal_cast_glows)
                .run_if(in_combat_scene),
        )
        // Heal-cast CastEnding consumption: FixedUpdate for the same
        // multi-tick-per-frame reason as `consume_cast_ending_signals`,
        // and BEFORE it — that consumer owns despawning the marker; this
        // one only reads it (launch flare vs stop-dead teardown).
        .add_systems(
            FixedUpdate,
            play_match::consume_heal_cast_endings
                .after(CombatSystemPhase::CombatResolution)
                .before(play_match::consume_cast_ending_signals)
                .run_if(in_combat_scene),
        )
        // Instant hand flashes (the Druid's zero-length casts and its Travel
        // Form shift): read off the `Landed` marker that names the ability,
        // so BEFORE `consume_cast_ending_signals` despawns it, and in
        // FixedUpdate because the cast starts and lands inside one sim tick.
        .add_systems(
            FixedUpdate,
            play_match::spawn_instant_cast_hands
                .after(CombatSystemPhase::CombatResolution)
                .after(play_match::consume_heal_cast_endings)
                .before(play_match::consume_cast_ending_signals)
                .before(play_match::consume_instant_ability_signals)
                .run_if(in_combat_scene),
        )
        // Divine Shield's hands, off its pending component: at the head of the
        // fixed tick, before Phase 1's `process_divine_shield` consumes it,
        // so a pending the AI queued last tick and one the animation sandbox
        // queued in Update are both read (`spawn_divine_shield_cast_hands`).
        .add_systems(
            FixedUpdate,
            play_match::spawn_divine_shield_cast_hands
                .before(CombatSystemPhase::ResourcesAndAuras)
                .run_if(in_combat_scene),
        )
        // The Medallion's break (AS-432, `medallion.rs`): its hands, its
        // gold ribbon and the scatter it hands the hard-CC group below. Read
        // in Phase 1, directly before `process_on_use_items` resolves the
        // use the AI queued last tick, so it sees the wearer exactly as the
        // break does — and only while that resolution runs
        // (`combat_sim_runs`): a use queued on the deciding tick is never
        // resolved, and is not drawn either.
        .add_systems(
            FixedUpdate,
            play_match::spawn_medallion_breaks
                .after(play_match::process_travel_form)
                .before(play_match::process_on_use_items)
                .run_if(combat_sim_runs),
        )
        // Combat resolution, death, and visual effects (after core combat)
        .add_systems(
            Update,
            (
                // Ordered against the Shadowform look, so a sync point stands
                // between them: stealth reads a translucent body as its own
                // fade, and unordered it could see the look's alpha on the
                // frame it lands, before the look's marker is applied.
                play_match::update_stealth_visuals.before(play_match::update_shadowform_visuals),
                play_match::trigger_death_animation,
                play_match::animate_death,
                play_match::update_victory_celebration,
                play_match::update_floating_combat_text,
                play_match::update_speech_bubbles,
                play_match::cleanup_expired_floating_text,
                play_match::animate_shadow_sight_orbs, // Pulsing orb animation
                play_match::animate_orb_consumption,   // Orb pickup shrink/move animation
                // The client shields (Power Word: Shield, Divine Shield, Ice
                // Barrier): their lifecycle and emitters; the cards are placed
                // in PostUpdate.
                play_match::update_shield_visuals,
                // Polymorph BEFORE Fear, chained so a sync point flushes
                // PolymorphedVisual before Fear evaluates its
                // `Without<PolymorphedVisual>` filter. A unit hit by both on the
                // same frame would otherwise get BOTH markers (each insert is a
                // deferred Command the other can't see that frame) and then
                // deadlock — both treatments exclude a double-marked unit, so
                // neither could ever restore. Chaining keeps at most one marker
                // set (sheep wins the tie). See
                // tests/fear_visual_probes.rs::simultaneous_fear_and_polymorph_do_not_deadlock.
                //
                // Travel Form after both, chained: the form defers to a sheep
                // already up (and the sheep to the form), so the same sync
                // point keeps at most one of the two mesh-swappers. Fear
                // composes with the form instead of excluding it, and
                // `dress_travel_form` runs last so the parts wear a husk tint
                // that lands this frame.
                //
                // The Shadowform look heads the chain: it tints the body's own
                // material in place, so a sheep or husk landing this frame
                // stores the already-tinted handle and gives it back when it
                // lifts.
                (
                    play_match::update_shadowform_visuals, // Violet, translucent body in Shadowform
                    play_match::update_polymorph_visuals,  // Sheep body swap when polymorphed
                    play_match::update_fear_visuals,       // Shadow-husk tint when feared
                    play_match::update_travel_form_visuals, // Druid on all fours in Travel Form
                    play_match::dress_travel_form,         // Form parts follow the body material
                )
                    .chain(),
                // Fear sub-effects nested to keep the outer tuple within Bevy's 20-limit.
                (
                    play_match::update_fear_shroud,        // Breathing fear shroud pulse
                    play_match::update_fear_mote_emitters, // Spawn rising fear motes per feared unit
                    play_match::update_fear_motes,         // Float/fade fear motes
                    play_match::cleanup_fear_motes,        // Despawn expired fear motes
                    play_match::update_fear_flashes,       // Grow/fade apply flash
                    play_match::cleanup_fear_flashes,      // Despawn expired fear flashes
                    play_match::update_fear_shards,        // Fall/tumble/fade shroud shatter shards
                    play_match::cleanup_fear_shards,       // Despawn expired shatter shards
                ),
                // Immolate apply burst: marker -> particles -> meshes -> motion.
                // Graphical-only, so the burst's scatter never reaches headless.
                (
                    play_match::spawn_immolate_apply_bursts, // Marker to flame particles
                    play_match::spawn_flame_visuals,         // Visual meshes for flame particles
                    play_match::update_flame_particles,      // Move/fade flame particles
                )
                    .chain(),
                // Lightning Bolt signature flash-crack, nested to keep the
                // outer tuple within Bevy's 20-item .add_systems limit.
                // Graphical-only (never registered in systems.rs) — headless
                // stays byte-identical.
                (
                    play_match::spawn_lightning_bolt,
                    play_match::update_lightning_bolt,
                    play_match::cleanup_lightning_bolt,
                ),
                // Mortal Strike signature: weapon trail, impact flash and
                // sparks, plus the Mortal Wounds heal fracture. Both live
                // in ONE nested tuple — the outer tuple is at Bevy's
                // 20-item .add_systems limit, so a second sibling here does
                // not compile. Graphical-only.
                (
                    (
                        play_match::update_weapon_trails,
                        // Fires the held flash/sparks when the blade
                        // arrives. Chained ahead of the updaters so a burst
                        // spawned this frame is not aged before it renders.
                        play_match::update_mortal_strike_impacts,
                        play_match::update_mortal_strike_flash,
                        play_match::update_mortal_strike_sparks,
                        play_match::cleanup_mortal_strike,
                    )
                        .chain(),
                    // `spawn_heal_fracture` is NOT here — it consumes a
                    // core-spawned marker and belongs in FixedUpdate with
                    // the other marker consumers (see below). These two are
                    // ordinary per-frame particle motion.
                    (
                        play_match::update_heal_fracture,
                        play_match::cleanup_heal_fracture,
                    ),
                ),
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Hard-CC receiver treatment: ice crystals / web sheet at a rooted
        // unit's feet, and the whirl over a stunned unit's head. Its own
        // group because the block above is AT Bevy's 20-item .add_systems
        // tuple limit, so a 21st sibling there does not compile.
        //
        // Graphical-only — never registered in `add_core_combat_systems`.
        // Keyed purely on the VICTIM's aura, which is what makes it faithful
        // in the animation sandbox too: Frost Nova, Cheap Shot, Kidney Shot
        // and Hammer of Justice are all applied inline in class AI and never
        // enter `process_casting`, but every path converges on `AuraPending`
        // -> `apply_pending_auras`, which does run under `in_combat_scene`.
        .add_systems(
            Update,
            (
                // Rogue stun crescents, consumed from the same
                // `InstantAbilityFired` marker the hard-CC treatment's
                // victims key on.
                play_match::update_crescent_flares,
                play_match::cleanup_crescent_flares,
                // Hammer of Justice's caster-centred ground wave and victim
                // rune. The uppercut stroke is dispatched separately, in
                // `consume_instant_ability_signals`.
                play_match::update_justice_waves,
                play_match::update_justice_runes,
                play_match::cleanup_holy_justice,
                // Frost Nova's wavefront.
                //
                // These four are order-INDEPENDENT of the hard-CC treatment
                // below; none of them writes `NovaFreezeDelay`. The real
                // invariant is a schedule apart: the delay is inserted by
                // `spawn_frost_nova`, called from
                // `consume_instant_ability_signals` in FIXED_UPDATE, which
                // therefore runs before any Update-schedule system can build
                // the victim's Root rig. Move that consumer out of
                // FixedUpdate and the rig grows immediately with the
                // propagation lost — reordering anything here will not save
                // it.
                play_match::update_nova_rings,
                play_match::update_nova_shards,
                play_match::cleanup_frost_nova,
                play_match::expire_nova_freeze_delays,
                play_match::update_hard_cc_visuals,
                play_match::update_cc_rigs,
                // After `update_cc_rigs`, which writes the hub rotation the
                // billboard has to cancel.
                play_match::billboard_cc_beads,
                // A stun the Medallion broke flies apart (AS-432): after
                // `update_cc_rigs`, which ages the scatter and freezes the hub.
                play_match::scatter_cc_beads,
                play_match::update_cc_flares,
                play_match::cleanup_cc_rigs,
                play_match::cleanup_cc_flares,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Druid control (`druid_control.rs`): Entangling Roots' bark roots,
        // grown on the root rigs the hard-CC group above spawns and ages (so
        // after it), and Cyclone's funnel. Graphical-only.
        .add_systems(
            Update,
            (
                play_match::update_root_tendrils,
                play_match::update_cyclone_visuals,
                play_match::update_cyclone_funnels,
                play_match::update_druid_motes,
            )
                .chain()
                .after(play_match::cleanup_cc_flares)
                .run_if(in_combat_scene),
        )
        // The cycloned victim's lift composes on top of every `Update`
        // writer of its body's transform (the gaits, the death sink, the
        // victory bounce, the swing lean, the heal posture, the pet tilt), so
        // it runs after all of them — in `PostUpdate`, before propagation, so
        // the body renders lifted this frame. See `CycloneLift`.
        .add_systems(
            PostUpdate,
            play_match::apply_cyclone_lift
                .before(TransformSystem::TransformPropagate)
                .run_if(in_combat_scene),
        )
        // Every system that stands on a unit's RENDERED body, or holds a
        // piece in front of it (`body_hold.rs`), is a `BodyPlacement`
        // system: after every writer of a body's transform — the `Update`
        // gaits, then the Cyclone lift above — and of the camera's
        // (`update_camera_position`, in `Update`), and before propagation,
        // so what it places is drawn this frame. Riding the body is also
        // what keeps their draw order fixed against the blended capsule.
        // `tests/body_placement_order.rs` pins the membership and the order.
        .configure_sets(
            PostUpdate,
            play_match::BodyPlacement
                .after(play_match::apply_cyclone_lift)
                .before(TransformSystem::TransformPropagate)
                .run_if(in_combat_scene),
        )
        .add_systems(
            PostUpdate,
            (
                // Power Word: Shield's cards (`shield.rs`).
                play_match::place_shield_cards,
                // Vengeance's hands, on the spell hands (`vengeance.rs`).
                play_match::place_vengeance_hands,
                // The Priest's Shadow cast hands' particles, born at the
                // spell hands (`heal_cast.rs`).
                play_match::place_shadow_hands,
                // Divine Protection's globe (`divine_protection.rs`).
                play_match::place_divine_protection_globes,
                // Shadow Dance's state (`shadow_dance.rs`).
                play_match::place_shadow_dance,
                // Vampiric Embrace's implosion and Priest Silence's breath
                // (`vampiric_embrace.rs`, `silence_breath.rs`).
                play_match::place_vampiric_embrace_implosions,
                play_match::place_silence_breaths,
                // Power Infusion's and Pain Suppression's states and the
                // swirl at the Priest's feet (`discipline_states.rs`).
                play_match::place_discipline_states,
                // Inner Focus's palms and Blessed Recovery's amber burst
                // (`inner_focus.rs`, `blessed_recovery.rs`).
                play_match::place_inner_focus,
                play_match::place_blessed_recovery_bursts,
                // The held particle effects (a tuple of their own: Bevy's
                // system tuples stop at twenty).
                (
                    play_match::place_siphon_life_glows,
                    play_match::place_aftermath_hits,
                    play_match::pose_expose_armor_crests,
                    play_match::pose_conflagrate_rings,
                    play_match::place_conflagrate_particles,
                    play_match::place_bleed_droplets,
                    play_match::place_demonology_landings,
                    play_match::place_ua_states,
                    play_match::place_mana_funnel_channels,
                    play_match::billboard_heal_impacts,
                ),
                // The Medallion's gold ribbon, on its wearer's drawn body
                // (`dispel_ribbon.rs`, AS-432).
                play_match::place_medallion_ribbons,
                // Hand of Justice's crescents, on the wearer's drawn body
                // (`hand_of_justice.rs`, AS-434).
                play_match::place_anchored_crescents,
            )
                .in_set(play_match::BodyPlacement),
        )
        // More `BodyPlacement` systems, a group of their own past Bevy's
        // tuple limit: Holy Nova's dome and star fall, the holy starburst
        // (`holy_nova.rs`, `holy_starburst.rs`), and the trinket one-shots
        // on their wearer's drawn body (`trinket_oneshots.rs`, AS-433).
        .add_systems(
            PostUpdate,
            (
                play_match::place_holy_nova_domes,
                play_match::place_holy_star_falls,
                play_match::place_holy_starbursts,
                play_match::place_trinket_oneshots,
            )
                .in_set(play_match::BodyPlacement),
        )
        // The world-space particles held in front of a body (`body_hold.rs`),
        // the Paladin talent one-shots, Repentance's head swirl and the
        // innerfocus impact Inner Focus and Divine Favor draw
        // (`paladin_oneshots.rs`, `repentance.rs`, `innerfocus_impact.rs`),
        // each drawn on its unit's rendered body and held in front of it.
        .add_systems(
            PostUpdate,
            (
                play_match::hold_body_particles,
                play_match::place_paladin_oneshots,
                play_match::place_repentance_swirls,
                play_match::place_innerfocus_impacts,
            )
                .in_set(play_match::BodyPlacement),
        )
        // The Warlock DoT rigs — the kit-117 apply burst, Corruption's shroud
        // and the curse apparitions (`warlock_dots.rs`) — and Immolate's burn
        // (`immolate.rs`): each stood on its victim's drawn body, turned to
        // the camera and held whole in front of the body.
        .add_systems(
            PostUpdate,
            (
                play_match::place_dot_apply_bursts,
                play_match::place_corruption_shrouds,
                play_match::place_curse_apparitions,
                play_match::place_immolate_burns,
            )
                .in_set(play_match::BodyPlacement),
        )
        // The one sheep rule for DoT states (`dot_state.rs`): hidden on a
        // polymorphed victim, after every system that spawns one.
        .add_systems(
            PostUpdate,
            play_match::hide_dot_states_on_sheep
                .before(bevy::render::view::VisibilitySystems::VisibilityPropagate)
                .run_if(in_combat_scene),
        )
        // Frostbolt and Shadow Bolt: the bespoke missiles and the bursts
        // they leave on their victims.
        //
        // Its OWN `.add_systems` group rather than more entries on the one
        // above, which had reached Bevy's 20-tuple limit — the same reason
        // the effect groups upstream are split.
        //
        // Order within the group is load-bearing twice over: `animate_*`
        // must follow `spawn_*` or a bolt's first frame drives a rig that
        // does not exist yet, and each `billboard_*` must follow BOTH,
        // because it cancels the rig's own aim out of every flat child and
        // therefore has to see the poses those two just wrote. `.chain()`
        // guarantees all of it.
        //
        // The Hunter shots and the Auto Shot arrow ride here too: their
        // ribbons are `BoltTrail` segments, so they are laid BEFORE
        // `billboard_bolt_sprites` turns them, or a new segment would draw
        // one frame edge-on.
        .add_systems(
            Update,
            (
                play_match::spawn_bolt_visuals,
                play_match::animate_bolts,
                play_match::spawn_hunter_shot_visuals,
                play_match::animate_hunter_shots,
                play_match::update_cosmetic_arrows,
                play_match::billboard_bolt_sprites,
                play_match::update_bolt_trails,
                play_match::update_bolt_motes,
                play_match::spawn_bolt_impacts,
                play_match::animate_bolt_impacts,
                play_match::billboard_bolt_impacts,
                // The shared school impact, same spawn -> animate ->
                // billboard contract as the bespoke bolt bursts above.
                play_match::spawn_school_impacts,
                play_match::animate_school_impacts,
                // The weapon poison cloud: emits, follows and retires before
                // its particles age, and turns them after.
                play_match::update_poison_clouds,
                // Every client-emitter particle (missile and landing) ages
                // here, after both have emitted and before either is turned.
                play_match::animate_client_particles,
                play_match::billboard_school_impacts,
                play_match::billboard_hunter_shots,
                play_match::billboard_poison_clouds,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The Shadowform feet shroud: emits, follows and retires before the
        // client particles age, and turns them after. Its own group so the
        // chain above keeps its size.
        .add_systems(
            Update,
            (
                play_match::update_shadowform_shrouds.before(play_match::animate_client_particles),
                play_match::billboard_shadowform_shrouds
                    .after(play_match::animate_client_particles),
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Guardian Spirit over its bearer's shoulders: raised and posed
        // before the client particles age (its sparks are client particles),
        // its sparks turned after; and the "Saved" cue's gold body flash.
        .add_systems(
            Update,
            (
                (
                    play_match::update_guardian_spirit_states,
                    play_match::animate_guardian_spirits,
                )
                    .chain()
                    .before(play_match::animate_client_particles),
                play_match::billboard_guardian_spirit_sparks
                    .after(play_match::animate_client_particles),
                (
                    play_match::spawn_saved_flashes,
                    play_match::animate_saved_flashes,
                )
                    .chain(),
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Vengeance's pale-blue hands (AS-377): raised, aged, hidden on a
        // sheep and taken down here; posed on the rendered body in
        // PostUpdate (`place_vengeance_hands`).
        .add_systems(
            Update,
            play_match::update_vengeance_hands
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Cheat Death's skull and ghost-fire on the Rogue it saved: built and
        // posed before the client particles age (its streaks and smoke are
        // client particles), its particles turned after.
        .add_systems(
            Update,
            (
                (
                    play_match::build_cheat_death_rigs,
                    play_match::update_cheat_death,
                )
                    .chain()
                    .before(play_match::animate_client_particles),
                play_match::billboard_cheat_death_particles
                    .after(play_match::animate_client_particles),
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Divine Protection's globe at the Paladin's chest (AS-376): raised,
        // aged and taken down (and its Holy hands flashed) here; posed on the
        // rendered body in PostUpdate (`place_divine_protection_globes`).
        .add_systems(
            Update,
            play_match::update_divine_protection_globes
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Shadow Dance's dark-red state on the Rogue (AS-368): raised, aged,
        // emitted, hidden on a sheep and taken down here; posed on the
        // rendered body in PostUpdate (`place_shadow_dance`).
        .add_systems(
            Update,
            play_match::update_shadow_dance
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Power Infusion's crackle and Pain Suppression's shell on the ally
        // (AS-353): raised (with the Priest's Holy hands and, for Pain
        // Suppression, the swirl at its feet), aged, emitted, hidden on a
        // sheep and taken down here; posed in PostUpdate
        // (`place_discipline_states`).
        .add_systems(
            Update,
            play_match::update_discipline_states
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Inner Focus (AS-352) and Divine Favor: each landing flashes the
        // arcane hands and raises `innerfocus_impact_chest.m2` at the chest
        // (`innerfocus_impact.rs`, AS-506), whose world-space particles are
        // emitted before the client particles age them; Inner Focus's palm
        // state is raised, aged, hidden on a sheep or while a cast hand holds
        // the same hand, and taken down here, after the cast hands' own
        // update so the yield reads this frame's rigs. Blessed Recovery's
        // burst rides its proc's landing. Posed in PostUpdate
        // (`place_innerfocus_impacts`, `place_inner_focus`,
        // `place_blessed_recovery_bursts`; the impact's particles by
        // `hold_body_particles`).
        .add_systems(
            Update,
            (
                (
                    play_match::spawn_innerfocus_impacts,
                    play_match::update_innerfocus_impacts
                        .before(play_match::animate_client_particles),
                    play_match::update_inner_focus_palms,
                )
                    .chain()
                    .after(play_match::cleanup_heal_cast_glows),
                (
                    play_match::spawn_blessed_recovery_bursts,
                    play_match::update_blessed_recovery_bursts,
                )
                    .chain(),
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The trinket one-shots (AS-433, `trinket_oneshots.rs`): the
        // Talisman's runes, Earthstrike's wolf, Kiss of the Spider's ring and
        // the Dragonspine's fire, each raised as its buff APPEARS in the
        // wearer's `ActiveAuras` (the aura band's level-state idiom, so at
        // render rate), with the arcane or nature hands. Chained, so a
        // one-shot ages the frame it lands. Posed in PostUpdate
        // (`place_trinket_oneshots`). Graphical-only.
        .add_systems(
            Update,
            (
                play_match::spawn_trinket_oneshots,
                play_match::update_trinket_oneshots,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Pet mesh tilt must run after movement sets Y-facing rotation
        .add_systems(
            Update,
            play_match::apply_pet_mesh_tilt
                .after(CombatSystemPhase::CombatAndMovement)
                .run_if(in_combat_scene),
        )
        // Per-spell heal landings (separate group to avoid tuple size
        // limits) — spawn -> animate, the same chained contract as the
        // shared school impact above: `animate` must see the rig `spawn`
        // just built. The billboard (which holds a held style's motes in
        // front of the rendered body) is a `BodyPlacement` system, below.
        .add_systems(
            Update,
            (
                play_match::spawn_heal_impacts,
                play_match::animate_heal_impacts,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The Druid's heal-over-time and Mark of the Wild visuals
        // (`druid_heals.rs`): spawn (consumes the sim's landing and bloom
        // markers, detects Lifebloom pulses) -> animate rigs (emit, ribbons,
        // plates, retire) -> particles -> billboard -> cleanup.
        .add_systems(
            Update,
            (
                play_match::spawn_druid_effects,
                play_match::animate_druid_effects,
                play_match::animate_druid_particles,
                play_match::billboard_druid_particles,
                play_match::cleanup_druid_effects,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The empowered ground flash of Amplify Curse and Shadow Trance, and
        // Shadow Trance's speck halo (`empowered_flash.rs`): spawn (consumes
        // their landing markers) -> flash -> halo, before the client
        // particles age (the specks are `ClientParticle`s), and the specks
        // turned after.
        .add_systems(
            Update,
            (
                (
                    play_match::spawn_empowered_flashes,
                    play_match::animate_empowered_flashes,
                    play_match::update_shadow_trance_halos,
                )
                    .chain()
                    .before(play_match::animate_client_particles),
                play_match::billboard_shadow_trance_specks
                    .after(play_match::animate_client_particles),
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Every world-space particle held in front of a body
        // (`body_hold.rs`, `BodyHeldParticle`) is put back where it truly is
        // before the particles age and before any emitter of them runs; the
        // hold itself, `hold_body_particles`, is a `BodyPlacement` system
        // (below).
        .add_systems(
            Update,
            play_match::unhold_body_particles
                .before(play_match::animate_client_particles)
                .before(play_match::spawn_demonology_landings)
                .before(play_match::update_paladin_oneshots)
                .before(play_match::update_innerfocus_impacts)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Soul Link's rune column and Demonic Sacrifice's triad
        // (`demonology_landings.rs`): spawn (off the gates opening, and
        // consuming Touch of Shadow's landing markers) -> column -> triad,
        // before the client particles age (the sparks and motes are
        // world-space held `ClientParticle`s, turned by
        // `billboard_hunter_shots`). Everything is stood on the rendered
        // body and held in front of it by `place_demonology_landings` and
        // `hold_body_particles`, `BodyPlacement` systems (below), once the
        // particles have aged.
        .add_systems(
            Update,
            (
                play_match::spawn_demonology_landings,
                play_match::animate_soul_link_columns,
                play_match::animate_sacrifice_triads,
            )
                .chain()
                .before(play_match::animate_client_particles)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Shadow Word: Pain's landing (`shadow_word_pain.rs`): spawn (consumes
        // the sim's SW:P landing markers) -> emit -> particles -> billboard.
        .add_systems(
            Update,
            (
                play_match::spawn_shadow_pain_hits,
                play_match::animate_shadow_pain_hits,
                play_match::animate_shadow_pain_particles,
                play_match::billboard_shadow_pain_particles,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The Paladin talent one-shots (`paladin_oneshots.rs`, AS-374): spawn
        // (consumes the sim's Paladin landing markers, flashes the cast's
        // hands) -> emit and pose, before the client particles age; they are
        // turned by `billboard_hunter_shots`. The rigs are stood on the
        // rendered body and held by `place_paladin_oneshots`, a
        // `BodyPlacement` system (below), and their particles by
        // `hold_body_particles`.
        .add_systems(
            Update,
            (
                play_match::spawn_paladin_oneshots,
                play_match::update_paladin_oneshots.before(play_match::animate_client_particles),
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Repentance's head swirl (`repentance.rs`, AS-378): raised, posed
        // and retired off the incapacitate it shows, its sparkles emitted
        // before the client particles age them; stood on the rendered head
        // and held by `place_repentance_swirls`, a `BodyPlacement` system
        // (below). (Its landing's gold impact and hands are a Paladin
        // one-shot above.)
        .add_systems(
            Update,
            play_match::update_repentance_swirls
                .before(play_match::animate_client_particles)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Dispel burst visual effects (separate group to avoid tuple size limits)
        // Still used by Concussive Shot impact and Master's Call — NOT the dispel.
        .add_systems(
            Update,
            (
                play_match::spawn_dispel_visuals, // Spawn burst when dispel succeeds
                play_match::update_dispel_bursts, // Expand sphere and fade
                play_match::cleanup_expired_dispel_bursts, // Remove expired bursts
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Transform puff visual effects (separate group to avoid tuple size limits)
        // The cloud pop at both ends of a polymorph — graphical only.
        // Chained as a defensive ordering: the lobes' attach flushes before
        // the cleanup can despawn the puff. Today a puff cannot expire before
        // its lobes attach (`spawn_transform_puff` gives the full lifetime, and
        // only `update_transform_puffs` lowers it, once the attach has given
        // the puff its material), so this pins the order against a future
        // path that lowers it first (AS-507).
        .add_systems(
            Update,
            (
                play_match::spawn_transform_puff_visuals, // Attach cloud lobes to new puffs
                play_match::update_transform_puffs,       // Expand, rise and fade
                play_match::cleanup_expired_transform_puffs, // Remove expired puffs
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // The shapeshift puff (kit 3610) at both ends of a Travel Form —
        // graphical only. Its particles are client particles, aged and turned
        // by `animate_client_particles` / `billboard_hunter_shots`.
        .add_systems(
            Update,
            play_match::update_shift_puffs
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Life Tap's landing (kit 1167, `lifetap.m2`) on the Warlock's chest —
        // graphical only. Spawned by `consume_instant_ability_signals`; its
        // particles are client particles, aged and turned by
        // `animate_client_particles` / `billboard_hunter_shots`.
        .add_systems(
            Update,
            (
                play_match::spawn_life_tap_glow_visuals,
                play_match::update_life_tap_glows,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Dispel ribbon visual effects (separate group to avoid tuple size limits)
        // The spiraling "you got cleansed" indicator — graphical only.
        .add_systems(
            Update,
            (
                play_match::spawn_dispel_ribbon_visuals, // Attach ribbon mesh when a dispel succeeds
                play_match::update_dispel_ribbons, // Climb the body, roll the fold, ignite, then play out
                play_match::update_dispel_sparks, // Sparks off the fixed top end while it plays out
                play_match::cleanup_expired_dispel_ribbons, // Remove expired ribbons
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Psychic Scream burst visuals (separate group to avoid tuple size limits)
        .add_systems(
            Update,
            (
                play_match::spawn_scream_burst, // Attach mesh when a scream marker appears
                play_match::update_scream_bursts, // Expand the AoE ring and fade
                play_match::cleanup_expired_scream_bursts, // Remove expired bursts
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Death Coil impact burst (separate group to avoid tuple size limits)
        .add_systems(
            Update,
            (
                play_match::spawn_death_coil_burst, // Attach mesh when a coil-impact marker appears
                play_match::update_death_coil_bursts, // Flash, punch outward, fade
                play_match::cleanup_expired_death_coil_bursts, // Remove expired bursts
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Berserker Rage activation visuals (separate group to avoid tuple size limits)
        // The TBC-style black angry mask + red glow at the Warrior's head.
        .add_systems(
            Update,
            (
                play_match::spawn_berserk_mask_visuals, // Attach glyph quad + glow when a mask marker appears
                play_match::update_berserk_masks,       // Follow head, billboard, pop/hold/collapse
                play_match::cleanup_expired_berserk_masks, // Remove expired masks and glows
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // UA dispel-backlash burst on the dispeller (graphical only —
        // never registered in headless systems.rs).
        .add_systems(
            Update,
            (
                play_match::spawn_backlash_burst_visuals, // Build mesh for new bursts
                play_match::update_backlash_bursts,       // Expand and fade
                play_match::cleanup_expired_backlash_bursts, // Remove expired bursts
                                                          // Silence visibility uses the standard CC pattern: [CC] log entry
                                                          // plus the HUD aura icon — no bespoke floating text.
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Warlock DoT + curse aura visuals: Corruption's darkening
        // shroud (the one deliberate AlphaMode::Blend exception — see
        // rendering/effects/warlock_dots.rs), the shared apply ring, the
        // three curse apply apparitions (Agony/Weakness skulls, Tongues'
        // rune circle), and UA's authored violet glow + crackle.
        // Aura-keyed and graphical only — never registered in headless
        // systems.rs. Chained: animates must see the rigs `spawn` just
        // built, and the particle pass must see the pieces the animates
        // emitted. Each rig is stood on its victim's drawn body, turned and
        // held by its `BodyPlacement` system (above).
        .add_systems(
            Update,
            (
                play_match::spawn_warlock_dot_visuals, // Detect DoT auras, build rigs
                play_match::animate_dot_apply_bursts,  // Ring ramp + spark burst
                play_match::animate_corruption_shrouds, // Shroud throb + wisps + fizz
                play_match::animate_curse_apparitions, // Curse envelopes + emitters
                play_match::animate_ua_states,         // Glow pulse + crackle
                play_match::age_warlock_dot_particles, // Motes/wisps/bolts age out
                play_match::cleanup_warlock_dot_visuals, // End states at aura end
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Conflagrate's landing (rendering/effects/conflagrate.rs): client kit
        // 4551's fire detonation at the victim's chest and its wound flinch,
        // off the sim's `ConflagrateLanding` marker. The Immolate it consumes
        // ends with the aura, in the burn's own chain below. Graphical only —
        // never registered in headless systems.rs. Chained: the emitter must
        // see the rig `spawn` just built. The rings and particles are posed
        // on the rendered body by `pose_conflagrate_rings` and
        // `place_conflagrate_particles`, `BodyPlacement` systems (below).
        .add_systems(
            Update,
            (
                play_match::spawn_conflagrate_landings, // Marker -> rig + flinch
                play_match::animate_conflagrate_bursts, // Emit five layers
                play_match::animate_conflagrate_particles, // Fly, rise, retire
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Immolate's burn STATE (rendering/effects/immolate.rs): client kit
        // 235's flame licks climbing the victim from the feet plus crown
        // embers, for as long as the DoT runs. Routed through the shared
        // DoT router (`DotStateVisual`). Graphical only — never registered
        // in headless systems.rs. Chained: the animate pass must see the rig
        // `spawn` just built. The rig stands on the victim's drawn feet, its
        // sparks turned upright to the camera, in `place_immolate_burns`, a
        // `BodyPlacement` system (above).
        .add_systems(
            Update,
            (
                play_match::spawn_immolate_burns,   // Detect Immolate, build the rig
                play_match::animate_immolate_burns, // Emit licks + embers
                play_match::age_immolate_sparks,    // Rise, ramp, retire
                play_match::cleanup_immolate_burns, // End the fire with the DoT
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Siphon Life's DoT state (rendering/effects/siphon_life.rs): TBC
        // kit 234's violet chest glow. Its rig and its kit-117 apply burst
        // are built by `spawn_warlock_dot_visuals` (the Warlock DoT chain
        // above), so this chain runs after it. Routed through the shared DoT
        // router (`DotStateVisual`). Graphical only — never registered in
        // headless systems.rs. Placed on the rendered body and held in front
        // of it by `place_siphon_life_glows`, a `BodyPlacement` system
        // (below).
        .add_systems(
            Update,
            (
                play_match::animate_siphon_life_glows, // Emit three layers
                play_match::age_siphon_life_particles, // Fly, retire
                play_match::cleanup_siphon_life_glows, // End the glow with the DoT
            )
                .chain()
                .after(play_match::spawn_warlock_dot_visuals)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Vampiric Embrace's landing (rendering/effects/vampiric_embrace.rs,
        // AS-357): client kit 3109's dust implosion at the victim's chest,
        // off the sim's `AuraLanding` marker. (Its heals' violet stream is a
        // heal landing, in the heal-impact chain.) Graphical only — never
        // registered in headless systems.rs. Chained: the emitter must see
        // the rig `spawn` just built. Posed on the rendered body in
        // PostUpdate (`place_vampiric_embrace_implosions`).
        .add_systems(
            Update,
            (
                play_match::spawn_vampiric_embrace_implosions, // Marker -> rig
                play_match::animate_vampiric_embrace_implosions, // Emit dust, retire
                play_match::age_vampiric_embrace_motes,        // Fly in, retire
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Priest Silence's state (rendering/effects/silence_breath.rs,
        // AS-357): client kit 297's breath at the victim's mouth while the
        // silence holds — the inhale, then an exhale each 4.167 s loop.
        // Raised and retired off `ActiveAuras`; the Unstable Affliction
        // backlash's silence keeps its burst. Graphical only — never
        // registered in headless systems.rs. Chained: the emitter must see
        // the rig `spawn` just built. Posed on the rendered body in
        // PostUpdate (`place_silence_breaths`).
        .add_systems(
            Update,
            (
                play_match::spawn_silence_breaths, // Detect the silence, build the rig
                play_match::animate_silence_breaths, // Hide on a sheep, emit
                play_match::age_silence_breath_particles, // Fly, spin, retire
                play_match::cleanup_silence_breaths, // End the breath with the silence
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Aftermath's fire hit (rendering/effects/aftermath.rs): kit 728's
        // small burst at the victim's chest. Spawn (consumes Aftermath's
        // landing markers and starts the wound flinch) -> emit -> fly; held
        // in front of the rendered body by `place_aftermath_hits`, a
        // `BodyPlacement` system (below). `.before(tick_hit_flinch)`, so the
        // dip renders on the landing frame, as a melee auto's does. Its slow
        // is the slow ring's (`SlowTint::Fire`). Graphical only.
        .add_systems(
            Update,
            (
                play_match::spawn_aftermath_hits,
                play_match::animate_aftermath_hits,
                play_match::age_aftermath_hit_particles,
            )
                .chain()
                .before(play_match::tick_hit_flinch)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Holy Nova and Reflective Shield (AS-355; rendering/effects/
        // holy_starburst.rs, holy_nova.rs). The holy starburst, at two
        // scales: Holy Nova's hit on each enemy and a Reflective Shield's
        // reflect on its attacker, off the sim's `StarburstLanding`; a
        // reflect's carries the wound flinch, so `.before(tick_hit_flinch)`
        // renders the dip on the landing frame. The TBC star fall on each
        // ally a Holy Nova heals, off `StarFallLanding`. The dome is built by
        // `consume_instant_ability_signals` off the Priest's caster-centred
        // marker, and aged here. Each chain builds a rig before it ages it,
        // and the ager is the one owner of a rig's end. Posed in PostUpdate
        // (`place_holy_starbursts`, `place_holy_nova_domes`,
        // `place_holy_star_falls`). Graphical only.
        .add_systems(
            Update,
            (
                (
                    play_match::spawn_holy_starbursts,
                    play_match::animate_holy_starbursts,
                )
                    .chain()
                    .before(play_match::tick_hit_flinch),
                (
                    play_match::spawn_holy_star_falls,
                    play_match::animate_holy_star_falls,
                )
                    .chain(),
                play_match::animate_holy_nova_domes,
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // DoT drip indicators: green poison / red bleed drops on afflicted
        // targets (graphical only — never registered in headless systems.rs).
        .add_systems(
            Update,
            (
                play_match::spawn_drip_emitters_for_afflicted, // Detect mapped DoTs, spawn emitters
                play_match::update_drip_emitters, // Tick emitters, spawn drips, cleanup
                play_match::spawn_drip_visuals,   // Build mesh for new drips
                play_match::update_drips,         // Fall, shrink, despawn
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Windfury Totem proc effect: a spinning wind funnel around the melee
        // ally that just landed a bonus swing (graphical only — the marker is
        // spawned in core like FCT; the mesh is built only here).
        .add_systems(
            Update,
            (
                play_match::spawn_windfury_tornado_visuals, // Build funnel mesh for new procs
                play_match::update_windfury_tornados,       // Spin fast, follow ally, fade
                play_match::cleanup_expired_windfury_tornados, // Despawn when expired
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Drain Life beam visual effects (separate group to avoid tuple size limits)
        .add_systems(
            Update,
            (
                play_match::spawn_drain_life_beams, // Spawn beam when Drain Life starts
                play_match::update_drain_life_beams, // Update beam position/rotation
                play_match::spawn_drain_particles,  // Spawn particles along beam
                play_match::update_drain_particles, // Move particles toward caster
                play_match::cleanup_drain_life_beams, // Remove beam when channel ends
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Mind Flay's channel (visual 277, Drain Mana's): the mana-funnel
        // stars at the Priest's hand and the victim's chest, and the mana beam
        // between them — graphical only. The victim star's particles are
        // client particles: emitted before `animate_client_particles` ages
        // them, turned after.
        .add_systems(
            Update,
            (
                play_match::sync_mind_flay_channels,
                play_match::animate_mind_flay_channels,
            )
                .chain()
                .before(play_match::animate_client_particles)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        .add_systems(
            Update,
            play_match::billboard_mind_flay_particles
                .after(play_match::animate_client_particles)
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Trap visual effects (ground circles + trigger bursts)
        .add_systems(
            Update,
            (
                play_match::spawn_trap_visuals,       // Ground circle on new traps
                play_match::update_trap_visuals,      // Arming pulse → armed shimmer
                play_match::spawn_trap_burst_visuals, // Burst sphere on trigger
                play_match::update_and_cleanup_trap_bursts, // Expand + fade + despawn
                play_match::spawn_trap_launch_visuals, // Glowing sphere on launched traps
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Ice block + slow zone visual effects
        .add_systems(
            Update,
            (
                play_match::spawn_ice_block_visuals, // Cuboid around frozen targets
                play_match::update_ice_blocks,       // Follow target position
                play_match::cleanup_ice_blocks,      // Despawn when aura breaks
                play_match::spawn_slow_zone_visuals, // Cyan disc on slow zones
                play_match::update_slow_zone_visuals, // Pulse + fade out
                play_match::spawn_flare_visuals,     // Detached rig: pool, rim, burning flare
                play_match::update_flare_visuals, // Pulse + twinkle + sparks; goes with its Flare
                // Totems: carved post + orbiting ribbons + top flame; a
                // detached rig that plays its death once the totem is gone
                play_match::spawn_totem_visuals,
                play_match::update_totem_visuals,
                play_match::cleanup_totem_visuals,
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Moonfire landing: moon orb, beam, base glow and wisps on the victim.
        // Graphical-only — the marker is spawned byte-neutrally by
        // `process_casting`, so headless never draws it.
        .add_systems(
            Update,
            (
                play_match::spawn_moonfire_landings,
                play_match::update_moonfire_landings,
                play_match::cleanup_moonfire_landings,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Disengage trail + charge trail visual effects
        .add_systems(
            Update,
            (
                play_match::spawn_disengage_trail, // Path-laid wind slivers + spark motes (Hunter)
                play_match::update_and_cleanup_disengage_trails, // Fade + despawn
                play_match::spawn_charge_trail,    // Path-laid streak + dust (Warrior + Boar)
                play_match::update_and_cleanup_charge_trails, // Fade + despawn
            )
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Walking animation: vertical bob on moving combatants/pets, and
        // the hop that replaces it while a unit is polymorphed. Must run
        // after movement has settled so the post-movement XZ is read.
        //
        // `.chain()`ed with the hit-flinch clock either side. The three gaits
        // are mutually exclusive by query filter and all take the same
        // `&mut Transform` body query, so Bevy already serialised them —
        // chaining costs no parallelism and buys two real orderings:
        //
        // * `tick_hit_flinch` runs FIRST, so a gait renders the dip on the
        //   frame it was advanced rather than one behind;
        // * `cleanup_hit_flinch` runs LAST, so a flinch is never removed
        //   between the tick and the gait that would have drawn it.
        //
        // The flinch has NO writer of its own: `apply_gait_offset` composes
        // it, because the gaits set the body's local Y absolutely every frame
        // and a separate writer would be erased by whichever ran later — on
        // a MOVING victim, which is the common case in a real match.
        .add_systems(
            Update,
            (
                play_match::tick_hit_flinch,
                play_match::update_walk_animation,
                play_match::update_sheep_hop,
                play_match::update_fear_run,
                play_match::update_travel_bound,
                play_match::cleanup_hit_flinch,
            )
                .chain()
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_combat_scene),
        )
        // Slow treatment: the bind ring at a slowed victim's feet and the
        // scuff along its path, only while it moves. After the gaits, which
        // keep the idle clock `gait_is_moving` reads.
        .add_systems(
            Update,
            (
                play_match::update_slow_treatment,
                play_match::update_slow_rings,
                play_match::update_slow_scuffs,
            )
                .chain()
                .after(play_match::cleanup_hit_flinch)
                .run_if(in_combat_scene),
        )
        // Kill-target call watcher (banter, graphical-only). An explicit
        // per-team diff of `MatchConfig`, NOT Bevy change detection —
        // `ResMut` deref marks the whole resource changed whether or not a
        // field moved, and `is_changed()` fires on the first run after
        // insert (KTD4). Ordinary `Update`: it reads the config and the
        // countdown's gate flag, touches no sim state, and only needs to
        // run before the beat scheduler that consumes its queue.
        .add_systems(
            Update,
            play_match::watch_kill_target_calls.run_if(in_state(GameState::PlayMatch)),
        )
        // Banter beat scheduler (graphical-only). Drains the watcher's
        // queue, resolves an exchange per change, and spawns each beat's
        // speech bubble as it falls due. Ordered `.after` the watcher so a
        // call change is picked up on the frame it is detected — both
        // systems take `ResMut<CallWatcher>`, so Bevy would otherwise
        // serialise them in an arbitrary order and the opening exchange
        // would sometimes start a frame late. It writes nothing but
        // `SpeechBubble` entities, which no sim system reads.
        .add_systems(
            Update,
            play_match::play_banter_beats
                .after(play_match::watch_kill_target_calls)
                .run_if(in_state(GameState::PlayMatch)),
        )
        // Render interpolation (`play_match::rendering::interpolation`): every
        // unit and missile is DRAWN between its last two sim ticks, position
        // and facing. The ends of the segment are recorded around each tick —
        // `FixedFirst` before the tick moves anyone, `FixedLast` after — the
        // interpolated pose goes into `Transform` once the fixed loop is done,
        // and the sim's own translation and rotation go back before the next
        // fixed loop starts, so nothing in `FixedUpdate` ever sees a drawn
        // pose. Writes only a component the sim never reads.
        .add_systems(
            FixedFirst,
            play_match::begin_render_interpolation_tick.run_if(in_state(GameState::PlayMatch)),
        )
        .add_systems(
            FixedLast,
            play_match::end_render_interpolation_tick.run_if(in_state(GameState::PlayMatch)),
        )
        .add_systems(
            RunFixedMainLoop,
            (
                play_match::restore_sim_pose.in_set(RunFixedMainLoopSystem::BeforeFixedMainLoop),
                play_match::apply_render_interpolation
                    .in_set(RunFixedMainLoopSystem::AfterFixedMainLoop),
            )
                .run_if(in_state(GameState::PlayMatch)),
        )
        // UI rendering systems.
        //
        // In `PostUpdate`, after transform propagation and before egui ends
        // its pass: the health bars, speech bubbles and floating combat text
        // are projected from this frame's FINAL `GlobalTransform`s — the unit
        // as drawn and the camera as it renders. From `Update` the camera's
        // `GlobalTransform` is last frame's. The whole chain moves together so
        // the egui paint order between these screens is unchanged.
        //
        // Drawing this late needs one edge bevy_egui does not declare: its
        // texture upload must precede the asset-event flush. When a draw puts
        // new glyphs in the font atlas, `update_egui_textures_system` stores
        // the atlas as a NEW `Image` asset, and the render world only
        // prepares an image once its `AssetEvent::Added` has been flushed
        // (`AssetEvents`, also in `PostUpdate`, unordered against egui). With
        // the UI waiting on transform propagation, the flush ran first on
        // every such frame, so the frame rendered with no font texture and
        // every piece of egui text and every filled shape vanished for a
        // frame while image-textured icons stayed.
        .configure_sets(
            PostUpdate,
            EguiPostUpdateSet::PostProcessOutput.before(AssetEvents),
        )
        .add_systems(
            PostUpdate,
            // Chained: egui systems are serialized on EguiContexts anyway,
            // and render_team_frames must run AFTER render_combat_panel —
            // it anchors to available_rect(), which only reflects panels
            // already shown this frame.
            (
                play_match::load_spell_icons,
                play_match::load_emoji_icons,
                // Class icons are painted by the team frames, the
                // countdown roster and the speech bubbles, and until now
                // NOTHING filled them on the way into a match:
                // `load_class_icons` ran only under ConfigureMatch, which
                // `--replay` skips entirely (it boots straight into
                // PlayMatch). A replay therefore ran the whole match with
                // class-less frames. Self-guards on an internal `loaded`
                // flag — and `ClassIcons` is owned for the app lifetime, so
                // that flag never goes back to false — making this free on
                // the normal path.
                configure_match_ui::load_class_icons,
                play_match::render_time_controls,
                play_match::render_camera_controls,
                play_match::render_combat_panel,
                play_match::render_countdown,
                play_match::render_victory_celebration,
                play_match::render_health_bars,
                play_match::render_team_frames,
                play_match::render_speech_bubbles,
            )
                .chain()
                .after(TransformSystem::TransformPropagate)
                .before(EguiPostUpdateSet::EndPass)
                .run_if(in_state(GameState::PlayMatch)),
        )
        // Floating combat text renders in the sandbox too (not just matches):
        // it is world-space damage/heal feedback, not HUD chrome, and for
        // FCT-only abilities (Holy Shock, the melee strikes) it is the only
        // visible confirmation that the hit landed. R13 excludes the HUD /
        // team frames / combat log / speech bubbles from the sandbox — not
        // this. `update_floating_combat_text` already runs under
        // `in_combat_scene`; this widens the egui draw to match.
        // Same `PostUpdate` slot as the HUD above, for the same camera.
        .add_systems(
            PostUpdate,
            play_match::render_floating_combat_text
                .after(TransformSystem::TransformPropagate)
                .before(EguiPostUpdateSet::EndPass)
                .run_if(in_combat_scene),
        )
        // Selection ring follow & cleanup — runs after combat resolution
        // so the ring tracks post-movement positions on the same frame
        // (as every follower of a unit does).
        .add_systems(
            Update,
            play_match::follow_selection_ring
                .after(CombatSystemPhase::CombatResolution)
                .run_if(in_state(GameState::PlayMatch)),
        )
        .add_systems(
            OnExit(GameState::PlayMatch),
            play_match::reset_selection_on_exit,
        )
        // Back to the "never observed" sentinel so the next match reports
        // its own opening call change, and so an unconsumed change cannot
        // leak into the next match's queue.
        .add_systems(
            OnExit(GameState::PlayMatch),
            play_match::reset_call_watcher_on_exit,
        )
        // Drop every queued beat, the scheduler clock, and the occurrence
        // counters, so nothing carries into the next match.
        .add_systems(
            OnExit(GameState::PlayMatch),
            play_match::reset_banter_scheduler_on_exit,
        )
        .add_systems(OnExit(GameState::PlayMatch), play_match::cleanup_play_match)
        // Results systems (defined in results_ui module).
        //
        // The icon loaders run here too. The Results screen reads its class
        // and ability icons through `EncyclopediaData`, and nothing else
        // fills those resources on the way in: the ability loader otherwise
        // runs only under ViewCombatant and Encyclopedia, so a reader who
        // went straight from a match to the results got an empty
        // placeholder tile on every ability bar until they happened to open
        // one of those screens. Both loaders self-guard on an internal
        // `loaded` flag, so registering them here as well as in their own
        // states is idempotent — the same trick the Encyclopedia and the
        // Animation Sandbox use.
        //
        // The ITEM loader is deliberately NOT here: the Results screen
        // resolves only `Topic::Class` and `Topic::Ability`, so it never
        // paints an item icon. Add it if that ever changes.
        .add_systems(
            Update,
            (
                view_combatant_ui::load_ability_icons,
                configure_match_ui::load_class_icons,
                results_ui::results_ui,
            )
                .chain()
                .run_if(in_state(GameState::Results)),
        );
    }
}

// ============================================================================
// Configure Match UI
// ============================================================================
// All Configure Match logic has been moved to src/states/configure_match_ui.rs
// See that module for team setup, character selection, and map controls.

// ============================================================================
// Play Match - 3D Combat Arena
// ============================================================================
// All Play Match logic has been moved to src/states/play_match.rs
// See that module for combat systems, combatant components, and match flow.

// ============================================================================
// Results Scene UI
// ============================================================================
// All Results screen logic has been moved to src/states/results_ui.rs
// See that module for match results display and statistics tables.
