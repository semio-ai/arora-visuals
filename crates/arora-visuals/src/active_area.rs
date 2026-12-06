//! The active area: the part of a view the user can see, when panels cover
//! the rest, so the view frames its subject there rather than in the middle
//! of the whole canvas.
//!
//! A host puts an [`ActiveArea`] on a camera: a rectangle within the camera's
//! viewport, in logical pixels from its top-left corner. The camera then
//! renders as a window onto a view the size of that rectangle, laid so the
//! rectangle's centre is the view's — Studio's `activeBounds`, which it
//! applies with three's `setViewOffset`, and here Bevy's [`SubCameraView`],
//! which takes the same three values.
//!
//! **The rectangle eases rather than jumps**, settling in about a tenth of a
//! second as Studio's spring does, so a panel sliding in carries the subject
//! along with it. Each ease is timed from the frame its target is first seen,
//! not from the frame before: a host that draws only on change hands the first
//! frame after an idle stretch the whole stretch as its delta, and counting it
//! would land a change set after idling at once. [`ActiveAreaShown`] is where
//! the eased rectangle stands this frame, for anything placed relative to it —
//! the view gizmo's corner, say.
//!
//! **It culls what it draws.** A framed camera's frustum is measured from the
//! window it draws, not the viewport's own centred view, so nothing it shows
//! is culled.
//!
//! **It frames; it does not decide gestures.** What happens to a press over a
//! covered part of the canvas is the host's, as it is in Studio, where the
//! panels are DOM elements that take their own presses.
//!
//! Removing [`ActiveArea`] renders the whole view again.

use bevy::camera::primitives::Frustum;
use bevy::camera::visibility::VisibilitySystems;
use bevy::camera::{CameraUpdateSystems, SubCameraView};
use bevy::prelude::*;
use bevy::shape::ViewFrustum;

/// The part of a camera's viewport the user can see ([module docs](self)).
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct ActiveArea(pub Rect);

/// Where a camera's active area stands this frame, as it eases toward its
/// [`ActiveArea`].
#[derive(Component, Clone, Copy, Debug, PartialEq)]
pub struct ActiveAreaShown(pub Rect);

/// How quickly the shown area closes on its target, as a time constant in
/// seconds: about a tenth of a second to settle, as Studio's spring does.
const EASE: f32 = 0.03;

/// An ease under way on a camera: the rectangle it set out from, the target
/// it heads for, and when it set out. Kept apart from [`ActiveAreaShown`] so
/// each frame is placed from the ease's start rather than stepped from the
/// last frame by that frame's delta, which after an idle stretch is the whole
/// stretch.
#[derive(Component, Clone, Copy, Debug, PartialEq)]
struct AreaEase {
    from: Rect,
    to: Rect,
    /// In seconds since startup, as `f64` so an ease keeps its timing in a
    /// session left open for days.
    since: f64,
}

impl AreaEase {
    /// Where the ease places the area at `elapsed` seconds since startup.
    fn at(&self, elapsed: f64) -> Rect {
        let progress = 1.0 - (-((elapsed - self.since) as f32) / EASE).exp();
        Rect {
            min: self.from.min.lerp(self.to.min, progress),
            max: self.from.max.lerp(self.to.max, progress),
        }
    }
}

/// Closer than this, in logical pixels, the shown area is the target.
const SETTLED: f32 = 0.01;

/// Where a camera's framing is set — its active area eased, a host's view
/// offset applied — in `PostUpdate`, before Bevy computes the camera's
/// projection from it, so a view is framed where this frame says. Anything
/// that follows a camera's framing, such as an outline's mask camera, orders
/// after it.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct FramingSystems;

pub struct ActiveAreaPlugin;

impl Plugin for ActiveAreaPlugin {
    /// Both consumers sharing an app may add it; it installs once.
    fn is_unique(&self) -> bool {
        false
    }

    fn build(&self, app: &mut App) {
        if !crate::installed::first_install::<Self>(app) {
            return;
        }
        app.add_systems(
            PostUpdate,
            (ease_areas, release_areas)
                .in_set(FramingSystems)
                .before(CameraUpdateSystems),
        )
        .add_systems(
            PostUpdate,
            frame_frusta
                .after(CameraUpdateSystems)
                .after(VisibilitySystems::UpdateFrusta)
                .before(VisibilitySystems::CheckVisibility),
        );
    }
}

/// A camera, what its frustum is measured from, and its frustum.
type CameraFrustum<'a> = (
    &'a Camera,
    &'a GlobalTransform,
    &'a Projection,
    &'a mut Frustum,
);
/// A camera whose frustum may have moved since it was last measured.
type CameraFrustumChanged = Or<(
    Changed<Camera>,
    Changed<GlobalTransform>,
    Changed<Projection>,
)>;

/// Measures each framed camera's frustum from the projection it draws with.
///
/// Bevy measures a camera's frustum from its projection alone, leaving out
/// its sub-view: a view the size of the whole viewport, centred on the
/// camera's axis. A camera framed on an active area draws another window
/// onto the scene — the area's view, which for a short, wide area reaches far
/// wider, laid off-centre — so anything drawn outside that frustum is culled
/// whole, and pops in and out as the camera turns rather than sliding out of
/// frame. A camera with no sub-view is measured as Bevy measures it, so one
/// whose area was removed is not left culling against the area's frustum.
fn frame_frusta(mut cameras: Query<CameraFrustum, CameraFrustumChanged>) {
    for (camera, transform, projection, mut frustum) in &mut cameras {
        *frustum = match camera.sub_camera_view {
            Some(_) => Frustum(ViewFrustum::from_clip_from_world_custom_far(
                &(camera.clip_from_view() * transform.affine().inverse()),
                &transform.translation(),
                &transform.back(),
                projection.far(),
            )),
            None => projection.compute_frustum(transform),
        };
    }
}

/// The sub-view that frames `area` in a viewport of `viewport`: the whole
/// view is the area's size, and the viewport looks onto it from the area's
/// origin turned back, so the area's centre lands on the view's.
pub fn framing(area: Rect, viewport: Vec2) -> SubCameraView {
    SubCameraView {
        full_size: area.size().round().max(Vec2::ONE).as_uvec2(),
        offset: -area.min,
        size: viewport.round().max(Vec2::ONE).as_uvec2(),
    }
}

/// A camera with an active area, where its area stands, and any ease under
/// way.
type FramedCamera<'a> = (
    Entity,
    &'a mut Camera,
    &'a ActiveArea,
    Option<&'a mut ActiveAreaShown>,
    Option<&'a mut AreaEase>,
);

/// Eases each camera's shown area toward its target and frames the camera on
/// it, writing only a change.
fn ease_areas(time: Res<Time>, mut commands: Commands, mut cameras: Query<FramedCamera>) {
    let elapsed = time.elapsed_secs_f64();
    for (entity, mut camera, area, shown, ease) in &mut cameras {
        let Some(viewport) = camera.logical_viewport_size() else {
            continue;
        };
        let target = area.0;
        let now = match shown {
            Some(mut shown) => {
                let ease = match ease {
                    Some(ease) if ease.to == target => Some(*ease),
                    // A new target sets out timed from this frame, so the
                    // first frame of an ease does not move the area however
                    // long the scene sat idle before it. It sets out from
                    // where the area stands — or, retargeting an ease under
                    // way, from where that ease places it now, so a target
                    // changing every frame (a panel sliding in) still carries
                    // the area along rather than holding it still.
                    _ if shown.0 != target => {
                        let fresh = AreaEase {
                            from: ease.as_deref().map_or(shown.0, |ease| ease.at(elapsed)),
                            to: target,
                            since: elapsed,
                        };
                        match ease {
                            Some(mut ease) => *ease = fresh,
                            None => {
                                commands.entity(entity).insert(fresh);
                            }
                        }
                        Some(fresh)
                    }
                    // Back at its target before a stale ease settled.
                    Some(_) => {
                        commands.entity(entity).remove::<AreaEase>();
                        None
                    }
                    None => None,
                };
                let next = match ease {
                    Some(ease) => {
                        let eased = ease.at(elapsed);
                        let settled = eased.min.distance(target.min) < SETTLED
                            && eased.max.distance(target.max) < SETTLED;
                        if settled {
                            commands.entity(entity).remove::<AreaEase>();
                            target
                        } else {
                            eased
                        }
                    }
                    None => target,
                };
                if shown.0 != next {
                    shown.0 = next;
                }
                next
            }
            // A camera's first area is taken at once: there is nothing on
            // screen yet to carry along.
            None => {
                commands.entity(entity).insert(ActiveAreaShown(target));
                target
            }
        };
        let wanted = Some(framing(now, viewport));
        if camera.sub_camera_view != wanted {
            camera.sub_camera_view = wanted;
        }
    }
}

/// Renders the whole view again on a camera whose active area was removed.
fn release_areas(
    mut commands: Commands,
    mut removed: RemovedComponents<ActiveArea>,
    mut cameras: Query<&mut Camera>,
) {
    for entity in removed.read() {
        if let Ok(mut camera) = cameras.get_mut(entity) {
            camera.sub_camera_view = None;
        }
        if let Ok(mut entity) = commands.get_entity(entity) {
            entity.remove::<(ActiveAreaShown, AreaEase)>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An area covering the whole viewport frames it unchanged; one beside a
    /// panel is the whole view, looked onto from its origin turned back — the
    /// values Studio hands `setViewOffset`.
    #[test]
    fn framing_is_studios_view_offset() {
        let viewport = Vec2::new(1280.0, 800.0);
        let whole = framing(Rect::new(0.0, 0.0, 1280.0, 800.0), viewport);
        assert_eq!(whole.full_size, UVec2::new(1280, 800));
        assert_eq!(whole.offset, Vec2::ZERO);
        assert_eq!(whole.size, UVec2::new(1280, 800));

        let beside = framing(Rect::new(0.0, 0.0, 900.0, 800.0), viewport);
        assert_eq!(beside.full_size, UVec2::new(900, 800));
        assert_eq!(beside.offset, Vec2::ZERO);
        assert_eq!(beside.size, UVec2::new(1280, 800));

        let right_of = framing(Rect::new(380.0, 0.0, 1280.0, 800.0), viewport);
        assert_eq!(right_of.full_size, UVec2::new(900, 800));
        assert_eq!(right_of.offset, Vec2::new(-380.0, 0.0));
    }

    /// A camera's first area is taken at once; a new one set after the scene
    /// sat idle — its first frame carrying the whole idle stretch as its
    /// delta, as a host drawing only on change hands it — still sets out from
    /// where the area stood and eases over the frames that follow.
    #[test]
    fn an_area_set_after_idling_eases() {
        use bevy::camera::{ComputedCameraValues, RenderTargetInfo};
        use bevy::ecs::system::RunSystemOnce;
        use std::time::Duration;

        let mut world = World::new();
        world.init_resource::<Time>();
        let camera = world
            .spawn((
                Camera {
                    computed: ComputedCameraValues {
                        target_info: Some(RenderTargetInfo {
                            physical_size: UVec2::new(1280, 800),
                            scale_factor: 1.0,
                        }),
                        ..default()
                    },
                    ..default()
                },
                ActiveArea(Rect::new(0.0, 0.0, 1280.0, 800.0)),
            ))
            .id();
        let frame = |world: &mut World, delta: Duration| {
            world.resource_mut::<Time>().advance_by(delta);
            world.run_system_once(ease_areas).unwrap();
            world.get::<ActiveAreaShown>(camera).unwrap().0
        };
        let nominal = Duration::from_secs_f32(1.0 / 60.0);

        let first = frame(&mut world, nominal);
        assert_eq!(first, Rect::new(0.0, 0.0, 1280.0, 800.0), "taken at once");

        let beside = Rect::new(0.0, 0.0, 900.0, 800.0);
        world.get_mut::<ActiveArea>(camera).unwrap().0 = beside;
        let mut widths = vec![frame(&mut world, Duration::from_millis(250)).max.x];
        for _ in 0..3 {
            widths.push(frame(&mut world, nominal).max.x);
        }
        // The long frame leaves most of the way still to go, rather than
        // landing within a fraction of a pixel of the target.
        assert!(
            widths[0] > 1090.0,
            "{widths:?}: the frame after idling moves less than halfway"
        );
        assert!(
            widths.windows(2).all(|w| w[1] < w[0]) && widths[3] > 901.0,
            "{widths:?}: the area closes on its target over several frames"
        );
        for _ in 0..30 {
            frame(&mut world, nominal);
        }
        assert_eq!(frame(&mut world, nominal), beside, "and settles on it");
    }

    /// A camera framed on a short, wide area draws much wider than its
    /// viewport's own frustum reaches: a box near the edge of what it draws is
    /// in its frustum, one beyond that edge is not, and removing the area
    /// measures the frustum as Bevy does again.
    #[test]
    fn a_framed_camera_culls_against_the_view_it_draws() {
        use bevy::camera::primitives::Aabb;
        use bevy::camera::{CameraProjection, ComputedCameraValues};
        use bevy::ecs::system::RunSystemOnce;
        use bevy::math::Affine3A;

        let viewport = Vec2::new(1600.0, 900.0);
        let sub = framing(Rect::new(210.0, 50.0, 1600.0, 330.0), viewport);
        let mut perspective = PerspectiveProjection::default();
        perspective.update(viewport.x, viewport.y);
        let drawn = perspective.get_clip_from_view_for_sub(&sub);
        let projection = Projection::Perspective(perspective);
        let mut world = World::new();
        let camera = world
            .spawn((
                Camera {
                    sub_camera_view: Some(sub),
                    computed: ComputedCameraValues {
                        clip_from_view: drawn,
                        ..default()
                    },
                    ..default()
                },
                GlobalTransform::default(),
                projection.clone(),
                Frustum::default(),
            ))
            .id();
        // A small box ten metres out, where the camera draws a point of the
        // canvas, in normalised device coordinates.
        let near = PerspectiveProjection::default().near;
        let at = |x: f32, y: f32| {
            let point = drawn.inverse().project_point3(Vec3::new(x, y, near / 10.0));
            Aabb::from_min_max(point - 0.05, point + 0.05)
        };
        let seen = |world: &World, aabb: &Aabb| {
            world.get::<Frustum>(camera).unwrap().intersects_obb(
                aabb,
                &Affine3A::IDENTITY,
                true,
                false,
            )
        };
        let edge = at(0.97, 0.97);
        let beyond = at(1.1, 0.0);

        let viewports = projection.compute_frustum(&GlobalTransform::default());
        assert!(
            !viewports.intersects_obb(&edge, &Affine3A::IDENTITY, true, false),
            "the viewport's own frustum misses a box the camera draws"
        );
        world.run_system_once(frame_frusta).unwrap();
        assert!(seen(&world, &edge), "a box the camera draws is kept");
        assert!(
            !seen(&world, &beyond),
            "a box beyond what it draws is culled"
        );

        world.get_mut::<Camera>(camera).unwrap().sub_camera_view = None;
        world.run_system_once(frame_frusta).unwrap();
        assert_eq!(
            world
                .get::<Frustum>(camera)
                .unwrap()
                .half_spaces
                .map(|h| h.normal_d()),
            viewports.half_spaces.map(|h| h.normal_d()),
            "without an area, the frustum is Bevy's own"
        );
    }

    /// A target that changes every frame — a panel sliding in, its edge a
    /// little further each frame — carries the area along with it rather than
    /// holding it where it stood until the target stops.
    #[test]
    fn an_area_retargeted_every_frame_moves() {
        use bevy::camera::{ComputedCameraValues, RenderTargetInfo};
        use bevy::ecs::system::RunSystemOnce;
        use std::time::Duration;

        let mut world = World::new();
        world.init_resource::<Time>();
        let camera = world
            .spawn((
                Camera {
                    computed: ComputedCameraValues {
                        target_info: Some(RenderTargetInfo {
                            physical_size: UVec2::new(1280, 800),
                            scale_factor: 1.0,
                        }),
                        ..default()
                    },
                    ..default()
                },
                ActiveArea(Rect::new(0.0, 0.0, 1280.0, 800.0)),
            ))
            .id();
        let nominal = Duration::from_secs_f32(1.0 / 60.0);
        let frame = |world: &mut World, width: f32| {
            world.get_mut::<ActiveArea>(camera).unwrap().0 = Rect::new(0.0, 0.0, width, 800.0);
            world.resource_mut::<Time>().advance_by(nominal);
            world.run_system_once(ease_areas).unwrap();
            world.get::<ActiveAreaShown>(camera).unwrap().0.max.x
        };

        frame(&mut world, 1280.0);
        let widths: Vec<f32> = (1..=10)
            .map(|i| frame(&mut world, 1280.0 - 38.0 * i as f32))
            .collect();
        assert!(
            widths.windows(2).all(|w| w[1] < w[0]) && widths[9] < 1000.0,
            "{widths:?}: the area follows the sliding target"
        );
    }
}
