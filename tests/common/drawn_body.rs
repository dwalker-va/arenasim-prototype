//! The drawn body and the hold, as a probe expects them: every value here is
//! derived from the body's shape and the client camera's orbit, never read
//! from `body_hold.rs`, so a probe that uses it checks the hold against an
//! independent statement of it.
//!
//! - A combatant's body is `Capsule3d::new(0.5, 1.5)` centred a yard above
//!   the floor its sim root stands on; a pet's is `Capsule3d::new(0.35, 0.6)`,
//!   hung 0.45 below its root at 0.55 of a combatant's stature, and held
//!   against the sphere bounding it (it lies along the pet's facing).
//! - A held piece is drawn on its own view ray, at least `CLEARANCE` in front
//!   of the body's nearest point, scaled by its depth ratio.
//! - A body runs, bobs on its gait and is lifted as a Cyclone lifts one
//!   ([`gait`]), at real-play speed: faster than any unit runs, so an anchor
//!   a frame behind its body would leave the body's far half.

use bevy::prelude::*;

/// How far in front of the body's nearest point a held piece stands.
pub const CLEARANCE: f32 = 0.05;
/// A combatant stands with its capsule centre a yard above the floor.
pub const COMBATANT_Y: f32 = 1.0;
/// Pets stand at sim y = 0.75 (`play_match/mod.rs`), their body hung 0.45
/// below that, at 0.55 of a combatant's stature.
pub const PET_SIM_Y: f32 = 0.75;
pub const PET_BODY_Y: f32 = -0.45;
pub const PET_STATURE: f32 = 0.55;
/// The sphere bounding a pet's laid-down capsule.
pub const PET_BOUND: f32 = 0.35 + 0.3;
/// The client camera's default orbit (`CameraController`): 38.7° from the
/// vertical at 60 yd. The near, low camera the client also allows: 1.5 rad
/// from the vertical (8.6° above the horizon) at 20 yd.
pub const MATCH_PITCH: f32 = 0.675;
pub const MATCH_ZOOM: f32 = 60.0;
pub const LOW_PITCH: f32 = 1.5;
pub const NEAR_ZOOM: f32 = 20.0;

/// The client camera at `polar` from the vertical, `zoom` yards out and
/// `yaw`, looking at `target`.
pub fn orbit(target: Vec3, polar: f32, zoom: f32, yaw: f32) -> Transform {
    let eye = target
        + Vec3::new(
            zoom * polar.sin() * yaw.sin(),
            zoom * polar.cos(),
            zoom * polar.sin() * yaw.cos(),
        );
    Transform::from_translation(eye).looking_at(target, Vec3::Y)
}

/// The three cameras every burial probe checks: the match camera, and the
/// near low one at two yaws.
pub fn cameras(target: Vec3) -> [Transform; 3] {
    [
        orbit(target, MATCH_PITCH, MATCH_ZOOM, 0.4),
        orbit(target, LOW_PITCH, NEAR_ZOOM, 1.9),
        orbit(target, LOW_PITCH, NEAR_ZOOM, 4.1),
    ]
}

/// A point's view depth.
pub fn depth(cam: &Transform, p: Vec3) -> f32 {
    (p - cam.translation).dot(cam.forward().as_vec3())
}

/// The centre of a drawn body whose unit stands at `root` with its body
/// moved `offset` yards up off its rest pose.
pub fn drawn_centre(root: Vec3, offset: f32, pet: bool) -> Vec3 {
    root + Vec3::Y * (offset + if pet { PET_BODY_Y } else { 0.0 })
}

/// The point `height` yards above the drawn body's feet: on a pet, at its
/// stature.
pub fn drawn_point(root: Vec3, offset: f32, height: f32, pet: bool) -> Vec3 {
    let local = if pet {
        PET_BODY_Y + (height - COMBATANT_Y) * PET_STATURE
    } else {
        height - COMBATANT_Y
    };
    root + Vec3::Y * (offset + local)
}

/// The view depth of the nearest point of a drawn body centred at `centre`.
pub fn body_nearest(cam: &Transform, centre: Vec3, pet: bool) -> f32 {
    if pet {
        depth(cam, centre) - PET_BOUND
    } else {
        depth(cam, centre - Vec3::Y * 0.75).min(depth(cam, centre + Vec3::Y * 0.75)) - 0.5
    }
}

/// Where a body runs and how far its drawn body stands off its rest pose,
/// `frame` frames of `dt` in: up to 7.5 yd/s about `start`, a 0.1 yd gait
/// bob, and a Cyclone's 1.5 yd lift from 0.5 s. The expectation is this
/// function of the frame count, never the rig's own clock.
pub fn gait(start: Vec3, frame: u32, dt: f32) -> (Vec3, f32) {
    let t = frame as f32 * dt;
    let run = Vec3::new(3.0 * (t * 2.5).sin(), 0.0, 2.0 * (t * 2.3).sin());
    let lift = if t >= 0.5 { 1.5 } else { 0.0 };
    (start + run, 0.1 * (t * 9.0).sin() + lift)
}

/// A piece truly at `truly`, drawn at `drawn` scaled by `k`, in front of the
/// body centred at `centre`: asserts it is drawn on its own view ray, at the
/// ratio of its depths, and at least the clearance in front of the body's
/// nearest point. Returns whether it was moved.
pub fn assert_held(
    label: &str,
    cam: &Transform,
    truly: Vec3,
    drawn: Vec3,
    k: f32,
    centre: Vec3,
    pet: bool,
) -> bool {
    let nearest = body_nearest(cam, centre, pet);
    let eye = cam.translation;
    assert!(
        depth(cam, drawn) <= nearest - CLEARANCE + 1e-3,
        "{label}: drawn at depth {} behind the drawn body's nearest {nearest}",
        depth(cam, drawn)
    );
    let moved = drawn.distance(truly) > 1e-4;
    if moved {
        assert!(
            (drawn - eye).normalize().dot((truly - eye).normalize()) > 1.0 - 1e-6,
            "{label}: off its view ray"
        );
        assert!(
            (k - depth(cam, drawn) / depth(cam, truly)).abs() < 1e-3,
            "{label}: scaled {k}, its depth ratio {}",
            depth(cam, drawn) / depth(cam, truly)
        );
    } else {
        assert!((k - 1.0).abs() < 1e-4, "{label}: unmoved but scaled {k}");
    }
    moved
}

/// Where a rig drawn at `drawn` at scale `k` (a homothety about the eye)
/// truly is.
pub fn unheld(cam: &Transform, drawn: Vec3, k: f32) -> Vec3 {
    cam.translation + (drawn - cam.translation) / k
}
