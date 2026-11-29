# AS-514: the Medallion break scatter for every crowd control it breaks

Phase 1 of AS-514: the bench, for the user's sign-off. No Rust is written before it.

- **Bench:** `docs/design/benches/2026-11-29-medallion-break-scatter-bench.html`, published
  as <https://claude.ai/artifact/4D3sEYrTqxLNaSoAannCNY>, version id 1795991173-ba37 (the
  version put up for sign-off; a signed-off version is recorded on the card).
- **The rule it extends:** the Trinket Effects Bench's authored scatter, signed off at
  1793333359-b46c (`2026-10-29-trinket-effects-client-data.md` §2, *Rulings*): when the
  Medallion breaks a crowd control, that CC's own visual flies apart outward instead of
  playing its ordinary end, so the eye reads it broken rather than expired. AS-432 shipped
  it for the stun whirl (`hard_cc.rs`, `stun_scatter_bead`); every other kind is
  `BreakEnd::KnownSilent { card: "AS-514" }` in `medallion.rs`.

## The shared grammar

The stun's: each piece flies out from the body's axis along `(cos θ, rise, sin θ)`
normalised, about 1.6 yd over 0.4 s, from exactly where the break caught it. Every ordinary
end moves inward or down (retract, sink, withdraw, fade, vanish), so outward motion is what
says "broken". Pieces that are light (additive or alpha-blended) grow and fade, as the beads
do. Lit, opaque pieces cannot fade without changing their blend, so they tumble and shrink to
nothing. No new hues: each scatter is the CC's own pieces in its own colours.

## Per crowd control (proposed)

| CC | Today's visual and its ordinary end | Proposed scatter on a Medallion break | Alternative on the bench |
|---|---|---|---|
| Fear (`fear.rs`) | Husk tint, fitted shroud, rising motes. Every end already shatters: a flash and 14 shards that pop up and fall (0.8 s). | The same 14 shards, weightless, flung straight out (1.6 yd, 0.4 s), tumbling, growing 2× and fading, over the same flash; live motes flung with them. The tint snaps back as today. | No change: the ordinary shatter. |
| Polymorph (`polymorph.rs`, `transform_puffs.rs`) | Sheep mesh swap; the puff plays on apply and on every end. | The puff's five lobes fly apart (1.6 yd, 0.4 s), growing 2× and fading: the wool blows off. | The sheep's own lit parts are flung off over today's puff. |
| Root (`hard_cc.rs`, `druid_control.rs`) | Ice crystals, silk web, bark roots: lit and opaque; they sink (0.22 s) or withdraw (1.3 s). | Each crystal, spoke or root snaps at its base and is flung (1.4 yd, 0.45 s, rise 0.6), tumbling 0.75 turns and shrinking to nothing; the bark roots kick out their brown dust. | None. |
| Cyclone (`druid_control.rs`) | Funnel of cloud bands; the victim lifted 0.35 yd. Ends by fading and easing down over 0.6 s. | No new bands; every live band freezes and is thrown outward (radius +1.8 yd over 0.4 s) as it fades; the victim drops in 0.22 s. | None. |
| Incapacitate: Freezing Trap (`traps.rs`) | A translucent ice block that vanishes in one frame. | The block splits 2 × 3 × 2 and the pieces fly out, tumbling and fading over 0.4 s. | None. |
| Incapacitate: Repentance (`repentance.rs`) | Three circling violet stars over falling sparkles; fade over the last 0.2 s. | The stun's own scatter: each star and its trail flies out from the head, growing 2× and fading; the sparkles stop. | None. |
| Slow (`slow_ring.rs`) | A ring pulse at the feet once a second, only while moving; it just stops. | One ring at the body's edge breaks into eight arcs that fly 1.6 yd outward along the floor and fade (0.4 s), in its school tint, whether or not the unit moves. | One whole ring snaps outward. |

## What does not scatter as such

- **Fear's tint** has no pieces; the scatter is the shroud's shards, and the tint snaps back
  at the break as it does today. Fear's ordinary end already shatters, so the break differs
  from an expiry only in how the shards move.
- **The sheep** is a mesh swap with no light of its own; the puff is what scatters.
- **The slow ring** is not drawn while its unit stands still, which is the usual case on a
  Medallion break (the break only fires during a hold). The proposal draws one ring to break.

## Legibility

Measured on the bench (95th-percentile |ΔL*| over lit sand, at the match camera, each part
drawn alone): the scatters peak at about 4 to 6, the same band as the shipped stun scatter
(5.4 to 5.8). Fear's (11, with its flash), the Cyclone's (13 to 21) and the lit root pieces
(about 25) read clearly. As on the Trinket bench, the shipped gold ribbon and hands are what
make a Medallion break read (12.8 with the stun's scatter); the scatter makes it read
*against the CC*.

## Questions for sign-off

1. Fear: is a break distinct from an expiry worth having, given its ordinary end already
   shatters? (Proposed: yes, the flung version.)
2. Slow: play the scatter when the unit is standing still and no ring is showing?
   (Proposed: always.)
3. Spider Web's threads are a third of a pixel at the match camera, held or flung. Accept, or
   thicken them during the scatter?
4. Freezing Trap's block: twelve pieces, or fewer and larger?

## Phase 2 (after sign-off)

Each kind becomes a `BreakEnd::Scatters` arm, driven off the `MedallionBreak` signal AS-432
added, through AS-501's body hold where a piece draws over the body, graphical only, with its
`KnownSilent` entry removed as it ships. Headless stays byte-identical; no sweep.
