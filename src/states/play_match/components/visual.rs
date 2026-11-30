use super::super::abilities::{AbilityType, SpellSchool};
use super::super::combat_core::{ExtraSwingSource, CHEAT_DEATH_NAME};
use super::super::demonology::TOUCH_OF_SHADOW_NAME;
use super::super::match_config::CharacterClass;
use super::auras::AuraType;
use super::combatant::AutoAttackKind;
use bevy::ecs::component::HookContext;
use bevy::ecs::world::DeferredWorld;
use bevy::prelude::*;
use bevy_egui::egui;

// ============================================================================
// Visual Effect Components
// ============================================================================

/// Floating combat text component for damage/healing numbers.
/// These appear above combatants and float upward before fading out.
#[derive(Component)]
pub struct FloatingCombatText {
    /// World position where the text is anchored
    pub world_position: Vec3,
    /// The text to display (damage/healing amount)
    pub text: String,
    /// Color of the text: always a `ui::theme::fct` token, the one table of
    /// floating-combat-text hues.
    pub color: egui::Color32,
    /// Time remaining before text disappears (in seconds)
    pub lifetime: f32,
    /// Vertical offset accumulated over time (makes text float upward)
    pub vertical_offset: f32,
    /// Whether this was a critical strike (renders larger with "!" suffix)
    pub is_crit: bool,
}

/// A floating text's offset ON SCREEN, in points, from where its
/// `world_position` projects: a line stacked over another text at the same
/// anchor ("Saved" over the save's heal number). Screen-space, so the stack
/// holds at every zoom and yaw, where a world offset shrinks with distance
/// and turns with the camera. Read by `render_floating_combat_text` through
/// [`fct_screen_position`].
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct FctScreenOffset(pub egui::Vec2);

/// Where a floating text is drawn: its projected anchor, moved by its
/// [`FctScreenOffset`] when it has one.
pub fn fct_screen_position(projected: egui::Pos2, offset: Option<&FctScreenOffset>) -> egui::Pos2 {
    projected + offset.map_or(egui::Vec2::ZERO, |o| o.0)
}

/// The segment an entity the sim moves is drawn along between ticks
/// (`rendering::interpolation`). Graphical-only; the sim never reads it.
#[derive(Component, Clone, Copy, Debug)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct RenderInterpolation {
    /// Translation at the start of the latest sim tick.
    pub previous: Vec3,
    /// Translation the latest sim tick left — the sim's own value.
    pub current: Vec3,
    /// Facing at the start of the latest sim tick.
    pub previous_rotation: Quat,
    /// Facing the latest sim tick left — the sim's own value.
    pub current_rotation: Quat,
    /// What this frame drew (translation, rotation), while the interpolated
    /// values are in `Transform`.
    pub drawn: Option<(Vec3, Quat)>,
}

/// Where on the victim a shared impact plays.
///
/// The Classic client attaches the Hunter shots' impact to chest attachment 34 and
/// Mind Blast's to head attachment 20; the two heights are what separate a
/// body hit from a mind hit at a glance. See `rendering/effects/school_impact.rs`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImpactAnchor {
    Chest,
    Head,
}

/// A landed ability playing the shared, school-coloured impact on its victim.
///
/// The third generic hook — the receiver-side counterpart of the casting orb
/// and `InstantAbilityFired`. Spawned by combat code at the site where the
/// ability RESOLVES (`process_projectile_hits` for projectiles, the
/// instant-effect landing in `process_casting` for Mind Blast), so it exists in
/// both modes like `BoltImpact`; rendered only in graphical mode. The interrupt
/// landings and Heroic Strike's are spawned graphical-side instead, off the
/// markers the sim tags (`InterruptedBy`, `HeroicStrikeSwing`). Purely
/// cosmetic: it reads combat state, writes none, and draws no `game_rng`.
#[derive(Component)]
pub struct SchoolImpact {
    /// The victim. The burst TRACKS it, so a target that keeps running carries
    /// its hit.
    pub target: Entity,
    /// What landed. The style is chosen by school, but an ability may
    /// override its school's row (Mana Burn is Shadow without being Mind
    /// Blast) — see `landing_style`.
    pub ability: AbilityType,
    pub school: SpellSchool,
    pub anchor: ImpactAnchor,
    /// Unit vector from the victim back toward where the hit came from.
    /// Debris splashes back along it.
    pub from: Vec3,
    /// Damage dealt (health plus absorbed) as a fraction of the victim's max
    /// health; `0.0` for an aura-only landing. Scales the burst, so a hard hit
    /// reads as a hard hit for every ability at once.
    pub magnitude: f32,
    /// Cosmetic only — never read by sim code.
    pub is_crit: bool,
    pub age: f32,
}

impl SchoolImpact {
    /// Which abilities land through the shared impact, and where — the single
    /// list the two spawn sites and the projectile audit derive from.
    ///
    /// `None` for anything with a bespoke landing (the two bolts' `BoltImpact`,
    /// Death Coil's `DeathCoilBurst`, Lightning Bolt's own burst), for Web —
    /// whose source has no impact kit at all, only the root STATE that
    /// `hard_cc.rs` already draws — and for everything that is not a landing.
    /// Every projectile in `abilities.ron` must reach SOME impact;
    /// `tests/school_impact_visual_probes.rs` checks that against the config.
    pub fn anchor_for(ability: AbilityType) -> Option<ImpactAnchor> {
        match ability {
            AbilityType::AimedShot
            | AbilityType::ArcaneShot
            | AbilityType::ConcussiveShot
            | AbilityType::SerpentSting
            // `holysmite_low_chest.m2` on attachment 34, per the client data.
            | AbilityType::HolyShock
            // `manaburn_chest.m2` on attachment 34 — its own model, so it
            // overrides the Shadow row (see `landing_style`).
            | AbilityType::ManaBurn
            // `ice_impactdd_med_chest.m2` on attachment 34 — its impact kit
            // (214) resolves to the SAME model as Frostbolt's landing, so the
            // stock Frost row is the faithful rendition and there is no
            // `landing_style` override. See
            // docs/design/2026-09-06-frost-shock-client-data.md.
            | AbilityType::FrostShock => Some(ImpactAnchor::Chest),
            AbilityType::MindBlast => Some(ImpactAnchor::Head),
            // Mind Blast's visual 3057 in the client, so Mind Blast's head
            // landing (kit 2709) — see `client_landing_style`.
            AbilityType::Shadowburn => Some(ImpactAnchor::Head),
            _ => None,
        }
    }
}

/// What a flat, per-landing piece of a shared impact is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImpactRole {
    /// The star flash at the point of contact.
    Flash,
    /// The expanding soft-rimmed band, for schools that have one.
    Ring,
    /// A dark blended mass behind the flash — the only piece that DARKENS.
    Blot,
}

#[derive(Component)]
pub struct ImpactSprite {
    pub role: ImpactRole,
    /// Full-size radius in yards; the growth curves scale around it.
    pub radius: f32,
}

/// One piece of a landing's debris, in the rig's own frame.
#[derive(Component)]
pub struct ImpactMote {
    pub kind: crate::states::play_match::rendering::SprayKind,
    pub velocity: Vec3,
    /// Downward acceleration; negative rises.
    pub gravity: f32,
    pub spin: f32,
    pub age: f32,
    pub life: f32,
    pub radius: f32,
}

/// Graphical-only state a `SchoolImpact` rig carries while it plays.
#[derive(Component)]
pub struct ImpactRig {
    pub mote_mesh: Handle<Mesh>,
    /// Material for a smoulder's emitted motes, when the style has one.
    pub smoulder_material: Option<Handle<StandardMaterial>>,
    /// Fractional motes owed since the last one was emitted.
    pub emit_carry: f32,
    /// How many the smoulder has emitted, seeding their scatter.
    pub emitted: u32,
    /// Fractional particles owed per client emitter (`ImpactStyle::emitters`),
    /// one slot per emitter.
    pub emitter_carry: Vec<f32>,
    /// One colour-ramp palette per client emitter, in emitter order.
    pub palettes: Vec<std::sync::Arc<[Handle<StandardMaterial>]>>,
}

/// Signature Lightning Bolt strike: an instant forked "flash-crack" arc drawn
/// from caster to target at the moment the cast lands.
///
/// Spawned deterministically in the shared casting-completion path (no `game_rng`
/// draw), so it is byte-neutral in headless. The
/// graphical-only systems in `rendering/effects/lightning_bolt.rs` consume it,
/// generate the jagged geometry with a visual-only RNG, and animate the flash
/// plus impact burst. `start`/`end` are snapshots taken at cast completion (the
/// strike is instant, so the endpoint is fixed).
#[derive(Component)]
pub struct LightningBoltStrike {
    /// Caster position (bolt start) at cast completion.
    pub start: Vec3,
    /// Target position (bolt end) at cast completion.
    pub end: Vec3,
}

/// Moonfire's landing — a moon orb overhead and a thin beam dropping onto the
/// victim (`moonfire_impact_base.m2`, kit 3293, @Base).
///
/// Spawned deterministically at the Moonfire landing in `process_casting` (no
/// `game_rng` draw), so it is byte-neutral in headless like
/// [`LightningBoltStrike`]. The graphical-only systems in
/// `rendering/effects/moonfire.rs` dress and animate it. Moonfire does NOT
/// route through [`SchoolImpact`]: this is its whole landing, and its DoT has
/// no sustained visual (the client has none; the aura icon carries it).
#[derive(Component)]
pub struct MoonfireLanding {
    /// The victim. The landing tracks it while it plays.
    pub target: Entity,
    /// Victim position at the landing — where the landing stays if the victim
    /// is gone.
    pub origin: Vec3,
}

/// Conflagrate's landing — `fire_impactdd_high_chest.m2` (kit 4551) detonating
/// at the victim's chest, and the victim's wound flinch.
///
/// Spawned deterministically at the hit in `process_casting` (no `game_rng`
/// draw), so it is byte-neutral in headless like [`MoonfireLanding`]. The
/// graphical-only systems in `rendering/effects/conflagrate.rs` consume it.
/// The Immolate the hit consumes needs nothing here: its burn ends with the
/// aura (`cleanup_immolate_burns`).
#[derive(Component)]
pub struct ConflagrateLanding {
    /// The victim. The burst's rings track it while they play.
    pub target: Entity,
    /// Cosmetic only — deepens the flinch, never read by sim code.
    pub is_crit: bool,
}

impl ConflagrateLanding {
    /// Which abilities land this burst — the one list the spawn site and the
    /// lands-silently audit read.
    pub fn is_spawned_for(ability: AbilityType) -> bool {
        ability == AbilityType::Conflagrate
    }
}

/// Which of the two holy starbursts a landing plays — one effect at two
/// scales (AS-355; `docs/design/2026-10-17-priest-talent-client-data.md` §4,
/// §12), drawn by `rendering/effects/holy_starburst.rs`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum StarburstScale {
    /// `holy_impactdd_high_chest.m2` (kit 3153, Holy Wrath's impact): Holy
    /// Nova's hit on each enemy, a 3.3 yd flash and spark showers.
    High,
    /// `holy_impactdd_low_chest.m2` (kit 121): Reflective Shield's reflect on
    /// the attacker, a 2.5 yd flash, showers and gold streaks, with the
    /// attacker's CombatWound flinch.
    Low,
}

/// A holy starburst landing at a unit's chest: Holy Nova's hit on an enemy,
/// or a Reflective Shield's reflect on its attacker.
///
/// Spawned deterministically at the landing (`instant_landings.rs`'s area
/// hits, `process_damage_follow_ups`' reflects) in both modes, with no
/// `game_rng` draw, so it is byte-neutral in headless; the graphical-only
/// systems in `rendering/effects/holy_starburst.rs` consume it
/// (`cosmetic-marker-cross-mode-spawn-parity.md`).
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct StarburstLanding {
    /// The unit struck: the enemy hit, or the attacker a reflect reaches.
    pub target: Entity,
    pub scale: StarburstScale,
}

impl StarburstLanding {
    /// The starburst an area hit of `ability` lands with, if any: the one
    /// list the area-damage landing and the lands-silently audit read.
    pub fn scale_for_area_hit(ability: AbilityType) -> Option<StarburstScale> {
        (ability == AbilityType::HolyNova).then_some(StarburstScale::High)
    }

    /// The starburst a reflect of `kind` lands with on its attacker, if any.
    /// Exhaustive, so a new kind of reflect must answer it. Retribution
    /// Aura's retaliation is silent by ruling (its client draws only combat
    /// text, AS-337).
    pub fn scale_for_reflect(
        kind: super::super::combat_core::ReflectKind,
    ) -> Option<StarburstScale> {
        use super::super::combat_core::ReflectKind;
        match kind {
            ReflectKind::Shield => Some(StarburstScale::Low),
            ReflectKind::Retaliation => None,
        }
    }
}

/// Holy Nova's heal landing on a healed ally: TBC's `holylight_impact_head.m2`
/// (kit 431, Prayer of Healing's), gold stars falling from the head over a
/// gold glow at the feet (AS-355). Spawned at the area heal's landing in both
/// modes, byte-neutral, and consumed by `rendering/effects/holy_nova.rs`.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct StarFallLanding {
    /// The ally healed.
    pub target: Entity,
}

impl StarFallLanding {
    /// Whether an area heal of `ability` lands with the star fall: the one
    /// list the area-heal landing and the lands-silently audit read.
    pub fn is_spawned_for_area_heal(ability: AbilityType) -> bool {
        ability == AbilityType::HolyNova
    }
}

/// Component for tracking death fall animation.
/// When a combatant dies, this component is added to animate them falling over.
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct DeathAnimation {
    /// Animation progress (0.0 = start, 1.0 = complete)
    pub progress: f32,
    /// Fall direction (normalized, in XZ plane)
    pub fall_direction: Vec3,
}

impl DeathAnimation {
    /// Duration of the death fall animation in seconds
    pub const DURATION: f32 = 0.6;

    pub fn new(fall_direction: Vec3) -> Self {
        Self {
            progress: 0.0,
            fall_direction: fall_direction.normalize(),
        }
    }

    pub fn is_complete(&self) -> bool {
        self.progress >= 1.0
    }
}

/// Lifecycle phase of a [`ShieldVisual`]: the three sequences the client's
/// three shield models share, `holydivineshield_state_base.m2` (Power Word:
/// Shield), `divineshield_low_base.m2` (Divine Shield) and
/// `iceshield_state.m2` (Ice Barrier) (`rendering/effects/shield.rs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShieldPhase {
    /// Sequence 0, 700 ms: the 200 ms delay, then the tall full-strength pop.
    Birth,
    /// Sequence 158, 633 ms, repeating: the faint shimmer and wobble.
    Loop,
    /// Sequence 159, 1100 ms: the swell-and-fade the shield leaves on, whether
    /// it broke or ran out (the client plays one ending for both).
    Death,
}

/// Which client shield a [`ShieldVisual`] draws. The three models share their
/// skeleton, cards and timing. Divine Shield adds a blue fill, recolours
/// streak A cyan and throws off sparkles
/// (`docs/design/2026-10-16-divine-shield-client-data.md`); Ice Barrier dresses
/// the cards frost blue at its own weights and adds icicles, a glint and a
/// falling frost mist (`docs/design/2026-10-17-ice-barrier-client-data.md`).
/// Aegis is PW:S's model with a silver outline
/// (`docs/design/2026-10-29-trinket-effects-client-data.md` §1). Sacred
/// Shield's absorb is a sibling model on PW:S's textures: one tall card, no
/// bone scale until its death swell, gold flares through the loop and gold
/// sparks as it dies (`docs/design/2026-10-18-paladin-talent-client-data.md`
/// §5).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ShieldKind {
    /// `holydivineshield_state_base.m2` (fdid 166342): hollow, all gold.
    PowerWordShield,
    /// `divineshield_low_base.m2` (fdid 165961): filled blue-white, sparkling.
    DivineShield,
    /// `iceshield_state.m2` (fdid 166392): bright frost blue, icicles, mist.
    IceBarrier,
    /// Aegis of the Last Stand's triggered absorb: PW:S's model (the client's
    /// own item absorbs wear its state kit 847), with a SILVER outline in
    /// place of PW:S's gold so the two can be told apart (AS-338 ruling).
    Aegis,
    /// Sacred Shield's absorb (Wrath 58597, `blessed_mending_proc_impact.m2`,
    /// kit 11040): `genericglow2b` and `shockwave10d` on one 3.2 x 4.1 yd
    /// card, flickering bright, held for as long as the absorb lasts.
    SacredShield,
}

impl ShieldKind {
    pub const ALL: [ShieldKind; 5] = [
        ShieldKind::PowerWordShield,
        ShieldKind::DivineShield,
        ShieldKind::IceBarrier,
        ShieldKind::Aegis,
        ShieldKind::SacredShield,
    ];

    /// The cards this shield wears, in draw order.
    pub fn layers(self) -> &'static [ShieldLayer] {
        match self {
            ShieldKind::PowerWordShield | ShieldKind::Aegis => &[
                ShieldLayer::Outline,
                ShieldLayer::Rim,
                ShieldLayer::StreakA,
                ShieldLayer::StreakB,
            ],
            ShieldKind::DivineShield => &[
                ShieldLayer::Outline,
                ShieldLayer::Tint,
                ShieldLayer::FillOuter,
                ShieldLayer::FillInner,
                ShieldLayer::Rim,
                ShieldLayer::StreakA,
                ShieldLayer::StreakB,
            ],
            ShieldKind::IceBarrier => &[
                ShieldLayer::Outline,
                ShieldLayer::Rim,
                ShieldLayer::StreakA,
                ShieldLayer::StreakB,
                ShieldLayer::Icicles,
                ShieldLayer::Glint,
            ],
            ShieldKind::SacredShield => &[
                ShieldLayer::Outline,
                ShieldLayer::Rim,
                ShieldLayer::StreakA,
                ShieldLayer::Flare(0),
                ShieldLayer::Flare(1),
                ShieldLayer::Flare(2),
                ShieldLayer::Flare(3),
                ShieldLayer::Flare(4),
                ShieldLayer::Flare(5),
                ShieldLayer::Flare(6),
                ShieldLayer::Flare(7),
                ShieldLayer::Spark(0),
                ShieldLayer::Spark(1),
                ShieldLayer::Spark(2),
                ShieldLayer::Spark(3),
                ShieldLayer::Spark(4),
                ShieldLayer::Spark(5),
            ],
        }
    }
}

/// One client shield on one bearer: the rig whose [`ShieldCard`] children
/// draw it. A bearer may wear one of each [`ShieldKind`] at once (a Priest's
/// shield on a bubbled Paladin). Graphical-only; spawned and advanced by
/// `update_shield_visuals`, placed by `place_shield_cards`.
#[derive(Component, Clone, Copy, Debug)]
pub struct ShieldVisual {
    /// The shielded combatant.
    pub bearer: Entity,
    pub kind: ShieldKind,
    pub phase: ShieldPhase,
    /// Seconds into `phase`.
    pub t: f32,
    /// Card scale (width, height) at the moment the shield went down: the
    /// death swell starts from where the wobble was, not from a fixed pose.
    pub from_scale: Vec2,
    /// Rim weight at the moment the shield went down, which the death fades.
    pub from_rim: f32,
    /// Fill weight at the moment the shield went down (Divine Shield only;
    /// the fill rides the rim's track, so it fades with it).
    pub from_fill: f32,
    /// The outline's and tint's envelope at the moment the shield went down,
    /// which the death fades as it fades the rim.
    pub from_env: f32,
}

/// The cards of the client shield models. Ordered as declared.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum ShieldLayer {
    /// `genericglow2b1`: the gold outline with a hard inner edge.
    Rim,
    /// About 17 radial streaks, `shockwave10d` (yellow on PW:S, cyan on
    /// Divine Shield); on Ice Barrier the bright `shockwave10b` ring.
    StreakA,
    /// About 15 streaks flickering against A, `shockwave10b`; on Ice Barrier
    /// the `shockwave10d` ring.
    StreakB,
    /// Divine Shield only, bone 3: `genericglow64`, a filled blue disc on the
    /// rim-sized card.
    FillOuter,
    /// Divine Shield only, bone 2: the same blue disc on the streak-sized card.
    FillInner,
    /// Ice Barrier only, bone 3: `ice3b_b` on submeshes 3-5, the icicle
    /// clusters at the shoulders and knees, a flat mesh on the card.
    Icicles,
    /// Ice Barrier only: the icicles' sphere-mapped second pass.
    Glint,
    /// Every shield, ours (AS-401): the rim's shape as an alpha-BLENDED line in
    /// one of the shield's client colours, sharp on the inside and glowing
    /// outward. Additive light cannot be seen on the bright sand; a blended
    /// line can darken it. Drawn behind every additive card.
    Outline,
    /// Divine Shield only, ours (AS-401): the blue fill as an alpha-blended
    /// wash, so the bubble reads filled on the sand. Drawn over the outline
    /// and behind every additive card.
    Tint,
    /// Sacred Shield only: one of the eight `t_vfx_flare07` stars that rise
    /// over the card through its loop, white -> yellow -> white. A sprite,
    /// facing the camera, not a card.
    Flare(u8),
    /// Sacred Shield only: one of the six `flare1_tc` gold sparks thrown out
    /// in a ring as the card dies. A sprite, facing the camera.
    Spark(u8),
}

impl ShieldLayer {
    /// The client's three cards every shield wears.
    pub const ALL: [ShieldLayer; 3] =
        [ShieldLayer::Rim, ShieldLayer::StreakA, ShieldLayer::StreakB];
    /// The two fill cards only Divine Shield wears.
    pub const FILL: [ShieldLayer; 2] = [ShieldLayer::FillOuter, ShieldLayer::FillInner];
}

/// One card of a [`ShieldVisual`] (its child).
#[derive(Component, Clone, Copy, Debug)]
pub struct ShieldCard {
    pub layer: ShieldLayer,
}

/// The particle emitters on a Divine Shield rig: the star sparkles and the
/// halo fall. Fractional particles carry from frame to frame.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct DivineShieldEmitters {
    pub sparkle_carry: f32,
    pub halo_carry: f32,
    /// Particles emitted so far: the jitter seed of the next one.
    pub emitted: u32,
}

/// The frost-mist emitter on an Ice Barrier rig. Fractional puffs carry from
/// frame to frame.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct IceBarrierEmitters {
    pub mist_carry: f32,
    /// Puffs emitted so far: the jitter seed of the next one.
    pub emitted: u32,
}

/// On Ice Barrier's glint card: the camera yaw its view-dependent sheen was
/// last written for, so its mesh is rewritten only when the view turns.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct GlintSheen {
    pub yaw: f32,
}

/// Component that stores the original mesh handle for a combatant.
/// Used to restore the mesh when polymorph ends.
#[derive(Component)]
pub struct OriginalMesh(pub Handle<Mesh>);

/// Marker component indicating the combatant is currently polymorphed.
/// Used to track mesh swapping state.
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct PolymorphedVisual;

/// The body material a polymorph's wool coat displaced, stored on the
/// [`VisualBody`] child beside [`OriginalMesh`] for the same reason that
/// component exists: nothing else records it, and `update_stealth_visuals`
/// edits the material asset in place, so the handle has to survive the swap.
/// Mirrors `OriginalWeaponMaterial`'s insert-at-swap / remove-at-restore
/// lifecycle.
#[derive(Component)]
pub struct OriginalBodyMaterial(pub Handle<StandardMaterial>);

/// One primitive of a polymorphed combatant's sheep body (head, ear, leg, ...),
/// spawned as a child of the victim's [`VisualBody`] while the aura lasts.
///
/// `owner` is the SIM entity, not the body child: restore despawns only the
/// parts belonging to the unit whose polymorph ended, so two sheep on the field
/// at once cannot strip each other.
#[derive(Component)]
pub struct SheepPart {
    pub owner: Entity,
}

/// Marker component indicating the combatant is currently feared (the terror
/// treatment is applied). Single source of truth for the Fear signature look:
/// the body-tint swap, the breathing shroud, and every exit-path restore key
/// off this marker's presence/absence — never re-derived from `ActiveAuras`.
/// Keyed on `AuraType::Fear`, so Death Coil's horror (a Fear-type aura) inherits
/// the treatment for free. Distinct from [`PolymorphedVisual`]: a unit can be
/// both feared and polymorphed (different DR categories), and the sheep look
/// wins while polymorphed (the fear system carries `Without<PolymorphedVisual>`).
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct FearedVisual;

/// Marker: a Druid's body is drawn as Travel Form, the pill on all fours
/// (`rendering/effects/shapeshift.rs`). Single source of truth for the form's
/// look — the hidden standing capsule, the form rig, the bound gait and the
/// hidden weapons all key off it, never off `ActiveAuras`.
///
/// The form owns its OWN restore slot ([`TravelFormBodyMesh`]) and never
/// touches the shared [`OriginalMesh`] / [`OriginalBodyMaterial`] pair, because
/// Fear lands on a shifted Druid: the form swaps the body's MESH and Fear its
/// MATERIAL, so the two compose in either order instead of excluding each other.
/// Polymorph cannot land on a shifted Druid (Travel Form is immune), and the
/// form defers to a sheep that is already up (`Without<PolymorphedVisual>`),
/// with the mirror guard on the polymorph system.
///
/// SparseSet, because it is inserted on the combatant on the frame clock: a
/// table-stored component would move the combatant between archetypes at
/// display rate and reorder the sim's queries with it.
#[derive(Component)]
#[component(storage = "SparseSet")]
pub struct TravelFormVisual {
    /// The [`TravelFormRig`] drawing the form, a child of the unit's
    /// [`VisualBody`].
    pub rig: Entity,
}

/// The standing capsule mesh Travel Form took off the [`VisualBody`], stored on
/// that body until the form ends. The form's own slot: see [`TravelFormVisual`].
#[derive(Component)]
#[component(storage = "SparseSet")]
pub struct TravelFormBodyMesh(pub Handle<Mesh>);

/// The pivot of a Druid's Travel Form body: a child of its [`VisualBody`] at
/// the lying pill's centre, laid along the unit's heading (+Z). The bound's
/// nose-up/nose-down rock is this entity's rotation; the bob rides the body's
/// own local Y, which the rig inherits.
#[derive(Component)]
pub struct TravelFormRig {
    /// The SIM entity, so the rig is never confused with another Druid's.
    pub owner: Entity,
    /// The current rock, radians, nose up positive.
    pub rock: f32,
    /// The body material the parts were last dressed in. When the body's
    /// material changes (a Fear's husk lands or lifts), the parts follow it.
    pub dressed_in: Option<Handle<StandardMaterial>>,
}

/// One primitive of the Travel Form body (the lying pill, head, an ear, the
/// tail), a child of its [`TravelFormRig`]. `shade` darkens the body's
/// material for this part (1.0 wears the body's material itself).
#[derive(Component)]
pub struct TravelFormPart {
    pub shade: f32,
}

/// The shapeshift puff (`druidmorph_impact_base.m2`, kit 3610), playing at a
/// Druid's feet as it shifts in or out. Emits world-space client particles
/// for [`SHIFT_PUFF_SECS`](crate::states::play_match::SHIFT_PUFF_SECS), then
/// retires; its particles finish their own lives.
#[derive(Component)]
pub struct ShiftPuff {
    /// The Druid the puff follows while it emits.
    pub owner: Entity,
    /// Where it emits from: the Druid's feet, refreshed while the Druid exists.
    pub origin: Vec3,
    /// The Druid's heading, yaw only: the client emitters' forward offsets.
    pub facing: Quat,
    pub age: f32,
    /// Particles owed per emitter, carried between frames.
    pub carry: [f32; 4],
    pub emitted: u32,
}

/// The Shadowform look on a Priest's body (`rendering/effects/shadowform.rs`):
/// its TRUE body material, tinted violet and made translucent IN PLACE, and
/// the values that material had before, which the form's end puts back.
///
/// Stored on the [`VisualBody`] child, never on the combatant, and never in
/// the shared [`OriginalBodyMaterial`] slot: the form edits the material
/// asset itself rather than swapping the handle, so Fear's husk and
/// Polymorph's wool, which swap the handle and later restore it, hand back the
/// tinted material untouched. Its presence is also the marker that the look
/// is on.
#[derive(Component)]
#[component(storage = "SparseSet")]
pub struct ShadowformLook {
    /// The material the form tinted: the body's own, whichever handle the
    /// body wore when the form landed (or the one Fear or Polymorph had
    /// displaced into [`OriginalBodyMaterial`]).
    pub material: Handle<StandardMaterial>,
    /// Its colour before the tint.
    pub base_color: Color,
    /// Its alpha mode before the tint.
    pub alpha_mode: AlphaMode,
}

/// The feet shroud of one Shadowform Priest (`shadow_precast_med_base.m2`,
/// kit 3129): a rig entity of its own at the Priest's feet, parent of every
/// flame, flare and smoke streak it emits, so the shroud moves with a running
/// Priest. Spawned with the [`ShadowformLook`], one per Priest, and despawned
/// on the frame the look lifts by the system that emits onto it.
#[derive(Component)]
pub struct ShadowformShroud {
    /// The Priest (the SIM entity) the shroud follows.
    pub owner: Entity,
    /// Particles owed per layer, carried between frames.
    pub carry: [f32; 3],
    /// Particles emitted over the rig's whole life: the jitter seed.
    pub emitted: u32,
}

/// The breathing shadow aura sphere spawned as a child of a feared combatant's
/// [`VisualBody`]. Mirrors [`SheepPart`]'s owner scoping: `owner` is the SIM
/// entity, so restore despawns exactly this unit's shroud and two
/// simultaneously-feared units never strip each other's.
#[derive(Component)]
pub struct FearShroud {
    pub owner: Entity,
}

/// Interval-timer state for the rising fear-mote emitter, attached to a feared
/// unit and gated by [`FearedVisual`]. Collapses the affliction detector +
/// emitter into one system: while the marker holds, motes spawn every
/// `FEAR_MOTE_INTERVAL`. When the marker is removed the unit simply stops being
/// iterated (no new motes), and any in-flight motes finish their own lifetime —
/// no owner-scoped despawn is needed. Mirrors [`DotDripEmitter`]'s
/// accumulator/count fields.
#[derive(Component, Default)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct FearMoteEmitter {
    /// Seconds accumulated toward the next mote spawn.
    pub spawn_accumulator: f32,
    /// Count of motes spawned — doubles as the visual-only jitter seed.
    pub motes_spawned: u32,
}

/// One rising shadow mote spawned by a [`FearMoteEmitter`]. A transient world
/// particle (NOT owner-scoped, NOT a child): it floats upward and fades over
/// its lifetime, then self-despawns. Mirrors [`DotDrip`] / [`FlameParticle`].
#[derive(Component)]
pub struct FearMote {
    /// Velocity vector (primarily upward with slight horizontal drift).
    pub velocity: Vec3,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the fade calculation.
    pub initial_lifetime: f32,
}

/// A glass-like shard flung from the fear shroud when it shatters on break — a
/// transient, unattached world particle with ballistic motion (gravity) and a
/// tumble, that fades and self-despawns. The dynamic replacement for the break
/// flash: the shroud appears to break apart and fall away.
#[derive(Component)]
pub struct FearShard {
    /// Current velocity (outward + up at spawn; gravity pulls it down each tick).
    pub velocity: Vec3,
    /// Tumble rate about each local axis (radians/sec).
    pub angular_velocity: Vec3,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the fade calculation.
    pub initial_lifetime: f32,
}

/// A brief shadow flash burst spawned at BOTH the Fear apply and the Fear break,
/// mirroring [`TransformPuff`]'s dual-direction role. Kept short-lived (~0.4s):
/// Fear breaks on ANY damage, so an apply and its break can land within a second
/// of each other and must each read as a distinct pop rather than one smear.
/// Grows and fades over its lifetime, then self-despawns.
#[derive(Component)]
pub struct FearFlash {
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the grow/fade curve.
    pub initial_lifetime: f32,
}

/// Immolate's apply-moment flame burst, as a one-frame marker.
///
/// Spawned deterministically at the Immolate landing in `process_casting` (no
/// `game_rng` draw), so the burst's look can never move a match. The
/// graphical-only `spawn_immolate_apply_bursts` (`rendering/effects/flame.rs`)
/// turns it into [`FlameParticle`]s with a visual-only RNG and despawns it.
#[derive(Component)]
pub struct ImmolateApplyBurst {
    /// Victim position at the landing; the burst does not follow the victim.
    pub origin: Vec3,
}

/// A rising flame particle for fire spell effects (e.g., Immolate).
/// Spawned at target location, rises upward while shrinking and fading.
#[derive(Component)]
pub struct FlameParticle {
    /// Velocity vector (primarily upward with slight horizontal drift)
    pub velocity: Vec3,
    /// Time remaining before despawn (seconds)
    pub lifetime: f32,
    /// Initial lifetime for fade/shrink calculation
    pub initial_lifetime: f32,
}

/// Drain Life beam effect connecting caster to target.
/// Created when a Drain Life channel starts, despawned when it ends.
#[derive(Component)]
pub struct DrainLifeBeam {
    /// The caster entity channeling Drain Life
    pub caster: Entity,
    /// The target entity being drained
    pub target: Entity,
    /// Timer for spawning particles along the beam
    pub particle_spawn_timer: f32,
}

/// A particle flowing along the Drain Life beam from target to caster.
#[derive(Component)]
pub struct DrainParticle {
    /// Progress along beam: 0.0 = at target, 1.0 = at caster
    pub progress: f32,
    /// Movement speed (progress units per second)
    pub speed: f32,
    /// Reference to the beam this particle belongs to
    pub beam: Entity,
}

/// Which per-spell heal landing a [`HealImpact`] plays.
///
/// From the Classic Era client data (build 1.15.9.69547 — see
/// `docs/design/2026-09-06-heal-impact-client-data.md`): several abilities
/// share one implementation. Holy Shock's heal is byte-identical to Priest
/// Heal in the client (visual 135, kit 232), Lesser Healing Wave and Healing
/// Wave are the same visual 58, and Flash of Light — impact-less for players
/// in the source — borrows Holy Light's head shower the way the non-player
/// FoL variants (visuals 6622/7379) do, at reduced intensity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum HealImpactKind {
    /// `flashheal_base.m2`: gold ray-fan flash + lens flare, then rising motes.
    FlashHeal,
    /// `heal_low_base.m2`: no flash — a narrow rising stream of gold motes.
    /// Priest Heal's model; Holy Shock's heal lands with it verbatim.
    HealStream,
    /// `holylight_low_head.m2`: head glow + a falling curtain of gold stars
    /// and soft light-puffs. The only head-attached heal in the set.
    HolyLight,
    /// Holy Light's shower at reduced intensity and duration — the sanctioned
    /// borrow the non-player Flash of Light variants use.
    FlashOfLight,
    /// `restoration_impact_base.m2`: green/gold torso glow, orbiting
    /// butterflies, rising gold stars. Nature's one heal landing.
    HealingWave,
    /// The Healing Stream Totem tick blip: a minimal one-shot of rising
    /// Nature-green sparkles in a ring around the bearer's feet, once per
    /// HoT tick.
    ///
    /// AUTHORED, not transcribed (see
    /// `docs/design/2026-09-07-healing-stream-totem-client-data.md`): the
    /// client draws NO per-tick visual at all — Healing Stream's only
    /// target-side identity is a persistent aura-state loop of
    /// `lesserheal_base.m2`, Priest Lesser Heal's gold impact model borrowed
    /// verbatim. Gold would alias Shaman sustain with Priest landings and a
    /// persistent loop is constant noise, so this keeps the client's SHAPE
    /// (rising motes from the Base attach, the source's 0.56 area as the
    /// ring's radial depth, source emitter speeds) recolored on the AS-10
    /// Nature vocabulary and cut to a per-tick one-shot, deliberately far
    /// below Healing Wave's swirl scale. The ring clears the body capsule
    /// (`TOTEM_PULSE_RING_RADIUS`) so the rise reads from the ground instead
    /// of being depth-rejected inside the body.
    TotemPulse,
    /// Vampiric Embrace's party heal: `vampiricembrace_state_base.m2` (kit
    /// 3072), the Heal stream's rig recoloured violet, on every ally the
    /// leech heals — at most once every
    /// `VAMPIRIC_EMBRACE_HEAL_VISUAL_MIN_INTERVAL_SECS` per ally (the AS-335
    /// ruling; `rendering/effects/vampiric_embrace.rs`).
    VampiricEmbrace,
}

/// A landed heal playing its per-spell, Classic-faithful landing on the
/// recipient — the healing counterpart of [`SchoolImpact`].
///
/// Spawned by combat code at the site where the heal RESOLVES (the
/// cast-completion heal branch in `process_casting`, and
/// `process_holy_shock_heals` for Holy Shock's instant heal), so it exists in
/// both modes; rendered only in graphical mode
/// (`rendering/effects/heal_impact.rs`). Purely cosmetic: it reads combat
/// state, writes none, and draws no `game_rng`.
#[derive(Component)]
pub struct HealImpact {
    /// The recipient. The landing TRACKS it, so a healed runner carries it.
    pub target: Entity,
    pub kind: HealImpactKind,
    pub age: f32,
}

impl HealImpact {
    /// Which landing a cast plays on its target — the single routing table
    /// the spawn sites derive from. Every direct heal has one
    /// (`tests/heal_impact_visual_probes.rs` checks every `is_heal()` ability
    /// in the config reaches SOME landing); Innervate is the one non-heal
    /// that lands one, because the client gives it the heal's kit.
    pub fn kind_for(ability: AbilityType) -> Option<HealImpactKind> {
        match ability {
            AbilityType::FlashHeal => Some(HealImpactKind::FlashHeal),
            // Holy Shock's heal reuses Heal's visual verbatim in the client.
            AbilityType::HolyShock => Some(HealImpactKind::HealStream),
            AbilityType::HolyLight => Some(HealImpactKind::HolyLight),
            AbilityType::FlashOfLight => Some(HealImpactKind::FlashOfLight),
            // LHW and Healing Wave are one visual in the client.
            AbilityType::LesserHealingWave => Some(HealImpactKind::HealingWave),
            // Swiftmend and Innervate land with this same kit in the client
            // (kit 101, `restoration_impact_base.m2`, shared with Healing
            // Wave — `docs/design/2026-10-03-druid-client-data.md`). Client-
            // faithful, not a borrow. Innervate heals nothing, so its landing
            // spawns beside the heal branch in `process_casting`.
            AbilityType::Swiftmend | AbilityType::Innervate => Some(HealImpactKind::HealingWave),
            _ => None,
        }
    }

    /// Which landing a LEECH heal plays on its recipient, by the leech's
    /// source name (`LeechHeal::source`, the aura's or ability's RON name) —
    /// the routing table for the heals `combat_core::leech::land` lands.
    /// Only Vampiric Embrace's party heal has a client visual (kit 3072);
    /// Death Coil's, Siphon Life's and Drain Life's heals back to the Warlock
    /// draw nothing (their green numbers carry them).
    pub fn kind_for_leech(source: &str) -> Option<HealImpactKind> {
        (source == VAMPIRIC_EMBRACE_AURA).then_some(HealImpactKind::VampiricEmbrace)
    }

    /// Which landing an aura-tick heal plays — the routing table for heals
    /// that arrive as AURA ticks rather than resolved casts, spawned at the
    /// tick application site (`process_hot_ticks`). This closes the hole
    /// [`Self::kind_for`] structurally cannot cover: a HoT heals through an
    /// aura, so its ability config has no healing fields, `is_heal()` is
    /// false, and a config-field audit never sees it (Healing Stream Totem
    /// healed 111 times in one 3v3 log with zero visuals).
    ///
    /// EXHAUSTIVE over [`AuraType`] on purpose — no wildcard arm — so adding
    /// a new aura type forces a decision here at compile time: either its
    /// ticks heal the bearer and it names a landing, or it goes in the
    /// explicit non-healing group. A heal over time is then routed by its RON
    /// `name:` through [`HotVisual::for_hot`], because two HoTs can share the
    /// type and still draw differently: Healing Stream pulses per tick, while
    /// the Druid's Rejuvenation and Lifebloom draw nothing on a tick (their
    /// identity is a landing and a sustained state). `name` is the aura's
    /// `ability_name`. `tests/heal_impact_visual_probes.rs` pins the mapping
    /// and proves the tick site actually spawns it.
    pub fn kind_for_hot_tick(aura: AuraType, name: &str) -> Option<HealImpactKind> {
        match aura {
            // The one aura type whose ticks heal the bearer: which HoT it is
            // decides whether a tick draws.
            AuraType::HealingOverTime => match HotVisual::for_hot(name)? {
                HotVisual::TickPulse(kind) => Some(kind),
                HotVisual::LandingSwirl | HotVisual::LandingRings | HotVisual::SustainedPulse => {
                    None
                }
            },
            // Every other aura type's ticks do not heal the bearer. DoT
            // leeches (Death Coil, Drain Life) heal the CASTER at their own
            // sites, not through the bearer's aura tick.
            AuraType::MovementSpeedSlow
            | AuraType::Root
            | AuraType::Stun
            | AuraType::MaxHealthIncrease
            | AuraType::DamageOverTime
            | AuraType::SpellSchoolLockout
            | AuraType::HealingReduction
            | AuraType::Fear
            | AuraType::MaxManaIncrease
            | AuraType::AttackPowerIncrease
            | AuraType::ShadowSight
            | AuraType::Absorb
            | AuraType::WeakenedSoul
            | AuraType::Polymorph
            | AuraType::DamageReduction
            | AuraType::CastTimeIncrease
            | AuraType::DamageTakenReduction
            | AuraType::DamageImmunity
            | AuraType::Incapacitate
            | AuraType::SpellResistanceBuff
            | AuraType::ArmorIncrease
            | AuraType::AttackPowerReduction
            | AuraType::CritChanceIncrease
            | AuraType::ManaRegenIncrease
            | AuraType::AttackSpeedSlow
            | AuraType::LockoutDurationReduction
            | AuraType::FrostArmorBuff
            | AuraType::Silence
            | AuraType::WeaponPoison
            | AuraType::SpellPowerIncrease
            | AuraType::WindfuryBuff
            | AuraType::FearImmunity
            | AuraType::SilenceInterruptImmunity
            | AuraType::ShadowDance
            | AuraType::Cyclone
            | AuraType::AttackSpeedIncrease
            | AuraType::NextCast
            | AuraType::DamageTakenIncrease
            | AuraType::DamageDealtIncrease
            | AuraType::ArmorPercentIncrease
            | AuraType::ArmorPercentReduction
            | AuraType::DamageTransfer
            | AuraType::TriggeredAbsorb
            | AuraType::KillingBlowSave
            | AuraType::HealingReceivedIncrease
            | AuraType::DamageReflect
            | AuraType::LeechMark
            | AuraType::TravelForm => None,
        }
    }
}

// ============================================================================
// Druid heals over time and Mark of the Wild (AS-212)
// ============================================================================
//
// From `docs/design/2026-10-03-druid-client-data.md` (Rulings 1): the client
// draws Rejuvenation as a one-shot ribbon swirl when it LANDS and nothing on
// its ticks; Lifebloom as a sustained pulse over the head while it lives and a
// gold burst when it BLOOMS; Mark of the Wild as a brief glyph above the head.
// The renderer is `rendering/effects/druid_heals.rs`.

/// Rejuvenation's aura name (the RON `name:` string).
pub const REJUVENATION_AURA: &str = "Rejuvenation";
/// Lifebloom's aura name (the RON `name:` string).
pub const LIFEBLOOM_AURA: &str = "Lifebloom";
/// Mark of the Wild's aura name (the RON `name:` string).
pub const MARK_OF_THE_WILD_AURA: &str = "Mark of the Wild";
/// Shadow Word: Pain's aura name (the RON `name:` string). Its landing is the
/// one visual the client gives it (`rendering/effects/shadow_word_pain.rs`).
pub const SHADOW_WORD_PAIN_AURA: &str = "Shadow Word: Pain";
/// Amplify Curse's aura name (the RON `name:` string): the primed curse its
/// cast lands on the Warlock. Its landing is the empowered ground flash
/// (`rendering/effects/empowered_flash.rs`).
pub const AMPLIFY_CURSE_AURA: &str = "Amplify Curse";
/// Shadow Trance's aura name (the `name:` Nightfall's proc gives its aura in
/// `talents.ron`). Its landing is the empowered ground flash plus the dark
/// speck halo at the head (`rendering/effects/empowered_flash.rs`).
pub const SHADOW_TRANCE_AURA: &str = "Shadow Trance";
/// Aftermath's aura name (the `name:` its proc gives the slow in
/// `talents.ron`). Its landing is the client's small fire hit at the chest
/// (`rendering/effects/aftermath.rs`); its state is the slow ring in the Fire
/// tint (`SlowTint::for_slow`).
pub const AFTERMATH_AURA: &str = "Aftermath";
/// Guardian Spirit's aura name: the RON `name:` string its face carries, and
/// the name its rider (`guardian_spirit_riders`) is given. Its state is the
/// spirit over the bearer's shoulders (`rendering/effects/guardian_spirit.rs`).
pub const GUARDIAN_SPIRIT_AURA: &str = "Guardian Spirit";
/// Vampiric Embrace's leech mark (the RON `name:` string). Its landing is the
/// dust implosion at the victim's chest, and the heals it gives each ally
/// play the violet heal stream (`rendering/effects/vampiric_embrace.rs`).
pub const VAMPIRIC_EMBRACE_AURA: &str = "Vampiric Embrace";
/// Inner Focus's primed-spell aura (the RON `name:` string). Its landing is
/// the arcane hand flash and the blue comets converging on the Priest's
/// chest; its state is the violet-cyan glow on both palms until a cast spends
/// it (`rendering/effects/inner_focus.rs`, AS-352).
pub const INNER_FOCUS_AURA: &str = "Inner Focus";
/// Blessed Recovery's heal over time (the name its proc's aura takes, the
/// talent's in `talents.ron`). Its landing is Renew's amber rings at the
/// Priest's chest, once per proc; its ticks draw nothing
/// (`rendering/effects/blessed_recovery.rs`, AS-352).
pub const BLESSED_RECOVERY_AURA: &str = "Blessed Recovery";
/// Priest Silence's silence (the RON `name:` string). Its state is the breath
/// at the victim's mouth while it holds (`rendering/effects/silence_breath.rs`);
/// Unstable Affliction's backlash silence, named after the DoT, keeps its
/// burst.
pub const SILENCE_AURA: &str = "Silence";

/// Whether an aura of `aura_type` named `name` is Priest Silence's: the one
/// predicate its breath, its band routing and the lands-silently audit all ask.
pub fn is_silence_breath(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::Silence && name == SILENCE_AURA
}

// The Paladin talent auras whose landings play a one-shot (AS-374,
// `docs/design/2026-10-18-paladin-talent-client-data.md`): each name is the
// RON `name:` the aura carries, an ability's in `abilities.ron` or a proc's
// effect `name:` in `talents.ron`.

/// Divine Favor's primed-heal aura.
pub const DIVINE_FAVOR_AURA: &str = "Divine Favor";
/// Aura Mastery's immunity.
pub const AURA_MASTERY_AURA: &str = "Aura Mastery";
/// Blessing of Sacrifice's damage transfer, on the ally.
pub const BLESSING_OF_SACRIFICE_AURA: &str = "Blessing of Sacrifice";
/// Retribution Aura's damage shield.
pub const RETRIBUTION_AURA_NAME: &str = "Retribution Aura";
/// Infusion of Light's proc buff.
pub const INFUSION_OF_LIGHT_AURA: &str = "Infusion of Light";
/// The Art of War's proc buff.
pub const ART_OF_WAR_AURA: &str = "The Art of War";
/// Repentance's incapacitate (AS-378). Its landing is the gold impact at the
/// victim's chest and its state the violet head swirl
/// (`rendering/effects/repentance.rs`) — never Freezing Trap's ice block.
pub const REPENTANCE_AURA: &str = "Repentance";
/// Freezing Trap's incapacitate, as `traps::freezing_trap_aura` names it:
/// the one incapacitate the ice block encloses (`rendering/effects/traps.rs`).
pub const FREEZING_TRAP_AURA: &str = "Freezing Trap";
/// Sacred Shield: its 30 s arming buff, and the absorb that buff raises
/// (`triggered_absorbs.rs` names the shield after its arming aura). The buff's
/// landing plays the disc; the absorb wears its card
/// (`rendering/effects/shield.rs`, `ShieldKind::SacredShield`).
pub const SACRED_SHIELD_AURA: &str = "Sacred Shield";
/// Vengeance's damage buff (AS-377): the name its node gives its procs'
/// aura in `talents.ron`. Not a landing: its state is the pale-blue glow on
/// both of the Paladin's hands for the buff's life
/// (`rendering/effects/vengeance.rs`), whose onset is its application.
pub const VENGEANCE_AURA: &str = "Vengeance";

/// Whether an aura of `aura_type` named `name` is Vengeance's: the one
/// predicate its hands, its band routing and the lands-silently audit all ask.
pub fn is_vengeance(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::DamageDealtIncrease && name == VENGEANCE_AURA
}

/// Divine Protection's damage reduction (AS-376). Not a landing: its state is
/// the red-gold globe at the Paladin's chest for the buff's life
/// (`rendering/effects/divine_protection.rs`), whose onset is its application.
pub const DIVINE_PROTECTION_AURA: &str = "Divine Protection";

/// Whether an aura of `aura_type` named `name` is Divine Protection's: the
/// one predicate its globe, its band routing and the lands-silently audit
/// all ask.
pub fn is_divine_protection(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::DamageTakenReduction && name == DIVINE_PROTECTION_AURA
}

/// Expose Armor's armor rend (AS-366). Its landing is the shield crest over
/// the victim's head that cracks blue (`rendering/effects/expose_armor.rs`),
/// held for the Rogue's backhand to make contact.
pub const EXPOSE_ARMOR_AURA: &str = "Expose Armor";

/// Whether an aura of `aura_type` named `name` is Expose Armor's: the one
/// predicate its crest, its band routing and the lands-silently audit all
/// ask.
pub fn is_expose_armor(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::ArmorPercentReduction && name == EXPOSE_ARMOR_AURA
}

/// Power Infusion's spell power buff (AS-353). Not a landing: its state is
/// the electric crackle at the ally's chest for the buff's life
/// (`rendering/effects/discipline_states.rs`), whose onset is its
/// application.
pub const POWER_INFUSION_AURA: &str = "Power Infusion";

/// Whether an aura of `aura_type` named `name` is Power Infusion's: the one
/// predicate its state, its band routing and the lands-silently audit ask.
pub fn is_power_infusion(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::SpellPowerIncrease && name == POWER_INFUSION_AURA
}

/// Pain Suppression's damage reduction (AS-353). Not a landing: its state is
/// the gold-and-teal shell in front of the ally for the buff's life
/// (`rendering/effects/discipline_states.rs`), whose onset is its
/// application.
pub const PAIN_SUPPRESSION_AURA: &str = "Pain Suppression";

/// Whether an aura of `aura_type` named `name` is Pain Suppression's: the one
/// predicate its shell, its band routing and the lands-silently audit ask.
pub fn is_pain_suppression(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::DamageTakenReduction && name == PAIN_SUPPRESSION_AURA
}

/// Hemorrhage's wound (AS-367): its RON `name`. Not a state — the client
/// has none, and the stacks are on the icon — but the name its strike's
/// bleed spray owns the application by.
pub const HEMORRHAGE_AURA: &str = "Hemorrhage";

/// Whether an aura of `aura_type` named `name` is Hemorrhage's wound: the one
/// predicate its band routing and the lands-silently audit ask.
pub fn is_hemorrhage(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::DamageTakenIncrease && name == HEMORRHAGE_AURA
}

/// The Talisman of Ephemeral Power's buff: an item aura is named after its
/// item (`OnUseConfig::aura`), so this is the item's `items.ron` name.
pub const TALISMAN_OF_EPHEMERAL_POWER_AURA: &str = "Talisman of Ephemeral Power";
/// Earthstrike's buff, named after its item.
pub const EARTHSTRIKE_AURA: &str = "Earthstrike";
/// Kiss of the Spider's haste, named after its item.
pub const KISS_OF_THE_SPIDER_AURA: &str = "Kiss of the Spider";
/// The Dragonspine Trophy's haste proc, named after its item
/// (`ProcConfig::aura`).
pub const DRAGONSPINE_TROPHY_AURA: &str = "Dragonspine Trophy";

/// Darkmoon Card: Blue Dragon's mana-regeneration proc, named after its item.
pub const DARKMOON_CARD_BLUE_DRAGON_AURA: &str = "Darkmoon Card: Blue Dragon";

/// Whether an aura of `aura_type` named `name` is Blue Dragon's proc: the
/// one predicate its routing and the lands-silently audit ask. Neither of its
/// spells has a `SpellXSpellVisual` row in either client, and the user ruled
/// it icon only (AS-338, `docs/design/2026-10-29-trinket-effects-client-data.md`,
/// *Rulings*).
pub fn is_blue_dragon(aura_type: AuraType, name: &str) -> bool {
    aura_type == AuraType::ManaRegenIncrease && name == DARKMOON_CARD_BLUE_DRAGON_AURA
}

/// The one-shot a trinket's buff plays on its wearer the moment it lands
/// (AS-433, `rendering/effects/trinket_oneshots.rs`). None has a state, in
/// the client or here: the buff bar's icon carries the duration. Each owns its
/// buff's application by NAME, because its type is shared with buffs that
/// keep the band (Flametongue Totem's spell power, Battle Shout's attack
/// power, any other haste).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum TrinketOneShotKind {
    /// Talisman of Ephemeral Power: `amplifymagic_impact_base.m2` (kit 991),
    /// a red rune disc slamming down at the feet and a column of rune rings
    /// rising through the body, 2.5 s, after the arcane hand flash.
    Talisman,
    /// Earthstrike: `aspectwolf_impact_head.m2` (kit 2829), a green wolf glyph
    /// popping over the head, 0.67 s, after the nature hand flash.
    Earthstrike,
    /// Kiss of the Spider: Sprint's `sprint_cast_base.m2` (kit 395), a blue
    /// floor ring contracting onto the feet and re-opening, 1.0 s.
    KissOfTheSpider,
    /// The Dragonspine Trophy's haste: Blessing of Might's
    /// `blessingofstrength_base.m2` (kit 146), a fire ring at the feet, a
    /// strength glyph over the head, a rising starburst and motes, 1.9 s.
    Dragonspine,
}

impl TrinketOneShotKind {
    /// Every one-shot, in declaration order.
    pub const ALL: [TrinketOneShotKind; 4] = [
        TrinketOneShotKind::Talisman,
        TrinketOneShotKind::Earthstrike,
        TrinketOneShotKind::KissOfTheSpider,
        TrinketOneShotKind::Dragonspine,
    ];

    /// The name of the buff that plays it: its item's name.
    pub fn aura_name(self) -> &'static str {
        match self {
            TrinketOneShotKind::Talisman => TALISMAN_OF_EPHEMERAL_POWER_AURA,
            TrinketOneShotKind::Earthstrike => EARTHSTRIKE_AURA,
            TrinketOneShotKind::KissOfTheSpider => KISS_OF_THE_SPIDER_AURA,
            TrinketOneShotKind::Dragonspine => DRAGONSPINE_TROPHY_AURA,
        }
    }

    /// The type of the buff that plays it.
    pub fn aura_type(self) -> AuraType {
        match self {
            TrinketOneShotKind::Talisman => AuraType::SpellPowerIncrease,
            TrinketOneShotKind::Earthstrike => AuraType::AttackPowerIncrease,
            TrinketOneShotKind::KissOfTheSpider | TrinketOneShotKind::Dragonspine => {
                AuraType::AttackSpeedIncrease
            }
        }
    }

    /// The one-shot an aura of `aura_type` named `name` plays, or `None`. The
    /// one predicate the spawn, the band's routing and the lands-silently
    /// audit ask.
    pub fn for_aura(aura_type: AuraType, name: &str) -> Option<TrinketOneShotKind> {
        TrinketOneShotKind::ALL
            .into_iter()
            .find(|kind| kind.aura_type() == aura_type && kind.aura_name() == name)
    }
}

/// What a heal-over-time aura draws — the ONE place a HoT meets its visual,
/// routed by the aura's RON name the way `DotStateVisual::for_dot` routes a
/// DoT. [`HealImpact::kind_for_hot_tick`] (the tick site) and the
/// lands-silently audit both ask it, so a HoT routed nowhere fails the build.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HotVisual {
    /// Each tick lands a heal impact: Healing Stream Totem's blip.
    TickPulse(HealImpactKind),
    /// Rejuvenation: a ribbon swirl when the aura lands (or is refreshed), and
    /// nothing on its ticks — the client has no sustained state for it.
    LandingSwirl,
    /// Lifebloom: a sustained pulse over the head for as long as the aura
    /// lives, and a gold burst when it blooms. Nothing on its ticks.
    SustainedPulse,
    /// Blessed Recovery: Renew's amber rings at the chest when the proc lands
    /// (or refreshes it), and nothing on its ticks — the client has no
    /// sustained state for it.
    LandingRings,
}

impl HotVisual {
    /// The visual for a heal over time named `name`, or `None` when nothing
    /// draws it. `None` is what the lands-silently audit fails on, so it never
    /// means "handled elsewhere".
    pub fn for_hot(name: &str) -> Option<HotVisual> {
        match name {
            REJUVENATION_AURA => Some(HotVisual::LandingSwirl),
            LIFEBLOOM_AURA => Some(HotVisual::SustainedPulse),
            BLESSED_RECOVERY_AURA => Some(HotVisual::LandingRings),
            _ if name == super::totems::TotemElement::Water.buff_name() => {
                Some(HotVisual::TickPulse(HealImpactKind::TotemPulse))
            }
            _ => None,
        }
    }
}

/// Which one-shot an aura plays on its bearer when it LANDS.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AuraLandingKind {
    /// Rejuvenation: five green ribbons orbit the body for 3 s
    /// (`rejuvenation_impact_base.m2`, kit 56).
    RejuvenationSwirl,
    /// Mark of the Wild: the paw glyph above the head for 0.667 s
    /// (`markofwild_impact_head.m2`, kit 542).
    MarkOfTheWildGlyph,
    /// Shadow Word: Pain: a dark, violet-edged hit on the victim's chest, 0.9 s
    /// of emission whose smoke trails off by about 2.3 s
    /// (`shadowwordpain_chest.m2`, kit 304). The DoT draws nothing else.
    ShadowWordPainHit,
    /// Divine Favor: `innerfocus_impact_chest.m2` (kit 3772), a 0.4 s blue,
    /// violet and red burst at the Paladin's chest, after the arcane hand
    /// flash (`magic_cast_hand.m2`) — the model Inner Focus draws, played by
    /// its one implementation at the Paladin bench's look
    /// (`rendering/effects/innerfocus_impact.rs`, AS-506). The primed heal
    /// draws nothing else.
    DivineFavorBurst,
    /// Aura Mastery: `holyward_impact_chest.m2` (kit 489), a 3 s gold ward on
    /// the Paladin ONLY, after the Holy hand flash. The client draws nothing
    /// on the teammates the immunity covers, so their landings play nothing.
    AuraMasteryWard,
    /// Blessing of Sacrifice: `blessingofsacrifice_impact.m2` (kit 7815), a
    /// 1.9 s red shell at the feet of BOTH the ally and the Paladin, after
    /// the Holy hand flash. No link and nothing per transfer.
    SacrificeShell,
    /// Retribution Aura: `retributionaurared_base.m2` (kits 753/810), a
    /// 1.43 s red rune disc at the Paladin's feet as the aura goes up.
    /// Nothing on the aura's other bearers, and nothing on its hit.
    RetributionDisc,
    /// Infusion of Light's proc: `infusion_of_light_impact.m2` (kit 11091),
    /// a gold halo above the Paladin's head for about 1.8 s.
    InfusionHalo,
    /// The Art of War's proc: `the_art_of_war_impact.m2` (kit 11038), a gold
    /// spark ring opening round the Paladin's chest, 2 s.
    ArtOfWarRing,
    /// Sacred Shield's 30 s buff: the instant Holy hand flash and
    /// `holy_precast_high_base.m2`'s brief gold disc at the Paladin's feet,
    /// then `blessed_mending_impact.m2` (kit 11039) on the ally, 2 s: a flat
    /// gold rune disc at the chest, streaks and two counter-turning runes.
    /// The buff draws nothing after; its absorb wears a shield card.
    SacredShieldDisc,
    /// Amplify Curse: the client's generic "empowered next cast" flash, three
    /// teal-to-blue additive discs blooming on the ground at the Warlock's
    /// feet for under half a second (`presenceofmind_cast_base.m2`, kit 4012).
    /// Once, on cast; the waiting buff is its icon.
    AmplifyFlash,
    /// Shadow Trance (Nightfall's proc): the same flash, plus a halo of tiny
    /// near-black specks drifting in about the head while the proc waits
    /// (kit 4569: the flash and `shadow_impactdot_med_head.m2`).
    ShadowTrance,
    /// Repentance: `holy_impactdd_low_chest.m2` (kit 6499), 0.93 s of
    /// yellow-to-white stars and gold streaks at the victim's chest, after
    /// the Holy hand flash on the Paladin. The violet head swirl that follows
    /// is the incapacitate's state, drawn while it holds
    /// (`rendering/effects/repentance.rs`).
    RepentanceImpact,
    /// Touch of Shadow, the buff Demonic Sacrifice grants:
    /// `demonicsacrifice_succubus_chest.m2` (kit 5134), three violet orbs
    /// spinning round the Warlock's chest trailing ribbons, then motes rising
    /// off three outer points, 2.37 s (`demonology_landings.rs`, AS-350). The
    /// buff draws nothing after; the Felhunter's death is its own.
    SacrificeTriad,
    /// Vampiric Embrace: `soothingkiss_impact_head.m2` (kit 3109), a 2 s ball
    /// of blue-to-magenta dust collapsing into the victim's chest
    /// (`vampiric_embrace.rs`, AS-357). The 60 s mark draws nothing after;
    /// its heals play the violet stream on each ally.
    VampiricEmbraceImplosion,
    /// Inner Focus: `innerfocus_impact_chest.m2` (kit 3772), four blue comets
    /// converging on the Priest's chest in 0.4 s and a small spark pop, after
    /// the arcane hand flash (`magic_cast_hand.m2`), played by the model's one
    /// implementation at the Priest bench's look
    /// (`rendering/effects/innerfocus_impact.rs`). The primed spell's state
    /// is the palm glow, drawn while the buff waits
    /// (`rendering/effects/inner_focus.rs`, AS-352).
    InnerFocusFlash,
    /// Blessed Recovery's proc: `renew_chest.m2` (kit 435), soft amber rings
    /// and orange-white glows swelling from the Priest's chest for 0.7 s
    /// (`rendering/effects/blessed_recovery.rs`, AS-352). Its heal over time
    /// draws nothing after.
    BlessedRecoveryRings,
    /// Aftermath's daze: `fire_impactdd_chest.m2` (kit 728), a small
    /// red-orange burst of falling flares and a gold-to-red glow at the
    /// victim's chest, about 1.7 s, with the victim's wound flinch
    /// (`aftermath.rs`, AS-349). The slow it lands is the slow ring's.
    AftermathFireHit,
}

impl AuraLandingKind {
    /// Every landing, in declaration order.
    pub const ALL: [AuraLandingKind; 18] = [
        AuraLandingKind::RejuvenationSwirl,
        AuraLandingKind::MarkOfTheWildGlyph,
        AuraLandingKind::ShadowWordPainHit,
        AuraLandingKind::DivineFavorBurst,
        AuraLandingKind::AuraMasteryWard,
        AuraLandingKind::SacrificeShell,
        AuraLandingKind::RetributionDisc,
        AuraLandingKind::InfusionHalo,
        AuraLandingKind::ArtOfWarRing,
        AuraLandingKind::SacredShieldDisc,
        AuraLandingKind::AmplifyFlash,
        AuraLandingKind::ShadowTrance,
        AuraLandingKind::RepentanceImpact,
        AuraLandingKind::SacrificeTriad,
        AuraLandingKind::VampiricEmbraceImplosion,
        AuraLandingKind::AftermathFireHit,
        AuraLandingKind::InnerFocusFlash,
        AuraLandingKind::BlessedRecoveryRings,
    ];

    /// The landing an aura of `aura_type` named `name` plays, or `None`.
    pub fn for_aura(aura_type: AuraType, name: &str) -> Option<AuraLandingKind> {
        match aura_type {
            AuraType::HealingOverTime => match HotVisual::for_hot(name)? {
                HotVisual::LandingSwirl => Some(AuraLandingKind::RejuvenationSwirl),
                HotVisual::LandingRings => Some(AuraLandingKind::BlessedRecoveryRings),
                HotVisual::TickPulse(_) | HotVisual::SustainedPulse => None,
            },
            AuraType::MaxHealthIncrease if name == MARK_OF_THE_WILD_AURA => {
                Some(AuraLandingKind::MarkOfTheWildGlyph)
            }
            AuraType::DamageOverTime if name == SHADOW_WORD_PAIN_AURA => {
                Some(AuraLandingKind::ShadowWordPainHit)
            }
            AuraType::NextCast if name == AMPLIFY_CURSE_AURA => Some(AuraLandingKind::AmplifyFlash),
            AuraType::NextCast if name == SHADOW_TRANCE_AURA => Some(AuraLandingKind::ShadowTrance),
            AuraType::NextCast if name == DIVINE_FAVOR_AURA => {
                Some(AuraLandingKind::DivineFavorBurst)
            }
            AuraType::NextCast if name == INNER_FOCUS_AURA => {
                Some(AuraLandingKind::InnerFocusFlash)
            }
            AuraType::SilenceInterruptImmunity if name == AURA_MASTERY_AURA => {
                Some(AuraLandingKind::AuraMasteryWard)
            }
            AuraType::DamageTransfer if name == BLESSING_OF_SACRIFICE_AURA => {
                Some(AuraLandingKind::SacrificeShell)
            }
            AuraType::DamageReflect if name == RETRIBUTION_AURA_NAME => {
                Some(AuraLandingKind::RetributionDisc)
            }
            AuraType::NextCast if name == INFUSION_OF_LIGHT_AURA => {
                Some(AuraLandingKind::InfusionHalo)
            }
            AuraType::NextCast if name == ART_OF_WAR_AURA => Some(AuraLandingKind::ArtOfWarRing),
            AuraType::Incapacitate if name == REPENTANCE_AURA => {
                Some(AuraLandingKind::RepentanceImpact)
            }
            AuraType::TriggeredAbsorb if name == SACRED_SHIELD_AURA => {
                Some(AuraLandingKind::SacredShieldDisc)
            }
            AuraType::DamageDealtIncrease if name == TOUCH_OF_SHADOW_NAME => {
                Some(AuraLandingKind::SacrificeTriad)
            }
            AuraType::LeechMark if name == VAMPIRIC_EMBRACE_AURA => {
                Some(AuraLandingKind::VampiricEmbraceImplosion)
            }
            AuraType::MovementSpeedSlow if name == AFTERMATH_AURA => {
                Some(AuraLandingKind::AftermathFireHit)
            }
            _ => None,
        }
    }

    /// The ability whose cast-side hand flash rides this landing, if any.
    ///
    /// The Paladin talent casts and the Priest's Inner Focus are applied
    /// inline by the class AI with no cast state, so no `Landed` marker names
    /// them; the landing of the aura they cast is where their hands flash
    /// (`rendering/effects/paladin_oneshots.rs`, `inner_focus.rs`). Their routes in
    /// [`HealCastKind::for_ability`] give the family.
    pub fn cast_ability(self) -> Option<AbilityType> {
        match self {
            AuraLandingKind::DivineFavorBurst => Some(AbilityType::DivineFavor),
            AuraLandingKind::AuraMasteryWard => Some(AbilityType::AuraMastery),
            AuraLandingKind::SacrificeShell => Some(AbilityType::BlessingOfSacrifice),
            AuraLandingKind::SacredShieldDisc => Some(AbilityType::SacredShield),
            AuraLandingKind::RepentanceImpact => Some(AbilityType::Repentance),
            AuraLandingKind::InnerFocusFlash => Some(AbilityType::InnerFocus),
            AuraLandingKind::RejuvenationSwirl
            | AuraLandingKind::MarkOfTheWildGlyph
            | AuraLandingKind::ShadowWordPainHit
            | AuraLandingKind::RetributionDisc
            | AuraLandingKind::InfusionHalo
            | AuraLandingKind::ArtOfWarRing
            | AuraLandingKind::AmplifyFlash
            | AuraLandingKind::ShadowTrance
            | AuraLandingKind::SacrificeTriad
            | AuraLandingKind::VampiricEmbraceImplosion
            | AuraLandingKind::AftermathFireHit
            | AuraLandingKind::BlessedRecoveryRings => None,
        }
    }

    /// Whether `ability`'s hands flash off its aura's landing rather than a
    /// cast marker — so a `Landed` marker naming it (the animation sandbox
    /// lands every entry through a zero-length cast) must not flash them a
    /// second time.
    pub fn flashes_hands_for(ability: AbilityType) -> bool {
        AuraLandingKind::ALL
            .into_iter()
            .any(|kind| kind.cast_ability() == Some(ability))
    }
}

/// An aura that LANDED — a fresh application or a refresh — playing its
/// one-shot on the bearer.
///
/// Spawned by `apply_pending_auras` at the two points an aura lands, so it
/// exists in both modes; rendered only in graphical mode. Purely cosmetic,
/// like [`HealImpact`]: it reads combat state, writes none, and draws no
/// `game_rng`.
#[derive(Component, Clone, Copy, Debug)]
pub struct AuraLanding {
    /// The bearer. The landing TRACKS it.
    pub target: Entity,
    pub kind: AuraLandingKind,
    /// The aura's caster (`Aura::caster`). A landing that draws on the
    /// caster as well as the bearer (Blessing of Sacrifice), or only when
    /// the bearer IS the caster (Aura Mastery, Retribution Aura), reads it.
    pub caster: Option<Entity>,
}

/// Which Paladin talent one-shot a [`PaladinOneShot`] rig plays
/// (`rendering/effects/paladin_oneshots.rs`, AS-374).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaladinOneShotKind {
    AuraMastery,
    /// Blessing of Sacrifice's shell at the ally's feet (the aura's bearer).
    SacrificeAlly,
    /// The same shell at the Paladin's feet: the other end of the cast.
    SacrificePaladin,
    Retribution,
    InfusionOfLight,
    ArtOfWar,
    /// Sacred Shield's rune disc at the ally's chest (the buff's bearer).
    SacredShield,
    /// `holy_precast_high_base.m2` at the Paladin's feet: the cast's brief
    /// gold disc, the other end of the cast.
    SacredShieldBase,
    /// Repentance's gold impact at the victim's chest (AS-378). Its head
    /// swirl is the incapacitate's state, a [`RepentanceSwirl`].
    RepentanceImpact,
}

impl PaladinOneShotKind {
    /// Every one-shot, in declaration order.
    pub const ALL: [PaladinOneShotKind; 9] = [
        PaladinOneShotKind::AuraMastery,
        PaladinOneShotKind::SacrificeAlly,
        PaladinOneShotKind::SacrificePaladin,
        PaladinOneShotKind::Retribution,
        PaladinOneShotKind::InfusionOfLight,
        PaladinOneShotKind::ArtOfWar,
        PaladinOneShotKind::SacredShield,
        PaladinOneShotKind::SacredShieldBase,
        PaladinOneShotKind::RepentanceImpact,
    ];

    /// The one-shot a landing plays on its bearer, or `None` for another
    /// renderer's. (Blessing of Sacrifice's other end, at its caster, is
    /// added where the landing is read, as is Sacred Shield's cast disc at
    /// its caster's feet.)
    pub fn for_landing(kind: AuraLandingKind) -> Option<Self> {
        match kind {
            AuraLandingKind::AuraMasteryWard => Some(PaladinOneShotKind::AuraMastery),
            AuraLandingKind::SacrificeShell => Some(PaladinOneShotKind::SacrificeAlly),
            AuraLandingKind::RetributionDisc => Some(PaladinOneShotKind::Retribution),
            AuraLandingKind::InfusionHalo => Some(PaladinOneShotKind::InfusionOfLight),
            AuraLandingKind::ArtOfWarRing => Some(PaladinOneShotKind::ArtOfWar),
            AuraLandingKind::SacredShieldDisc => Some(PaladinOneShotKind::SacredShield),
            AuraLandingKind::RepentanceImpact => Some(PaladinOneShotKind::RepentanceImpact),
            AuraLandingKind::RejuvenationSwirl
            | AuraLandingKind::MarkOfTheWildGlyph
            | AuraLandingKind::ShadowWordPainHit
            | AuraLandingKind::AmplifyFlash
            | AuraLandingKind::ShadowTrance
            | AuraLandingKind::SacrificeTriad
            | AuraLandingKind::VampiricEmbraceImplosion
            | AuraLandingKind::AftermathFireHit
            // Divine Favor and Inner Focus play one model through its one
            // implementation (`innerfocus_impact.rs`).
            | AuraLandingKind::DivineFavorBurst
            | AuraLandingKind::InnerFocusFlash
            | AuraLandingKind::BlessedRecoveryRings => None,
        }
    }
}

/// One Paladin talent one-shot playing on a unit (graphical only): its
/// emitters' particles are world-space, born at the unit; its drawn pieces
/// ([`PaladinOneShotPiece`]) are children of the rig, which stands at the
/// unit's feet and follows it. Spawned off an [`AuraLanding`], retired when
/// the one-shot's sequence has run.
#[derive(Component, Debug)]
pub struct PaladinOneShot {
    pub kind: PaladinOneShotKind,
    /// The unit it plays on.
    pub bearer: Entity,
    /// Whether the unit is a pet (a smaller body, lower centre).
    pub is_pet: bool,
    pub age: f32,
    /// Particles owed per emitter layer (fractional carry).
    pub carry: [f32; 4],
    /// Particles emitted so far — the scatter seed.
    pub emitted: u32,
}

/// What one drawn piece of a [`PaladinOneShot`] is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OneShotPieceRole {
    /// Aura Mastery's 4.4 yd camera-facing gold glow.
    WardGlow,
    /// Blessing of Sacrifice's red shell, its ground ring and its glyph.
    ShellGlow,
    ShellRing,
    ShellGlyph,
    /// Retribution Aura's rune disc: glyph rings, the inner red ring, the
    /// four arrows and the pale-gold underlay.
    RetributionGlyph,
    RetributionRing,
    RetributionArrow {
        index: u8,
    },
    RetributionUnderlay,
    /// Infusion of Light's ring above the head, and its glow.
    HaloRing,
    HaloGlow,
    /// The Art of War's small disc at the chest, its glow, and one spark of
    /// the opening ring.
    ArtOfWarDisc,
    ArtOfWarGlow,
    ArtOfWarSpark {
        index: u8,
    },
    /// Sacred Shield's flat gold rune disc at the ally's chest, and its two
    /// counter-turning rune stars (`index` 0 above the disc, 1 below).
    SacredDisc,
    SacredRune {
        index: u8,
    },
    /// The cast's gold glyph disc at the Paladin's feet.
    SacredBase,
}

/// One drawn piece of a [`PaladinOneShot`], a child of the rig.
#[derive(Component, Clone, Copy, Debug)]
pub struct PaladinOneShotPiece {
    pub role: OneShotPieceRole,
}

/// Repentance's head swirl on its victim (graphical only, AS-378,
/// `rendering/effects/repentance.rs`): `shadowwordbefuddle_head.m2`'s two
/// falling sparkle emitters and its three circling violet star points, for
/// as long as the incapacitate holds. A world-space rig at the victim's head
/// that follows it; the sparkles and stars are its children, so all of it
/// goes the moment the incapacitate ends, breaks, is dispelled or its victim
/// dies. Never a child of the victim, and it touches no body.
#[derive(Component, Debug)]
pub struct RepentanceSwirl {
    /// The victim.
    pub owner: Entity,
    /// Whether the victim is a pet (a smaller body, lower head).
    pub is_pet: bool,
    /// Seconds since the swirl began.
    pub age: f32,
    /// Sparkles owed per emitter (fractional carry).
    pub carry: [f32; 2],
    /// Sparkles emitted so far — the scatter seed.
    pub emitted: u32,
}

/// One drawn star of a [`RepentanceSwirl`]: `point` is which of the three
/// circling points (0..3), `trail` its place in the point's trail (0 the
/// lead, then three fainter, smaller stars behind it).
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub struct RepentanceStar {
    pub point: u8,
    pub trail: u8,
}

/// What an aura's BLOOM draws when it lands, routed by the aura's RON name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BloomVisual {
    /// Lifebloom's gold flower-burst at the chest (`lifebloom_impact.m2`,
    /// kit 6965).
    GoldBurst,
}

impl BloomVisual {
    /// The burst a bloom from the aura named `name` plays, or `None`.
    pub fn for_bloom(name: &str) -> Option<BloomVisual> {
        match name {
            LIFEBLOOM_AURA => Some(BloomVisual::GoldBurst),
            _ => None,
        }
    }
}

/// A bloom that LANDED, playing its burst on the bearer.
///
/// Spawned by `process_blooms`, the one site every bloom lands at, after that
/// system's own alive check — so it follows the sim's bloom rules exactly:
/// expiry, a purge and a dispel bloom; a refresh and the bearer's death do
/// not. It is not a heal site. Purely cosmetic, like [`AuraLanding`].
#[derive(Component, Clone, Copy, Debug)]
pub struct BloomBurst {
    pub target: Entity,
    pub kind: BloomVisual,
}

/// The four Druid effects the AS-160 bench signed off.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DruidEffect {
    RejuvenationSwirl,
    LifebloomPulse,
    LifebloomBloom,
    MarkOfTheWildGlyph,
}

/// The rig one Druid effect plays from (graphical only). A one-shot (the
/// swirl, the bloom, the glyph) emits for its window and retires when its last
/// particle has died. A [`DruidEffect::LifebloomPulse`] rig is ONE caster's
/// Lifebloom on one bearer — two Druids' Lifeblooms are two auras and draw as
/// two pulses — and lives exactly as long as that aura does on a living
/// bearer.
#[derive(Component, Debug)]
pub struct DruidEffectRig {
    pub target: Entity,
    pub effect: DruidEffect,
    /// The Lifebloom's caster, for a pulse; `None` for the one-shots.
    pub caster: Option<Entity>,
    pub age: f32,
    /// Particles owed per emitter (fractional carry).
    pub carry: Vec<f32>,
    /// Particles emitted so far — the scatter seed.
    pub emitted: u32,
}

/// One Rejuvenation ribbon: a camera-facing band whose mesh is rebuilt each
/// frame along the last stretch of its orbit (graphical only).
#[derive(Component, Debug)]
pub struct RejuvenationRibbon {
    /// The swirl rig it belongs to.
    pub rig: Entity,
    /// 0..5 — sets its phase, height, direction and green.
    pub index: usize,
    pub mesh: Handle<Mesh>,
}

/// One of Mark of the Wild's two superimposed glyph plates (graphical only).
#[derive(Component, Debug)]
pub struct MarkOfTheWildPlate {
    pub rig: Entity,
    /// 0 = red-orange, 1 = gold.
    pub layer: usize,
}

/// A particle from one of the Druid effects' emitters (graphical only). The
/// entity carries the position; its children are the sprite and, for an
/// emitter with a tail, the streak behind it.
#[derive(Component, Debug)]
pub struct DruidParticle {
    /// The rig that emitted it. A particle whose rig is gone is retired with
    /// it, which is how a sustained state's particles leave with its aura.
    pub rig: Entity,
    pub effect: DruidEffect,
    /// Index into the effect's emitter table.
    pub emitter: usize,
    pub age: f32,
    pub life: f32,
    pub velocity: Vec3,
    /// The bearer it follows, and where the bearer was last frame.
    pub follow: Option<(Entity, Vec3)>,
    /// Sprite roll, radians.
    pub angle: f32,
    /// Stature scale (a pet bearer draws smaller).
    pub stature: f32,
    /// The emitter's colour/alpha palettes over a life: sprite, then streak.
    pub sprite_palette: std::sync::Arc<[Handle<StandardMaterial>]>,
    pub streak_palette: std::sync::Arc<[Handle<StandardMaterial>]>,
}

/// The sprite or streak child of a [`DruidParticle`].
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum DruidParticlePart {
    Sprite,
    Streak,
}

/// The rig one Shadow Word: Pain landing plays from (graphical only): it
/// tracks the victim, emits for the model's 0.9 s and retires when its
/// longest-lived particle has died. Drawn by `shadow_word_pain.rs`.
#[derive(Component, Debug)]
pub struct ShadowPainHit {
    pub target: Entity,
    pub age: f32,
    /// Particles owed per emitter (fractional carry).
    pub carry: Vec<f32>,
    /// Particles emitted so far — the scatter seed.
    pub emitted: u32,
}

/// A particle of a [`ShadowPainHit`] (graphical only). It stays where it was
/// born — none of the model's emitters follows the victim — and its children
/// are the sprite and, for an emitter with a tail, the streak behind it.
#[derive(Component, Debug)]
pub struct ShadowPainParticle {
    pub rig: Entity,
    /// Index into the landing's emitter table.
    pub emitter: usize,
    pub age: f32,
    pub life: f32,
    pub velocity: Vec3,
    /// Sprite roll, radians.
    pub angle: f32,
    /// Stature scale (a pet victim draws smaller).
    pub stature: f32,
    /// The emitter's colour/alpha palettes over a life: sprite, then streak.
    pub sprite_palette: std::sync::Arc<[Handle<StandardMaterial>]>,
    pub streak_palette: std::sync::Arc<[Handle<StandardMaterial>]>,
}

/// The sprite or streak child of a [`ShadowPainParticle`].
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShadowPainParticlePart {
    Sprite,
    Streak,
}

/// The empowered ground flash (graphical only): the client's
/// `presenceofmind_cast_base.m2`, three concentric additive discs on the
/// ground at a Warlock's feet that bloom outward and fade within half a
/// second. Amplify Curse plays it on cast and Shadow Trance on its proc
/// (`rendering/effects/empowered_flash.rs`). It follows its Warlock's feet,
/// and retires with a dead one.
#[derive(Component, Debug)]
pub struct EmpoweredFlash {
    /// The Warlock whose feet it blooms at.
    pub caster: Entity,
    pub age: f32,
    /// This flash's own material: its colour and alpha ramp are written here
    /// each frame, so two flashes never share one.
    pub material: Handle<StandardMaterial>,
}

/// One of an [`EmpoweredFlash`]'s three disc children; `half_width` is its
/// client half-width in yards before the bloom scale.
#[derive(Component, Clone, Copy, Debug)]
pub struct EmpoweredFlashDisc {
    pub half_width: f32,
}

/// Shadow Trance's dark speck halo (graphical only): tiny near-black specks
/// born on a flat shell about the Warlock's head and drifting in
/// (`shadow_impactdot_med_head.m2`). It follows the head and plays as the
/// client's one-shot: it emits for the client's window from the proc and
/// retires after its last speck, whether or not Shadow Trance is spent
/// meanwhile, or at once, specks and all, when its Warlock dies. One halo per
/// Warlock: a proc that refreshes Shadow Trance restarts it.
#[derive(Component, Debug)]
pub struct ShadowTranceHalo {
    /// The Warlock whose head it rings.
    pub owner: Entity,
    /// Seconds since the (latest) proc.
    pub age: f32,
    /// Fractional specks owed.
    pub carry: f32,
    /// Specks emitted so far, the running part of every speck's seed.
    pub emitted: u32,
}

/// A flat, per-landing piece of a heal impact (graphical only).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum HealSpriteRole {
    /// One of Flash Heal's radiating gradient light rays, rolled to `angle`
    /// in the billboard plane.
    Ray { angle: f32 },
    /// The central lens-flare flash under Flash Heal's rays.
    LensFlare,
    /// Holy Light's glow bloom at the head.
    HeadGlow,
    /// One of Healing Wave's green/gold torso glow layers — halo quads whose
    /// radii clear the combatant capsule so the wrap reads AROUND the body.
    TorsoGlow,
    /// Healing Wave's green pool of light at the recipient's feet. Lies flat
    /// on the ground and is never billboarded.
    UnderGlow,
}

#[derive(Component)]
pub struct HealSprite {
    pub role: HealSpriteRole,
    /// Full-size radius in yards (for rays: full length).
    pub radius: f32,
    pub base_alpha: f32,
}

/// What a heal landing's motes look like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HealMoteKind {
    /// A small star flash (`star5a` / `yellow_star_dim`).
    Star,
    /// A vertically stretched streak (`ribbonblur1bd_gold_side`).
    Ribbon,
    /// A soft, wide light-puff (`clouds8x8fade`).
    Puff,
    /// A soft round glow on its own material, coloured, faded and sized over
    /// its life by its style's `HealMoteLook` — a bench-transcribed mote
    /// (Vampiric Embrace's violet stream).
    Glow,
}

/// One rising or falling gold mote of a heal landing, in the rig's frame.
#[derive(Component)]
pub struct HealMote {
    pub kind: HealMoteKind,
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
    pub radius: f32,
    /// Where the mote truly is, in the rig's frame. Its `Transform` is where
    /// it is DRAWN: here, or held in front of its recipient's body when its
    /// style says so.
    pub offset: Vec3,
}

/// One butterfly wing of the Healing Wave swirl. Wings are direct children
/// of the rig; the animate system computes the whole butterfly pose (orbit
/// position, heading, flap) from these fields each frame.
#[derive(Component)]
pub struct HealButterflyWing {
    /// Which butterfly of the swirl this wing belongs to.
    pub index: u32,
    /// -1.0 for the left wing, +1.0 for the right.
    pub side: f32,
}

/// Graphical-only state a [`HealImpact`] rig carries while it plays.
#[derive(Component)]
pub struct HealImpactRig {
    /// Fractional motes owed per emitter since the last one was spawned.
    pub carry: [f32; 8],
    /// How many motes the rig has emitted, seeding their scatter.
    pub emitted: u32,
    pub quad: Handle<Mesh>,
    pub star_material: Handle<StandardMaterial>,
    pub ribbon_material: Handle<StandardMaterial>,
    pub puff_material: Handle<StandardMaterial>,
    /// The soft glow sprite a [`HealMoteKind::Glow`] mote's own material
    /// wears.
    pub glow_texture: Handle<Image>,
}

/// Which cast-side family a heal's hand glow plays while the caster winds up.
///
/// From the Classic Era client data (build 1.15.9.69547 — see
/// `docs/design/2026-09-06-cast-side-heal-client-data.md`): every heal's
/// entire cast-side show lives on the caster's two spell hands (attach 21/22,
/// always both, always symmetric), and the vocabulary splits cleanly by
/// school. Holy (Priest + Paladin) is `holy_precast_low_hand.m2` — a gold
/// two-layer glow ball with three wide gold ribbon wisps; Nature (Shaman) is
/// `nature_precast_low_hand.m2` — the same swirl skeleton re-dressed green
/// with thin star-threads plus a lazy shed of leaves.
///
/// The Druid draws these hands on EVERY cast, heal or not
/// (`docs/design/2026-10-03-druid-client-data.md`): the Nature pair on all
/// but Moonfire, whose hands are the arcane sparkle of `magic_cast_hand.m2`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HealCastKind {
    /// Gold glow + wide gold ribbon wisps; launch is a one-shot re-flare of
    /// the SAME glow (kit 270 resolves to the precast model verbatim).
    Holy,
    /// Green glow + thin green star-thread wisps + leaf drift; launch is a
    /// dedicated ~0.3s water-ring and gold-spark jet (`nature_cast_hand.m2`).
    Nature,
    /// Moonfire's cast kit 730, `magic_cast_hand.m2`: a 1000 ms one-shot of
    /// cyan motes, star twinkles and a brief ring disc on each hand. The
    /// client gives it no precast loop, so it only ever plays as a launch.
    Arcane,
    /// Ice Barrier's cast kit 207, `ice_precast_high_hand.m2`: a 1000 ms
    /// one-shot deep-blue glow and pulsing ring on each hand, with sparks
    /// (`docs/design/2026-10-17-ice-barrier-client-data.md`). Ice Barrier is
    /// an instant, so it only ever plays as a launch.
    Frost,
    /// The instant Holy hand flash (AS-374): the Holy glow and wisps of
    /// `holy_precast_*_hand.m2` played once, 0.7 s on both hands, for a Holy
    /// instant with no cast window (Aura Mastery, Blessing of Sacrifice,
    /// Repentance, Divine Protection). Only ever a launch.
    HolyFlash,
    /// The Shadow casts: `shadow_precast_low_hand.m2` (fdid 166807), which
    /// kits 114, 118, 217, 218 and 418 attach to both hands. The Priest's
    /// Shadow Word: Pain, Vampiric Embrace, Silence and Mind Blast (AS-449)
    /// and the Warlock's Shadow Bolt, Fear, Corruption, curses, Death Coil,
    /// Life Tap, Siphon Life and Shadowburn (AS-512) cast with it. No mesh:
    /// three emitters, green licks that darken to black smoke, and a pulsing
    /// green and a pulsing violet ring (`rendering/effects/heal_cast.rs`,
    /// *The Shadow hands*). A cast bar loops it; an instant plays the cast
    /// kit alone.
    Shadow,
}

impl HealCastKind {
    /// Which cast-side family an ability's hands play — the single routing
    /// table for the hand glows, mirroring [`HealImpact::kind_for`] on the
    /// impact side. A hard cast winds up through the precast loop and
    /// launches on landing (`spawn_heal_cast_glows`); a zero-length cast
    /// plays the launch alone as it lands (`spawn_instant_cast_hands`).
    /// `None` keeps the generic casting orb on a hard cast and draws nothing
    /// on an instant: every other class's instants are unrouted (Holy Shock
    /// never carries a `CastingState`; Frost Shock is a zero-length one).
    pub fn for_ability(ability: AbilityType) -> Option<HealCastKind> {
        match ability {
            AbilityType::FlashHeal | AbilityType::HolyLight | AbilityType::FlashOfLight => {
                Some(HealCastKind::Holy)
            }
            // Kit 270, the Holy launch, is PW:S's whole cast side. It has no
            // `CastingState`, so its hands fire off `InstantAbilityFired`.
            AbilityType::PowerWordShield => Some(HealCastKind::Holy),
            // Kit 417 is kit 270 plus a sound. Divine Shield has no
            // `CastingState` either; its hands fire off `DivineShieldPending`.
            AbilityType::DivineShield => Some(HealCastKind::Holy),
            AbilityType::LesserHealingWave => Some(HealCastKind::Nature),
            // The Druid: kits 345/181 and 100/183 are the Shaman's two Nature
            // hand models, on every cast but Moonfire. Travel Form carries no
            // cast state; its shift (`ShapeshiftPending`) plays its hands.
            AbilityType::Rejuvenation
            | AbilityType::Lifebloom
            | AbilityType::Swiftmend
            | AbilityType::Innervate
            | AbilityType::MarkOfTheWild
            | AbilityType::EntanglingRoots
            | AbilityType::Cyclone
            | AbilityType::TravelForm => Some(HealCastKind::Nature),
            AbilityType::Moonfire => Some(HealCastKind::Arcane),
            // Kit 207 is Ice Barrier's whole cast side. Like PW:S it has no
            // `CastingState`, so its hands fire off `InstantAbilityFired`.
            AbilityType::IceBarrier => Some(HealCastKind::Frost),
            // The Paladin talent instants (AS-374). Applied inline by the
            // class AI with no cast state; their hands flash off their aura's
            // landing (`AuraLandingKind::cast_ability`). Divine Favor's cast
            // kit 425 is Moonfire's `magic_cast_hand.m2`; Aura Mastery (kit
            // 191), Blessing of Sacrifice (kits 186/189), Sacred Shield (kit
            // 193, AS-375) and Repentance (kit 190, AS-378) are the Holy
            // hands, played as the instant flash.
            AbilityType::DivineFavor => Some(HealCastKind::Arcane),
            // The Priest's Inner Focus casts with the same kit 425 (AS-352),
            // its hands flashed off its aura's landing too.
            AbilityType::InnerFocus => Some(HealCastKind::Arcane),
            // Divine Protection (AS-376) too; its hands flash at its globe's
            // onset (`divine_protection.rs`). So do the Priest's Power
            // Infusion (kit 191, Aura Mastery's) and Pain Suppression (kit
            // 165's high hands), at their states' onsets
            // (`discipline_states.rs`, AS-353).
            AbilityType::AuraMastery
            | AbilityType::BlessingOfSacrifice
            | AbilityType::SacredShield
            | AbilityType::Repentance
            | AbilityType::DivineProtection
            | AbilityType::PowerInfusion
            | AbilityType::PainSuppression => Some(HealCastKind::HolyFlash),
            // Holy Nova's cast kit 3154 carries the high Holy hands (AS-355),
            // flashed off its caster-centred `InstantAbilityFired`.
            AbilityType::HolyNova => Some(HealCastKind::HolyFlash),
            // The Priest's Shadow casts (AS-449): every precast and cast kit
            // of their four visuals attaches `shadow_precast_low_hand.m2`.
            // Mind Blast's cast bar loops it (`spawn_heal_cast_glows`); the
            // three instants are applied inline by the Priest AI, so their
            // hands fire off `InstantAbilityFired`.
            AbilityType::ShadowWordPain
            | AbilityType::VampiricEmbrace
            | AbilityType::Silence
            | AbilityType::MindBlast => Some(HealCastKind::Shadow),
            // The Warlock's casts on the same model (AS-512): every one whose
            // precast or cast kit is 114, 118, 217 or 218 in the Classic
            // client's Warlock book (`db2_spell_sweep.py --skill-line 354 355
            // 593 --caster-anims`). Shadow Bolt's and Fear's cast bars loop
            // it; the instants the Warlock AI applies inline fire it off
            // `InstantAbilityFired` (Life Tap's marker already carried its
            // landing); Shadowburn's zero-length cast off its `Landed`
            // marker. Immolate (60/61), Conflagrate (30/38), Drain Life
            // (341) and Amplify Curse (4012) cast with other kits.
            AbilityType::Shadowbolt
            | AbilityType::Fear
            | AbilityType::Corruption
            | AbilityType::CurseOfAgony
            | AbilityType::CurseOfWeakness
            | AbilityType::CurseOfTongues
            | AbilityType::CurseOfExhaustion
            | AbilityType::DeathCoil
            | AbilityType::LifeTap
            | AbilityType::SiphonLife
            | AbilityType::Shadowburn => Some(HealCastKind::Shadow),
            _ => None,
        }
    }

    /// Whether the family has a precast loop for a hard cast to wind up
    /// through. Arcane has none in the client; Frost has one (kit 199), but
    /// Ice Barrier is an instant, so it never plays; the Holy flash is the
    /// instant form of the Holy hands. Shadow's is Mind Blast's kit 114.
    pub fn has_precast(self) -> bool {
        !matches!(
            self,
            HealCastKind::Arcane | HealCastKind::Frost | HealCastKind::HolyFlash
        )
    }
}

/// Lifecycle phase of a [`HealCastHand`] rig.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum HealCastPhase {
    /// The precast loop — alive for exactly as long as the `CastingState`
    /// (the loop duration is the ACTUAL cast time, decided by gameplay).
    Loop,
    /// The one-shot launch, entered on a `CastEndingKind::Landed` marker.
    /// Holy re-flares its own glow; Nature swaps to the burst jet.
    Flare { remaining: f32 },
}

/// One spell-hand rig of a heal cast (graphical only): a CHILD of the
/// caster's [`VisualBody`] parked at the spell-hand socket, so it rides the
/// walk bob, the facing and the cast posture rigidly — composed in the socket
/// frame, never re-derived from sim movement (fixed-timestep strobe lesson).
/// Both hands always: the client attaches every heal's precast and launch
/// kits at attach 21 AND 22 with pure symmetric KMA rows.
#[derive(Component)]
pub struct HealCastHand {
    /// The sim combatant casting (NOT the `VisualBody` parent).
    pub caster: Entity,
    /// The `VisualBody` the rig hangs off — kept so the billboard pass can
    /// compose the parent world rotation without walking the hierarchy.
    pub body: Entity,
    pub kind: HealCastKind,
    /// +1 main-hand side, -1 off-hand side (mirrors [`WeaponHand`]'s mounts).
    pub side: f32,
    pub age: f32,
    pub phase: HealCastPhase,
    /// Whether a `Landed` ending plays the launch flare. True for every heal
    /// except Flash of Light when `FLASH_OF_LIGHT_HAS_LAUNCH_FLASH` is off.
    pub has_launch_flash: bool,
    /// Whether the rig drives the caster's cast posture. A hard cast's rigs
    /// do; an instant's one-shot hand flash leaves the torso alone.
    pub drives_posture: bool,
    /// Fractional leaves owed since the last spawn (Nature loop).
    pub leaf_carry: f32,
    /// Fractional launch-burst motes owed: `[water rings, gold sparks]`.
    pub burst_carry: [f32; 2],
    /// Monotonic mote counter, seeding position-hashed scatter (never RNG).
    pub emitted: u32,
    pub quad: Handle<Mesh>,
    /// The water-ring annulus mesh (Nature launch).
    pub ring_mesh: Handle<Mesh>,
    pub leaf_material: Handle<StandardMaterial>,
    pub spark_material: Handle<StandardMaterial>,
    pub ring_material: Handle<StandardMaterial>,
}

/// A flat piece of a heal-cast hand rig (graphical only).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum HealCastPieceRole {
    /// The outer soft glow quad (`yellow_glow3a` / `green_glow3`).
    GlowOuter,
    /// The brighter core quad (`genericglow2c` / inner `green_glow3`).
    GlowCore,
    /// One of the three orbiting wisps (gold ribbons / green star-threads).
    Wisp { index: u32 },
    /// One of Moonfire's rising `cyan_glow3` motes (P0 of `magic_cast_hand.m2`).
    ArcaneMote { index: u32 },
    /// One of Moonfire's `star5a` twinkles (P1).
    ArcaneStar { index: u32 },
    /// Moonfire's `teleporttarget` ring disc, the kit's first 300 ms (P2).
    ArcaneRing,
    /// Ice Barrier's deep-blue `blue_glow2` card (`ice_precast_high_hand.m2`).
    FrostGlow,
    /// Ice Barrier's `shockwave10` ring, pulsing with the glow.
    FrostRing,
    /// One of Ice Barrier's sparks circling the hand.
    FrostSpark { index: u32 },
}

#[derive(Component)]
pub struct HealCastPiece {
    pub role: HealCastPieceRole,
    pub base_alpha: f32,
}

/// One leaf puffing off a glowing Nature hand, in the rig's frame.
#[derive(Component)]
pub struct HealCastLeaf {
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
}

/// What a Nature launch-burst mote looks like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HealCastBurstKind {
    /// An expanding water-ring sprite (`shockwavewater1`).
    WaterRing,
    /// A gold glow spark (`yellow_glow2/3`).
    GoldSpark,
}

/// One mote of the Nature cast-launch jet, in the rig's frame.
#[derive(Component)]
pub struct HealCastBurstMote {
    pub kind: HealCastBurstKind,
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
}

/// One particle of a [`HealCastKind::Shadow`] hand rig (graphical only): a
/// lick or one of the two rings of `shadow_precast_low_hand.m2`. It lives in
/// the world, as the client's do: born at the hand and left where it was
/// born. Its colour and alpha ride the emitter's palette (one material per
/// ramp step, shared), its size its scale.
#[derive(Component, Debug)]
pub struct HealCastShadowMote {
    /// The hand rig that emitted it; the particle goes with it.
    pub rig: Entity,
    /// Which of the model's three emitters it came from (0 lick, 1 green
    /// ring, 2 violet ring).
    pub emitter: usize,
    /// Where it was born, in the world.
    pub origin: Vec3,
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
    /// The palette step on the mesh now.
    pub step: usize,
}

/// The emission state of a [`HealCastKind::Shadow`] hand rig (graphical
/// only), beside its [`HealCastHand`].
#[derive(Component)]
pub struct HealCastShadowEmitter {
    /// Seconds the model has emitted: the rig's age while it loops or plays
    /// its cast kit, frozen once the kit ends.
    pub clock: f32,
    /// The hand's world position as last placed, so a particle born
    /// part-way through a frame is born where the hand was then.
    pub hand: Option<Vec3>,
    /// Particles emitted per emitter so far.
    pub emitted: [u32; 3],
    /// Each emitter's palette, one material per ramp step.
    pub palettes: [std::sync::Arc<[Handle<StandardMaterial>]>; 3],
    pub quad: Handle<Mesh>,
}

/// The cast body posture of a healer mid-heal (graphical only): the
/// primitive-rig approximation of the omni cast pair — ReadySpellOmni's
/// hands-raised loop leans the torso slightly BACK for the whole cast,
/// SpellCastOmni's release surges it forward as the launch flares. Lives on
/// the CASTER entity; the posture system derives its target from the live
/// [`HealCastHand`] rigs and writes the `VisualBody`'s rotation, snapping
/// back to identity (and removing itself) the frame no rig remains — an
/// interrupted Classic heal's body loop stops dead, no failure flourish.
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct HealCastPosture {
    /// Current eased torso pitch, radians (negative = leaning back).
    pub pitch: f32,
}

/// Visual effect for dispel spells - an expanding sphere burst at the target.
/// Spawned when a dispel successfully removes an aura, expands and fades over its lifetime.
#[derive(Component)]
pub struct DispelBurst {
    /// The entity that was dispelled (burst follows this target)
    pub target: Entity,
    /// The class of the dispeller (affects color: Priest = white/silver, Paladin = golden)
    pub caster_class: CharacterClass,
    /// Time remaining before despawn (seconds)
    pub lifetime: f32,
    /// Initial lifetime for fade calculation
    pub initial_lifetime: f32,
}

/// Visual effect for a successful dispel — a twisting ribbon that spirals up off
/// the dispelled combatant's head and fades. Distinct from `DispelBurst` (the
/// expanding sphere, still used by Master's Call): the ribbon's
/// unique silhouette + upward rise make it unmistakable as a cleanse and draw the
/// eye to *which* combatant lost a buff. Spawned only on a successful dispel.
#[derive(Component)]
pub struct DispelRibbon {
    /// The entity that was dispelled (ribbon anchors above this target's head)
    pub target: Entity,
    /// What took the aura off, which picks the ribbon's colour and anchor.
    pub source: RibbonSource,
    /// Time remaining before despawn (seconds)
    pub lifetime: f32,
    /// Initial lifetime for fade/rise progress
    pub initial_lifetime: f32,
    /// Spin accumulator (seconds) driving the ribbon's slow Y-axis rotation
    pub spin: f32,
}

/// What a [`DispelRibbon`] marks the removal by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RibbonSource {
    /// A dispeller's dispel, Purge or Devour Magic: the ribbon takes the
    /// dispeller's class colour (Priest = white/silver, Paladin = golden).
    Dispel(CharacterClass),
    /// The Medallion of the Alliance's break (AS-432): the client's gold
    /// `dispel_low_base.m2` ribbon on the wearer, held on its drawn body.
    Medallion,
}

/// A Medallion break the client draws (AS-432): spawned by
/// `spawn_medallion_breaks` as the use resolves, and read once by
/// `update_hard_cc_visuals`, which plays the broken crowd control's own end
/// as a scatter instead of its retract, and despawns it.
#[derive(Component, Clone, Debug, PartialEq)]
pub struct MedallionBreak {
    pub wearer: Entity,
    /// The crowd-control rigs whose end the break scatters.
    pub scatters: Vec<CcKind>,
}

/// Graphical-only state a [`DispelRibbon`] carries while it plays: the spark
/// sprite and this ribbon's own class-coloured spark material, plus the
/// emitter accumulator for the play-out stream off the fixed top end.
#[derive(Component)]
pub struct DispelRibbonRig {
    pub spark_mesh: Handle<Mesh>,
    pub spark_material: Handle<StandardMaterial>,
    /// Fractional sparks owed since the last one was emitted.
    pub emit_carry: f32,
    /// How many sparks this ribbon has emitted, seeding their scatter.
    pub emitted: u32,
}

/// One spark streaming off a playing-out dispel ribbon's top end. A transient,
/// unattached world particle: rises, shrinks, self-expires.
#[derive(Component)]
pub struct DispelSpark {
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
    pub radius: f32,
}

/// Visual effect for a polymorph transition — a cluster of pale cloud lobes that
/// puffs outward at the victim's torso. Spawned at BOTH the transform-in and the
/// restore, in the same style: the sim cannot distinguish an expiry from a damage
/// break, so one puff covers every direction.
///
/// Static by design — it carries the position it was spawned at rather than
/// following the victim, so it marks the point the transform happened instead of
/// dragging behind a fleeing sheep. Kept short-lived: polymorph breaks on ANY
/// damage, so a rapid apply-break pair must read as two distinct pops, not one
/// smear.
#[derive(Component)]
pub struct TransformPuff {
    /// World position the puff was spawned at (the victim's torso).
    pub position: Vec3,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the expand/fade curve.
    pub initial_lifetime: f32,
}

/// Visual effect for Psychic Scream — a self-centered expanding shadow burst
/// around the caster that conveys the AoE fear radius. Spawned on cast, expands
/// outward to roughly the scream radius and fades over its lifetime. Distinct
/// from `DispelBurst`: centered on the caster (not a dispelled target), larger
/// terminal scale, and shadow-violet to read as the Shadow-school AoE fear.
#[derive(Component)]
pub struct ScreamBurst {
    /// The caster — the burst follows this entity for its short life.
    pub caster: Entity,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the expand/fade curve.
    pub initial_lifetime: f32,
}

/// Flashy impact burst for Death Coil — a bright skull-green pop on the *target*
/// when the coil lands. Death Coil is often used as a point-blank self-peel
/// against melee (near-zero projectile travel), so the traveling sphere reads as
/// too subtle; this burst pops on the victim and is visible regardless of range.
/// Follows the target for its short life, starts as an intense flash, then
/// expands and fades. Distinct from `ScreamBurst` (caster-centered, violet) and
/// `DispelBurst` (small): target-centered, vivid green, with a hot initial flash.
#[derive(Component)]
pub struct DeathCoilBurst {
    /// The struck target — the burst follows this entity for its short life.
    pub target: Entity,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the expand/fade curve.
    pub initial_lifetime: f32,
}

/// Visual effect for Berserker Rage activation — the TBC-style flat black
/// "angry face" mask that flashes at the Warrior's head. Billboarded to the
/// camera, pops in with a scale overshoot, holds, then collapses. Spawned as a
/// bare marker by `process_berserker_rage` (headless-safe); the graphical
/// systems attach the textured quad and spawn the companion [`BerserkGlow`].
#[derive(Component)]
pub struct BerserkMask {
    /// The Warrior — the mask follows this entity's head for its short life.
    pub caster: Entity,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the pop/hold/collapse curve.
    pub initial_lifetime: f32,
}

/// Companion effect to [`BerserkMask`] — the hot red-orange emissive glow
/// behind the mask. Separate top-level entity (not a child) so both pieces use
/// the same flat follow-the-caster idiom as every other effect here. Spawned
/// by the graphical mask-spawn system only, never by combat code.
#[derive(Component)]
pub struct BerserkGlow {
    /// The Warrior — the glow follows this entity's head for its short life.
    pub caster: Entity,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for the pulse/fade curve.
    pub initial_lifetime: f32,
}

// ============================================================================
// Aura application — the shared family cue
// ============================================================================
//
// One brief, apply-moment band for every aura type whose application nothing
// else draws: the stat buffs (Arcane Intellect, the Mage armors, Power Word:
// Fortitude, the shouts, the Paladin auras), the Rogue's poison coating and
// every totem landing. Differentiated only by the aura's school tint and by
// polarity (a buff rises up the body, a debuff presses down it), so the NEXT
// aura of an existing type costs nothing and a new aura TYPE costs one arm in
// `AuraApplyRoute::for_aura`, which the compiler forces somebody to write.
//
// Graphical-only: detected off `ActiveAuras` transitions by
// `rendering/effects/aura_band.rs`, never spawned by core, so headless stays
// byte-identical by construction and every application path (pending auras,
// totem pulses, the Frost Trap zone, spawn-stamped poison) reaches the one
// classifier below.

/// What an aura's APPLICATION shows in the world — the single routing decision
/// for the shared [`AuraBand`] cue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AuraApplyRoute {
    /// The shared family cue: an [`AuraBand`] sweeps the bearer's body.
    Band,
    /// A bespoke effect already draws this type's application. The band stays
    /// off it so it never doubles a treatment that exists.
    Owned(AuraApplyOwner),
}

/// The bespoke effect that owns an aura type's application moment — the named,
/// reviewable suppression set for [`AuraBand`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AuraApplyOwner {
    /// Root crystals / web sheet / bark roots and the stun whirl
    /// (`hard_cc.rs`, the roots in `druid_control.rs`).
    HardCc,
    /// Cyclone's funnel of cloud bands and its lifted, spinning victim
    /// (`druid_control.rs`). The funnel builds from the ground up the moment
    /// the aura lands, so a rising band would only double it.
    CycloneFunnel,
    /// Fear shroud, apply flash and flee run (`fear.rs`).
    FearShroud,
    /// Sheep body swap and transform puffs (`polymorph.rs`).
    Polymorph,
    /// Freezing Trap's ice block (`traps.rs`), spawned by the trap's
    /// trigger and kept while its victim holds the incapacitate NAMED
    /// [`FREEZING_TRAP_AURA`]. An incapacitate by any other name raises no
    /// band and no block; Repentance's is [`AuraApplyOwner::Repentance`].
    IceBlock,
    /// The shields: the client cards of Power Word: Shield, Divine Shield
    /// and Ice Barrier (`shield.rs`), and Weakened Soul, which only ever
    /// lands WITH Power Word: Shield.
    Shields,
    /// Berserker Rage's mask (`berserk.rs`).
    BerserkMask,
    /// Curse of Weakness / Curse of Tongues apply apparitions — the only
    /// sources of these two types (`warlock_dots.rs`).
    CurseApparition,
    /// The DoT layer: Corruption / Unstable Affliction / Curse of Agony apply
    /// bursts and the Rend / Serpent Sting drips (`warlock_dots.rs`,
    /// `affliction.rs`). Per-DoT coverage inside that layer is the DoT
    /// family's own audit.
    DotLayer,
    /// Mortal Wounds: the debuff lands on a hit whose impact is already drawn
    /// (Mortal Strike's flourish, Aimed Shot's impact), and its tell is the
    /// heal fracture at the moment it bites (`mortal_wounds.rs`).
    MortalWounds,
    /// An interrupt's lockout: the victim's casting orb sputters
    /// (`casting_orbs.rs`).
    InterruptSputter,
    /// Unstable Affliction's dispel backlash burst (`affliction.rs`): the
    /// owner of the Silence TYPE, and so of the backlash's silence, which is
    /// named after the DoT. Priest Silence is the other source; its instance
    /// is routed by name to [`AuraApplyOwner::SilenceBreath`].
    BacklashBurst,
    /// Priest Silence: the breath at the victim's mouth while it holds
    /// (`silence_breath.rs`, AS-357), whose inhale is its application. Owned
    /// per aura NAME ([`SILENCE_AURA`]), because its type is the backlash's.
    SilenceBreath,
    /// Shadow Sight: the orb pickup animation (`shadow_sight` orbs).
    ShadowSightOrb,
    /// The slow family — movement slows and Frost Armor's paired attack-speed
    /// chill (`slow_ring.rs`). The bind ring and scuff draw the STATE while the
    /// victim moves; the apply moment is the hit a slow rides on (the bolt or
    /// arrow impact, the swing into Frost Armor, the Frost Trap zone's decal),
    /// plus Crippling Poison's landing, which has no hit of its own and plays
    /// the weapon poison cloud (`poison_landing.rs`). A band
    /// here would double every one of those impacts. (Aftermath's slow is
    /// drawn by the ring too, but its apply moment is a named landing of its
    /// own, so it routes [`AuraApplyOwner::AuraLanding`].)
    SlowRing,
    /// A named aura whose LANDING has its own one-shot: Rejuvenation's ribbon
    /// swirl and Mark of the Wild's glyph (`druid_heals.rs`), Shadow Word:
    /// Pain's dark hit (`shadow_word_pain.rs`), the Paladin talent one-shots
    /// (`paladin_oneshots.rs`), the empowered ground flash of Amplify
    /// Curse and Shadow Trance (`empowered_flash.rs`), Touch of Shadow's
    /// sacrifice triad (`demonology_landings.rs`), Aftermath's fire hit
    /// (`aftermath.rs`), Vampiric Embrace's dust implosion
    /// (`vampiric_embrace.rs`), Inner Focus's converging comets
    /// (`inner_focus.rs`) and Blessed Recovery's amber rings
    /// (`blessed_recovery.rs`). Owned per aura
    /// NAME, not per type — see [`AuraApplyRoute::for_instance`] — because
    /// their types are shared with auras that keep the band (Healing Stream's
    /// HoT, Power Word: Fortitude). Lifebloom is not here: its pulse starts a
    /// beat after it lands, so the band is its only application cue.
    AuraLanding,
    /// Guardian Spirit: the halo and wings over the bearer's shoulders, whose
    /// own onset is its application (`guardian_spirit.rs`). Owned per aura
    /// NAME, both the face and its rider, because their types
    /// (`HealingReceivedIncrease`, `KillingBlowSave`) are the damage
    /// pipeline's, which any later user meets on the band.
    GuardianSpirit,
    /// Vengeance: the pale-blue glow on both of the Paladin's hands, whose
    /// onset is its application (`vengeance.rs`, AS-377). Owned per aura
    /// NAME, because its type (`DamageDealtIncrease`) is the damage
    /// pipeline's, which any other user meets on the band.
    VengeanceHands,
    /// Repentance (AS-378): the gold impact at the victim's chest as it lands,
    /// then the violet head swirl for as long as the incapacitate holds
    /// (`repentance.rs`). Owned per aura NAME, because its type
    /// (`Incapacitate`) is Freezing Trap's, whose ice block it never draws.
    Repentance,
    /// Cheat Death's damage cut: the skull over the Rogue's head and the
    /// ghost-fire round it, raised by the save itself (`cheat_death.rs`).
    /// Owned per aura NAME, because its type (`DamageTakenReduction`) is
    /// shared with auras that keep the band (Devotion Aura).
    CheatDeath,
    /// Divine Protection: the red-gold globe at the Paladin's chest, whose
    /// onset (with the instant Holy hand flash) is its application
    /// (`divine_protection.rs`, AS-376). Owned per aura NAME, because its type
    /// (`DamageTakenReduction`) is the damage pipeline's, which any other user
    /// meets on the band.
    DivineProtectionGlobe,
    /// Shadow Dance: the dark-red shadow state on the Rogue's chest for the
    /// whole window, thinning and flickering over its last 1.5 s
    /// (`shadow_dance.rs`, AS-368). Owned by TYPE: `ShadowDance` has no other
    /// user.
    ShadowDanceState,
    /// Power Infusion: the electric crackle at the ally's chest for the
    /// buff's life (`discipline_states.rs`, AS-353). Owned per aura NAME,
    /// because its type (`SpellPowerIncrease`) is shared with auras that
    /// keep the band (Flametongue Totem's pulse).
    InfusionCrackle,
    /// Pain Suppression: the gold-and-teal shell in front of the ally for the
    /// buff's life (`discipline_states.rs`, AS-353). Owned per aura NAME,
    /// because its type (`DamageTakenReduction`) is shared with auras that
    /// keep the band (Devotion Aura).
    SuppressionShell,
    /// Expose Armor: the shield crest over the victim's head that glints
    /// gold and cracks blue, fired at the backhand's contact
    /// (`expose_armor.rs`, AS-366). Owned per aura NAME, because its type
    /// (`ArmorPercentReduction`) is the damage pipeline's, which any other
    /// user meets on the band.
    ExposeArmorCrest,
    /// Hemorrhage's wound (AS-367): the bleed spray at the victim's chest on
    /// every hit that lands it, fresh or a refresh of its stacks
    /// (`bleed_spray.rs`, fired off the strike by `instant_ability.rs`).
    /// Owned per aura NAME, because its type (`DamageTakenIncrease`) is the
    /// damage pipeline's, which any other user meets on the band.
    BleedSpray,
    /// The trinket one-shots (AS-433): Talisman of Ephemeral Power's runes,
    /// Earthstrike's wolf glyph, Kiss of the Spider's ring and the Dragonspine
    /// Trophy's fire, each played as its buff lands
    /// (`trinket_oneshots.rs`). Owned per aura NAME
    /// ([`TrinketOneShotKind::for_aura`]), because their types are shared with
    /// buffs that keep the band.
    TrinketOneShot,
    /// An aura whose whole visual is its buff-bar icon: nothing in the world,
    /// not even the band. Darkmoon Card: Blue Dragon's proc
    /// ([`is_blue_dragon`]), by the user's AS-338 ruling ("icon only";
    /// `docs/design/2026-10-29-trinket-effects-client-data.md`, *Rulings*).
    /// Owned per aura NAME, because its type (`ManaRegenIncrease`) is shared
    /// with buffs that keep the band.
    IconOnly,
}

impl AuraApplyRoute {
    /// Route one aura INSTANCE's application: Repentance's incapacitate is
    /// owned by its impact and head swirl ([`REPENTANCE_AURA`]), a named aura
    /// with a bespoke landing ([`AuraLandingKind::for_aura`]) by that,
    /// Guardian Spirit by its state ([`GUARDIAN_SPIRIT_AURA`]), Vengeance by
    /// its hands ([`VENGEANCE_AURA`]), Cheat Death by its save
    /// ([`CHEAT_DEATH_NAME`]), Divine Protection by its globe
    /// ([`DIVINE_PROTECTION_AURA`]), Power Infusion by its crackle
    /// ([`POWER_INFUSION_AURA`]), Pain Suppression by its shell
    /// ([`PAIN_SUPPRESSION_AURA`]), Priest Silence by its breath
    /// ([`SILENCE_AURA`]), Expose Armor by its crest
    /// ([`EXPOSE_ARMOR_AURA`]), Hemorrhage by its strike's bleed spray
    /// ([`HEMORRHAGE_AURA`]), the four trinket buffs by their one-shots
    /// ([`TrinketOneShotKind::for_aura`]) and Blue Dragon's proc by its icon
    /// alone ([`is_blue_dragon`]); every other aura routes by its type
    /// ([`Self::for_aura`]). The renderers ask this — the band, and the
    /// Repentance swirl to find its incapacitate.
    pub fn for_instance(aura_type: AuraType, name: &str) -> Self {
        if aura_type == AuraType::Incapacitate && name == REPENTANCE_AURA {
            AuraApplyRoute::Owned(AuraApplyOwner::Repentance)
        } else if AuraLandingKind::for_aura(aura_type, name).is_some() {
            AuraApplyRoute::Owned(AuraApplyOwner::AuraLanding)
        } else if name == GUARDIAN_SPIRIT_AURA {
            AuraApplyRoute::Owned(AuraApplyOwner::GuardianSpirit)
        } else if is_vengeance(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::VengeanceHands)
        } else if name == CHEAT_DEATH_NAME {
            AuraApplyRoute::Owned(AuraApplyOwner::CheatDeath)
        } else if is_divine_protection(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::DivineProtectionGlobe)
        } else if is_power_infusion(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::InfusionCrackle)
        } else if is_pain_suppression(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::SuppressionShell)
        } else if is_silence_breath(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::SilenceBreath)
        } else if is_expose_armor(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::ExposeArmorCrest)
        } else if is_hemorrhage(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::BleedSpray)
        } else if TrinketOneShotKind::for_aura(aura_type, name).is_some() {
            AuraApplyRoute::Owned(AuraApplyOwner::TrinketOneShot)
        } else if is_blue_dragon(aura_type, name) {
            AuraApplyRoute::Owned(AuraApplyOwner::IconOnly)
        } else {
            Self::for_aura(aura_type)
        }
    }

    /// Route an aura type's application.
    ///
    /// **EXHAUSTIVE on purpose — never add a `_ =>` arm.** A new aura type must
    /// be SEEN here and given an answer: the band, or a named bespoke owner. A
    /// wildcard would quietly file variant N+1 under one of
    /// those, and a silent aura application is exactly the defect this router
    /// exists to end. Pinned as a set equality over [`AuraType::ALL`] by
    /// `tests/aura_band_visual_probes.rs`.
    pub fn for_aura(aura: AuraType) -> Self {
        match aura {
            AuraType::MaxHealthIncrease
            | AuraType::MaxManaIncrease
            | AuraType::AttackPowerIncrease
            | AuraType::AttackPowerReduction
            | AuraType::DamageTakenReduction
            | AuraType::SpellResistanceBuff
            | AuraType::ArmorIncrease
            | AuraType::CritChanceIncrease
            | AuraType::ManaRegenIncrease
            | AuraType::LockoutDurationReduction
            | AuraType::FrostArmorBuff
            | AuraType::WeaponPoison
            | AuraType::SpellPowerIncrease
            | AuraType::HealingOverTime
            | AuraType::WindfuryBuff
            | AuraType::AttackSpeedIncrease
            | AuraType::NextCast => AuraApplyRoute::Band,

            // The damage-pipeline modifiers (AS-408) have no bespoke apply
            // treatment yet: the family cue draws each, buff or debuff by
            // its hostility. Their users' visual cards (AS-333..337) own any
            // bespoke one.
            AuraType::DamageTakenIncrease
            | AuraType::DamageDealtIncrease
            | AuraType::ArmorPercentIncrease
            | AuraType::ArmorPercentReduction
            | AuraType::DamageTransfer
            | AuraType::TriggeredAbsorb
            | AuraType::KillingBlowSave
            | AuraType::HealingReceivedIncrease
            | AuraType::DamageReflect => AuraApplyRoute::Band,

            // A leech mark by any other name keeps the family cue, drawn as a
            // debuff; Vampiric Embrace's is owned by its NAMED landing, the
            // dust implosion (`for_instance`, AS-357).
            AuraType::LeechMark => AuraApplyRoute::Band,

            // Aura Mastery's immunity is owned by its NAMED landing, the ward
            // on the Paladin (`for_instance`, AS-374); an unnamed one keeps
            // the family cue.
            AuraType::SilenceInterruptImmunity => AuraApplyRoute::Band,

            // Travel Form has no bespoke apply treatment of its own, so the
            // family cue draws it.
            AuraType::TravelForm => AuraApplyRoute::Band,
            AuraType::Cyclone => AuraApplyRoute::Owned(AuraApplyOwner::CycloneFunnel),

            AuraType::Root | AuraType::Stun => AuraApplyRoute::Owned(AuraApplyOwner::HardCc),
            AuraType::Fear => AuraApplyRoute::Owned(AuraApplyOwner::FearShroud),
            AuraType::Polymorph => AuraApplyRoute::Owned(AuraApplyOwner::Polymorph),
            AuraType::Incapacitate => AuraApplyRoute::Owned(AuraApplyOwner::IceBlock),
            AuraType::Absorb | AuraType::DamageImmunity | AuraType::WeakenedSoul => {
                AuraApplyRoute::Owned(AuraApplyOwner::Shields)
            }
            AuraType::FearImmunity => AuraApplyRoute::Owned(AuraApplyOwner::BerserkMask),
            AuraType::DamageReduction | AuraType::CastTimeIncrease => {
                AuraApplyRoute::Owned(AuraApplyOwner::CurseApparition)
            }
            AuraType::DamageOverTime => AuraApplyRoute::Owned(AuraApplyOwner::DotLayer),
            AuraType::HealingReduction => AuraApplyRoute::Owned(AuraApplyOwner::MortalWounds),
            AuraType::SpellSchoolLockout => AuraApplyRoute::Owned(AuraApplyOwner::InterruptSputter),
            // The backlash's silence; Priest Silence's is routed by its name
            // to its breath (`for_instance`).
            AuraType::Silence => AuraApplyRoute::Owned(AuraApplyOwner::BacklashBurst),
            AuraType::ShadowSight => AuraApplyRoute::Owned(AuraApplyOwner::ShadowSightOrb),
            // Shadow Dance's window: its state on the Rogue is its landing.
            AuraType::ShadowDance => AuraApplyRoute::Owned(AuraApplyOwner::ShadowDanceState),

            AuraType::MovementSpeedSlow | AuraType::AttackSpeedSlow => {
                AuraApplyRoute::Owned(AuraApplyOwner::SlowRing)
            }
        }
    }
}

/// Which way an [`AuraBand`] sweeps. DERIVED from the sim's own exhaustive
/// hostility classifier ([`AuraType::is_hostile_effect`]) — polarity has one
/// correct answer per type, so it is never restated here.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AuraBandPolarity {
    /// A beneficial aura: the band rises from the feet past the crown, opening.
    Buff,
    /// A hostile aura: the band presses down from the crown to the feet,
    /// tightening.
    Debuff,
}

impl AuraBandPolarity {
    pub fn of(aura: AuraType) -> Self {
        if aura.is_hostile_effect() {
            AuraBandPolarity::Debuff
        } else {
            AuraBandPolarity::Buff
        }
    }
}

/// The aura-application cue: one soft ring that sweeps the bearer's body once,
/// tinted by the aura's school. Graphical-only (spawned by the renderer's
/// `detect_aura_applications`, never by core).
#[derive(Component, Clone, Debug)]
pub struct AuraBand {
    /// The unit the aura landed on — the band follows it.
    pub target: Entity,
    pub polarity: AuraBandPolarity,
    /// Seconds since the band was born.
    pub age: f32,
    /// Whether the bearer is a pet (smaller body, lower centre).
    pub is_pet: bool,
    /// The band's colour (the aura's school, or the neutral tint).
    pub tint: Color,
}

// ============================================================================
// Warlock DoT aura visuals (Corruption / Curse of Agony / Unstable Affliction)
// ============================================================================
//
// Aura-keyed state visuals from the measured Classic client data
// (`docs/design/2026-09-06-warlock-dot-client-data.md`) plus the authored UA
// redesign. All graphical-only: detected off `ActiveAuras`, never spawned by
// core, so headless stays byte-identical by construction. Systems live in
// `rendering/effects/warlock_dots.rs`.

/// Which shared apply-moment burst a [`DotApplyBurst`] plays. Corruption and
/// Unstable Affliction share ONE apply visual (client kit 117 — the
/// green→violet shadow ring + spark burst); Curse of Agony's apply is the
/// skull apparition, its own rig.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotApplyKind {
    /// Kit 117: expanding shadow ring + green/violet spark burst at the chest.
    /// Played verbatim for both Corruption and Unstable Affliction (the client
    /// gives UA no apply identity of its own — same SpellVisual 381).
    ShadowRing,
}

/// A one-shot Warlock-DoT apply burst playing on the victim (graphical only,
/// self-expiring). Spawned by the aura detector on the apply transition.
#[derive(Component)]
pub struct DotApplyBurst {
    /// The victim — the burst tracks it for its short life.
    pub target: Entity,
    pub kind: DotApplyKind,
    pub age: f32,
    /// Fractional sparks owed since the last one was emitted.
    pub spark_carry: f32,
    /// Sparks emitted so far — seeds the deterministic scatter.
    pub emitted: u32,
}

/// Corruption's persistent aura-state rig (client kit 535): the DARKENING
/// alpha-blend shroud over the victim's head/torso, re-blooming every
/// `PULSE_PERIOD`, plus murk-green swelling wisps and a green mote fizz.
/// Lives from aura-apply to aura-expire/dispel/death — no end flourish.
#[derive(Component)]
pub struct CorruptionShroudRig {
    /// The corrupted victim the rig follows.
    pub target: Entity,
    pub age: f32,
    /// Fractional wisps owed since the last one was emitted.
    pub wisp_carry: f32,
    /// Fractional fizz motes owed since the last one was emitted.
    pub fizz_carry: f32,
    /// Pieces emitted so far — seeds the deterministic scatter.
    pub emitted: u32,
}

/// Which Warlock curse an apparition belongs to. The client gives all three
/// curses a one-shot on-victim apparition at apply and (for Agony and
/// Weakness) nothing afterwards; the per-curse constants live in the
/// `CURSE_APPARITIONS` table in `rendering/effects/warlock_dots.rs`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CurseKind {
    /// Red-shell, yellow-core skull above the head (client kit 884).
    Agony,
    /// Violet skull-and-bone with a green core glow, above the head
    /// (client kit 719 — `curseofmannoroth_head.m2`; the filenames in this
    /// family lie, the kit joins do not).
    Weakness,
    /// Magenta-violet rune circle at the chest (client kit 503).
    Tongues,
}

impl CurseKind {
    /// Every curse, in table order — the detector and cleanup iterate this.
    pub const ALL: [CurseKind; 3] = [CurseKind::Agony, CurseKind::Weakness, CurseKind::Tongues];

    /// This curse's bit in [`CurseApparitionsFired`].
    pub fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// A curse's apply-only apparition on the victim, self-expiring at the end of
/// its spec's envelope. NOTHING follows for the rest of the curse — the
/// era-faithful behaviour for Agony and Weakness alike (see
/// `CURSE_SUSTAIN_WHISPER`).
#[derive(Component)]
pub struct CurseApparitionRig {
    /// The cursed victim the apparition plays on.
    pub target: Entity,
    /// Which curse's spec drives the envelope, palette and emitters.
    pub curse: CurseKind,
    pub age: f32,
    /// Fractional sparks/rune motes owed since the last one was emitted.
    pub spark_carry: f32,
    /// Fractional falling glow motes owed since the last one was emitted
    /// (Curse of Agony only — no other curse kit has a downward emitter).
    pub fall_carry: f32,
    /// Fractional swelling blooms owed since the last one was emitted.
    pub bloom_carry: f32,
    /// Pieces emitted so far — seeds the deterministic scatter.
    pub emitted: u32,
}

/// Latch on a CURSED combatant recording which curses' apparitions have
/// already fired for the current application, one bit per [`CurseKind`]. The
/// apparitions are apply-only, so this — not a live rig — is what stops the
/// detector re-firing every frame. A bit is cleared when its curse leaves the
/// victim, so a fresh curse fires a fresh apparition.
#[derive(Component, Default)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct CurseApparitionsFired {
    /// Bitmask over [`CurseKind::bit`].
    pub fired: u8,
}

/// Unstable Affliction's authored aura state (the client gives UA no identity
/// of its own): an additive violet torso glow pulsing at `UA_PULSE_PERIOD`
/// with a nervous flicker, discharging a crackle of jagged violet bolts and a
/// bright pop every `UA_CRACKLE_PERIOD`. Lives from aura-apply to
/// expire/dispel/death.
#[derive(Component)]
pub struct UaStateRig {
    /// The afflicted victim the rig follows.
    pub target: Entity,
    pub age: f32,
    /// Index of the last crackle cycle whose bolts were spawned, so each
    /// discharge fires exactly once. `u32::MAX` before the first.
    pub last_crackle_cycle: u32,
}

/// What a flat piece of a Warlock-DoT rig is — picks its animation arm.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DotSpriteRole {
    /// The apply burst's expanding shadow ring (a flat torus, never
    /// billboarded — it lies in the ground plane at chest height).
    ShadowRing,
    /// Corruption's darkening shroud shell (a 3D capsule, never billboarded).
    ShroudShell,
    /// The skull's cranium sphere (3D, not billboarded).
    SkullCranium,
    /// The skull's jaw sphere (3D, not billboarded).
    SkullJaw,
    /// One of the skull's dark eye sockets (3D, alpha-blend dark — reads as a
    /// hole in the additive shell).
    SkullEye,
    /// The skull's core glow behind the shell (billboarded quad) — yellow for
    /// Curse of Agony, green for Curse of Weakness.
    SkullCore,
    /// Curse of Weakness's bone beside the skull (a 3D capsule; the client's
    /// `bone_purple` submesh, the silhouette that tells CoW from CoA).
    SkullBone,
    /// One of Curse of Tongues' flat horizontal rune discs (a torus lying in
    /// the ground plane at chest height — never billboarded).
    RuneDisc,
    /// One of Curse of Tongues' upright glyph tablets standing on the rune
    /// ring, facing outward (oriented quad, not billboarded — its radial pose
    /// IS what makes the ring read as a ring).
    RuneTablet,
    /// UA's violet torso glow (billboarded quad).
    UaGlow,
    /// UA's crackle pop — the bright violet flash that must read through
    /// Corruption's shroud when stacked (billboarded quad).
    CracklePop,
    /// One segment of a jagged UA crackle bolt (oriented quad, not
    /// billboarded — its kinked world pose IS the jag).
    CrackleBolt,
}

/// A non-mote piece of a Warlock-DoT rig.
#[derive(Component)]
pub struct DotSprite {
    pub role: DotSpriteRole,
    /// Full-size radius in yards (for bolt segments: the segment length).
    pub radius: f32,
    pub base_alpha: f32,
    /// Seconds this piece stays alive, or `f32::INFINITY` to live with the
    /// rig. Bolt segments and pops use it to die between discharges.
    pub life: f32,
    /// Seconds lived (only meaningful for finite-life pieces).
    pub age: f32,
}

/// What an emitted Warlock-DoT mote looks like — picks material and fade arm.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotMoteKind {
    /// Apply-burst spark: green→violet→near-black over its life.
    ApplySpark,
    /// Corruption fizz: a small green mote streaming upward off the victim.
    Fizz,
    /// Curse apparition star spark, shrinking (CoA's red-orange `red_star2`
    /// crackle and CoW's green `starflash_grey`/`star5a` pair — same track,
    /// the rig's material carries the palette).
    SkullSpark,
    /// CoA glow mote sinking down over the victim's face/chest.
    SkullFall,
    /// Curse of Tongues rune mote: a slow, near-static violet mote shrinking
    /// off the chest sigil (client `aurarune_a`).
    RuneMote,
}

/// What an emitted Warlock-DoT wisp looks like — picks its scale/colour/alpha
/// tracks. Wisps are the pieces that GROW over their life (and so must fade
/// by alpha, not by shrinking), which is why each carries its own material.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotWispKind {
    /// Corruption's murk: near-black green swelling to sickly yellow-green
    /// (client kit 535, `clouds8x8fade`).
    CorruptionMurk,
    /// Curse of Weakness's violet bloom swelling around the skull (client kit
    /// 719, the additive `toonsmoke16` pair).
    CurseBloom,
    /// Curse of Tongues' rune glow: near-black swelling to violet (client kits
    /// 502/503, `genericglow_black`).
    RuneGlow,
}

/// One emitted mote of a Warlock-DoT rig, in the rig's local frame.
#[derive(Component)]
pub struct DotMote {
    pub kind: DotMoteKind,
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
    /// Full-size radius, yards.
    pub size: f32,
}

/// One swelling wisp: drifts slowly and GROWS over its life while its colour
/// ramps along its kind's track. Carries its own material so the ramp can be
/// written per-wisp (a growing piece cannot fade by shrinking the way the
/// shared-material motes do).
#[derive(Component)]
pub struct DotWisp {
    pub kind: DotWispKind,
    pub velocity: Vec3,
    pub age: f32,
    pub life: f32,
    /// Pet-stature multiplier baked at spawn so a wisp on a Felhunter grows
    /// to pet proportions.
    pub stature: f32,
}

/// Shared graphical assets a Warlock-DoT rig carries: the unit quad and the
/// rig's shared mote materials (motes fade by SHRINKING, so one material
/// serves every mote of a kind — per-mote materials are reserved for pieces
/// whose COLOR ramps individually, i.e. wisps).
#[derive(Component)]
pub struct WarlockDotRigAssets {
    pub quad: Handle<Mesh>,
    /// Apply sparks / Corruption fizz / CoA star sparks, per rig kind.
    pub mote_material: Handle<StandardMaterial>,
    /// CoA falling glow motes; clones `mote_material` on other rigs.
    pub extra_material: Handle<StandardMaterial>,
    /// The shared soft radial-falloff sprite, carried on the rig because
    /// per-wisp materials are built in the animate system (which never sees
    /// `DotAssets`). An untextured additive quad has a hard edge — the
    /// round-2 "chunky green blocks" finding.
    pub soft_dot: Handle<Image>,
}

/// Affliction family for DoT drip indicators. The drip color is game
/// language, not per-ability decoration: green = poison, red = bleed.
#[derive(Component, Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum DripKind {
    /// Green drips — Serpent Sting today; future rogue poisons join the table.
    Poison,
    /// Red drips — Rend and Rupture; a future Garrote joins the table.
    Bleed,
}

/// Continuous drip emitter attached (logically) to a combatant carrying a
/// mapped DoT. One emitter per (target, kind); spawns falling `DotDrip`
/// particles on an interval until the mapped aura is gone.
#[derive(Component)]
pub struct DotDripEmitter {
    /// The afflicted combatant the drips fall from.
    pub target: Entity,
    /// Which affliction family (and therefore color) this emitter renders.
    pub kind: DripKind,
    /// Seconds accumulated toward the next drip spawn.
    pub spawn_accumulator: f32,
    /// Count of drips spawned — doubles as the jitter seed.
    pub drips_spawned: u32,
}

/// One falling drop spawned by a `DotDripEmitter`. Mirrors `FlameParticle`:
/// constant velocity, shrink over lifetime, despawn at zero.
#[derive(Component)]
pub struct DotDrip {
    /// Which affliction family — picks the drop color at visual-spawn time.
    pub kind: DripKind,
    /// Velocity vector (primarily downward).
    pub velocity: Vec3,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for shrink calculation.
    pub initial_lifetime: f32,
}

/// Visual effect spawned on the dispeller the frame UA backlash fires.
/// Distinct from `DispelBurst`: ~2x particle count, dark-violet shadow color,
/// snappier 0.3s lifetime — reads as "impact" rather than "sparkle".
#[derive(Component)]
pub struct BacklashBurst {
    /// The dispeller entity that took the backlash.
    pub target: Entity,
    /// Time remaining before despawn (seconds).
    pub lifetime: f32,
    /// Initial lifetime for fade calculation.
    pub initial_lifetime: f32,
}

/// Drives a subtle vertical bob on combatant/pet capsules while they are moving.
/// `phase` advances by horizontal distance traveled, so slowed units bob slowly
/// and stationary units do not bob at all.
///
/// Lives on the SIM entity (it needs that entity's post-movement XZ), but the bob
/// it drives is written to the [`VisualBody`] child — see that type for why.
#[derive(Component)]
pub struct WalkAnim {
    pub phase: f32,
    pub previous_xz: Vec2,
    /// Seconds since the sim last moved this unit. The sim steps positions in
    /// FixedUpdate, so at render rates above the tick rate every other frame
    /// sees zero movement — treating those frames as "idle" snapped the bob
    /// offset to rest and back every frame, strobing the body and anything
    /// attached to it. Idle is declared only after this exceeds a real pause
    /// (~0.1s), so the bob holds its height between ticks.
    pub idle_time: f32,
    /// The gait's CURRENT contribution to the [`VisualBody`] child's local Y,
    /// owned and rewritten by `apply_gait_offset` every frame.
    ///
    /// The body's Y is now composed — `rest_y + body_offset + flinch` (see
    /// [`HitFlinch`]) — so the gait can no longer recover its own contribution
    /// by reading the transform back: what it would read includes the dip. The
    /// settle-to-idle ease is the one place that used to do exactly that, so
    /// the channel it eases is kept here instead. Equivalent to the read-back
    /// whenever no flinch is live, which is why the composition did not move
    /// any existing gait.
    pub body_offset: f32,
}

/// The rendered body of a combatant or pet: a CHILD entity carrying `Mesh3d`,
/// `MeshMaterial3d` and [`OriginalMesh`], with a local `Transform` relative to
/// its parent.
///
/// **This exists to keep graphical animation out of the simulation's state.**
/// Gameplay range checks use `Vec3::distance`, which includes `y`. The walk bob,
/// the death sink and the victory bounce all used to write `translation.y`
/// directly on the combatant entity, so a ±0.10 visual bob perturbed real range
/// checks and a seed stopped reproducing between the client and headless (see
/// `docs/design/2026-08-01-nagrand-camp-handoff.md` §3.3). Those animations now
/// write this child's LOCAL transform, which nothing in the simulation reads.
///
/// The parent's `Transform` is therefore the unit's logical position, written
/// only by simulation systems. Keep it that way: a graphical system that needs
/// to move a unit visually should move its `VisualBody`, never its parent.
///
/// `rest_y` is the child's neutral local height — the offset that makes the mesh
/// sit correctly on the ground given wherever the sim puts the parent. It is not
/// always 0: pets spawn at the `y` headless uses (0.75) so the two modes agree,
/// while the pet capsule is tuned to render lower.
#[derive(Component)]
pub struct VisualBody {
    pub rest_y: f32,
}

/// Which weapon model a [`WeaponSocket`] holds. Decides the art (a glTF asset,
/// or the primitives a staff is built from), the mount pose, and the swing
/// arc. Chosen from the equipped item's weapon type by `weapon_model` in
/// `play_match/mod.rs`, where the items drawn with a stand-in silhouette are
/// named.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WeaponKind {
    TwoHandAxe,
    Dagger,
    Bow,
    Mace,
    Shield,
    /// A caster's wand: held raised between shots and flicked per shot, never
    /// swung. The client's wand autos animate as `HoldThrown` -> `AttackThrown`
    /// (see the AS-132 client-data doc §4), which is why this is its own kind
    /// rather than a re-skinned melee weapon.
    Wand,
    /// A two-handed staff: a long wooden haft with a knob at the head, built
    /// from primitives (`staff_parts` in `play_match/mod.rs`). Held and swung
    /// like the two-hand axe — only the silhouette differs.
    Staff,
}

/// Which hand a [`WeaponSocket`] occupies, and which hand an
/// [`AutoAttackSwing`] came from. The sim swings each hand on its own timer
/// (`attack_timer` / `offhand_timer`), so a dual-wielder's daggers each follow
/// their own hand's swings rather than taking turns. A Hunter carrying melee
/// weapons holds two main-hand models — its bow on `attack_timer` and its blade
/// on `melee_timer` — told apart by their [`WeaponSet`]. The Paladin's shield
/// is held statically.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WeaponHand {
    Main,
    Off,
}

/// A weapon held by a combatant: a child of the [`VisualBody`] carrying a glTF
/// `SceneRoot`, or for a [`WeaponKind::Staff`] the primitive meshes it is
/// built from as its own children. Purely graphical — spawned only by the
/// graphical `spawn_combatant` path, so headless never sees one.
///
/// The swing animation writes this entity's LOCAL `Transform` every frame
/// (never the sim parent's — see [`VisualBody`]). `rest` is the mount pose the
/// weapon returns to between swings; `release_t` is the seconds elapsed in the
/// current release stroke (`None` when no release is playing), set by the
/// swing-signal consumer when an auto-attack actually lands; `aim` is the
/// world-space point the current/last swing was aimed at, captured at the hit
/// frame so a dead or despawned target cannot orphan the stroke.
#[derive(Component)]
pub struct WeaponSocket {
    pub kind: WeaponKind,
    pub hand: WeaponHand,
    /// The sim combatant holding this weapon (NOT the `VisualBody` parent).
    pub owner: Entity,
    pub rest: Transform,
    pub release_t: Option<f32>,
    pub aim: Vec3,
    /// Smoothed aim correction, as a yaw angle LOCAL to the owner's facing
    /// (radians). The weapon is rigid to the body — when the body turns, the
    /// weapon turns with it instantly — and this angle eases toward the
    /// target bearing at a bounded rate. Smoothing in world space instead
    /// made the compensation sweep the weapon around the body every time the
    /// parent's tick-quantized facing snapped, which read as flashing while
    /// units moved.
    pub yaw_local: f32,
    /// The owner's facing yaw last frame. Large one-frame facing jumps
    /// (gate-open first move, a hard target switch) are absorbed into
    /// `yaw_local` so the weapon holds its world bearing through the snap and
    /// then eases to the new aim, instead of whipping around with the body.
    pub prev_owner_yaw: f32,
    /// Smoothed windup parameter (0 to -1). The raw value is discontinuous
    /// while chasing: an overdue attack timer pins it at full windup the
    /// moment the target enters reach and drops it to rest the moment it
    /// leaves, which strobes the pose every few frames during pursuit.
    /// Easing at a bounded rate turns that into a deliberate raise/lower.
    pub windup_s: f32,
    /// Which named stroke the current release is playing. `Auto` between
    /// strokes and for every ordinary auto-attack; set alongside `release_t`
    /// by `consume_instant_ability_signals` for a signature ability, and reset
    /// to `Auto` when that stroke expires. Selects both the timing profile and
    /// the arc SHAPE in `animate_weapon_swings`.
    pub swing_style: SwingStyle,
    /// The swinging hand's effective attack interval, captured when the
    /// current auto-attack stroke began. An auto's stroke timing scales with
    /// it (`weapon_stroke_profile`); freezing it at the hit keeps a slow that
    /// lands mid-stroke from re-timing the stroke already playing. Ignored by
    /// signature styles, whose timing belongs to the ability.
    pub stroke_interval: f32,
    /// The swing parameter this socket last rendered at, published by
    /// `animate_weapon_swings` for `animate_body_lean` to consume.
    ///
    /// The body lean must be driven by the SAME value as the weapon or the two
    /// desync, and recomputing it would mean duplicating the windup
    /// eligibility gates, the easing and the release timing. Written once per
    /// frame by the swing animation; read-only everywhere else.
    pub last_s: f32,
}

/// Which weapon set a [`WeaponSocket`] belongs to, for a combatant that holds
/// two — a Hunter carrying melee weapons beside its bow — and so shows only one
/// set at a time. A socket without this component is always shown.
///
/// The rule, applied by `animate_weapon_swings`: the melee weapons come out
/// when the owner's target comes within melee reach (the melee windup band,
/// where its melee swing is about to fire), and the bow comes back out once the
/// target is at or beyond the Auto Shot minimum (`HUNTER_DEAD_ZONE`). Inside the
/// dead zone between the two the owner keeps whichever set it last had out, so
/// the swap cannot strobe while a target hovers at either edge. With no target,
/// the bow is out.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeaponSetSwap {
    /// The set this socket belongs to.
    pub set: WeaponSet,
    /// The set this socket's owner currently has out. Every socket of one
    /// owner latches from the same inputs, so their copies agree.
    pub out: WeaponSet,
}

impl WeaponSetSwap {
    /// A socket of `set`, spawned with the bow out.
    pub fn new(set: WeaponSet) -> Self {
        Self {
            set,
            out: WeaponSet::Ranged,
        }
    }

    /// Whether this socket is drawn right now.
    pub fn shown(&self) -> bool {
        self.set == self.out
    }
}

/// The two weapon sets a [`WeaponSetSwap`] chooses between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeaponSet {
    /// The bow (or gun, crossbow, thrown weapon): Auto Shot.
    Ranged,
    /// The hand weapons: the melee auto-attack.
    Melee,
}

impl WeaponSet {
    /// The set a weapon model belongs to.
    pub fn of(kind: WeaponKind) -> Self {
        match kind {
            WeaponKind::Bow | WeaponKind::Wand => WeaponSet::Ranged,
            WeaponKind::TwoHandAxe
            | WeaponKind::Dagger
            | WeaponKind::Mace
            | WeaponKind::Shield
            | WeaponKind::Staff => WeaponSet::Melee,
        }
    }
}

/// One landed auto-attack, spawned in core at the damage-APPLY site (mirrors
/// [`FloatingCombatText`] / [`WindfuryTornado`]): a bare marker entity, inert in
/// headless, consumed and despawned by the graphical swing systems in
/// `rendering/effects.rs` (registered only in `states/mod.rs`). Spawned in the
/// apply loop rather than the queue loop so an attack dropped by a same-frame
/// death never telegraphs a phantom release.
#[derive(Component)]
pub struct AutoAttackSwing {
    pub attacker: Entity,
    pub target: Entity,
    /// The swing's kind — the attacker's derived [`AutoAttackKind`], or
    /// `Melee` for a Hunter's melee swing beside its bow — the same value that
    /// chose the range gate and the combat-log name, so a consumer can never
    /// disagree with the sim about what kind of attack just landed. Replaces
    /// an earlier `ranged: bool`, which could not tell a wand shot from an
    /// arrow.
    pub kind: AutoAttackKind,
    /// Whether the landed swing crit. Selects the deeper flinch
    /// (`CombatCritical`) and the bigger impact burst; cosmetic only.
    pub is_crit: bool,
    /// The hand that swung: `Off` only for a dual-wielder's off-hand swing,
    /// `Main` for everything else (a Windfury bonus swing included, since the
    /// totem procs off the main hand). The swing consumer releases the socket
    /// in THIS hand, so each weapon strikes exactly when its own timer lands.
    pub hand: WeaponHand,
}

/// Rides an [`AutoAttackSwing`] marker when the swing carried a queued Heroic
/// Strike (`next_attack_bonus_damage`), which is otherwise invisible: the bonus
/// rides the ordinary swing, and until this only the combat-log name knew.
/// Inserted on the same marker entity in the apply loop, so the sim spawns
/// nothing extra; read by the graphical `spawn_heroic_strike_flourish`
/// (`rendering/effects/heroic_strike.rs`) before `consume_swing_signals`
/// despawns the marker.
#[derive(Component, Clone, Copy, Debug)]
pub struct HeroicStrikeSwing;

/// Rides an [`AutoAttackSwing`] marker when the swing that landed was an EXTRA
/// swing, naming what granted it: Windfury Totem, or an extra-swing proc item
/// (Hand of Justice). Inserted on the same marker entity in the apply loop,
/// so it marks only a swing that LANDED — an avoided extra swing, or one
/// dropped by its target's same-frame death, has no marker to ride — and the
/// sim spawns nothing extra. Read by the graphical
/// `spawn_extra_swing_crescents` (`rendering/effects/hand_of_justice.rs`)
/// before `consume_swing_signals` despawns the marker.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtraSwingLanded(pub ExtraSwingSource);

/// A victim's hit reaction: a short downward compression of the
/// [`VisualBody`] child, one per landed auto-attack.
///
/// Lives on the SIM entity of the VICTIM (combatant or pet). Carries no
/// geometry of its own — `apply_gait_offset` composes
/// [`hit_flinch_offset`](crate::states::play_match::hit_flinch_offset) onto
/// the gait channel, so exactly one system writes the body's local Y and
/// there is no ordering hazard between the flinch and the walk bob / sheep
/// hop / panic run. That also makes the flinch visible on a MOVING victim,
/// which a separate writer ordered before the gait would not be.
///
/// Refreshed rather than stacked: a second hit inside the window restarts the
/// dip at the deeper of the two depths, so focus fire reads as a body being
/// held down rather than as an offset that keeps growing. That holds WITHIN a
/// tick as well as across one — `consume_hit_reactions` floors against the
/// depths it has already queued this tick, because its own inserts are not
/// visible in this component until the schedule ends.
///
/// Graphical-only: spawned by `consume_hit_reactions`, which is registered in
/// `states/mod.rs` and nowhere else.
#[derive(Component, Debug, Clone, Copy)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct HitFlinch {
    /// Seconds since the dip started.
    pub elapsed: f32,
    /// Total duration of this dip — per-VICTIM, because the client authors
    /// the wound animation per rig (human 1000 ms, wolf 667 ms).
    pub duration: f32,
    /// Peak downward displacement in arena units, already scaled for a crit.
    pub depth: f32,
}

/// Which named stroke a [`WeaponSocket`]'s current release is playing.
///
/// `Auto` is the ordinary auto-attack. A signature ability adds one variant
/// here plus one arm in `swing_style_for_ability` / [`SwingStyle::profile`]
/// (`rendering/effects/weapon_swing.rs`), instead of scattering new consts
/// through that file or widening `swing_param`'s call sites again.
///
/// One-shot: `animate_weapon_swings` resets the socket to `Auto` the frame its
/// release stroke expires, and `consume_swing_signals` clears it on any
/// ordinary auto — so a styled stroke can never leak into the next swing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SwingStyle {
    #[default]
    Auto,
    /// Warrior Mortal Strike: a rising diagonal that reverses the auto-attack's
    /// raise-and-chop — the blade drops low and behind, then rips up and across
    /// the body. Matches the ability's WoW animation ("bottom left to top
    /// right") and is a different arc PLANE, not a heavier version of the same
    /// swing.
    MortalStrike,
    /// Rogue Cheap Shot: a fast, shallow swing. The source plays plain
    /// `Attack1H` over 634ms — genuinely generic, and half the length of Kidney
    /// Shot's lunge. Its job is to be QUICK, which is the whole contrast with
    /// the finisher.
    CheapShot,
    /// Rogue Kidney Shot: a deep lunging thrust. The source plays
    /// `Attack1HPierce` over 1233ms — twice Cheap Shot's length, and a PIERCE
    /// rather than a swing. That shape difference, plus its unique magenta cast
    /// model, is the whole of what separates the two rogue stuns; they are
    /// byte-identical on the receiver side.
    KidneyShot,
    /// Paladin Hammer of Justice: an UPPERCUT. The mace drops low, then drives
    /// vertically up as the seal lands on the victim.
    ///
    /// Nearly sagittal, where Mortal Strike's signature is a 49-degree diagonal
    /// — the two must not be mistaken for each other, and a rise is the natural
    /// reading of a hammer of judgement being brought up.
    HammerOfJustice,
    /// Warrior Pummel: a POMMEL STRIKE — the weapon flips tip-back about its
    /// grip while thrusting, so the haft's butt end slams into the target. The
    /// source is `SpecialUnarmed` (anim 118, a punch, no weapon motion), but a
    /// limbless capsule has no punch to throw, so the gesture deliberately
    /// moves onto the prop the caster holds — a bench-reviewed design call.
    Pummel,
    /// Rogue Kick: the literal `Kick` animation (anim 95) — a leg strike, kept
    /// source-faithful as body-only motion: the torso loads forward, then
    /// ROCKS BACK at full extension as the leg extends (the front-kick
    /// silhouette) while the weapon rides rigidly, never swinging. The
    /// backward body direction — opposite Pummel's forward drive — is what
    /// separates the two interrupts at a glance.
    Kick,
    /// Rogue Ambush: a fast dagger PIERCE from stealth. The source shares
    /// Backstab's visual wholesale (SpellVisualID 155 on every rank): caster
    /// anim `Attack1HPierce` (85) — the same anim FAMILY as Kidney Shot — with
    /// a 634ms cast model (`backstab_cast_base.m2`), half Kidney Shot's
    /// 1233ms. So the opener is a lunge that reads as SPEED where the
    /// finisher's reads as weight.
    Ambush,
    /// Rogue Sinister Strike: a plain one-hand slash. The source plays
    /// `Attack1H` (anim 17) — the same generic swing Cheap Shot uses — with no
    /// cast model at all, only a muted pink-violet weapon-trail procedural
    /// (SpellProceduralEffect type 8, 0xBD55C6; Kidney Shot carries the same
    /// effect in magenta). Stroke-only here: the tilt of its swing plane is
    /// what separates the spammed builder from Cheap Shot's near-sagittal jab.
    SinisterStrike,
    /// The Rogue's apply stroke for a finisher that puts a debuff ON its
    /// target — Rupture and Expose Armor. A BACKHAND sweep, authored
    /// at the AS-336 bench (the client plays a generic Special1H here): the
    /// weapon hand winds up across the body to the off shoulder, sweeps outward
    /// across the victim's chest with contact mid-arc, and follows through
    /// wide on the weapon side. A sweep, never a thrust, so it reads apart
    /// from Ambush's and Kidney Shot's lunges and Sinister Strike's rising
    /// slash. Unlike every other signature it plays its own windup from rest,
    /// inside the stroke.
    Backhand,
}

/// One instant ability performed by a caster, spawned by combat code at that
/// ability's own resolution site and consumed by the graphical gesture router
/// (`consume_instant_ability_signals`, `rendering/effects/instant_ability.rs`,
/// registered only in `states/mod.rs`).
///
/// This is the caster-side counterpart to `CastingState` -> casting orb: a hard
/// cast telegraphs itself for its whole duration, an instant does not, so an
/// instant that wants an actor-side animation states it here. Mirrors
/// [`AutoAttackSwing`] and [`CastEnding`]: a bare marker entity, spawned
/// unconditionally in BOTH modes (headless spawns it and never reads it) per
/// `cosmetic-marker-cross-mode-spawn-parity.md`.
///
/// Deliberately ability-AGNOSTIC: core never learns which instants have a
/// signature. The graphical router decides, so a new signature costs one match
/// arm there and touches no combat code.
///
/// **Each spawn site owns its own gate and documents it.** The
/// `QueuedInstantAttack` drain spawns only inside the landed-hit `is_alive`
/// gate, like `AutoAttackSwing`, so a same-frame death never telegraphs a
/// phantom strike. The class-AI sites spawn on the committed-use branch,
/// because the caster performed the gesture whether or not every aura stuck.
#[derive(Component)]
pub struct InstantAbilityFired {
    pub caster: Entity,
    /// The single unit the gesture is aimed at, or `None` for a caster-centred
    /// effect. An AoE has no one target, and picking one out of the victim list
    /// would be an arbitrary lie that the geometry would then be anchored on.
    pub target: Option<Entity>,
    pub ability: AbilityType,
    /// Cosmetic only — scales the flourish. Never read by sim code. `false` for
    /// aura-only abilities, which roll no crit.
    pub is_crit: bool,
}

impl InstantAbilityFired {
    /// Every ability whose combat path spawns this marker — the single list.
    ///
    /// The animation sandbox runs neither the class AIs nor the
    /// `QueuedInstantAttack` drain, so it must spawn the marker itself for
    /// exactly this set. Deriving the sandbox's behaviour from this one
    /// predicate is what stops the two drifting.
    ///
    /// TWO audits guard it, because they catch different mistakes.
    /// `animation_sandbox/playback.rs` asserts every ability listed here
    /// classifies as `EntryFamily::Residue`, so a LISTED ability always
    /// previews. `tests/instant_ability_audit.rs` scans the source for real
    /// spawn sites and checks the list against them, so an ability given a
    /// spawn site but forgotten HERE fails too — which the family check alone
    /// cannot see, because a `commands.spawn` in class AI is invisible to it.
    pub fn is_spawned_for(ability: AbilityType) -> bool {
        use AbilityType::*;
        matches!(
            ability,
            // Resolved through the `QueuedInstantAttack` drain in instant_landings.rs.
            MortalStrike | Ambush | SinisterStrike | CrusaderStrike | Hemorrhage
            // Instant AND aura-only: applied inline in class AI, entering
            // neither generic caster hook (A2). Power Word: Shield's marker
            // carries its Holy launch hands (`spawn_instant_cast_hands`).
            // Ice Barrier's carries its Frost launch hands the same way.
            | CheapShot | KidneyShot | HammerOfJustice | FrostNova | PowerWordShield | IceBarrier
            // The Rogue's apply stroke (AS-336): an aura-only finisher applied
            // inline in the Rogue AI, its marker spawned before the avoidance
            // roll, so a dodged one still strikes. Expose Armor (AS-366) swings
            // the same stroke.
            | Rupture | ExposeArmor
            // The melee interrupts: spawned at the committed-use site in
            // combat_ai.rs's interrupt system (roadmap B). Wind Shear is
            // deliberately absent — the Shaman has no weapon sockets and its
            // answer is a victim-side effect, not an actor stroke.
            | Pummel | Kick
            // Instant and caster-centred, applied inline in the Warlock AI:
            // Life Tap's landing plays on the Warlock's own chest.
            | LifeTap
            // Instant and caster-centred, queued by the Priest AI
            // (`priest_holy.rs`): Holy Nova's hands and its dome (AS-355).
            | HolyNova
            // The Priest's Shadow instants (AS-449), applied inline in the
            // Priest AI: their markers carry the Shadow hands
            // (`spawn_instant_cast_hands`).
            | ShadowWordPain | VampiricEmbrace | Silence
            // The Warlock's Shadow instants (AS-512), applied inline in the
            // Warlock AI, the same way.
            | Corruption | CurseOfAgony | CurseOfWeakness | CurseOfTongues
            | CurseOfExhaustion | SiphonLife | DeathCoil
        )
    }

    /// Whether this ability's gesture is anchored on the caster rather than a
    /// victim — the `target: None` cases.
    pub fn is_caster_centred(ability: AbilityType) -> bool {
        matches!(
            ability,
            AbilityType::FrostNova | AbilityType::LifeTap | AbilityType::HolyNova
        )
    }
}

/// One heal that a [`AuraType::HealingReduction`] debuff cut down, spawned in
/// core by `combat_core::apply_healing` — the one site every heal lands
/// through, so every reduced heal sheds one. Consumed by the graphical
/// `spawn_heal_fracture` (`rendering/effects/mortal_wounds.rs`).
///
/// This is how Mortal Wounds is shown: the debuff has no body treatment at
/// rest, and states itself at the moment it costs someone something — the
/// incoming heal column visibly sheds the share it refused. Keyed on the aura
/// TYPE at the reduction site, so Hunter's Aimed Shot (identical 10s/0.65
/// debuff) gets the same treatment with no Hunter-side code.
#[derive(Component)]
pub struct HealingRefused {
    /// Who was being healed.
    pub target: Entity,
    /// Fraction of the heal the debuff refused, in `0..1` (0.35 for a single
    /// Mortal Strike). Scales the ash so a bigger cut sheds more.
    pub refused_fraction: f32,
}

/// How a hard cast or channel ended, for the casting-orb ending animation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CastEndingKind {
    /// The cast completed and its effect actually landed (mana was charged).
    Landed,
    /// The cast reached completion but fizzled — target dead, despawned, or
    /// out of line of sight at the resolution gates, or its caster no longer
    /// able to pay (no mana charged).
    Fizzled,
    /// The cast or channel was cut short: ability interrupt (Pummel/Kick),
    /// crowd control (stun/fear/polymorph), or Silence.
    Interrupted,
}

/// One cast/channel ending, spawned in core at the resolution site (mirrors
/// [`AutoAttackSwing`]): a bare marker entity, inert in headless, consumed and
/// despawned by the graphical casting-orb systems in `rendering/effects.rs`
/// (registered only in `states/mod.rs`). Spawned at the OUTCOME site rather
/// than inferred from `CastingState` removal because pass 1 of
/// `process_casting` removes the component before pass 2 decides landed vs
/// fizzled — the two endings are indistinguishable from component state alone.
/// Caster death and match end deliberately spawn NO marker (silent vanish —
/// the death/celebration animation owns that moment).
#[derive(Component)]
pub struct CastEnding {
    pub caster: Entity,
    pub kind: CastEndingKind,
}

/// Rides a [`CastEnding`] marker when an interrupt ABILITY cut the cast
/// short, naming it and who used it. Spawned on the same marker entity at the
/// two ability-interrupt sites in `process_interrupts`, and nowhere else: a
/// cast broken by crowd control or Silence, or one that fizzled, carries none.
/// Read by the graphical `spawn_interrupt_landings`
/// (`rendering/effects/client_landings.rs`), which lands the interrupt's mark
/// on the victim. A component on the existing marker rather than a field of it,
/// so the sim spawns no extra entity and every other ending site is untouched.
#[derive(Component, Clone, Copy, Debug)]
pub struct InterruptedBy {
    /// The interrupt ability (Kick, Pummel, Spell Lock, Wind Shear).
    pub ability: AbilityType,
    /// Who used it.
    pub interrupter: Entity,
}

/// Rides a `Landed` [`CastEnding`] marker, naming the ability that landed.
/// Spawned on the same marker at the two landed sites in `process_casting`,
/// and read by the graphical `spawn_instant_cast_hands`, which plays a
/// zero-length cast's hand flash: such a cast is inserted and completed
/// inside one sim tick, so no render-frame system ever sees its
/// `CastingState`. A component on the existing marker (the [`InterruptedBy`]
/// idiom), so the sim spawns no extra entity; inert in headless.
#[derive(Component, Clone, Copy, Debug)]
pub struct LandedCast {
    pub ability: AbilityType,
}

/// Rides a [`CastEnding`] marker whose cast's hand LOOP the graphical
/// `consume_heal_cast_endings` ended (into its launch, or dead). So a
/// `Landed` marker without it is a cast with no cast bar on screen — a
/// zero-length cast, configured instant or made instant by a next-cast
/// modifier (Shadow Trance's Shadow Bolt) — and `spawn_instant_cast_hands`
/// plays its launch alone. Graphical only.
#[derive(Component, Clone, Copy, Debug)]
pub struct CastHandLoopEnded;

/// Lifecycle phase of a [`CastingOrb`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CastingOrbPhase {
    /// Hard cast in progress — the orb grows with cast progress.
    Growing,
    /// Channel in progress — the orb holds at full intensity.
    Holding,
    /// Ending: shrink/dissipate after an interrupt or fizzle.
    Sputter,
    /// Ending: brief release pulse after a landed completion.
    Flash,
}

/// The gathering-orb casting animation: one free-standing world-space entity
/// per casting/channeling combatant (drain-life-beam follow pattern — NOT a
/// `VisualBody` child), colored via [`AbilityConfig::cast_color`]. Growing and
/// Holding read live cast state; the Sputter/Flash endings are driven by
/// consumed [`CastEnding`] markers, and a state-gone-with-no-marker caster
/// (death, match end, natural channel end) despawns the orb silently.
///
/// [`AbilityConfig::cast_color`]: crate::states::play_match::ability_config::AbilityConfig::cast_color
#[derive(Component)]
pub struct CastingOrb {
    /// The combatant this orb hovers in front of.
    pub caster: Entity,
    /// 0..1 growth captured continuously; an ending animates from this value.
    pub intensity: f32,
    pub phase: CastingOrbPhase,
    /// Seconds remaining in the current ending phase (Sputter/Flash only).
    pub ending_remaining: f32,
    /// Countdown to the next mote spawn.
    pub mote_spawn_timer: f32,
    /// Monotonic mote counter — drives the deterministic golden-angle spread
    /// of mote start offsets (no RNG: visual code never touches `game_rng`).
    pub mote_index: u32,
    /// Total cast duration captured at spawn, so growth tracks the LIVE cast
    /// time incl. CastTimeIncrease auras, not the base config value.
    pub cast_total: f32,
}

/// One mote streaming into its parent orb's focus point. Travels a straight
/// lerp from a deterministic start offset to the orb, then despawns (drain-
/// particle idiom aimed at the orb instead of along a beam).
#[derive(Component)]
pub struct CastingOrbMote {
    pub orb: Entity,
    /// 0..1 travel progress toward the orb center.
    pub progress: f32,
    /// Progress units per second.
    pub speed: f32,
    /// World-space offset from the orb center where this mote started.
    pub start_offset: Vec3,
}

/// The pre-stealth material of one weapon-mesh descendant, remembered so the
/// stealth fade can restore it exactly on unstealth. glTF materials are
/// SHARED assets across every spawned instance of the model, so the fade
/// must swap in a per-instance clone rather than mutate in place — mutating
/// would fade every copy of that weapon in the arena.
#[derive(Component)]
pub struct OriginalWeaponMaterial(pub Handle<StandardMaterial>);

/// A purely cosmetic arrow for Hunter Auto Shot. Damage already landed
/// (hit-scan) when this spawns; the arrow just flies the visual. Never touches
/// the sim `Projectile` machinery — spawn/move/cleanup live in
/// `rendering/effects/hunter_shots.rs`, registered only in `states/mod.rs`.
///
/// The entity sits at the arrow's TIP and the shaft hangs back along local
/// -Z, so "arrived" means the point reached the victim. The victim's hit
/// reaction is HELD until then: the arrow leaves a [`RangedHitArrival`] behind
/// the frame it arrives.
#[derive(Component)]
pub struct CosmeticArrow {
    /// The victim. The arrow homes on its chest anchor every frame, so it
    /// ends AT the target however far it has run since the hit.
    pub target: Entity,
    /// Whether the landed shot crit, carried to the arrival so the held
    /// reaction plays the crit's deeper flinch and bigger burst.
    pub is_crit: bool,
    /// Last known aim point — flown to if the victim despawns mid-flight.
    pub to: Vec3,
    /// Yards per second of cosmetic travel.
    pub speed: f32,
    /// Distance travelled since the last ribbon segment, in yards.
    pub ribbon_carry: f32,
    /// Where the tip was last frame, so ribbon spacing is measured along the
    /// step rather than sampled at frame boundaries.
    pub last_pos: Vec3,
    pub ribbon_mesh: Handle<Mesh>,
    pub ribbon_material: Handle<StandardMaterial>,
}

/// A ranged auto (`AutoAttackKind::Shot` or `Wand`) whose projectile has just
/// reached its victim: a bare marker entity, consumed and despawned by
/// `hit_reaction::consume_ranged_hit_arrivals`, which plays the victim's
/// reaction — the flinch, plus the impact burst for a kind that throws one.
///
/// It exists because the sim resolves an auto's damage AT THE SWING and the
/// cosmetic projectile flies afterwards, so a reaction hung on the damage
/// would lead its own projectile by the whole flight. Left behind the frame
/// the projectile arrives — by `update_cosmetic_arrows` for an arrow,
/// `update_wand_missiles` for a wand bolt — or, for a shot that has nothing
/// in flight, at once by whichever consumer would have launched it
/// (`consume_swing_signals` for a Shot, `consume_hit_reactions` for a wand),
/// so every landed ranged auto still reacts exactly once. Graphical-only; the
/// sim never sees it.
#[derive(Component)]
pub struct RangedHitArrival {
    pub target: Entity,
    /// Which ranged auto arrived. Selects the reaction: a Shot throws the
    /// weapon-spark burst, a wand bolt the flinch alone.
    pub kind: AutoAttackKind,
    pub is_crit: bool,
    /// The direction the shot came FROM, as seen from the victim — the side
    /// of the silhouette it struck. Only its horizontal part is read.
    pub from: Vec3,
}

/// The emitter state a Hunter shot missile carries while it flies.
///
/// Lives on the `Projectile` entity itself, like `BoltRig`, so the core dies
/// with the projectile on impact. The particles and ribbon it sheds are NOT
/// children: they are left behind in world space and fade on their own clock.
#[derive(Component)]
pub struct HunterShotRig {
    pub kind: crate::states::play_match::rendering::HunterShotKind,
    /// Fractional particles owed per emitter since the last one was spawned.
    pub carry: [f32; 4],
    /// How many particles this missile has shed, seeding their scatter.
    pub emitted: u32,
    /// Distance travelled since the last ribbon segment, in yards.
    pub ribbon_carry: f32,
    /// Where the missile was last frame.
    pub last_pos: Vec3,
    /// Per-missile scatter seed. Visual only — never `game_rng`.
    pub seed: u32,
    pub quad: Handle<Mesh>,
    pub ribbon_material: Handle<StandardMaterial>,
    /// One colour-ramp palette per emitter, in emitter order.
    pub palettes: Vec<std::sync::Arc<[Handle<StandardMaterial>]>>,
}

/// A billboarded glow in a Hunter shot missile's core.
#[derive(Component)]
pub struct HunterShotCore;

/// How a client-emitter particle is oriented.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParticleFacing {
    /// A sprite turned to face the camera.
    Camera,
    /// Lying flat in the ground plane and turning about world up — the rune.
    Flat,
    /// Facing the camera and turning in the view plane — a seal rune closing
    /// on the chest (Spell Lock).
    Seal,
    /// Facing the camera, its long axis laid along the particle's own flight —
    /// a ribbon-blur or a streak (Holy Shock).
    Streak,
    /// Facing the camera and spinning in the view plane at its own rate from
    /// its own start angle, both in milliradians (an M2 emitter's `spin`):
    /// Divine Shield's star glints.
    Spin { mrad_per_sec: i16, start_mrad: i16 },
}

/// Drag on a [`ClientParticle`]: its velocity decays by `exp(-per_sec × dt)`
/// each frame, so the particle bursts out and stalls (an M2 emitter's `drag`).
/// Read by `animate_client_particles`; a particle without it keeps its speed.
#[derive(Component, Clone, Copy, Debug)]
pub struct ParticleDrag {
    pub per_sec: f32,
}

/// Life Tap's landing (`lifetap.m2`, kit 1167) on the Warlock's own chest
/// (`rendering/effects/life_tap.rs`): a blue glow, about a body tall, that
/// swells and throbs, with the green puff, the converging red-to-blue motes
/// and the cyan twinkles emitted around it. Spawned by the instant-ability
/// router off the Warlock's `InstantAbilityFired`; graphical only.
///
/// The glow's two quads are its [`LifeTapGlowQuad`] children. It follows the
/// Warlock's chest for its whole life; its particles are world-space and
/// finish their own lives after it retires.
#[derive(Component)]
pub struct LifeTapGlow {
    /// The Warlock who tapped.
    pub caster: Entity,
    pub age: f32,
    /// Particles owed per emitter layer, carried between frames.
    pub carry: [f32; 4],
    pub emitted: u32,
}

/// One of the two camera-facing glow quads of a [`LifeTapGlow`]; `size` is its
/// client `(width, height)` in yards before the scale pulse.
#[derive(Component)]
pub struct LifeTapGlowQuad {
    pub size: Vec2,
}

/// A particle's size ramp — at birth, midlife and death — in yards.
///
/// A particle is a unit quad drawn at this size, so what it holds is the
/// DIAMETER. It is built in the unit its source keys it in, and that is the
/// only way to build one, so a transcription copies its bench's numbers
/// verbatim and says which unit they are:
///
/// - [`ParticleSize::radii`]: the source keys a sprite's RADIUS (half its
///   width). The M2 particle scale is a half-size, and the benches that draw it
///   that way are the AS-160 Druid bench and the AS-333 Baseline Kit bench
///   (`sc = keys(scale, t) * size * 2`, `r = sc * q.s * 0.5`), the Ice Barrier
///   and Divine Shield benches (`r = half * q.s`), and the AS-130 Totem
///   bench's dust and smoke (`r = key * zoom`; its flame at 1.4 times that).
/// - [`ParticleSize::diameters`]: the source keys the full width. The AS-136
///   Hunter Shot, AS-137 Interrupt Landing and AS-222 Flare benches draw their
///   keys that way (`r = size * zoom / 2`).
///
/// Benches do not share one convention, so read the bench's draw code before
/// choosing.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ParticleSize([f32; 3]);

impl ParticleSize {
    /// From keys that are the sprite's radius: drawn at twice each key.
    pub const fn radii(radius: [f32; 3]) -> Self {
        Self([radius[0] * 2.0, radius[1] * 2.0, radius[2] * 2.0])
    }

    /// From keys that are the sprite's full width: drawn at each key.
    pub const fn diameters(diameter: [f32; 3]) -> Self {
        Self(diameter)
    }

    /// Every key multiplied by `k` (a bench's size knob, or a model scale).
    pub const fn scaled(self, k: f32) -> Self {
        Self([self.0[0] * k, self.0[1] * k, self.0[2] * k])
    }

    /// The diameter the quad is drawn at, at birth, midlife and death.
    pub const fn diameter_keys(self) -> [f32; 3] {
        self.0
    }

    /// The quad's scale on the frame it is born: its birth diameter, never
    /// quite zero (a singular matrix breaks normals).
    pub fn birth_scale(self) -> Vec3 {
        Vec3::splat(self.0[0].max(1e-4))
    }
}

/// Sets a newly spawned [`ClientParticle`]'s scale to its birth size.
///
/// The one place a particle's birth scale is written. Spawners do not order
/// themselves before `animate_client_particles`, so a particle can be drawn
/// for a frame at the scale it was spawned with; this hook makes that scale
/// the size ramp's first key whatever the spawner's `Transform` said.
fn scale_at_birth(mut world: DeferredWorld, ctx: HookContext) {
    let Some(size) = world.get::<ClientParticle>(ctx.entity).map(|p| p.size) else {
        return;
    };
    if let Some(mut transform) = world.get_mut::<Transform>(ctx.entity) {
        transform.scale = size.birth_scale();
    }
}

/// One particle of a transcribed client emitter
/// (`rendering/effects/hunter_shots.rs`).
///
/// Its colour and alpha ramp is carried by swapping between the emitter's
/// pre-built palette materials as it ages — one material per ramp step, shared
/// by every particle of that emitter — and its size ramp by scale, so nothing
/// per-particle is ever written to an asset. Its birth scale is set when it
/// is spawned (`scale_at_birth`), so a spawner places it without one.
#[derive(Component)]
#[component(on_add = scale_at_birth)]
pub struct ClientParticle {
    pub age: f32,
    pub life: f32,
    pub velocity: Vec3,
    /// Downward acceleration, yd/s².
    pub gravity: f32,
    /// The size ramp; the quad is drawn at its diameter.
    pub size: ParticleSize,
    /// Where in the life the middle ramp key sits, 0..1 (0.5 for most
    /// emitters; the source keys some earlier or later).
    pub mid: f32,
    pub palette: std::sync::Arc<[Handle<StandardMaterial>]>,
    /// The palette step currently on the mesh.
    pub step: usize,
    pub facing: ParticleFacing,
    /// `true` when a parent rig retires this particle (a landing's pieces die
    /// with its `SchoolImpact`); `false` for a world-space particle that
    /// despawns itself at the end of its life.
    pub owned: bool,
}

/// The drawn body of one Shaman totem (`rendering/effects/totems.rs`): the
/// carved post, its rune plate, the orbiting ribbons and the flame and death
/// emitters.
///
/// A top-level entity DETACHED from the gameplay [`Totem`](super::Totem), which
/// it stands beside but never touches: the sim despawns the totem the moment it
/// expires or is replaced, and the rig outlives it by the death sequence. It
/// notices the despawn itself and starts dying then.
#[derive(Component)]
pub struct TotemRig {
    /// The gameplay totem this rig draws. Once it is gone the rig dies.
    pub totem: Entity,
    pub element: super::TotemElement,
    /// Seconds since the rig was built.
    pub age: f32,
    /// Seconds into the death sequence, from the frame the totem despawned.
    pub death_age: Option<f32>,
    /// The tilting body under the rig; the post, rune plate and orbit hang
    /// off it.
    pub body: Entity,
    pub post: Entity,
    pub rune: Entity,
    pub orbit: Entity,
    /// This rig's own copy of its element's ribbon material, so its ribbons
    /// can fade out at death without fading every other totem's.
    pub ribbon_material: Handle<StandardMaterial>,
    /// Deterministic particle seed (the totem's entity index).
    pub seed: u32,
    /// Particles emitted so far, the running part of every particle seed.
    pub emitted: u32,
    /// Fractional particles owed to the flame, dust and smoke.
    pub carry: [f32; 3],
    /// Sprite and palettes for the flame, dust and smoke particles.
    pub quad: Handle<Mesh>,
    pub palettes: [std::sync::Arc<[Handle<StandardMaterial>]>; 3],
}

/// A child of a [`TotemRig`]: which piece it is.
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum TotemPart {
    /// Pivots at the base; carries the birth wobble and the death tilt.
    Body,
    /// The carved post mesh, rising at birth by its vertical scale.
    Post,
    /// The circular glyph plate on the post's front.
    Rune,
    /// The ribbons, turning about the post's axis.
    Orbit,
}

/// Marker component for the player's selection ring — a translucent torus
/// laid flat at the selected combatant's feet. One ring exists at most.
#[derive(Component)]
pub struct SelectionRing {
    /// The combatant entity this ring follows.
    pub target: Entity,
}

/// Transient Windfury Totem proc effect: a spinning wind funnel ("tornado") that
/// swirls up around a melee ally the instant it lands a Windfury bonus swing.
/// Spawned in core at the proc site (like FloatingCombatText); the
/// spawn/update/cleanup systems live in `rendering/effects.rs` and are
/// registered ONLY in `states/mod.rs`, so headless never builds the mesh.
#[derive(Component)]
pub struct WindfuryTornado {
    /// The combatant the funnel swirls around (followed each frame).
    pub target: Entity,
    /// Seconds remaining before despawn.
    pub lifetime: f32,
    /// Initial lifetime, for fade/grow progress.
    pub initial_lifetime: f32,
    /// Spin accumulator (seconds) driving the fast Y-axis rotation.
    pub spin: f32,
}

/// Which restraint object a rooted unit wears. Selected by
/// `hard_cc::root_style_for`: Entangling Roots by its RON name, everything else
/// from the aura's `spell_school` (Frost Nova is `Frost`, Spider Web is
/// `Nature`), so a future root inherits a treatment with no code change.
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum RootStyle {
    /// Faceted ice crystals stabbing up around the feet.
    Ice,
    /// A webbed sheet over the shins — spokes out to a hem pinned on the floor,
    /// crossed by concentric rings.
    Web,
    /// Bark roots curling up out of the ground around the legs, with a puff of
    /// dust and pebbles while they grow (`entanglingroots_state.m2`, kit 66;
    /// drawn by `druid_control.rs`).
    Roots,
}

/// Marker: this unit is rooted and wearing the feet treatment.
///
/// The SINGLE source of truth for every visual keyed on `AuraType::Root` — the
/// rig's lifetime and its retract arm both key off this marker, never off a
/// second system re-deriving state from `ActiveAuras` (predicates that each
/// re-derive drift apart; see `aura-driven-visual-exit-paths.md`). Carrying the
/// style makes a style CHANGE — a Web root replaced by a Frost Nova within one
/// tick — a detectable rebuild rather than silent drift.
///
/// Composes with [`StunnedVisual`]: Root and Stun are separate DR categories
/// occupying disjoint space, and both must show at once.
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct RootedVisual {
    pub style: RootStyle,
}

/// Marker: this unit is stunned and wearing the overhead whirl. See
/// [`RootedVisual`] for the ownership rule.
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct StunnedVisual;

/// Which hard-CC treatment a [`CcRig`] carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CcKind {
    Root,
    Stun,
}

/// One crowd-control rig: a WORLD-SPACE hub that follows its owner, with every
/// primitive of the treatment as its own child.
///
/// Deliberately NOT a child of the `VisualBody` (whose local y belongs to the
/// gaits and the victory bounce, which would lift a ground piece off the floor)
/// and deliberately NOT a child of the sim entity (whose yaw is sim-written,
/// which would make the whirl's spin fight the unit's facing snaps).
///
/// `owner` is the SIM entity and `kind` disambiguates, mirroring
/// `FearShroud { owner }`: the retract arm filters on BOTH, so two
/// simultaneously rooted units never strip each other's rig and a root and a
/// stun on one unit never strip each other's. Children are UNMARKED — `despawn`
/// is recursive, the same reason `SheepPart`'s siblings are untagged.
#[derive(Component)]
pub struct CcRig {
    pub owner: Entity,
    pub kind: CcKind,
    /// Seconds since spawn. Drives the grow ease, the spin and the bob — all off
    /// `Res<Time>`, never off sim displacement (`fixed-timestep-visual-strobe`).
    pub age: f32,
    /// `Some` once the exit was armed: the rig plays out its retract, then
    /// despawns. A retracting rig is not "held", so a re-application spawns a
    /// fresh one rather than reviving it.
    pub retract: Option<f32>,
    /// Seconds to wait before the rig starts growing. Non-zero only for a
    /// Frost Nova victim, so its crystals rise as the wavefront reaches it
    /// rather than the instant the aura lands (see `NovaFreezeDelay`).
    pub delay: f32,
    /// Vertical offset from the owner's SIM y to this rig's anchor, resolved
    /// once at spawn from the owner's `VisualBody::rest_y` (which is the
    /// sim-to-render correction, and is large and negative for pets). Used by
    /// the Stun whirl; the Root rig ignores it and pins to the floor instead.
    pub lift: f32,
    /// The restraint a Root rig carries, `None` on a Stun rig. Decides the
    /// rig's timing: the ice and the web scale in and out on the shared
    /// envelope, while bark roots grow along their own length and take longer
    /// to withdraw (`druid_control.rs`).
    pub style: Option<RootStyle>,
    /// `Some` once a Medallion broke the CC the rig shows (AS-432): seconds
    /// since the break. The rig scatters instead of retracting, then
    /// despawns. A scattering rig is not "held", and never retracts.
    pub scatter: Option<f32>,
}

/// The one-shot ring marking the instant a hard CC lands. Per VICTIM, so a Frost
/// Nova catching three enemies pops three rings and the AoE reads as an AoE with
/// no caster-side hook.
#[derive(Component)]
pub struct CcFlare {
    /// Seconds remaining before despawn.
    pub lifetime: f32,
    /// Scale the ring expands to — wider on the ground than overhead.
    pub end_scale: f32,
    /// Seconds to hold invisible before the ring starts, mirroring the
    /// [`CcRig::delay`] of the rig it accompanies.
    ///
    /// A Frost Nova catching victims at different distances gives each a
    /// different delay, so the freeze propagates outward with the wavefront.
    /// Without the same delay here, every victim's "landing" ring pops at once
    /// and then their crystals rise seconds apart — the flare contradicting the
    /// propagation it is supposed to announce. Zero for a root from any other
    /// source, which lands everywhere at once.
    pub delay: f32,
}

/// One sparkle in a stunned unit's overhead whirl.
///
/// The beads are camera-facing quads, not spheres — geometry cannot produce a
/// soft-edged glow, so the falloff lives in a procedural sparkle texture's
/// alpha. This marker exists so the billboard system can find them, and because
/// they are children of a hub that SPINS, the billboard must counter-rotate by
/// the hub's own rotation rather than simply copying the camera's.
#[derive(Component)]
pub struct CcBead {
    /// Where the bead sits in its whirl, in the hub's frame.
    pub rest: Vec3,
    /// The bead's core size; its sparkle quad spans `STUN_SPARKLE_SPAN` of it.
    pub size: f32,
}

/// The alpha-blended disc under one [`CcBead`]'s sparkle (AS-435), so the
/// whirl reads on the bright arena sand. A child of its bead, so it billboards,
/// spins and scales with it.
#[derive(Component)]
pub struct CcBeadDisc;

/// One crescent slash in a rogue stun's caster-side flare.
///
/// A camera-facing quad carrying the procedural arc texture from
/// `rendering/effects/rogue_crescents.rs`. `delay` staggers it within its fan —
/// the source pops Cheap Shot's four in two quick pairs and spreads Kidney
/// Shot's three much wider — so the whole fan spawns in one loop and each
/// crescent holds itself invisible until its turn.
#[derive(Component, Clone)]
pub struct CrescentFlare {
    /// World-space unit vector the slash SWEEPS along — across the caster's
    /// body, from its right to its left, perpendicular to the line of attack.
    ///
    /// The streak's long axis is turned to follow this once projected into the
    /// camera's plane. It is deliberately NOT the aim: a blade sweeps across a
    /// target rather than stabbing along the line to it, and the aim is close to
    /// the view axis for the usual over-the-shoulder camera, so projecting IT
    /// yields a near-vertical screen direction — the streaks then run head to
    /// toe down the body, which is what shipped before this was corrected.
    pub sweep: Vec3,
    /// Seconds before this crescent appears.
    pub delay: f32,
    /// Seconds since spawn, including the delay.
    pub age: f32,
    /// Seconds this crescent lives once it has appeared.
    pub lifetime: f32,
    /// Roll about the view axis, so a fan spreads across the screen rather than
    /// around the world.
    pub roll: f32,
    pub size: f32,
    pub color: Color,
    /// Mid-travel tint, for the source's early white-pink flash.
    pub color_mid: Color,
    pub color_end: Color,
    /// The stroke's opacity ladder (AS-435), shared by every crescent.
    pub ladder: CrescentLadder,
}

/// The crescent stroke's texture at each rung of its opacity gain (AS-435).
///
/// The stroke is alpha-blended at `min(1, gain × fade × texture)`. A material
/// alpha above 1 over-blends rather than clamping, so the gain cannot ride on
/// the material: each rung bakes `min(1, g × texture)` for one gain `g`, and the
/// update picks the rung at or just above `gain × fade` and makes up the rest
/// on the material alpha, which then stays at or below 1. See
/// `rogue_crescents::crescent_rung`.
#[derive(Clone)]
pub struct CrescentLadder(pub std::sync::Arc<[Handle<Image>]>);

/// Stands a [`CrescentFlare`] on a unit's RENDERED body: the crescent is drawn
/// `offset` from the body's rendered root (`body_hold::rendered_root`) every
/// frame, held in front of the body, so a fan worn by a running or bobbing unit
/// moves with the body the player sees. Hand of Justice's crescents ride their
/// wearer this way (`hand_of_justice.rs`); a rogue stun's fan, planted where
/// the stun landed, carries none.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct CrescentAnchor {
    /// The unit whose drawn body the crescent stands on.
    pub unit: Entity,
    /// The crescent's place relative to that body's rendered root.
    pub offset: Vec3,
}

/// Hammer of Justice's ground wave: a flat gold arc sweeping outward from the
/// Paladin's own feet.
///
/// The NAME is historical. This began as a streak racing toward the victim, on
/// a reading of `HasMissile = 0` and a `SpecialUnarmed` animation name as "no
/// weapon motion at all". Reference imagery reversed that: nothing travels
/// between the two units, and the source draws a wavefront rolling out around
/// the caster. See `src/states/play_match/rendering/effects/holy_justice.rs`.
#[derive(Component)]
pub struct JusticeWave {
    pub age: f32,
    /// How far the wave rolls out, in yards. A FIXED radius — the wave is
    /// caster-centred, so unlike the streak it replaced it does not scale to
    /// the caster-target distance.
    pub length: f32,
    /// The caster's feet — the wave's fixed centre.
    pub origin: Vec3,
}

/// The golden seal that blooms on a Hammer of Justice victim's chest.
#[derive(Component)]
pub struct JusticeRune {
    pub age: f32,
}

/// One of Frost Nova's three expanding ground rings.
///
/// The geometry is a ragged unit-radius annulus built once at spawn; only the
/// uniform scale changes, because the wobble is fixed and the radius is not.
/// See `rendering/effects/frost_nova.rs`.
#[derive(Component)]
pub struct NovaRing {
    /// 0, 1 or 2 — decides the radius, the stagger and the wobble's phase.
    pub ring: u32,
    pub age: f32,
}

/// One ice crystal thrown up along Frost Nova's outer wavefront.
#[derive(Component)]
pub struct NovaShard {
    /// Nova-age at which the wave reaches this crystal's radius.
    pub born_at: f32,
    pub age: f32,
    /// Full height, jittered per crystal.
    pub height: f32,
}

/// How long a freshly-rooted unit should wait before its root crystals grow,
/// so the freeze propagates outward with Frost Nova's wavefront instead of
/// happening everywhere at once.
///
/// Inserted by the nova's graphical flourish on every enemy the wave will
/// reach, and CONSUMED (removed) by `update_hard_cc_visuals` when it builds the
/// Root rig. Purely cosmetic: if it is missing — a root from any other source,
/// or a race where the rig is built first — the rig simply grows immediately,
/// which is the pre-existing behaviour.
///
/// It carries its own expiry because it is inserted on everyone in RADIUS, and
/// the graphical side cannot know who the sim actually rooted. A target that is
/// immune (Divine Shield) or already dead gets no aura and therefore no rig, so
/// nothing would ever consume its delay — and it would then silently postpone
/// that unit's NEXT root, from any source, by up to a full wavefront. Expiring
/// it after the wave has passed keeps the stranding harmless.
#[derive(Component)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct NovaFreezeDelay {
    pub secs: f32,
    /// Seconds since insertion; the component is dropped once this passes the
    /// wavefront's own life, whether or not it was ever used.
    pub age: f32,
}

/// Which bespoke missile a projectile carries.
///
/// The two are one shared vocabulary — faceted body, twin helical ribbons, shed
/// sprites — parameterised into opposite silhouettes, which is the relationship
/// the Classic models themselves have. See `rendering/effects/spell_bolts.rs`.
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoltKind {
    Frost,
    Shadow,
}

/// The emitter state a bespoke bolt carries while it flies.
///
/// Lives on the `Projectile` entity itself, so the whole rig — shard, sprites,
/// and the accumulators below — dies with the projectile on impact. Trail
/// segments and motes are deliberately NOT children: they are left behind in
/// world space and fade on their own clock.
#[derive(Component)]
pub struct BoltRig {
    pub kind: BoltKind,
    pub age: f32,
    /// Distance travelled since the last ribbon segment, in yards.
    pub ribbon_carry: f32,
    /// Fractional shed sprites owed since the last one was spawned.
    pub shed_carry: f32,
    /// How many sprites this bolt has shed, seeding their scatter.
    pub shed_count: u32,
    /// Where the bolt was last frame, so ribbon spacing can be measured along
    /// the step rather than sampled at frame boundaries.
    pub last_pos: Vec3,
    /// Per-bolt scatter seed. Visual only — never `game_rng`.
    pub seed: u32,
}

/// The rolling hub carrying Frostbolt's two shard cones.
#[derive(Component)]
pub struct BoltShard;

/// Shadow Bolt's opaque core — the one part of either bolt that is not a light.
#[derive(Component)]
pub struct BoltCore;

/// What a billboarded bolt sprite is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoltSpriteRole {
    /// Frostbolt's wide head flare.
    Flare,
    /// Frostbolt's tight additive core, just ahead of the shard's shoulder.
    TipGlow,
    /// Shadow Bolt's breathing glow.
    Halo,
    /// Shadow Bolt's churn layers, on the source's 200ms and 433ms loops.
    ChurnA,
    ChurnB,
}

/// A billboarded quad parented to a bolt.
#[derive(Component)]
pub struct BoltSprite {
    pub role: BoltSpriteRole,
    /// Radius in yards at full size; the pulses scale around it.
    pub radius: f32,
}

/// One segment of a bolt's ribbon trail, left behind in world space.
///
/// A STRETCHED band, not a dot: it spans `length` along `dir` so consecutive
/// segments overlap into a continuous ribbon. Round sprites cannot do this —
/// their alpha falls off radially, so however tightly they are spaced the
/// bright cores stay separate and the trail reads as a dotted line.
#[derive(Component)]
pub struct BoltTrail {
    pub age: f32,
    pub life: f32,
    /// Half-width of the band, in yards. This is what the fade shrinks.
    pub half_width: f32,
    /// Length along `dir`, in yards. Held CONSTANT as the segment fades —
    /// shrinking it would open gaps at the tail as the ribbon died.
    pub length: f32,
    /// Direction of travel when this segment was laid down.
    pub dir: Vec3,
}

/// One shed snowflake or shadow mote, drifting off the bolt's head.
#[derive(Component)]
pub struct BoltMote {
    pub age: f32,
    pub life: f32,
    pub radius: f32,
    pub velocity: Vec3,
}

/// A landed bolt, playing its burst on the victim.
///
/// Spawned by `process_projectile_hits` (so it exists in both modes, like
/// `DeathCoilBurst`) and rendered only in graphical mode. Purely cosmetic: it
/// reads combat state, writes none, and draws no `game_rng`.
#[derive(Component)]
pub struct BoltImpact {
    pub kind: BoltKind,
    /// The victim. The burst TRACKS it — the client attaches both impacts to
    /// chest attachment 34, so a target that keeps running carries its hit.
    pub target: Entity,
    /// Unit vector from the victim back toward where the bolt came from.
    ///
    /// Shadow Bolt's burst is bilateral — its two arcs straddle this axis — so
    /// without it the pair would spread along a fixed world axis and collapse
    /// to a line for half of all bearings.
    pub from: Vec3,
    pub age: f32,
}

/// What a billboarded piece of an impact is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BoltImpactRole {
    /// Frostbolt's cyan star flash.
    Flash,
    /// Frostbolt's expanding shockwave ring.
    Ring,
    /// Shadow Bolt's brief additive core flash.
    Core,
    /// Shadow Bolt's dark blot — the source's Opaque batch, taken literally.
    /// The only piece of either burst that DARKENS rather than brightens.
    Blot,
    /// One of Shadow Bolt's two arcs.
    Arc,
}

#[derive(Component)]
pub struct BoltImpactSprite {
    pub role: BoltImpactRole,
    /// Full-size radius in yards; the growth curves scale around it.
    pub radius: f32,
    /// `+1` / `-1` for the two arcs, `0` for everything else.
    pub side: f32,
}

/// One ice chip thrown out by a Frostbolt impact, in the rig's own frame.
#[derive(Component)]
pub struct BoltImpactShard {
    pub velocity: Vec3,
    pub spin: f32,
}

// ============================================================================
// Slow treatment — the bind ring and scuff (`rendering/effects/slow_ring.rs`)
// ============================================================================

/// Per-victim state of the slow treatment, present exactly while the unit is
/// alive and carries a routed `MovementSpeedSlow`. Graphical-only: inserted and
/// removed by `update_slow_treatment`, never read by the sim.
#[derive(Component, Clone, Copy, Debug)]
#[component(storage = "SparseSet")] // frame-clock visual state on a sim entity (AS-175)
pub struct SlowTrailEmitter {
    /// Ground point the scuff was last laid to. Distance-paced from here, the
    /// way the charge trail lays its segments.
    pub last_emit: Vec3,
    /// Seconds since the last bind ring. Keeps counting while the unit stands
    /// still, so the first step after a stop pulses at once.
    pub since_pulse: f32,
}

// ============================================================================
// Weapon poison landing (`rendering/effects/poison_landing.rs`)
// ============================================================================

/// One victim's weapon-poison landing: `poison_impact_chest.m2` (kit 3031) on
/// its chest, the cloud every Rogue poison lands with.
///
/// A rig entity of its own, never a component on the victim, and AT MOST ONE
/// PER VICTIM: a new application RESTARTS this rig's timeline (`age` back to
/// zero) instead of spawning a second, so the particles already alive finish
/// their lives and the cloud never thickens. Its particles are its children and
/// ride the victim's chest. Graphical-only: spawned by
/// `detect_poison_landings`, never read by the sim.
#[derive(Component, Clone, Copy, Debug)]
pub struct PoisonCloud {
    /// The bearer. The cloud TRACKS it.
    pub victim: Entity,
    /// Seconds since the latest application: the emitters' shared timeline.
    pub age: f32,
    /// Fractional particles owed, per emitter.
    pub carry: [f32; 3],
    /// Particles emitted over the rig's whole life — the jitter seed.
    pub emitted: u32,
}

/// One pulse of the bind ring: a flat annulus at the victim's feet that grows
/// and fades over its life. It FOLLOWS the victim (see `slow_ring.rs`).
#[derive(Component, Clone, Copy, Debug)]
pub struct SlowBindRing {
    pub owner: Entity,
    /// Seconds since the pulse.
    pub age: f32,
    /// Body-size scale on the ring's diameter: 1.0 for a combatant, smaller
    /// for a pet.
    pub stature: f32,
    pub tint: Color,
    /// The soft outer stroke rather than the core band.
    pub halo: bool,
}

/// One segment of the scuff streak laid along a slowed victim's path. Stays
/// where it was laid and fades.
#[derive(Component, Clone, Copy, Debug)]
pub struct SlowScuff {
    /// Seconds since it was laid.
    pub age: f32,
    /// Body-size scale on its width: 1.0 for a combatant, smaller for a pet.
    pub stature: f32,
    pub tint: Color,
}
