//! The editing camera's input: the bindings that drive Bevy's pan-orbit
//! controller, which ships none of its own.
//!
//! A host puts Bevy's `PanOrbitCamera` and a [`CameraBindings`] on a camera.
//! The bindings default to Studio's: the left button orbits, the right pans,
//! the wheel zooms.
//!
//! **A touch screen drives the same camera.** One finger is the left button:
//! it orbits, or pans if the bindings pan with the left button. A second
//! finger landing on the same view turns the gesture into a pinch, as
//! three.js's OrbitControls does: the point between the two fingers pans the
//! view and the distance between them zooms it, by the ratio it changed —
//! spread twice as far apart, the camera stands half as far from its target.
//! Lifting one of the two leaves the other orbiting from where it is;
//! lifting the last ends the gesture as a button coming up does. A finger
//! moves no button and no cursor, so it is followed through the pointer
//! `bevy_picking` keeps for it.
//!
//! **Which way is up is each camera's own**: the controller's
//! `orbit_constraint`, Bevy's Y by default. A view of a Z-up world, such as a
//! face's, sets it to that world's up on its camera, and a robot scene's
//! camera in the same app keeps Y.
//!
//! **A gesture is the camera's only if it begins on the scene.** A press that
//! lands on a UI node — a panel, a toggle, a slider — reaches that node and
//! not the window, so it never starts one; neither does a press that takes a
//! gizmo's handle, nor a press with another button on a handle, which is the
//! host's (`GizmoPress`): a right-drag begun within a handle's reach does not
//! pan. Once begun, a gesture is the camera's until its button
//! comes up, wherever the pointer goes, so nothing it passes over can take
//! it. A scroll over the scene zooms; over UI it does not.
//!
//! **Every gesture moves about the same point: the view's target.** It sits on
//! the camera's axis at the controller's anchor depth, which the host sets
//! when it frames the scene. An orbit turns about it, a pan carries it with
//! the view, and a zoom closes on it. Where the press lands does not matter,
//! on the robot or beside it, so a gesture behaves the same from anywhere in
//! the scene — as an orbit target does in three.js's OrbitControls.
//!
//! **A zoom is OrbitControls' zoom.** Each scroll moves the camera along its
//! axis at once, scaling its distance to the target by
//! `0.95^(|pixels| × 0.01 × zoom_speed)`: no smoothing to spread a scroll
//! over the frames after it, and no momentum of its own. Under an
//! orthographic projection, where moving the camera changes nothing on
//! screen, the same factor scales the projection instead, unbounded as
//! OrbitControls' orthographic zoom is by default. What the camera has
//! moved is exactly what has been scrolled, so a zoom stops the moment the
//! scrolling does. As in OrbitControls, a scroll during an orbit or a pan is
//! ignored.
//!
//! **Inertia is one choice, as Studio's damping is.** With
//! [`CameraBindings::inertia`] off, an orbit or pan stops when its button
//! comes up, and a trackpad zoom stops when the fingers lift: macOS keeps
//! scrolling for a while afterward, as the fingers would have carried on,
//! and the camera ignores that. With it on, an orbit or pan carries on and
//! slows, and the trackpad's own inertia zooms on. A mouse wheel has no
//! inertia either way.
//!
//! **A floor, when a host sets one, keeps the camera above it**
//! ([`CameraBindings::floor`]), as Studio keeps its camera above the ground:
//! wherever an orbit, pan or zoom leaves the camera below the floor, it is
//! raised back to it and turned to look at the target again, so an orbit
//! that dips toward the floor slides along it instead. A face editor has no
//! floor and sets none.
//!
//! Drags are measured as the cursor's movement in logical pixels rather than
//! the mouse's raw motion, so a pan keeps what was pressed under the pointer
//! as the controller means it to.
//!
//! **A drag carries on past the window's edge**, as Studio's does: the cursor
//! is followed through the moves the platform reports while the button is
//! held, which go on outside the window — a browser captures the pointer to
//! the canvas on the press — and not through the window's cursor position,
//! which goes empty outside it. Followed that way, a drag out and back would
//! stall at the edge and then jump by everything it travelled outside.

use bevy::camera::{NormalizedRenderTarget, RenderTarget};
use bevy::camera_controller::pan_orbit_camera::controller::momentum::Velocity;
use bevy::camera_controller::pan_orbit_camera::controller::motion::CurrentMotion;
use bevy::camera_controller::pan_orbit_camera::prelude::{
    DefaultPanOrbitCameraPlugins, PanOrbitCamera,
};
use bevy::camera_controller::pan_orbit_camera::SyncCameraPosition;
use bevy::ecs::system::SystemParam;
use bevy::input::mouse::MouseScrollUnit;
use bevy::input::touch::TouchPhase;
use bevy::math::DVec3;
use bevy::picking::events::{Pointer, PointerPress, PointerScroll};
use bevy::picking::pointer::{PointerButton, PointerId};
use bevy::prelude::*;
use bevy::window::{CursorMoved, PrimaryWindow};

use crate::fingers::Fingers;
use crate::pick::on_the_scene;
use crate::transform_gizmo::{keeps_press, GizmoPointer, HandleFinder, TransformGizmoSystems};

/// Which inputs move a camera ([module docs](self)).
#[derive(Component, Clone, Copy, Debug)]
#[require(PanOrbitCamera)]
pub struct CameraBindings {
    pub orbit: MouseButton,
    pub pan: MouseButton,
    /// How strongly a scroll zooms: OrbitControls' `zoomSpeed`.
    pub zoom_speed: f32,
    /// How many pixels of scrolling one line of a wheel counts as. A wheel
    /// reports lines and a trackpad pixels; this puts them on one scale.
    pub pixels_per_line: f32,
    /// Whether motion carries on after the input stops ([module docs](self)).
    pub inertia: bool,
    /// A height the camera may not go below ([module docs](self)).
    pub floor: Option<CameraFloor>,
    /// How near and how far a zoom may take the camera from its target:
    /// OrbitControls' `minDistance` and `maxDistance`. A zoom stops at either
    /// rather than passing into the target or shrinking it to nothing.
    pub min_distance: f32,
    pub max_distance: f32,
}

/// A height the camera is kept at or above, measured along `up` from the
/// world's origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFloor {
    pub up: Dir3,
    pub height: f32,
}

impl Default for CameraBindings {
    /// Studio's: left orbits, right pans, the wheel zooms.
    fn default() -> Self {
        Self {
            orbit: MouseButton::Left,
            pan: MouseButton::Right,
            zoom_speed: 1.0,
            // A browser's wheel step, so a notch zooms as it does in Studio.
            pixels_per_line: 100.0,
            min_distance: 0.0,
            max_distance: f32::INFINITY,
            inertia: false,
            floor: None,
        }
    }
}

/// The gesture in hand.
#[derive(Resource, Default)]
struct Gesture(Option<Held>);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    camera: Entity,
    by: By,
    /// The window the press landed in, whose cursor the gesture follows.
    window: Entity,
    /// Where that cursor or finger was last frame, in logical pixels; for a
    /// pinch, the point between its two fingers.
    last: Vec2,
}

/// What holds a gesture.
#[derive(Clone, Copy, Debug, PartialEq)]
enum By {
    /// A mouse button, followed through its window's cursor.
    Button(MouseButton),
    /// One finger, orbiting or panning as the left button would.
    Finger(PointerId),
    /// Two fingers, panning by the point between them and zooming by the
    /// distance between them, which was `span` logical pixels last frame.
    Pinch { fingers: [PointerId; 2], span: f32 },
}

/// Where a trackpad's scrolling stands, read from the phases its scrolls
/// carry. The fingers' scrolling runs from a start to an end; the inertia
/// that follows runs from a second start, straight after that end, to its own
/// end. A mouse wheel's scrolls carry no phase but movement, and leave this
/// as it is.
#[derive(Resource, Default)]
struct Trackpad {
    /// When the fingers last lifted.
    lifted: Option<f32>,
    /// Whether the scrolling now arriving is the inertia's.
    coasting: bool,
}

/// How soon after the fingers lift a start is the inertia's rather than a
/// new gesture's, in seconds. macOS begins the inertia at once, and fingers
/// cannot come back down that fast.
const INERTIA_FOLLOWS: f32 = 0.05;

impl Trackpad {
    /// Takes in a scroll's phase at `now`, and says whether the scroll is the
    /// inertia's.
    fn coasting(&mut self, phase: TouchPhase, now: f32) -> bool {
        match phase {
            TouchPhase::Started => {
                self.coasting = self
                    .lifted
                    .take()
                    .is_some_and(|lifted| now - lifted <= INERTIA_FOLLOWS);
                self.coasting
            }
            TouchPhase::Ended | TouchPhase::Canceled => {
                let coasting = self.coasting;
                if coasting {
                    self.coasting = false;
                } else {
                    self.lifted = Some(now);
                }
                coasting
            }
            TouchPhase::Moved => self.coasting,
        }
    }
}

pub struct CameraInputPlugin;

impl Plugin for CameraInputPlugin {
    /// Both consumers sharing an app may add it; it installs once.
    fn is_unique(&self) -> bool {
        false
    }

    fn build(&self, app: &mut App) {
        if !crate::installed::first_install::<Self>(app) {
            return;
        }
        app.add_plugins(DefaultPanOrbitCameraPlugins)
            .init_resource::<Gesture>()
            .init_resource::<Trackpad>()
            .add_observer(start_gesture)
            .add_observer(zoom)
            // After the gizmos' pointer handling, so a handle taken by the
            // same press that began a gesture ends the gesture before it
            // moves the view.
            .add_systems(Update, drag.after(TransformGizmoSystems))
            .add_systems(PreUpdate, keep_above_floor.after(SyncCameraPosition));
    }
}

/// The cameras a gesture can move, with their bindings.
type Cameras<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Camera,
        &'static CameraBindings,
        &'static mut PanOrbitCamera,
        &'static mut Transform,
    ),
>;

/// Every camera, with what it draws to, and the primary window, which a
/// camera drawing to "the primary window" means.
#[derive(SystemParam)]
struct AllCameras<'w, 's> {
    cameras: Query<'w, 's, (Entity, &'static Camera, &'static RenderTarget)>,
    primary: Query<'w, 's, Entity, With<PrimaryWindow>>,
}

/// The camera a gesture by `pointer` belongs to, if any: of the cameras
/// drawing to the window the pointer is in, the topmost active one whose
/// viewport holds it — bound or not, so a view drawn over a bound one
/// shields it — and only if that camera has bindings. An inactive camera, a
/// view beneath another, one in another window and one drawing to an image,
/// such as an outline's mask, never moves.
fn camera_under(pointer: &Pointer, all: &AllCameras, bound: &Cameras) -> Option<Entity> {
    let primary = all.primary.iter().next();
    topmost(
        pointer.position,
        all.cameras
            .iter()
            .filter(|(_, _, target)| target.normalize(primary).as_ref() == Some(&pointer.target))
            .map(|(entity, camera, _)| {
                (
                    entity,
                    camera.is_active,
                    camera.order,
                    camera.logical_viewport_rect(),
                )
            }),
    )
    .filter(|entity| bound.contains(*entity))
}

/// The topmost of `cameras` — each its entity, whether it is active, its
/// order and its viewport — whose viewport holds `position`.
fn topmost(
    position: Vec2,
    cameras: impl Iterator<Item = (Entity, bool, isize, Option<Rect>)>,
) -> Option<Entity> {
    cameras
        .filter(|(_, active, _, viewport)| {
            *active && viewport.is_some_and(|rect| rect.contains(position))
        })
        .max_by_key(|(_, _, order, _)| *order)
        .map(|(entity, ..)| entity)
}

/// Starts an orbit or a pan on a press that reaches the scene, or turns a
/// finger's into a pinch when a second finger lands on the same view.
#[allow(clippy::too_many_arguments)]
fn start_gesture(
    press: On<PointerPress>,
    windows: Query<(), With<Window>>,
    gizmos: Option<Res<GizmoPointer>>,
    finder: HandleFinder,
    fingers: Fingers,
    all: AllCameras,
    mut cameras: Cameras,
    mut gesture: ResMut<Gesture>,
) {
    if !on_the_scene(press.entity, press.original_event_target(), &windows) {
        return;
    }
    // A button a gizmo already owns keeps the gesture from starting — a drag
    // in hand, or one ended by its gizmo going inert or being taken away —
    // and so does a press with any button but the primary on a handle, which
    // is the host's (`GizmoPress`). A primary press on a handle the pointer
    // is merely over may never take it, and when it does, the gesture gives
    // way to it at once (`drag`).
    let pointer = &press.pointer;
    if gizmos.as_ref().is_some_and(|gizmos| {
        keeps_press(press.button, gizmos, || {
            finder.at(pointer.position, &pointer.target)
        })
    }) {
        return;
    }
    if let Some(held) = gesture.0 {
        if let Some(pinch) = pinch(held, pointer, &fingers, &all, &mut cameras) {
            gesture.0 = Some(pinch);
        }
        return;
    }
    let button = match press.button {
        PointerButton::Primary => MouseButton::Left,
        PointerButton::Secondary => MouseButton::Right,
        PointerButton::Middle => MouseButton::Middle,
    };
    let position = press.pointer.position;
    let NormalizedRenderTarget::Window(window) = &press.pointer.target else {
        return;
    };
    let window = window.entity();
    let Some(entity) = camera_under(&press.pointer, &all, &cameras) else {
        return;
    };
    let Ok((_, _, bindings, mut controller, _)) = cameras.get_mut(entity) else {
        return;
    };
    if !start(&mut controller, bindings, button) {
        return;
    }
    gesture.0 = Some(Held {
        camera: entity,
        by: if pointer.id.is_touch() {
            By::Finger(pointer.id)
        } else {
            By::Button(button)
        },
        window,
        last: position,
    });
}

/// Starts the motion `button` is bound to, saying whether it is bound to one.
fn start(controller: &mut PanOrbitCamera, bindings: &CameraBindings, button: MouseButton) -> bool {
    if button == bindings.orbit {
        controller.start_orbit(None);
    } else if button == bindings.pan {
        controller.start_pan(None);
    } else {
        return false;
    }
    true
}

/// The pinch a second finger landing at `pointer` makes of the one-finger
/// gesture `held`, if it lands on the same view while the first is still
/// down. The first finger's motion stops where it is, without carrying on,
/// and a pan begins from the point between the two.
fn pinch(
    held: Held,
    pointer: &Pointer,
    fingers: &Fingers,
    all: &AllCameras,
    cameras: &mut Cameras,
) -> Option<Held> {
    let By::Finger(first) = held.by else {
        return None;
    };
    if !pointer.id.is_touch() || pointer.id == first {
        return None;
    }
    let at = fingers.down(first)?;
    if at.target != pointer.target || camera_under(pointer, all, cameras) != Some(held.camera) {
        return None;
    }
    let (_, _, _, mut controller, _) = cameras.get_mut(held.camera).ok()?;
    controller.end_move();
    controller.current_motion = CurrentMotion::Stationary;
    controller.start_pan(None);
    Some(Held {
        by: By::Pinch {
            fingers: [first, pointer.id],
            span: at.position.distance(pointer.position),
        },
        last: at.position.midpoint(pointer.position),
        ..held
    })
}

/// Feeds the gesture in hand the cursor's or the fingers' movement, and ends
/// it when its button comes up or its last finger lifts — at once, or
/// carrying on, as the bindings ask.
fn drag(
    buttons: Res<ButtonInput<MouseButton>>,
    mut moves: MessageReader<CursorMoved>,
    fingers: Fingers,
    gizmos: Option<Res<GizmoPointer>>,
    mut cameras: Query<(
        &mut PanOrbitCamera,
        &CameraBindings,
        &mut Transform,
        Option<&mut Projection>,
    )>,
    mut gesture: ResMut<Gesture>,
) {
    // Where the latest move in the gesture's window put the cursor, wherever
    // that is relative to the window's bounds. Every move is read every
    // frame, so a gesture's first frame sees only the moves since the frame
    // before it, not ones queued while no gesture was in hand.
    let moved = moves.read().fold(None, |latest, moved| match gesture.0 {
        Some(held) if moved.window == held.window => Some(moved.position),
        _ => latest,
    });
    let Some(held) = gesture.0 else {
        return;
    };
    let Ok((mut controller, bindings, mut transform, mut projection)) =
        cameras.get_mut(held.camera)
    else {
        gesture.0 = None;
        return;
    };
    // A gizmo drag owns the pointer. A gesture can begin on the same press
    // that takes a handle — the first frame the pointer reaches the handle,
    // before it is known to be over it — and it yields at once, without
    // carrying on, so the view never turns under a handle in hand.
    if gizmos.is_some_and(|gizmos| gizmos.dragging.is_some()) {
        controller.end_move();
        controller.current_motion = CurrentMotion::Stationary;
        gesture.0 = None;
        return;
    }
    let end = |controller: &mut PanOrbitCamera| {
        controller.end_move();
        if !bindings.inertia {
            controller.current_motion = CurrentMotion::Stationary;
        }
    };
    // Where the gesture's pointer is now, and how far a pinch's fingers are
    // apart. The movement is sent every frame, zero when the pointer held
    // still: the controller keeps applying the last input it was sent until
    // another replaces it, so a frame that sent nothing would turn the view
    // again by the previous frame's movement.
    let (at, by) = match held.by {
        By::Button(button) => {
            if !buttons.pressed(button) {
                end(&mut controller);
                gesture.0 = None;
                return;
            }
            // The cursor is followed on the window or off it ([module
            // docs](self)).
            (moved.unwrap_or(held.last), held.by)
        }
        By::Finger(finger) => {
            let Some(at) = fingers.down(finger) else {
                end(&mut controller);
                gesture.0 = None;
                return;
            };
            (at.position, held.by)
        }
        By::Pinch {
            fingers: pair,
            span,
        } => match pair.map(|finger| fingers.down(finger).map(|at| at.position)) {
            [Some(a), Some(b)] => {
                let apart = a.distance(b);
                // Fingers so close they are one point say nothing about a
                // zoom; the span is kept until they part.
                if apart >= 1.0 && span >= 1.0 {
                    zoom_by(
                        f64::from(span / apart),
                        &mut controller,
                        bindings,
                        &mut transform,
                        projection.as_deref_mut(),
                    );
                }
                (
                    a.midpoint(b),
                    By::Pinch {
                        fingers: pair,
                        span: if apart >= 1.0 { apart } else { span },
                    },
                )
            }
            // One finger lifted: the other orbits on from where it is.
            [Some(left), None] | [None, Some(left)] => {
                let finger = pair[usize::from(fingers.down(pair[0]).is_none())];
                controller.end_move();
                controller.current_motion = CurrentMotion::Stationary;
                if !start(&mut controller, bindings, MouseButton::Left) {
                    gesture.0 = None;
                    return;
                }
                gesture.0 = Some(Held {
                    by: By::Finger(finger),
                    last: left,
                    ..held
                });
                return;
            }
            [None, None] => {
                end(&mut controller);
                gesture.0 = None;
                return;
            }
        },
    };
    controller.send_screenspace_input(at - held.last);
    gesture.0 = Some(Held {
        last: at,
        by,
        ..held
    });
}

/// The camera's distance to its target after scrolling `pixels` — upward
/// positive, closing on the target — as OrbitControls' wheel zoom scales it.
fn dolly(distance: f64, pixels: f32, zoom_speed: f32) -> f64 {
    let scale = 0.95_f64.powf(f64::from(zoom_speed * (pixels * 0.01).abs()));
    if pixels > 0.0 {
        distance * scale
    } else {
        distance / scale
    }
}

/// Zooms the camera under a scroll that reaches the scene toward its target,
/// unless an orbit or pan is in hand.
#[allow(clippy::too_many_arguments)]
fn zoom(
    scroll: On<PointerScroll>,
    windows: Query<(), With<Window>>,
    all: AllCameras,
    mut cameras: Cameras,
    mut projections: Query<&mut Projection>,
    gesture: Res<Gesture>,
    time: Res<Time>,
    mut trackpad: ResMut<Trackpad>,
) {
    if !on_the_scene(scroll.entity, scroll.original_event_target(), &windows) {
        return;
    }
    // Read every scroll's phase, taken or not, so the inertia is still told
    // from the fingers when the scrolling around it was ignored.
    let coasting = trackpad.coasting(scroll.phase, time.elapsed_secs());
    if gesture.0.is_some() {
        return;
    }
    let Some(entity) = camera_under(&scroll.pointer, &all, &cameras) else {
        return;
    };
    if let Ok((_, _, bindings, mut controller, mut transform)) = cameras.get_mut(entity) {
        if coasting && !bindings.inertia {
            return;
        }
        let pixels = scroll.y
            * match scroll.unit {
                MouseScrollUnit::Line => bindings.pixels_per_line,
                MouseScrollUnit::Pixel => 1.0,
            };
        if pixels == 0.0 {
            return;
        }
        zoom_by(
            dolly(1.0, pixels, bindings.zoom_speed),
            &mut controller,
            bindings,
            &mut transform,
            projections.get_mut(entity).ok().as_deref_mut(),
        );
    }
}

/// Zooms a camera by `factor`: its distance to its target is scaled by it,
/// within the bindings' bounds, or under an orthographic projection the
/// projection's scale is.
fn zoom_by(
    factor: f64,
    controller: &mut PanOrbitCamera,
    bindings: &CameraBindings,
    transform: &mut Transform,
    projection: Option<&mut Projection>,
) {
    if let Some(Projection::Orthographic(lens)) = projection {
        zoom_orthographic(lens, controller, transform, factor as f32);
        return;
    }
    let distance = controller.last_anchor_depth().abs();
    let closer = (distance * factor).clamp(
        f64::from(bindings.min_distance),
        f64::from(bindings.max_distance),
    );
    let forward = transform.forward().as_vec3();
    transform.translation += forward * (distance - closer) as f32;
    stand_at(controller, closer);
}

/// Puts a camera's target `depth` along its axis, and the anchor of any
/// motion in hand or carrying on with it, so the motion turns about or
/// carries the target where it now stands.
fn stand_at(controller: &mut PanOrbitCamera, depth: f64) {
    controller.last_anchor_depth = -depth;
    match &mut controller.current_motion {
        CurrentMotion::UserControlled { anchor, .. }
        | CurrentMotion::Momentum {
            velocity: Velocity::Orbit { anchor, .. } | Velocity::Pan { anchor, .. },
            ..
        } => anchor.z = -depth,
        _ => {}
    }
}

/// Zooms an orthographic camera by scaling its projection by `factor`.
///
/// The controller keeps an orthographic camera at a depth from its target set
/// by the scale. It is moved there along its axis here, at once, with its
/// target and the anchor of any gesture carrying on under inertia moved to
/// match, as a perspective zoom moves them: the controller turns an orbit
/// about that anchor before it places the camera, so an anchor moved alone
/// would shift the point the view turns about.
fn zoom_orthographic(
    lens: &mut OrthographicProjection,
    controller: &mut PanOrbitCamera,
    transform: &mut Transform,
    factor: f32,
) {
    lens.scale *= factor;
    let settings = &controller.orthographic;
    let depth = f64::from((settings.scale_to_near_clip * lens.scale).clamp(
        settings.near_clip_limits.start,
        settings.near_clip_limits.end,
    ));
    let distance = controller.last_anchor_depth().abs();
    let forward = transform.forward().as_vec3();
    transform.translation += forward * (distance - depth) as f32;
    stand_at(controller, depth);
}

/// Where a camera at `at`, `depth` from its target along its axis, stands
/// once kept above `floor`: raised to it if below, and turned back to the
/// target. `None` when it is not below.
fn above_floor(at: &Transform, depth: f32, floor: CameraFloor) -> Option<Transform> {
    let up = floor.up.as_vec3();
    let below = floor.height - at.translation.dot(up);
    if below <= 0.0 {
        return None;
    }
    let target = at.translation + at.forward().as_vec3() * depth;
    Some(Transform::from_translation(at.translation + up * below).looking_at(target, up))
}

/// Raises a camera the controller or a zoom has left below its floor.
fn keep_above_floor(mut cameras: Query<(&CameraBindings, &mut PanOrbitCamera, &mut Transform)>) {
    for (bindings, mut controller, mut transform) in &mut cameras {
        let Some(floor) = bindings.floor else {
            continue;
        };
        let depth = controller.last_anchor_depth().abs();
        let Some(raised) = above_floor(&transform, depth as f32, floor) else {
            continue;
        };
        // The controller's anchors are in view space; carry each through the
        // move in world space, so a motion in progress keeps its point.
        let (before, after) = (
            transform.to_matrix().as_dmat4(),
            raised.to_matrix().as_dmat4().inverse(),
        );
        let carry =
            |anchor: &mut DVec3| *anchor = after.transform_point3(before.transform_point3(*anchor));
        match &mut controller.current_motion {
            CurrentMotion::UserControlled { anchor, .. }
            | CurrentMotion::Momentum {
                velocity: Velocity::Orbit { anchor, .. } | Velocity::Pan { anchor, .. },
                ..
            } => carry(anchor),
            _ => {}
        }
        let target = transform.translation + transform.forward().as_vec3() * depth as f32;
        controller.last_anchor_depth = -f64::from(raised.translation.distance(target));
        *transform = raised;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The scrolling that starts straight after the fingers lift is the
    /// inertia's, until it ends; a mouse wheel's is never.
    #[test]
    fn inertia_is_the_scrolling_that_follows_a_lift() {
        let mut pad = Trackpad::default();
        assert!(!pad.coasting(TouchPhase::Started, 0.0));
        assert!(!pad.coasting(TouchPhase::Moved, 0.1));
        assert!(!pad.coasting(TouchPhase::Ended, 0.2));
        assert!(pad.coasting(TouchPhase::Started, 0.2));
        assert!(pad.coasting(TouchPhase::Moved, 0.5));
        assert!(pad.coasting(TouchPhase::Ended, 0.9));
        assert!(!pad.coasting(TouchPhase::Moved, 1.0), "a wheel after it");
    }

    /// The topmost active camera holding the pointer is the gesture's; an
    /// inactive one, one beneath, and one whose viewport misses are not.
    #[test]
    fn a_gesture_goes_to_the_topmost_active_camera_under_it() {
        let [beneath, above, inactive, elsewhere] =
            [1, 2, 3, 4].map(|index| Entity::from_raw_u32(index).unwrap());
        let full = Some(Rect::new(0.0, 0.0, 800.0, 600.0));
        let cameras = [
            (beneath, true, 0, full),
            (above, true, 1, full),
            (inactive, false, 5, full),
            (
                elsewhere,
                true,
                9,
                Some(Rect::new(900.0, 0.0, 1000.0, 100.0)),
            ),
        ];
        assert_eq!(
            topmost(Vec2::new(10.0, 10.0), cameras.into_iter()),
            Some(above)
        );
        assert_eq!(topmost(Vec2::new(850.0, 10.0), cameras.into_iter()), None);
    }

    /// A scroll up closes on the target by OrbitControls' factor, and the same
    /// scroll down undoes it exactly.
    #[test]
    fn a_scroll_scales_the_distance_and_its_reverse_undoes_it() {
        let closer = dolly(2.0, 100.0, 1.0);
        assert!((closer - 2.0 * 0.95).abs() < 1e-9, "{closer}");
        assert!((dolly(closer, -100.0, 1.0) - 2.0).abs() < 1e-9);
        assert!((dolly(2.0, 100.0, 2.0) - 2.0 * 0.95 * 0.95).abs() < 1e-9);
    }

    /// A scroll over an orthographic camera scales its projection by the
    /// zoom's factor, the camera moving along its axis only to the depth the
    /// controller keeps at that scale; over a perspective camera it moves the
    /// camera and leaves the projection.
    #[test]
    fn a_scroll_zooms_an_orthographic_camera_by_its_scale() {
        use bevy::camera::{ComputedCameraValues, RenderTargetInfo};
        use bevy::picking::backend::HitData;
        use bevy::picking::pointer::{Location, PointerId};
        use bevy::window::WindowRef;

        let scrolled = |projection: Projection| {
            let mut world = World::new();
            world.init_resource::<Gesture>();
            world.init_resource::<Trackpad>();
            world.init_resource::<Time>();
            world.add_observer(zoom);
            let window = world.spawn(Window::default()).id();
            let camera = world
                .spawn((
                    Camera {
                        computed: ComputedCameraValues {
                            target_info: Some(RenderTargetInfo {
                                physical_size: UVec2::splat(400),
                                scale_factor: 1.0,
                            }),
                            ..default()
                        },
                        ..default()
                    },
                    RenderTarget::Window(WindowRef::Entity(window)),
                    CameraBindings::default(),
                    projection,
                    Transform::from_xyz(0.0, 0.0, 5.0),
                ))
                .id();
            world
                .get_mut::<PanOrbitCamera>(camera)
                .unwrap()
                .last_anchor_depth = -5.0;
            let target =
                NormalizedRenderTarget::Window(WindowRef::Entity(window).normalize(None).unwrap());
            world.trigger(PointerScroll {
                entity: window,
                pointer: Pointer::new(
                    PointerId::Mouse,
                    Location {
                        target,
                        position: Vec2::splat(200.0),
                    },
                ),
                unit: MouseScrollUnit::Pixel,
                x: 0.0,
                y: 100.0,
                hit: HitData::new(window, 0.0, None, None),
                phase: TouchPhase::Moved,
            });
            world.flush();
            (
                world.get::<Projection>(camera).unwrap().clone(),
                world.get::<Transform>(camera).unwrap().translation,
            )
        };

        let (lens, at) = scrolled(Projection::Orthographic(
            OrthographicProjection::default_3d(),
        ));
        let Projection::Orthographic(lens) = lens else {
            panic!("still orthographic");
        };
        assert!((lens.scale - 0.95).abs() < 1e-6, "{}", lens.scale);
        let settings = PanOrbitCamera::default().orthographic;
        let depth = (settings.scale_to_near_clip * 0.95).clamp(
            settings.near_clip_limits.start,
            settings.near_clip_limits.end,
        );
        assert!(
            at.truncate() == Vec2::ZERO && (at.z - depth).abs() < 1e-4,
            "{at}: the target at the origin stays at the origin",
        );

        let (lens, at) = scrolled(Projection::Perspective(PerspectiveProjection::default()));
        assert!(matches!(lens, Projection::Perspective(_)));
        assert!((at.z - 5.0 * 0.95).abs() < 1e-4, "{at}");
    }

    /// An orthographic zoom keeps the point the view turns about where it
    /// was, for the camera's target and for an orbit carrying on under
    /// inertia: the camera moves to its scale's depth along its axis, and both
    /// anchors move with it.
    #[test]
    fn an_orthographic_zoom_keeps_the_point_an_orbit_turns_about() {
        use bevy::platform::time::Instant;

        let mut controller = PanOrbitCamera {
            current_motion: CurrentMotion::Momentum {
                velocity: Velocity::Orbit {
                    anchor: DVec3::new(0.0, 0.0, -1.0e6),
                    velocity: bevy::math::DVec2::ONE,
                },
                momentum_start: Instant::now(),
            },
            ..default()
        };
        controller.last_anchor_depth = -1.0e6;
        let mut lens = OrthographicProjection::default_3d();
        // Looking down −Z at the origin, a million units away.
        let mut at = Transform::from_xyz(0.0, 0.0, 1.0e6);
        zoom_orthographic(&mut lens, &mut controller, &mut at, 0.95);
        let CurrentMotion::Momentum {
            velocity: Velocity::Orbit { anchor, .. },
            ..
        } = controller.current_motion
        else {
            panic!("still carrying on");
        };
        // The point an anchor names: its depth along the camera's axis.
        let pivot = |depth: f64| f64::from(at.translation.z) + depth;
        assert!(
            pivot(anchor.z).abs() < 1e-3,
            "orbit pivot {}",
            pivot(anchor.z)
        );
        assert!(
            pivot(controller.last_anchor_depth).abs() < 1e-3,
            "target {}",
            pivot(controller.last_anchor_depth)
        );
        assert!(at.translation.z < 1.0e6, "the camera moved to its depth");
    }

    /// A camera below the floor is raised onto it and still looks at its
    /// target; one above it is left alone.
    #[test]
    fn a_camera_below_the_floor_is_raised_and_still_faces_its_target() {
        let floor = CameraFloor {
            up: Dir3::Y,
            height: 0.01,
        };
        let target = Vec3::new(0.0, 0.7, 0.0);
        let below = Transform::from_xyz(0.0, -0.5, 3.0).looking_at(target, Vec3::Y);
        let depth = below.translation.distance(target);
        let raised = above_floor(&below, depth, floor).expect("it was below");
        assert!((raised.translation.y - 0.01).abs() < 1e-5);
        assert!((raised.translation.z - 3.0).abs() < 1e-5);
        let facing = (target - raised.translation).normalize();
        assert!(raised.forward().as_vec3().abs_diff_eq(facing, 1e-5));
        let above = Transform::from_xyz(0.0, 1.0, 3.0).looking_at(target, Vec3::Y);
        assert!(above_floor(&above, 3.0, floor).is_none());
    }

    /// A drag follows the cursor out past the window's edge and back, by
    /// the moves the window reports, and ignores another window's. A frame
    /// with no move sends no movement, rather than nothing, which would leave
    /// the controller applying the movement before it.
    #[test]
    fn a_drag_follows_the_cursor_off_the_window_and_back() {
        use bevy::camera_controller::pan_orbit_camera::controller::inputs::MotionInputs;

        fn last_input(world: &mut World, camera: Entity) -> Option<Vec2> {
            match &world.get::<PanOrbitCamera>(camera)?.current_motion {
                CurrentMotion::UserControlled {
                    motion_inputs:
                        MotionInputs::OrbitZoom {
                            screenspace_inputs, ..
                        },
                    ..
                } => screenspace_inputs
                    .iter_unsmoothed()
                    .next()
                    .map(|(_, input)| input),
                _ => None,
            }
        }

        let mut world = World::new();
        world.init_resource::<Messages<CursorMoved>>();
        let mut buttons = ButtonInput::<MouseButton>::default();
        buttons.press(MouseButton::Left);
        world.insert_resource(buttons);
        let window = world.spawn_empty().id();
        let other = world.spawn_empty().id();
        let mut controller = PanOrbitCamera::default();
        controller.start_orbit(None);
        let camera = world
            .spawn((controller, CameraBindings::default(), Transform::default()))
            .id();
        world.insert_resource(Gesture(Some(Held {
            camera,
            by: By::Button(MouseButton::Left),
            window,
            last: Vec2::new(10.0, 10.0),
        })));
        // One system for the whole drag, as in an app, so its reader keeps its
        // place between frames rather than rereading the frame before.
        let drag = world.register_system(drag);
        let step = |world: &mut World, moves: &[(Entity, Vec2)]| {
            for &(window, position) in moves {
                world.write_message(CursorMoved {
                    window,
                    position,
                    delta: None,
                });
            }
            world.run_system(drag).unwrap();
            world.resource_mut::<Messages<CursorMoved>>().update();
            world.resource::<Gesture>().0.map(|held| held.last)
        };
        let off = Vec2::new(-40.0, 10.0);
        assert_eq!(
            step(&mut world, &[(window, off)]),
            Some(off),
            "followed off the window"
        );
        assert_eq!(last_input(&mut world, camera), Some(Vec2::new(-50.0, 0.0)));
        assert_eq!(
            step(
                &mut world,
                &[
                    (window, Vec2::new(-80.0, 12.0)),
                    (other, Vec2::new(5.0, 5.0))
                ]
            ),
            Some(Vec2::new(-80.0, 12.0)),
            "another window's move is not the gesture's",
        );
        assert_eq!(
            step(&mut world, &[]),
            Some(Vec2::new(-80.0, 12.0)),
            "no move is no movement"
        );
        assert_eq!(
            last_input(&mut world, camera),
            Some(Vec2::ZERO),
            "and says so"
        );
        let back = Vec2::new(30.0, 12.0);
        assert_eq!(
            step(&mut world, &[(window, back)]),
            Some(back),
            "and back on"
        );
    }

    /// Fingers that come back down after a pause start a gesture of their
    /// own, not inertia.
    #[test]
    fn a_later_start_is_a_new_gesture() {
        let mut pad = Trackpad::default();
        pad.coasting(TouchPhase::Started, 0.0);
        pad.coasting(TouchPhase::Ended, 0.2);
        assert!(!pad.coasting(TouchPhase::Started, 0.6));
        assert!(!pad.coasting(TouchPhase::Moved, 0.7));
    }

    /// What the camera's controller was last sent, and as which motion.
    fn motion(world: &World, camera: Entity) -> Option<(&'static str, Vec2)> {
        use bevy::camera_controller::pan_orbit_camera::controller::inputs::MotionInputs;

        match &world.get::<PanOrbitCamera>(camera)?.current_motion {
            CurrentMotion::UserControlled { motion_inputs, .. } => {
                let (kind, inputs) = match motion_inputs {
                    MotionInputs::OrbitZoom {
                        screenspace_inputs, ..
                    } => ("orbit", screenspace_inputs),
                    MotionInputs::PanZoom {
                        screenspace_inputs, ..
                    } => ("pan", screenspace_inputs),
                    MotionInputs::Zoom { .. } => return None,
                };
                Some((
                    kind,
                    inputs
                        .iter_unsmoothed()
                        .next()
                        .map_or(Vec2::ZERO, |(_, input)| input),
                ))
            }
            _ => None,
        }
    }

    /// A world with the camera's input observers and its drag, a window, and
    /// a camera five metres from its target drawing to the whole of it. Its
    /// fingers are moved by `PointerInput`, as `bevy_picking` moves them.
    struct Touching {
        world: World,
        window: Entity,
        camera: Entity,
        drag: bevy::ecs::system::SystemId,
        receive: bevy::ecs::system::SystemId,
    }

    impl Touching {
        fn new(projection: Projection) -> Self {
            use bevy::camera::{ComputedCameraValues, RenderTargetInfo};
            use bevy::picking::pointer::PointerInput;
            use bevy::window::WindowRef;

            let mut world = World::new();
            world.init_resource::<Gesture>();
            world.init_resource::<Trackpad>();
            world.init_resource::<Time>();
            world.init_resource::<ButtonInput<MouseButton>>();
            world.init_resource::<Messages<CursorMoved>>();
            world.init_resource::<Messages<PointerInput>>();
            world.init_resource::<bevy::picking::pointer::PointerMap>();
            world.add_observer(start_gesture);
            let window = world.spawn(Window::default()).id();
            let camera = world
                .spawn((
                    Camera {
                        computed: ComputedCameraValues {
                            target_info: Some(RenderTargetInfo {
                                physical_size: UVec2::splat(400),
                                scale_factor: 1.0,
                            }),
                            ..default()
                        },
                        ..default()
                    },
                    RenderTarget::Window(WindowRef::Entity(window)),
                    CameraBindings::default(),
                    projection,
                    Transform::from_xyz(0.0, 0.0, 5.0),
                ))
                .id();
            world
                .get_mut::<PanOrbitCamera>(camera)
                .unwrap()
                .last_anchor_depth = -5.0;
            let drag = world.register_system(drag);
            let receive = world.register_system(PointerInput::receive);
            Self {
                world,
                window,
                camera,
                drag,
                receive,
            }
        }

        fn location(&self, at: Vec2) -> bevy::picking::pointer::Location {
            use bevy::window::WindowRef;
            bevy::picking::pointer::Location {
                target: NormalizedRenderTarget::Window(
                    WindowRef::Entity(self.window).normalize(None).unwrap(),
                ),
                position: at,
            }
        }

        /// Puts finger `id` down at `at`, as a touch starting there does: its
        /// pointer is spawned, pressed, and the press reaches the window.
        fn land(&mut self, id: u64, at: Vec2) {
            use bevy::picking::backend::HitData;
            use bevy::picking::pointer::{PointerAction, PointerInput, PointerLocation};

            let location = self.location(at);
            let finger = PointerId::Touch(id);
            self.world
                .spawn((finger, PointerLocation::new(location.clone())));
            self.world.write_message(PointerInput::new(
                finger,
                location.clone(),
                PointerAction::Press(PointerButton::Primary),
            ));
            self.world.run_system(self.receive).unwrap();
            self.world.trigger(PointerPress {
                entity: self.window,
                pointer: Pointer::new(finger, location),
                button: PointerButton::Primary,
                hit: HitData::new(self.window, 0.0, None, None),
                count: 1,
            });
            self.world.flush();
        }

        fn act(&mut self, id: u64, at: Vec2, action: bevy::picking::pointer::PointerAction) {
            use bevy::picking::pointer::PointerInput;
            let location = self.location(at);
            self.world
                .write_message(PointerInput::new(PointerId::Touch(id), location, action));
            self.world.run_system(self.receive).unwrap();
        }

        fn slide(&mut self, id: u64, at: Vec2) {
            self.act(
                id,
                at,
                bevy::picking::pointer::PointerAction::Move { delta: Vec2::ZERO },
            );
        }

        fn lift(&mut self, id: u64, at: Vec2) {
            self.act(
                id,
                at,
                bevy::picking::pointer::PointerAction::Release(PointerButton::Primary),
            );
        }

        /// One frame of the drag.
        fn frame(&mut self) -> Option<(&'static str, Vec2)> {
            use bevy::picking::pointer::PointerInput;
            self.world.run_system(self.drag).unwrap();
            self.world.resource_mut::<Messages<PointerInput>>().update();
            self.world.resource_mut::<Messages<CursorMoved>>().update();
            motion(&self.world, self.camera)
        }

        fn distance(&self) -> f32 {
            self.world
                .get::<Transform>(self.camera)
                .unwrap()
                .translation
                .z
        }
    }

    /// One finger orbits by its own movement, which moves no cursor and no
    /// button. A second finger on the view makes a pinch: spreading the two
    /// zooms by the ratio of their spans without panning, and moving both
    /// pans by the point between them. Lifting one leaves the other
    /// orbiting, and lifting it ends the gesture without carrying on.
    #[test]
    fn a_finger_orbits_and_two_pinch() {
        let mut touch = Touching::new(Projection::Perspective(default()));
        touch.land(1, Vec2::new(100.0, 200.0));
        assert_eq!(touch.frame(), Some(("orbit", Vec2::ZERO)));
        touch.slide(1, Vec2::new(110.0, 205.0));
        assert_eq!(touch.frame(), Some(("orbit", Vec2::new(10.0, 5.0))));

        touch.land(2, Vec2::new(310.0, 205.0));
        assert_eq!(
            touch.frame(),
            Some(("pan", Vec2::ZERO)),
            "a second finger pans from the point between the two"
        );
        assert!((touch.distance() - 5.0).abs() < 1e-4);
        // From 200 apart to 300, about the same midpoint.
        touch.slide(1, Vec2::new(60.0, 205.0));
        touch.slide(2, Vec2::new(360.0, 205.0));
        assert_eq!(
            touch.frame(),
            Some(("pan", Vec2::ZERO)),
            "a spread pans not"
        );
        assert!(
            (touch.distance() - 5.0 * 200.0 / 300.0).abs() < 1e-3,
            "spread by half again, a third closer: {}",
            touch.distance()
        );
        let controller = touch.world.get::<PanOrbitCamera>(touch.camera).unwrap();
        assert!(
            (controller.anchor_view_space().unwrap().z + f64::from(touch.distance())).abs() < 1e-3,
            "the pan in hand carries the target where it now stands"
        );
        touch.slide(1, Vec2::new(80.0, 215.0));
        touch.slide(2, Vec2::new(380.0, 215.0));
        assert_eq!(touch.frame(), Some(("pan", Vec2::new(20.0, 10.0))));
        assert!(
            (touch.distance() - 5.0 * 200.0 / 300.0).abs() < 1e-3,
            "a pan zooms not"
        );

        touch.lift(2, Vec2::new(380.0, 215.0));
        assert_eq!(
            touch.frame(),
            Some(("orbit", Vec2::ZERO)),
            "the finger left down orbits"
        );
        touch.slide(1, Vec2::new(90.0, 215.0));
        assert_eq!(touch.frame(), Some(("orbit", Vec2::new(10.0, 0.0))));
        touch.lift(1, Vec2::new(90.0, 215.0));
        assert_eq!(touch.frame(), None, "lifted, it stops");
        assert!(touch.world.resource::<Gesture>().0.is_none());
    }

    /// A pinch over an orthographic camera scales its projection by the
    /// ratio of the fingers' spans, as a scroll scales it by its factor.
    #[test]
    fn a_pinch_zooms_an_orthographic_camera_by_its_scale() {
        let mut touch = Touching::new(Projection::Orthographic(
            OrthographicProjection::default_3d(),
        ));
        touch.land(1, Vec2::new(100.0, 200.0));
        touch.land(2, Vec2::new(300.0, 200.0));
        touch.frame();
        touch.slide(1, Vec2::new(150.0, 200.0));
        touch.slide(2, Vec2::new(250.0, 200.0));
        touch.frame();
        let Some(Projection::Orthographic(lens)) = touch.world.get::<Projection>(touch.camera)
        else {
            panic!("still orthographic");
        };
        assert!(
            (lens.scale - 2.0).abs() < 1e-5,
            "pinched to half: {}",
            lens.scale
        );
    }

    /// A second finger on another view, or after the first has lifted, is no
    /// pinch.
    #[test]
    fn a_pinch_needs_both_fingers_on_the_view() {
        let mut touch = Touching::new(Projection::Perspective(default()));
        touch.land(1, Vec2::new(100.0, 200.0));
        touch.frame();
        // Outside the camera's 400-pixel viewport.
        touch.land(2, Vec2::new(500.0, 200.0));
        assert_eq!(
            touch.frame(),
            Some(("orbit", Vec2::ZERO)),
            "still one finger's"
        );
        touch.lift(1, Vec2::new(100.0, 200.0));
        touch.frame();
        touch.land(3, Vec2::new(300.0, 200.0));
        assert_eq!(
            touch.frame(),
            Some(("orbit", Vec2::ZERO)),
            "a finger after the last one lifted starts a gesture of its own"
        );
    }
}
