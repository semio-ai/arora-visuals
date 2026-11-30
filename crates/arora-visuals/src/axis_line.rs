//! A dashed guide line along one direction from an entity's origin: the
//! line a frame's axis or a held gizmo handle constrains to, reaching well
//! past whatever marks the axis itself.
//!
//! An [`AxisLine`] on an entity draws it, in the entity's own space. It runs
//! out along its direction, or both ways through the origin: both ways where
//! something else already says which way is positive — a frame's arrows, a
//! gizmo's handles — and one way where the line alone has to.
//!
//! **Its reach and its dashes take a size, as a gizmo does** ([`GizmoSize`]),
//! so a line can stay fixed in the world or the same on screen however far.
//! Its width does not: it is always [`WIDTH_PX`] across wherever a camera is
//! given to measure with, so a guide never swells into a bar up close or
//! thins to nothing far away. It fades out over the outer half of its reach
//! rather than stopping on a hard edge. It is flat, fainter than a handle, drawn over
//! everything as the gizmos are, never picked and casts no shadow. It follows
//! the entity's position and turn but not its scale.

use bevy::asset::{embedded_asset, embedded_path, AssetPath};
use bevy::camera::visibility::{NoFrustumCulling, VisibilitySystems};
use bevy::camera::CameraUpdateSystems;
use bevy::light::NotShadowCaster;
use bevy::mesh::{CylinderAnchor, CylinderMeshBuilder, MeshVertexBufferLayoutRef};
use bevy::pbr::{MaterialPipeline, MaterialPipelineKey};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, CompareFunction, RenderPipelineDescriptor, ShaderType,
    SpecializedMeshPipelineError,
};
use bevy::shader::ShaderRef;

use crate::transform_gizmo::{metres_per_pixel, unit_size, GizmoPart, GizmoSize, TUBE};

/// A dashed line from this entity's origin ([module docs](self)).
#[derive(Component, Clone, Debug, PartialEq)]
pub struct AxisLine {
    /// Which way it runs, in the entity's own space.
    pub direction: Dir3,
    /// How far it reaches from the origin, in units of `size`.
    pub reach: f32,
    /// Whether it runs back through the origin as far again.
    pub both_ways: bool,
    /// The unit its reach and dashes are measured in. A size on screen is
    /// measured through `camera`, and shows nothing without one.
    pub size: GizmoSize,
    pub camera: Option<Entity>,
    pub colour: Color,
    pub style: LineStyle,
}

/// How a line is drawn: a guide's dashes that trail off, or an annotation's
/// solid stroke.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineStyle {
    /// In dashes counted out from the origin, or solid.
    pub dashed: bool,
    /// Fading out over the outer half of its reach, or stopping at its end.
    pub fades: bool,
    /// How much of its colour's alpha it is drawn with.
    pub opacity: f32,
}

impl LineStyle {
    /// A guide: dashed, fading, fainter than a handle.
    pub const GUIDE: Self = Self {
        dashed: true,
        fades: true,
        opacity: OPACITY,
    };
    /// A line that marks something itself: solid, ending where it ends, in
    /// its full colour.
    pub const SOLID: Self = Self {
        dashed: false,
        fades: false,
        opacity: 1.0,
    };
}

/// How wide a line is on screen, in logical pixels, when a camera is given.
pub const WIDTH_PX: f32 = 1.5;

/// One dash and the gap after it, in units of the line's size.
const DASH_PERIOD: f32 = 0.08;

/// How much of each period is dash.
const DUTY: f32 = 0.5;

/// Where along each half the line starts fading out, as a fraction of its
/// reach: the outer half trails off to nothing.
const FADE_FROM: f32 = 0.5;

/// How much fainter than its colour a guide is drawn.
const OPACITY: f32 = 0.6;

#[derive(ShaderType, Clone, Debug, Default)]
pub struct AxisLineUniform {
    pub colour: Vec4,
    pub dashes: f32,
    pub duty: f32,
    pub fade_from: f32,
    /// The line's width at each point as a share of the clip-space `w`
    /// there, so its width on screen is the same all along it; zero to keep
    /// the width the mesh is placed at, in metres.
    pub width_per_w: f32,
}

/// A line's material: one flat colour in dashes, never hidden; see
/// `axis_line.wesl`.
#[derive(Asset, TypePath, AsBindGroup, Clone, Debug, Default)]
pub struct AxisLineMaterial {
    #[uniform(0)]
    pub line: AxisLineUniform,
}

impl Material for AxisLineMaterial {
    fn vertex_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("axis_line.wesl")).with_source("embedded"),
        )
    }

    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("axis_line.wesl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        // A thin tube seen from any side: no face of it is a back face.
        descriptor.primitive.cull_mode = None;
        if let Some(depth) = descriptor.depth_stencil.as_mut() {
            depth.depth_compare = Some(CompareFunction::Always);
            depth.depth_write_enabled = Some(false);
        }
        Ok(())
    }
}

/// Where lines are placed, in `PostUpdate` after transforms propagate. Anything
/// placing a line's parent by hand after propagation — a gizmo does — runs
/// before it, so a line never trails what it marks by a frame.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct AxisLineSystems;

/// One drawn half of a line: `1.0` out along its direction, `-1.0` back.
#[derive(Component)]
pub(crate) struct Half(f32);

#[cfg(test)]
impl Half {
    /// The outward half, for a test that only needs its mark.
    pub(crate) fn stub() -> Self {
        Self(1.0)
    }
}

/// What a line's halves were built for, so a change rebuilds them.
#[derive(Component, PartialEq)]
struct Built {
    both_ways: bool,
    material: Handle<AxisLineMaterial>,
}

/// The unit tube every half is drawn with: a radius of one, a length of one,
/// standing up from its base.
#[derive(Resource)]
struct Tube(Handle<Mesh>);

pub struct AxisLinePlugin;

impl Plugin for AxisLinePlugin {
    /// Frames and gizmos each install this, and a host may too; installing it
    /// again does nothing.
    fn is_unique(&self) -> bool {
        false
    }

    fn build(&self, app: &mut App) {
        if app.is_plugin_added::<MaterialPlugin<AxisLineMaterial>>() {
            return;
        }
        embedded_asset!(app, "axis_line.wesl");
        // Every aid builds on this plugin, and each is kept to the view it is
        // seen through.
        app.add_plugins((
            MaterialPlugin::<AxisLineMaterial>::default(),
            crate::view_layer::ViewLayerPlugin,
        ))
        .add_systems(Startup, make_tube)
        .add_systems(
            PostUpdate,
            (drop_lines, build_lines, place_lines)
                .chain()
                .in_set(AxisLineSystems)
                .after(TransformSystems::Propagate)
                // A width in pixels is measured through the camera's
                // projection, which is brought to this frame's viewport there.
                .after(CameraUpdateSystems)
                // A half shown or hidden here is seen so in this frame: with
                // a frame drawn only on request, a change left for the next
                // one may not be drawn at all.
                .before(VisibilitySystems::VisibilityPropagate),
        );
    }
}

fn make_tube(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>) {
    let tube = CylinderMeshBuilder::new(1.0, 1.0, 12)
        .without_caps()
        .anchor(CylinderAnchor::Bottom);
    commands.insert_resource(Tube(meshes.add(tube)));
}

/// Lines whose settings changed this frame, with what they were built as.
type ChangedLines<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static AxisLine,
        Option<&'static Built>,
        Option<&'static Children>,
    ),
    Changed<AxisLine>,
>;

/// Builds the halves of each line that is new or has changed which ways it
/// runs.
fn build_lines(
    mut commands: Commands,
    tube: Option<Res<Tube>>,
    lines: ChangedLines,
    halves: Query<(), With<Half>>,
    mut materials: ResMut<Assets<AxisLineMaterial>>,
) {
    let Some(tube) = tube else {
        return;
    };
    for (entity, line, built, children) in &lines {
        if built.is_some_and(|built| built.both_ways == line.both_ways) {
            continue;
        }
        for child in children.into_iter().flatten() {
            if halves.contains(*child) {
                commands.entity(*child).despawn();
            }
        }
        let material = materials.add(AxisLineMaterial::default());
        commands.entity(entity).insert(Built {
            both_ways: line.both_ways,
            material: material.clone(),
        });
        let signs: &[f32] = if line.both_ways { &[1.0, -1.0] } else { &[1.0] };
        for sign in signs {
            commands.spawn((
                Half(*sign),
                Mesh3d(tube.0.clone()),
                MeshMaterial3d(material.clone()),
                Transform::default(),
                Visibility::Hidden,
                // The shader widens the tube by distance from the eye, past
                // the bounds of the mesh as placed, so near the edge of the
                // view those bounds can fall outside it while the line shows.
                NoFrustumCulling,
                GizmoPart,
                NotShadowCaster,
                Pickable::IGNORE,
                ChildOf(entity),
            ));
        }
    }
}

/// Takes a line's halves away from an entity no longer drawing one, leaving
/// its other children.
fn drop_lines(
    mut commands: Commands,
    mut removed: RemovedComponents<AxisLine>,
    children: Query<&Children>,
    halves: Query<(), With<Half>>,
) {
    for entity in removed.read() {
        let Ok(mut line) = commands.get_entity(entity) else {
            continue;
        };
        line.remove::<Built>();
        for child in children.iter_descendants(entity) {
            if halves.contains(child) {
                commands.entity(child).despawn();
            }
        }
    }
}

/// Where a line's width in pixels is measured: at its origin, or, with the
/// origin behind the camera, midway along the first half that comes out in
/// front of it, so a line running past the eye is drawn where it is seen
/// rather than hidden whole. `None` when none of it is in front.
fn measured_at(
    (camera, eye): (&Camera, &GlobalTransform),
    origin: Vec3,
    ends: impl IntoIterator<Item = Vec3>,
) -> Option<Vec3> {
    let seen = |point: Vec3| camera.world_to_viewport(eye, point).is_ok();
    if seen(origin) {
        return Some(origin);
    }
    ends.into_iter()
        .filter(|&end| seen(end))
        .map(|end| {
            // Where the half comes out past the near plane, to well under a
            // millimetre on any line a scene would draw.
            let (mut behind, mut before) = (origin, end);
            for _ in 0..24 {
                let middle = (behind + before) / 2.0;
                if seen(middle) {
                    before = middle;
                } else {
                    behind = middle;
                }
            }
            (before + end) / 2.0
        })
        .next()
}

/// The clip-space `w` of `point` through `camera`: its depth in front of the
/// eye under perspective, one under an orthographic projection.
fn clip_w((camera, eye): (&Camera, &GlobalTransform), point: Vec3) -> f32 {
    let view = eye.to_matrix().inverse() * point.extend(1.0);
    (camera.clip_from_view() * view).w
}

/// Lays each line's halves along it at its reach and width, and sets its
/// dashes and colour.
fn place_lines(
    lines: Query<(&AxisLine, &GlobalTransform, &Built, &Children), Without<Half>>,
    cameras: Query<(&Camera, &GlobalTransform), Without<Half>>,
    mut halves: Query<(&Half, &mut Transform, &mut GlobalTransform, &mut Visibility)>,
    mut materials: ResMut<Assets<AxisLineMaterial>>,
) {
    for (line, at, built, children) in &lines {
        let origin = at.translation();
        let camera = line.camera.and_then(|camera| cameras.get(camera).ok());
        let unit = match (line.size, camera) {
            (GizmoSize::World(metres), _) => Some(metres),
            (size, Some(camera)) => unit_size(size, camera, origin),
            (GizmoSize::Pixels(_), None) => None,
        };
        // The width in pixels holds along the whole line, not only where it is
        // measured: under perspective a point's metres per pixel go as its
        // clip-space `w`, so the shader widens the tube by `w`, at the share
        // of it measured here.
        let mut width_per_w = 0.0;
        let width = match camera {
            Some(camera) => unit
                .and_then(|unit| {
                    let signs: &[f32] = if line.both_ways { &[1.0, -1.0] } else { &[1.0] };
                    let ends = signs.iter().filter_map(|sign| {
                        let axis = at
                            .affine()
                            .transform_vector3(line.direction.as_vec3() * sign);
                        Some(origin + axis.try_normalize()? * line.reach * unit)
                    });
                    measured_at(camera, origin, ends)
                })
                .and_then(|point| {
                    let width = metres_per_pixel(camera, point)? * WIDTH_PX;
                    let w = clip_w(camera, point);
                    if w > f32::EPSILON {
                        width_per_w = width / w;
                    }
                    Some(width)
                }),
            None => unit.map(|unit| 2.0 * TUBE[0] * unit),
        };
        let shown = match (unit, width) {
            (Some(unit), Some(width)) => Some((unit, width)),
            _ => None,
        };

        if shown.is_some() {
            let style = line.style;
            let faint = line.colour.with_alpha(line.colour.alpha() * style.opacity);
            let wanted = AxisLineUniform {
                colour: LinearRgba::from(faint).to_vec4(),
                dashes: line.reach / DASH_PERIOD,
                // A dash the whole period long is a solid line, and a fade
                // from the very end is none.
                duty: if style.dashed { DUTY } else { 1.0 },
                fade_from: if style.fades { FADE_FROM } else { 1.0 },
                width_per_w,
            };
            // Touched only on a change, since touching a material re-uploads it.
            let stale = materials.get(&built.material).is_some_and(|material| {
                let line = &material.line;
                line.colour != wanted.colour
                    || (style.dashed && line.dashes != wanted.dashes)
                    || line.duty != wanted.duty
                    || line.fade_from != wanted.fade_from
                    // Steady while the projection is: it moves with the
                    // viewport's size and the field of view, not the eye.
                    || (line.width_per_w - wanted.width_per_w).abs()
                        > 1e-4 * wanted.width_per_w.abs()
            });
            if stale {
                if let Some(mut material) = materials.get_mut(&built.material) {
                    material.line = wanted;
                }
            }
        }

        // A line runs along its entity's axis as the entity actually holds it
        // in the world — under a parent's uneven scale and a turn that axis
        // is sheared off the entity's own rotation, and the frame's arrows,
        // which are its children, follow the true one. Its length and width
        // are its own, so no scale of the entity reaches them. An axis the
        // entity has scaled to nothing has no direction, and its line hides.
        let affine = at.affine();
        let origin = at.translation();
        let invertible = affine.matrix3.determinant().abs() > f32::EPSILON;
        for child in children.iter() {
            let Ok((half, mut transform, mut global, mut visibility)) = halves.get_mut(child)
            else {
                continue;
            };
            let axis = affine.transform_vector3(line.direction.as_vec3() * half.0);
            let (Some((unit, width)), Ok(along)) = (shown, Dir3::new(axis)) else {
                visibility.set_if_neq(Visibility::Hidden);
                continue;
            };
            visibility.set_if_neq(Visibility::Inherited);
            let placed = GlobalTransform::from(Transform {
                translation: origin,
                rotation: Quat::from_rotation_arc(Vec3::Y, *along),
                scale: Vec3::new(width / 2.0, line.reach * unit, width / 2.0),
            });
            // Placed by hand, after propagation, so the half stands where its
            // line is this frame. Its local transform is kept to match where
            // the entity's transform can be undone; where it cannot, the
            // world placement is the one drawn, and the local is left alone
            // rather than set to what a singular inverse makes of it.
            global.set_if_neq(placed);
            if invertible {
                transform.set_if_neq(placed.reparented_to(at));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), TransformPlugin))
            .init_asset::<Mesh>()
            .init_asset::<AxisLineMaterial>()
            .add_systems(Startup, make_tube)
            .add_systems(
                PostUpdate,
                (drop_lines, build_lines, place_lines)
                    .chain()
                    .after(TransformSystems::Propagate),
            );
        app
    }

    fn line(both_ways: bool) -> AxisLine {
        AxisLine {
            direction: Dir3::X,
            reach: 4.0,
            both_ways,
            size: GizmoSize::World(0.25),
            camera: None,
            colour: Color::WHITE,
            style: LineStyle::GUIDE,
        }
    }

    /// The far ends of a line's halves, in the world.
    fn ends(app: &mut App) -> Vec<Vec3> {
        let world = app.world_mut();
        world
            .query::<(&Half, &GlobalTransform)>()
            .iter(world)
            .map(|(_, at)| at.transform_point(Vec3::Y))
            .collect()
    }

    /// A one-way line reaches out along its direction only; a two-way one as
    /// far back again.
    #[test]
    fn a_line_reaches_one_way_or_both() {
        let mut app = app();
        let entity = app
            .world_mut()
            .spawn((Transform::from_xyz(1.0, 0.0, 0.0), line(false)))
            .id();
        app.update();
        app.update();
        let one = ends(&mut app);
        assert_eq!(one.len(), 1);
        assert!(
            one[0].abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-5),
            "{one:?}"
        );

        app.world_mut().entity_mut(entity).insert(line(true));
        app.update();
        app.update();
        let mut both = ends(&mut app);
        both.sort_by(|a, b| a.x.total_cmp(&b.x));
        assert_eq!(both.len(), 2);
        assert!(
            both[0].abs_diff_eq(Vec3::new(0.0, 0.0, 0.0), 1e-5),
            "{both:?}"
        );
        assert!(
            both[1].abs_diff_eq(Vec3::new(2.0, 0.0, 0.0), 1e-5),
            "{both:?}"
        );
    }

    /// Taking the line away takes its halves, and leaves the entity's other
    /// children.
    #[test]
    fn removing_a_line_removes_its_halves() {
        let mut app = app();
        let entity = app
            .world_mut()
            .spawn((Transform::default(), line(true)))
            .id();
        let other = app.world_mut().spawn(ChildOf(entity)).id();
        app.update();
        app.update();
        assert_eq!(ends(&mut app).len(), 2);
        app.world_mut().entity_mut(entity).remove::<AxisLine>();
        app.update();
        assert_eq!(ends(&mut app).len(), 0);
        assert!(app.world().get_entity(other).is_ok());
    }

    /// A sheared entity's line runs along its true axis, as its arrows do:
    /// a child turned under a parent's uneven scale.
    #[test]
    fn a_sheared_line_follows_its_true_axis() {
        let mut app = app();
        let parent = app
            .world_mut()
            .spawn(Transform::from_scale(Vec3::new(1.0, 3.0, 1.0)))
            .id();
        let child = app
            .world_mut()
            .spawn((
                Transform::from_rotation(Quat::from_rotation_z(0.6)),
                line(false),
                ChildOf(parent),
            ))
            .id();
        app.update();
        app.update();
        let axis = app
            .world()
            .get::<GlobalTransform>(child)
            .unwrap()
            .affine()
            .transform_vector3(Vec3::X)
            .normalize();
        let end = ends(&mut app)[0];
        assert!(
            end.normalize().abs_diff_eq(axis, 1e-4),
            "{end:?} against {axis:?}"
        );
        assert!((end.length() - 1.0).abs() < 1e-4, "{end:?}");
    }

    /// An axis scaled to nothing hides its line rather than drawing NaN.
    #[test]
    fn a_collapsed_axis_hides_its_line() {
        let mut app = app();
        app.world_mut()
            .spawn((Transform::from_scale(Vec3::new(0.0, 1.0, 1.0)), line(false)));
        app.update();
        app.update();
        let world = app.world_mut();
        let halves: Vec<(Visibility, Transform)> = world
            .query::<(&Half, &Visibility, &Transform)>()
            .iter(world)
            .map(|(_, visibility, transform)| (*visibility, *transform))
            .collect();
        assert_eq!(halves.len(), 1);
        assert_eq!(halves[0].0, Visibility::Hidden);
        assert!(halves[0].1.is_finite(), "{:?}", halves[0].1);
    }

    /// A camera at the origin looking down +X, drawing 400 pixels a side.
    fn camera(app: &mut App) -> Entity {
        use bevy::camera::{CameraProjection, ComputedCameraValues, RenderTargetInfo};

        app.world_mut()
            .spawn((
                Camera {
                    computed: ComputedCameraValues {
                        clip_from_view: PerspectiveProjection {
                            aspect_ratio: 1.0,
                            ..default()
                        }
                        .get_clip_from_view(),
                        target_info: Some(RenderTargetInfo {
                            physical_size: UVec2::splat(400),
                            scale_factor: 1.0,
                        }),
                        ..default()
                    },
                    ..default()
                },
                Transform::IDENTITY.looking_to(Vec3::X, Vec3::Z),
            ))
            .id()
    }

    /// A line's width on screen is the same all along it: its share of `w`
    /// is the same wherever it is measured, so a line near the eye and one
    /// far from it widen alike. A line with no camera keeps its mesh's width.
    #[test]
    fn a_lines_width_on_screen_holds_along_it() {
        let mut app = app();
        let camera = camera(&mut app);
        let seen = AxisLine {
            size: GizmoSize::World(1.0),
            camera: Some(camera),
            ..line(false)
        };
        let near = app
            .world_mut()
            .spawn((Transform::from_xyz(1.0, 0.0, 0.1), seen.clone()))
            .id();
        let far = app
            .world_mut()
            .spawn((Transform::from_xyz(9.0, 0.5, 0.0), seen))
            .id();
        let unseen = app
            .world_mut()
            .spawn((Transform::from_xyz(2.0, 0.0, 0.0), line(false)))
            .id();
        app.update();
        app.update();
        let share = |entity: Entity| {
            let built = app.world().get::<Built>(entity).unwrap();
            let materials = app.world().resource::<Assets<AxisLineMaterial>>();
            materials.get(&built.material).unwrap().line.width_per_w
        };
        let (near, far) = (share(near), share(far));
        assert!(near > 0.0, "{near}");
        assert!((near - far).abs() < 1e-4 * near, "{near} against {far}");
        assert_eq!(share(unseen), 0.0);
    }

    /// A line whose origin is behind the camera, running out in front of it,
    /// is drawn where it is seen; one wholly behind the camera hides.
    #[test]
    fn a_line_from_behind_the_camera_is_drawn_where_it_is_seen() {
        let mut app = app();
        let camera = camera(&mut app);
        let seen = |reach: f32| AxisLine {
            reach,
            size: GizmoSize::World(1.0),
            camera: Some(camera),
            ..line(false)
        };
        // From a metre behind the eye, out to three in front.
        let entity = app
            .world_mut()
            .spawn((Transform::from_xyz(-1.0, 0.2, 0.0), seen(4.0)))
            .id();
        app.update();
        app.update();
        let visibility = |app: &mut App| {
            let world = app.world_mut();
            world
                .query::<(&Half, &Visibility)>()
                .iter(world)
                .map(|(_, visibility)| *visibility)
                .collect::<Vec<_>>()
        };
        assert_eq!(visibility(&mut app), [Visibility::Inherited]);
        // Ending half a metre behind the eye: none of it is seen.
        app.world_mut().entity_mut(entity).insert(seen(0.5));
        app.update();
        assert_eq!(visibility(&mut app), [Visibility::Hidden]);
    }

    /// A scaled entity's line keeps its reach, however unevenly it is
    /// scaled.
    #[test]
    fn a_scaled_line_keeps_its_reach() {
        for scale in [Vec3::splat(3.0), Vec3::new(2.0, 4.0, 0.5)] {
            let mut app = app();
            app.world_mut()
                .spawn((Transform::from_scale(scale), line(false)));
            app.update();
            app.update();
            let end = ends(&mut app)[0];
            assert!(
                end.abs_diff_eq(Vec3::new(1.0, 0.0, 0.0), 1e-5),
                "{scale}: {end:?}"
            );
        }
    }
}
