//! Lines, arrows and markers a host draws in the scene, by keys of its own.
//!
//! An annotation marks something the scene shows — where a goal is against
//! where the tip reached, a force at a foot, a support polygon, the path a
//! centre of mass took — without
//! being part of any instance or taking the pointer. A host sets one under a
//! key and removes it by key, through [`AnnotationCommands`], as it does a
//! control; setting a key again replaces what it drew.
//!
//! **Where an annotation is mounted and which way it points are separate
//! choices.** Each point is a [`Mount`]: a position in the world, or an
//! element of an instance with an offset in that element's own axes, which
//! the point then follows as the element moves. An arrow's direction is
//! given in a [`Orient`] frame of its own: the world's, or its mount's. So an
//! arrow mounted on a foot can point straight down in the world however the
//! foot turns, or along the foot's own axis as it turns.
//!
//! **Positions and directions in the world are in the driver's frame**: Z up,
//! metres, as a control's are ([`DriverFrame`]). The frame is the one of the
//! camera marked [`ControlCamera`], or [`DefaultDriverFrame`] when it carries
//! none; that camera also measures every size given in pixels.
//!
//! **An annotation is drawn with the shapes the gizmos are drawn with**: a
//! line is an [`AxisLine`] in [`LineStyle::SOLID`] (or dashed), an
//! arrowhead is the gizmo's ([`arrow_head`]) in the gizmo's
//! [`HandleMaterial`], so changing how either looks changes both. Like the
//! gizmos, annotations draw over everything, are never picked and cast no
//! shadow.
//!
//! **Any point can be dropped to the ground** (`ground`): its position in the
//! driver's frame with Z set to 0. A polygon through a robot's feet, so
//! dropped, is its support polygon however the feet lift; a marker on its
//! body, its centre's projection on the floor.
//!
//! A path or a polygon is drawn through its points in order: a path as
//! lines, closed or not; a polygon filled, translucent, and outlined. A
//! polygon's points are taken to lie in one plane, as a ground polygon's do;
//! its fill is a triangulation of their outline as that plane sees it.
//!
//! A mount on an instance that is not there, or not yet indexed, or an
//! element it lacks, leaves its annotation hidden until it can be placed:
//! a host can set an annotation before the robot it marks has loaded.

use std::collections::HashMap;

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::{NoFrustumCulling, VisibilitySystems};
use bevy::camera::CameraUpdateSystems;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::window::RequestRedraw;
use serde::Deserialize;

use crate::axis_line::{AxisLine, AxisLinePlugin, AxisLineSystems, LineStyle};
use crate::control::{ControlCamera, DefaultDriverFrame, DriverFrame};
use crate::instance::{EntityInstance, InstanceIndex, InstancePlugin};
use crate::transform_gizmo::{
    add_handle_material, arrow_head, unit_size, GizmoPart, GizmoSize, HandleMaterial,
    HandleUniform, CONE_LENGTH, CONE_RADIUS, GIZMO_SIZE,
};

/// Where a point of an annotation is.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Mount {
    /// A position in the world, in the driver's frame.
    World { position: [f32; 3] },
    /// An element of an instance, by the host's id for the instance and the
    /// id `RobotData` gives the element, and an offset in the element's own
    /// axes, as its node holds them. The point follows the element.
    Element {
        instance: String,
        id: String,
        #[serde(default)]
        offset: [f32; 3],
    },
}

/// The frame an arrow's direction is given in.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Orient {
    /// The world's, in the driver's frame: the arrow keeps its direction
    /// however its mount turns.
    #[default]
    World,
    /// Its mount's own axes: the arrow turns with the element it is on. For
    /// a mount in the world this is the world's.
    Mount,
}

/// What an annotation draws.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Annotation {
    /// A line from one point to another.
    Line {
        from: Mount,
        to: Mount,
        /// A CSS hex colour; white when absent.
        #[serde(default)]
        color: Option<String>,
        /// Drawn in dashes rather than solid.
        #[serde(default)]
        dashed: bool,
    },
    /// An arrow from a point, along a direction whose length is the arrow's
    /// length in metres.
    Arrow {
        at: Mount,
        direction: [f32; 3],
        /// The frame `direction` is in; the world's when absent.
        #[serde(default)]
        frame: Orient,
        #[serde(default)]
        color: Option<String>,
        /// The unit its head is sized in, as a gizmo's arrows are: a head
        /// looks as a gizmo's does at the same size. A gizmo's when absent.
        #[serde(default)]
        size: Option<GizmoSize>,
    },
    /// A dot at a point.
    Marker {
        at: Mount,
        #[serde(default)]
        color: Option<String>,
        /// Its diameter; [`MARKER_SIZE`] when absent.
        #[serde(default)]
        size: Option<GizmoSize>,
        /// Dropped to the ground ([module docs](self)).
        #[serde(default)]
        ground: bool,
    },
    /// Lines through points in order, and back to the first when `closed`.
    Path {
        points: Vec<Mount>,
        #[serde(default)]
        closed: bool,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        dashed: bool,
        /// Every point dropped to the ground ([module docs](self)).
        #[serde(default)]
        ground: bool,
    },
    /// An area within points in order, filled and outlined.
    Polygon {
        points: Vec<Mount>,
        #[serde(default)]
        color: Option<String>,
        /// How opaque its fill is, from 0 to 1; [`POLYGON_FILL`] when absent.
        #[serde(default = "polygon_fill")]
        fill: f32,
        /// Whether its edges are drawn as lines over the fill.
        #[serde(default = "outlined")]
        outline: bool,
        /// Every point dropped to the ground ([module docs](self)).
        #[serde(default)]
        ground: bool,
    },
}

/// How opaque a polygon's fill is when it gives none: enough to see, faint
/// enough to see what stands in it.
pub const POLYGON_FILL: f32 = 0.3;

fn polygon_fill() -> f32 {
    POLYGON_FILL
}

fn outlined() -> bool {
    true
}

impl Annotation {
    /// A path's or polygon's points, whether it closes, and whether its points
    /// drop to the ground; `None` for the annotations drawn from one point.
    fn outline(&self) -> Option<(&[Mount], bool, bool)> {
        match self {
            Annotation::Path {
                points,
                closed,
                ground,
                ..
            } => Some((points, *closed, *ground)),
            Annotation::Polygon { points, ground, .. } => Some((points, true, *ground)),
            _ => None,
        }
    }
}

/// A host's instruction about one annotation.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum AnnotationCommand {
    /// Draws `annotation` under `key`, in place of what the key drew.
    Set { key: String, annotation: Annotation },
    /// Takes away what `key` drew.
    Remove { key: String },
}

/// Instructions waiting for the next frame, in the order they were given.
#[derive(Resource, Default)]
pub struct AnnotationCommands(pub Vec<AnnotationCommand>);

/// A marker's diameter when it gives none.
pub const MARKER_SIZE: GizmoSize = GizmoSize::Pixels(12.0);

/// Each annotation's root entity, by its key.
#[derive(Resource, Default)]
pub struct Annotations(HashMap<String, Entity>);

impl Annotations {
    /// The entity drawing `key`, if anything does.
    pub fn get(&self, key: &str) -> Option<Entity> {
        self.0.get(key).copied()
    }
}

/// On an annotation's root: what it draws.
#[derive(Component, Clone, Debug)]
pub struct Annotated(pub Annotation);

/// On an annotation's root: the camera it is drawn for, the one marked
/// [`ControlCamera`], so every part of it — lines, heads, dots and fills —
/// is kept to that camera's view as a gizmo's parts are
/// ([`view_layer`](crate::view_layer)).
#[derive(Component, Clone, Copy, Debug, Default, PartialEq)]
pub struct SeenThrough(pub Option<Entity>);

/// On an arrow's head, a marker's dot and a polygon's fill: a part of the
/// annotation above it, which takes its [`SeenThrough`].
#[derive(Component, Clone, Copy, Debug)]
pub struct AnnotationPart;

/// An arrow's head, under its root.
#[derive(Component)]
struct Head;

/// A marker's dot, under its root.
#[derive(Component)]
struct Dot;

/// One edge of a path or a polygon, from its point at this index to the next,
/// under its root.
#[derive(Component)]
struct Segment(usize);

/// A polygon's fill, under its root, with the points its mesh was last built
/// from.
#[derive(Component, Default)]
struct Fill {
    built: Vec<Vec3>,
}

/// The meshes every arrow and marker share: a head at a gizmo unit of one,
/// and a dot of radius one.
#[derive(Resource)]
struct Shapes {
    head: Handle<Mesh>,
    dot: Handle<Mesh>,
}

/// Where annotations are placed, in `PostUpdate` after transforms propagate
/// and before lines are laid, so a line stands where its points are this
/// frame.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnnotationSystems;

pub struct AnnotationPlugin;

impl Plugin for AnnotationPlugin {
    /// A host and anything embedding it may each install this; installing it
    /// again does nothing.
    fn is_unique(&self) -> bool {
        false
    }

    fn build(&self, app: &mut App) {
        if !crate::installed::first_install::<Self>(app) {
            return;
        }
        add_handle_material(app);
        // The index element mounts are found through, whichever other plugin
        // installs it first.
        app.add_plugins((AxisLinePlugin, InstancePlugin));
        add_systems(app);
    }
}

/// Everything but the render stack, so a test can run it.
fn add_systems(app: &mut App) {
    app.init_resource::<AnnotationCommands>()
        .init_resource::<Annotations>()
        .add_message::<RequestRedraw>()
        .init_resource::<DefaultDriverFrame>()
        .add_systems(Startup, make_shapes)
        .add_systems(Update, apply_commands)
        .add_systems(
            PostUpdate,
            place
                .in_set(AnnotationSystems)
                .after(TransformSystems::Propagate)
                // Sizes in pixels are measured through the camera's
                // projection, which is brought to this frame's viewport there.
                .after(CameraUpdateSystems)
                .before(AxisLineSystems)
                // Shown or hidden this frame, not the next.
                .before(VisibilitySystems::VisibilityPropagate),
        );
}

fn make_shapes(mut commands: Commands, mut meshes: ResMut<Assets<Mesh>>) {
    commands.insert_resource(Shapes {
        head: meshes.add(arrow_head(CONE_RADIUS, CONE_LENGTH)),
        dot: meshes.add(Sphere::new(1.0)),
    });
}

/// A CSS hex colour, white for none, said in the log for one that is not a
/// colour.
fn colour(hex: &Option<String>) -> Color {
    match hex.as_deref().map(Srgba::hex) {
        None => Color::WHITE,
        Some(Ok(colour)) => colour.into(),
        Some(Err(_)) => {
            log::warn!("{hex:?} is not a hex colour; drawn white");
            Color::WHITE
        }
    }
}

fn apply_commands(
    mut commands: Commands,
    mut pending: ResMut<AnnotationCommands>,
    mut annotations: ResMut<Annotations>,
    shapes: Option<Res<Shapes>>,
    mut materials: ResMut<Assets<HandleMaterial>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let Some(shapes) = shapes else {
        return;
    };
    // A host that draws only when asked is asked, so a set or a removal shows
    // without waiting for something else to move.
    if !pending.0.is_empty() {
        redraw.write(RequestRedraw);
    }
    for command in std::mem::take(&mut pending.0) {
        match command {
            AnnotationCommand::Remove { key } => {
                if let Some(root) = annotations.0.remove(&key) {
                    commands.entity(root).despawn();
                }
            }
            AnnotationCommand::Set { key, annotation } => {
                if let Some(root) = annotations.0.remove(&key) {
                    commands.entity(root).despawn();
                }
                let root = if annotation.outline().is_some() {
                    spawn_outline(&mut commands, &mut materials, &mut meshes, annotation)
                } else {
                    spawn(&mut commands, &shapes, &mut materials, annotation)
                };
                annotations.0.insert(key, root);
            }
        }
    }
}

/// Spawns what an annotation draws, hidden until it is first placed.
fn spawn(
    commands: &mut Commands,
    shapes: &Shapes,
    materials: &mut Assets<HandleMaterial>,
    annotation: Annotation,
) -> Entity {
    let (color, line_style) = match &annotation {
        Annotation::Line { color, dashed, .. } => (
            colour(color),
            Some(if *dashed {
                LineStyle {
                    dashed: true,
                    ..LineStyle::SOLID
                }
            } else {
                LineStyle::SOLID
            }),
        ),
        Annotation::Arrow { color, .. } => (colour(color), Some(LineStyle::SOLID)),
        Annotation::Marker { color, .. } => (colour(color), None),
        Annotation::Path { .. } | Annotation::Polygon { .. } => {
            unreachable!("paths and polygons are spawned by spawn_outline")
        }
    };
    let shape = match &annotation {
        Annotation::Arrow { .. } => Some((shapes.head.clone(), true)),
        Annotation::Marker { .. } => Some((shapes.dot.clone(), false)),
        _ => None,
    };
    let mut root = commands.spawn((
        Annotated(annotation),
        SeenThrough::default(),
        Transform::default(),
        Visibility::Hidden,
    ));
    if let Some(style) = line_style {
        root.insert(AxisLine {
            direction: Dir3::Y,
            reach: 0.0,
            both_ways: false,
            // Its reach is set in metres, each frame; its width is a
            // camera's pixels, or a gizmo tube's without one.
            size: GizmoSize::World(1.0),
            camera: None,
            colour: color,
            style,
        });
    }
    let root = root.id();
    if let Some((mesh, head)) = shape {
        let material = materials.add(HandleMaterial {
            handle: HandleUniform {
                colour: LinearRgba::from(color).to_vec4(),
            },
        });
        let mut part = commands.spawn((
            Mesh3d(mesh),
            MeshMaterial3d(material),
            Transform::default(),
            Visibility::Inherited,
            GizmoPart,
            AnnotationPart,
            NotShadowCaster,
            Pickable::IGNORE,
            ChildOf(root),
        ));
        if head {
            part.insert(Head);
        } else {
            part.insert(Dot);
        }
    }
    root
}

/// A line of an annotation, laid by [`place`]: its reach is set in metres each
/// frame, and its width is a camera's pixels, or a gizmo tube's without one.
fn line(colour: Color, dashed: bool) -> AxisLine {
    AxisLine {
        direction: Dir3::Y,
        reach: 0.0,
        both_ways: false,
        size: GizmoSize::World(1.0),
        camera: None,
        colour,
        style: LineStyle {
            dashed,
            ..LineStyle::SOLID
        },
    }
}

/// Spawns a path's or a polygon's edges, and a polygon's fill, hidden until
/// first placed.
fn spawn_outline(
    commands: &mut Commands,
    materials: &mut Assets<HandleMaterial>,
    meshes: &mut Assets<Mesh>,
    annotation: Annotation,
) -> Entity {
    let (edges, edge_colour, dashed, fill) = match &annotation {
        Annotation::Path {
            points,
            closed,
            color,
            dashed,
            ..
        } => {
            let n = points.len();
            let edges = if *closed && n > 2 {
                n
            } else {
                n.saturating_sub(1)
            };
            (edges, colour(color), *dashed, None)
        }
        Annotation::Polygon {
            points,
            color,
            fill,
            outline,
            ..
        } => {
            let edges = if *outline { points.len() } else { 0 };
            (
                edges,
                colour(color),
                false,
                Some((colour(color), fill.clamp(0.0, 1.0))),
            )
        }
        _ => unreachable!("spawn_outline takes paths and polygons"),
    };
    let root = commands
        .spawn((
            Annotated(annotation),
            SeenThrough::default(),
            Transform::default(),
            Visibility::Hidden,
        ))
        .id();
    for edge in 0..edges {
        commands.spawn((
            Segment(edge),
            line(edge_colour, dashed),
            Transform::default(),
            Visibility::Hidden,
            ChildOf(root),
        ));
    }
    if let Some((colour, opacity)) = fill {
        let material = materials.add(HandleMaterial {
            handle: HandleUniform {
                colour: LinearRgba::from(colour.with_alpha(colour.alpha() * opacity)).to_vec4(),
            },
        });
        commands.spawn((
            Mesh3d(meshes.add(polygon_mesh(&[]))),
            MeshMaterial3d(material),
            Fill::default(),
            Transform::default(),
            Visibility::Inherited,
            GizmoPart,
            AnnotationPart,
            // Its vertices move in the world while its entity stays at the
            // origin, so bounds taken from its first mesh would cull it.
            NoFrustumCulling,
            NotShadowCaster,
            Pickable::IGNORE,
            ChildOf(root),
        ));
    }
    root
}

/// A polygon's fill through `points`, in the world: their outline
/// triangulated as the plane they lie in sees it.
fn polygon_mesh(points: &[Vec3]) -> Mesh {
    let (indices, normal) = triangulate(points);
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, points.to_vec())
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![normal; points.len()])
    .with_inserted_indices(Indices::U32(indices))
}

/// Triangles covering the outline through `points` in order, by clipping
/// ears in the plane the points lie in, and that plane's normal. An outline
/// that crosses itself has no ear left at some step; what is left of it is
/// then fanned from its first point, which covers it if not exactly.
fn triangulate(points: &[Vec3]) -> (Vec<u32>, Vec3) {
    let n = points.len();
    // Newell's normal: the outline's area vector, so its direction is the
    // plane's and its sign says which way the outline winds.
    let mut normal = Vec3::ZERO;
    for i in 0..n {
        let (a, b) = (points[i], points[(i + 1) % n]);
        normal += Vec3::new(
            (a.y - b.y) * (a.z + b.z),
            (a.z - b.z) * (a.x + b.x),
            (a.x - b.x) * (a.y + b.y),
        );
    }
    // Its length is twice the outline's area, so this keeps any outline
    // bigger than a square micrometre and drops only one with no area.
    if n < 3 || normal.length() <= LEAST * LEAST {
        return (Vec::new(), Vec3::Z);
    }
    let normal = normal.normalize();
    // Seen from the side the outline winds counter-clockwise about.
    let u = normal.any_orthonormal_vector();
    let v = normal.cross(u);
    let flat: Vec<Vec2> = points
        .iter()
        .map(|p| Vec2::new(p.dot(u), p.dot(v)))
        .collect();
    let cross = |o: Vec2, a: Vec2, b: Vec2| (a - o).perp_dot(b - o);
    let inside = |p: Vec2, a: Vec2, b: Vec2, c: Vec2| {
        cross(a, b, p) >= 0.0 && cross(b, c, p) >= 0.0 && cross(c, a, p) >= 0.0
    };

    let mut left: Vec<usize> = (0..n).collect();
    // A point on top of the one before it, or on the line through its
    // neighbours, adds no area and leaves no ear to clip at it; it would
    // stall the clipping into a fan that covers the wrong ground. Grounding
    // makes such points: two mounts straight above each other drop to one.
    let mut dropped = true;
    while dropped && left.len() > 3 {
        dropped = false;
        let m = left.len();
        for k in 0..m {
            let (a, b, c) = (left[(k + m - 1) % m], left[k], left[(k + 1) % m]);
            let (pa, pb, pc) = (flat[a], flat[b], flat[c]);
            if pa.distance(pb) <= LEAST || cross(pa, pb, pc).abs() <= LEAST * LEAST {
                left.remove(k);
                dropped = true;
                break;
            }
        }
    }
    if left.len() < 3 {
        return (Vec::new(), normal);
    }
    let mut indices = Vec::with_capacity(3 * (left.len() - 2));
    while left.len() > 3 {
        let m = left.len();
        let ear = (0..m).find(|&k| {
            let (a, b, c) = (left[(k + m - 1) % m], left[k], left[(k + 1) % m]);
            let (pa, pb, pc) = (flat[a], flat[b], flat[c]);
            cross(pa, pb, pc) > 0.0
                && left
                    .iter()
                    .filter(|&&q| q != a && q != b && q != c)
                    .all(|&q| !inside(flat[q], pa, pb, pc))
        });
        let Some(k) = ear else {
            break;
        };
        let (a, b, c) = (left[(k + m - 1) % m], left[k], left[(k + 1) % m]);
        indices.extend([a as u32, b as u32, c as u32]);
        left.remove(k);
    }
    for k in 1..left.len().saturating_sub(1) {
        indices.extend([left[0] as u32, left[k] as u32, left[k + 1] as u32]);
    }
    (indices, normal)
}

/// Where the nodes an element mount is on stand: any entity but an
/// annotation's own, which [`place`] moves.
type Nodes<'w, 's> = Query<
    'w,
    's,
    &'static GlobalTransform,
    (
        Without<Annotated>,
        Without<Head>,
        Without<Dot>,
        Without<Segment>,
    ),
>;

/// Where a mount is in the world this frame, and the map from its own axes
/// to the world's: its node's rotation, scale and any shear its parents'
/// uneven scales give it; `None` while what it is on cannot be found.
fn locate(
    mount: &Mount,
    frame: &DriverFrame,
    index: &InstanceIndex,
    instances: &Query<&EntityInstance>,
    nodes: &Nodes,
) -> Option<(Vec3, Mat3)> {
    match mount {
        Mount::World { position } => Some((
            frame.0.inverse() * Vec3::from(*position),
            Mat3::from_quat(frame.0.inverse()),
        )),
        Mount::Element {
            instance,
            id,
            offset,
        } => {
            let instance = instances.get(index.current(instance)?).ok()?;
            if !instance.bindings.indexed {
                return None;
            }
            let node = nodes.get(instance.bindings.elements.get(id)?.node).ok()?;
            Some((
                node.transform_point(Vec3::from(*offset)),
                Mat3::from(node.affine().matrix3),
            ))
        }
    }
}

/// A length below which a line or an arrow has no direction to draw in.
const LEAST: f32 = 1e-6;

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn place(
    mut roots: Query<
        (
            &Annotated,
            &mut Transform,
            &mut GlobalTransform,
            &mut Visibility,
            &mut SeenThrough,
            Option<&mut AxisLine>,
            Option<&Children>,
        ),
        (Without<Head>, Without<Dot>),
    >,
    mut parts: Query<
        (&mut Transform, &mut GlobalTransform, Has<Head>),
        (
            Or<(With<Head>, With<Dot>)>,
            Without<Annotated>,
            Without<Segment>,
        ),
    >,
    mut segments: Query<
        (
            &Segment,
            &mut AxisLine,
            &mut Transform,
            &mut GlobalTransform,
            &mut Visibility,
        ),
        Without<Annotated>,
    >,
    mut fills: Query<(&mut Fill, &Mesh3d)>,
    mut meshes: ResMut<Assets<Mesh>>,
    nodes: Nodes,
    instances: Query<&EntityInstance>,
    index: Res<InstanceIndex>,
    cameras: Query<
        (Entity, &Camera, &GlobalTransform, Option<&DriverFrame>),
        (
            With<ControlCamera>,
            Without<Annotated>,
            Without<Head>,
            Without<Dot>,
            Without<Segment>,
        ),
    >,
    default_frame: Res<DefaultDriverFrame>,
) {
    let camera = cameras.single().ok();
    let frame = camera
        .and_then(|(_, _, _, frame)| frame.copied())
        .unwrap_or(default_frame.0);
    let measure = |size: GizmoSize, point: Vec3| match (size, camera) {
        (GizmoSize::World(metres), _) => Some(metres),
        (size, Some((_, camera, at, _))) => unit_size(size, (camera, at), point),
        (GizmoSize::Pixels(_), None) => None,
    };
    let find = |mount: &Mount| locate(mount, &frame, &index, &instances, &nodes);
    // A point in the world, dropped to the ground: Z set to 0 in the driver's
    // frame.
    let drop = |point: Vec3| {
        let driver = frame.0 * point;
        frame.0.inverse() * Vec3::new(driver.x, driver.y, 0.0)
    };
    let camera_entity = camera.map(|(entity, ..)| entity);

    for (annotated, mut transform, mut global, mut visibility, mut seen, line, children) in
        &mut roots
    {
        seen.set_if_neq(SeenThrough(camera_entity));
        if let Some((mounts, closed, ground)) = annotated.0.outline() {
            let points: Option<Vec<Vec3>> = mounts
                .iter()
                .map(|mount| find(mount).map(|(p, _)| if ground { drop(p) } else { p }))
                .collect();
            let Some(points) = points.filter(|points| points.len() >= 2) else {
                visibility.set_if_neq(Visibility::Hidden);
                continue;
            };
            visibility.set_if_neq(Visibility::Inherited);
            // The root stays at the origin: its edges and fill are placed
            // in the world.
            transform.set_if_neq(Transform::IDENTITY);
            global.set_if_neq(GlobalTransform::IDENTITY);
            let n = points.len();
            for child in children.into_iter().flatten() {
                if let Ok((Segment(i), mut line, mut local, mut world, mut shown)) =
                    segments.get_mut(*child)
                {
                    let (a, b) = (points[*i % n], points[(*i + 1) % n]);
                    let along = b - a;
                    let length = along.length();
                    if length <= LEAST || (!closed && *i + 1 >= n) {
                        shown.set_if_neq(Visibility::Hidden);
                        continue;
                    }
                    shown.set_if_neq(Visibility::Inherited);
                    let at = Transform::from_translation(a)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Y, along / length));
                    local.set_if_neq(at);
                    world.set_if_neq(GlobalTransform::from(at));
                    if line.camera != camera_entity {
                        line.camera = camera_entity;
                    }
                    if (line.reach - length).abs() > LEAST {
                        line.reach = length;
                    }
                } else if let Ok((mut fill, mesh)) = fills.get_mut(*child) {
                    let moved = fill.built.len() != n
                        || fill
                            .built
                            .iter()
                            .zip(&points)
                            .any(|(a, b)| a.distance(*b) > LEAST);
                    if moved {
                        if let Some(mut mesh) = meshes.get_mut(&mesh.0) {
                            *mesh = polygon_mesh(&points);
                        }
                        fill.built = points.clone();
                    }
                }
            }
            continue;
        }
        // Where the root stands and which way its +Y runs, how far its line
        // reaches, and where its head or dot stands along it and how big.
        let placed: Option<(Vec3, Quat, f32, Option<(f32, f32)>)> = match &annotated.0 {
            Annotation::Line { from, to, .. } => find(from).zip(find(to)).and_then(|(a, b)| {
                let along = b.0 - a.0;
                let length = along.length();
                (length > LEAST).then(|| {
                    let turn = Quat::from_rotation_arc(Vec3::Y, along / length);
                    (a.0, turn, length, None)
                })
            }),
            Annotation::Arrow {
                at,
                direction,
                frame: orient,
                size,
                ..
            } => find(at).and_then(|(origin, axes)| {
                let direction = Vec3::from(*direction);
                let along = match orient {
                    Orient::World => frame.0.inverse() * direction,
                    // Along the mount's own axes as the world holds them,
                    // sheared by any uneven scale above it, at the length
                    // asked for: a scale stretches the mount, not the arrow.
                    Orient::Mount => (axes * direction).normalize_or_zero() * direction.length(),
                };
                let length = along.length();
                // Its head is sized where the arrow stands, as a gizmo's are,
                // or, with that behind the camera, at its tip: an arrow
                // running out past the eye is drawn where it is seen. With
                // both behind, the whole of it is.
                let size = size.unwrap_or(GIZMO_SIZE);
                let unit = measure(size, origin).or_else(|| measure(size, origin + along))?;
                (length > LEAST).then(|| {
                    // A head longer than the arrow shrinks to fit it.
                    let head = (CONE_LENGTH * unit).min(length);
                    let turn = Quat::from_rotation_arc(Vec3::Y, along / length);
                    (
                        origin,
                        turn,
                        length - head,
                        Some((length - head, head / CONE_LENGTH)),
                    )
                })
            }),
            Annotation::Marker {
                at, size, ground, ..
            } => find(at).and_then(|(origin, _)| {
                let origin = if *ground { drop(origin) } else { origin };
                let diameter = measure(size.unwrap_or(MARKER_SIZE), origin)?;
                Some((origin, Quat::IDENTITY, 0.0, Some((0.0, diameter / 2.0))))
            }),
            Annotation::Path { .. } | Annotation::Polygon { .. } => None,
        };

        let Some((origin, turn, reach, part)) = placed else {
            visibility.set_if_neq(Visibility::Hidden);
            continue;
        };
        visibility.set_if_neq(Visibility::Inherited);
        let at = Transform::from_translation(origin).with_rotation(turn);
        transform.set_if_neq(at);
        // Placed after propagation, so set in the world too: the line and the
        // parts below read it this frame.
        global.set_if_neq(GlobalTransform::from(at));
        if let Some(mut line) = line {
            if line.camera != camera_entity {
                line.camera = camera_entity;
            }
            if (line.reach - reach).abs() > LEAST {
                line.reach = reach;
            }
        }
        let (Some((offset, scale)), Some(children)) = (part, children) else {
            continue;
        };
        for child in children.iter() {
            let Ok((mut local, mut world, _)) = parts.get_mut(child) else {
                continue;
            };
            let placed =
                Transform::from_translation(Vec3::Y * offset).with_scale(Vec3::splat(scale));
            local.set_if_neq(placed);
            world.set_if_neq(GlobalTransform::from(at).mul_transform(placed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{ElementTargets, SceneBindings};
    use crate::instance::InstancePlugin;
    use std::f32::consts::FRAC_PI_2;

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            TransformPlugin,
            InstancePlugin,
        ))
        .init_asset::<Mesh>()
        .init_asset::<HandleMaterial>();
        add_systems(&mut app);
        app
    }

    fn set(app: &mut App, key: &str, annotation: Annotation) {
        app.world_mut()
            .resource_mut::<AnnotationCommands>()
            .0
            .push(AnnotationCommand::Set {
                key: key.into(),
                annotation,
            });
    }

    fn root(app: &App, key: &str) -> Entity {
        app.world().resource::<Annotations>().get(key).unwrap()
    }

    fn world(position: [f32; 3]) -> Mount {
        Mount::World { position }
    }

    fn foot() -> Mount {
        Mount::Element {
            instance: "robot".into(),
            id: "foot".into(),
            offset: [0.0; 3],
        }
    }

    /// A robot whose element `foot` is the returned node.
    fn robot(app: &mut App, at: Transform) -> Entity {
        let world = app.world_mut();
        let node = world.spawn(at).id();
        let camera = world.spawn_empty().id();
        world.spawn(EntityInstance {
            id: "robot".into(),
            asset_path: String::new(),
            meta: Default::default(),
            bindings: SceneBindings {
                elements: HashMap::from([(
                    "foot".to_string(),
                    ElementTargets {
                        node,
                        mesh: None,
                        morph: None,
                    },
                )]),
                indexed: true,
                ..Default::default()
            },
            camera,
            draw_order: 0,
            ready: true,
        });
        node
    }

    fn line(from: Mount, to: Mount) -> Annotation {
        Annotation::Line {
            from,
            to,
            color: None,
            dashed: false,
        }
    }

    fn arrow(direction: [f32; 3], frame: Orient) -> Annotation {
        Annotation::Arrow {
            at: foot(),
            direction,
            frame,
            color: None,
            size: Some(GizmoSize::World(0.25)),
        }
    }

    /// Where a root's +Y runs.
    fn pointing(app: &App, key: &str) -> Vec3 {
        app.world()
            .get::<Transform>(root(app, key))
            .unwrap()
            .rotation
            * Vec3::Y
    }

    /// An arrow sized in pixels whose base is behind the camera, with its
    /// tip in front, is drawn; one wholly behind it hides.
    #[test]
    fn an_arrow_from_behind_the_camera_is_drawn_where_it_is_seen() {
        use bevy::camera::{CameraProjection, ComputedCameraValues, RenderTargetInfo};

        let mut app = app();
        app.world_mut().spawn((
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
            // At the origin, looking down +X.
            Transform::IDENTITY.looking_to(Vec3::X, Vec3::Z),
            ControlCamera,
            DriverFrame(Quat::IDENTITY),
        ));
        let arrow = |length: f32| Annotation::Arrow {
            at: world([-1.0, 0.2, 0.0]),
            direction: [length, 0.0, 0.0],
            frame: Orient::World,
            color: None,
            size: Some(GizmoSize::Pixels(80.0)),
        };
        // From a metre behind the eye, out to three in front.
        set(&mut app, "a", arrow(4.0));
        app.update();
        app.update();
        let shown = |app: &App| *app.world().get::<Visibility>(root(app, "a")).unwrap();
        assert_eq!(shown(&app), Visibility::Inherited);
        // Ending half a metre behind the eye: none of it is seen.
        set(&mut app, "a", arrow(0.5));
        app.update();
        assert_eq!(shown(&app), Visibility::Hidden);
    }

    #[test]
    fn a_line_runs_between_its_points() {
        let mut app = app();
        set(
            &mut app,
            "l",
            line(world([1.0, 0.0, 0.0]), world([1.0, 0.0, 2.0])),
        );
        app.update();
        let root = root(&app, "l");
        assert_eq!(
            app.world().get::<Transform>(root).unwrap().translation,
            Vec3::X
        );
        assert!(pointing(&app, "l").abs_diff_eq(Vec3::Z, 1e-6));
        assert!((app.world().get::<AxisLine>(root).unwrap().reach - 2.0).abs() < 1e-6);
        assert_eq!(
            app.world().get::<Visibility>(root),
            Some(&Visibility::Inherited)
        );
    }

    #[test]
    fn world_points_are_in_the_drivers_frame() {
        let mut app = app();
        app.insert_resource(DefaultDriverFrame(DriverFrame::y_up()));
        set(&mut app, "l", line(world([0.0; 3]), world([0.0, 0.0, 1.0])));
        app.update();
        // The driver's Z is the Y-up world's Y.
        assert!(pointing(&app, "l").abs_diff_eq(Vec3::Y, 1e-6));
    }

    #[test]
    fn an_element_mount_follows_its_element() {
        let mut app = app();
        let node = robot(&mut app, Transform::from_xyz(1.0, 0.0, 0.0));
        set(&mut app, "l", line(foot(), world([1.0, 0.0, 1.0])));
        app.update();
        let at = |app: &App| {
            app.world()
                .get::<Transform>(root(app, "l"))
                .unwrap()
                .translation
        };
        assert!(at(&app).abs_diff_eq(Vec3::X, 1e-6));
        app.world_mut()
            .get_mut::<Transform>(node)
            .unwrap()
            .translation = Vec3::new(1.0, 0.0, -1.0);
        app.update();
        assert!(at(&app).abs_diff_eq(Vec3::new(1.0, 0.0, -1.0), 1e-6));
        assert!((app.world().get::<AxisLine>(root(&app, "l")).unwrap().reach - 2.0).abs() < 1e-6);
    }

    #[test]
    fn an_arrow_points_in_the_world_or_turns_with_its_mount() {
        let mut app = app();
        // The foot is turned a quarter about Z: its own X is the world's Y.
        robot(
            &mut app,
            Transform::from_rotation(Quat::from_rotation_z(FRAC_PI_2)),
        );
        set(&mut app, "world", arrow([1.0, 0.0, 0.0], Orient::World));
        set(&mut app, "mount", arrow([1.0, 0.0, 0.0], Orient::Mount));
        app.update();
        assert!(pointing(&app, "world").abs_diff_eq(Vec3::X, 1e-6));
        assert!(pointing(&app, "mount").abs_diff_eq(Vec3::Y, 1e-6));
    }

    #[test]
    fn an_arrows_head_ends_at_its_tip_and_its_line_short_of_it() {
        let mut app = app();
        robot(&mut app, Transform::default());
        set(&mut app, "a", arrow([0.0, 0.0, 2.0], Orient::World));
        app.update();
        let root = root(&app, "a");
        let head_length = CONE_LENGTH * 0.25;
        let reach = app.world().get::<AxisLine>(root).unwrap().reach;
        assert!((reach - (2.0 - head_length)).abs() < 1e-5);
        let head = app.world().get::<Children>(root).unwrap()[0];
        let placed = app.world().get::<GlobalTransform>(head).unwrap();
        // The head stands on the line's end and is as long as a gizmo's
        // arrowhead at the same size.
        assert!(placed
            .translation()
            .abs_diff_eq(Vec3::Z * (2.0 - head_length), 1e-5));
        assert!((placed.scale().y - 0.25).abs() < 1e-6);
    }

    #[test]
    fn a_mount_that_cannot_be_found_hides_its_annotation() {
        let mut app = app();
        set(
            &mut app,
            "m",
            Annotation::Marker {
                at: foot(),
                color: None,
                size: Some(GizmoSize::World(0.05)),
                ground: false,
            },
        );
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(root(&app, "m")),
            Some(&Visibility::Hidden)
        );
        // The robot arrives: the marker shows, a dot of the size asked for.
        robot(&mut app, Transform::from_xyz(0.0, 0.0, 1.0));
        app.update();
        app.update();
        let root = root(&app, "m");
        assert_eq!(
            app.world().get::<Visibility>(root),
            Some(&Visibility::Inherited)
        );
        let dot = app.world().get::<Children>(root).unwrap()[0];
        assert!((app.world().get::<GlobalTransform>(dot).unwrap().scale().x - 0.025).abs() < 1e-6);
    }

    #[test]
    fn a_key_set_again_replaces_and_removed_is_gone() {
        let mut app = app();
        set(&mut app, "k", line(world([0.0; 3]), world([1.0, 0.0, 0.0])));
        app.update();
        let first = root(&app, "k");
        set(&mut app, "k", line(world([0.0; 3]), world([0.0, 1.0, 0.0])));
        app.update();
        assert!(app.world().get_entity(first).is_err());
        assert!(pointing(&app, "k").abs_diff_eq(Vec3::Y, 1e-6));
        let second = root(&app, "k");
        app.world_mut()
            .resource_mut::<AnnotationCommands>()
            .0
            .push(AnnotationCommand::Remove { key: "k".into() });
        app.update();
        assert!(app.world().get_entity(second).is_err());
        assert!(app.world().resource::<Annotations>().get("k").is_none());
    }

    /// Each edge's start and reach, in edge order.
    fn edges(app: &mut App, key: &str) -> Vec<(Vec3, f32, bool)> {
        let root = root(app, key);
        let mut edges: Vec<(usize, Vec3, f32, bool)> = app
            .world_mut()
            .query::<(&Segment, &Transform, &AxisLine, &Visibility, &ChildOf)>()
            .iter(app.world())
            .filter(|(.., parent)| parent.parent() == root)
            .map(|(Segment(i), at, line, shown, _)| {
                (*i, at.translation, line.reach, *shown != Visibility::Hidden)
            })
            .collect();
        edges.sort_by_key(|e| e.0);
        edges.into_iter().map(|(_, a, r, s)| (a, r, s)).collect()
    }

    fn path(points: &[[f32; 3]], closed: bool) -> Annotation {
        Annotation::Path {
            points: points.iter().map(|p| world(*p)).collect(),
            closed,
            color: None,
            dashed: false,
            ground: false,
        }
    }

    #[test]
    fn a_path_runs_through_its_points_and_closes_when_asked() {
        let mut app = app();
        let corners = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]];
        set(&mut app, "open", path(&corners, false));
        set(&mut app, "closed", path(&corners, true));
        app.update();
        let open = edges(&mut app, "open");
        assert_eq!(open.len(), 2);
        assert!(open[0].0.abs_diff_eq(Vec3::ZERO, 1e-6) && (open[0].1 - 1.0).abs() < 1e-6);
        assert!(open[1].0.abs_diff_eq(Vec3::X, 1e-6) && (open[1].1 - 1.0).abs() < 1e-6);
        let closed = edges(&mut app, "closed");
        assert_eq!(closed.len(), 3);
        assert!((closed[2].1 - 2f32.sqrt()).abs() < 1e-6);
        assert!(closed.iter().all(|e| e.2));
    }

    #[test]
    fn grounded_points_drop_to_the_floor_as_their_element_moves() {
        let mut app = app();
        let node = robot(&mut app, Transform::from_xyz(1.0, 0.0, 0.5));
        set(
            &mut app,
            "support",
            Annotation::Polygon {
                points: vec![world([0.0, 0.0, 0.0]), foot(), world([0.0, 1.0, 0.0])],
                color: None,
                fill: POLYGON_FILL,
                outline: true,
                ground: true,
            },
        );
        set(
            &mut app,
            "centre",
            Annotation::Marker {
                at: foot(),
                color: None,
                size: Some(GizmoSize::World(0.05)),
                ground: true,
            },
        );
        app.update();
        let mut fill = app.world_mut().query::<(&Fill, &Mesh3d)>();
        let (built, mesh) = {
            let (fill, mesh) = fill.single(app.world()).unwrap();
            (fill.built.clone(), mesh.0.clone())
        };
        assert!(
            built[1].abs_diff_eq(Vec3::X, 1e-6),
            "the foot, dropped: {built:?}"
        );
        let indices = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&mesh)
            .unwrap()
            .indices()
            .unwrap()
            .len();
        assert_eq!(indices, 3);
        let marker = app
            .world()
            .get::<Transform>(root(&app, "centre"))
            .unwrap()
            .translation;
        assert!(marker.abs_diff_eq(Vec3::X, 1e-6));

        // The foot moves: the fill is rebuilt where it now drops.
        app.world_mut()
            .get_mut::<Transform>(node)
            .unwrap()
            .translation = Vec3::new(2.0, 0.0, 0.3);
        app.update();
        let (fill, _) = fill.single(app.world()).unwrap();
        assert!(fill.built[1].abs_diff_eq(Vec3::X * 2.0, 1e-6));
    }

    #[test]
    fn a_concave_outline_is_covered_by_its_own_triangles() {
        // A U, 3 by 2 with a 1 by 1 notch in the top, area 5. A fan from its
        // first corner would reach across the notch and cover more.
        let points = [
            [0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [3.0, 2.0, 0.0],
            [2.0, 2.0, 0.0],
            [2.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 2.0, 0.0],
            [0.0, 2.0, 0.0],
        ]
        .map(Vec3::from);
        let covered = |points: &[Vec3], indices: &[u32]| -> f32 {
            indices
                .chunks(3)
                .map(|t| {
                    let [a, b, c] = [t[0], t[1], t[2]].map(|i| points[i as usize]);
                    (b - a).cross(c - a).length() / 2.0
                })
                .sum()
        };
        let (indices, normal) = triangulate(&points);
        assert_eq!(indices.len(), 3 * (points.len() - 2));
        assert!(normal.abs_diff_eq(Vec3::Z, 1e-6));
        let area = covered(&points, &indices);
        assert!((area - 5.0).abs() < 1e-5, "covers {area}");
        // Wound the other way, the same outline covers the same, facing down.
        let mut reversed = points;
        reversed.reverse();
        let (indices, normal) = triangulate(&reversed);
        assert!((covered(&reversed, &indices) - 5.0).abs() < 1e-5);
        assert!(normal.abs_diff_eq(Vec3::NEG_Z, 1e-6));
    }

    #[test]
    fn a_command_asks_for_a_frame() {
        let mut app = app();
        app.update();
        let asked = |app: &App| {
            app.world()
                .resource::<Messages<RequestRedraw>>()
                .iter_current_update_messages()
                .count()
        };
        assert_eq!(asked(&app), 0);
        set(&mut app, "l", line(world([0.0; 3]), world([1.0, 0.0, 0.0])));
        app.update();
        assert_eq!(asked(&app), 1);
    }

    #[test]
    fn repeated_and_collinear_points_add_no_area() {
        let covered = |points: &[Vec3]| -> f32 {
            let (indices, _) = triangulate(points);
            indices
                .chunks(3)
                .map(|t| {
                    let [a, b, c] = [t[0], t[1], t[2]].map(|i| points[i as usize]);
                    (b - a).cross(c - a).length() / 2.0
                })
                .sum()
        };
        // The U again, with its second corner repeated.
        let repeated = [
            [0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
            [3.0, 2.0, 0.0],
            [2.0, 2.0, 0.0],
            [2.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 2.0, 0.0],
            [0.0, 2.0, 0.0],
        ]
        .map(Vec3::from);
        assert!((covered(&repeated) - 5.0).abs() < 1e-5);
        // A 2 by 1 rectangle with a point midway along its bottom edge.
        let collinear = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [2.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ]
        .map(Vec3::from);
        assert!((covered(&collinear) - 2.0).abs() < 1e-5);
        // A half-millimetre square still has its fill.
        let small = [
            [0.0, 0.0, 0.0],
            [0.0005, 0.0, 0.0],
            [0.0005, 0.0005, 0.0],
            [0.0, 0.0005, 0.0],
        ]
        .map(Vec3::from);
        assert!((covered(&small) - 2.5e-7).abs() < 1e-10);
    }

    #[test]
    fn a_mount_frame_arrow_follows_its_elements_axis_under_uneven_scale() {
        let mut app = app();
        // The foot is turned 45 degrees about Z under a parent stretched
        // twice along X: its own X runs at atan(1/2) in the world.
        let parent = app
            .world_mut()
            .spawn(Transform::from_scale(Vec3::new(2.0, 1.0, 1.0)))
            .id();
        let node = robot(
            &mut app,
            Transform::from_rotation(Quat::from_rotation_z(std::f32::consts::FRAC_PI_4)),
        );
        app.world_mut().entity_mut(node).insert(ChildOf(parent));
        set(&mut app, "a", arrow([1.0, 0.0, 0.0], Orient::Mount));
        app.update();
        app.update();
        let expected = Vec3::new(2.0, 1.0, 0.0).normalize();
        assert!(
            pointing(&app, "a").abs_diff_eq(expected, 1e-5),
            "{:?}",
            pointing(&app, "a")
        );
        // At the length asked for: the line and its head make one metre.
        let root = root(&app, "a");
        let reach = app.world().get::<AxisLine>(root).unwrap().reach;
        assert!((reach + CONE_LENGTH * 0.25 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn commands_read_as_a_driver_writes_them() {
        let command: AnnotationCommand = serde_json::from_str(
            r##"{ "op": "set", "key": "push", "annotation": {
                "kind": "arrow",
                "at": { "kind": "element", "instance": "robot", "id": "foot", "offset": [0, 0, 0.1] },
                "direction": [0, 0, -0.3], "frame": "world", "color": "#ff8800" } }"##,
        )
        .unwrap();
        let AnnotationCommand::Set { annotation, .. } = command else {
            panic!("a set");
        };
        assert!(matches!(
            annotation,
            Annotation::Arrow {
                frame: Orient::World,
                ..
            }
        ));
    }
}
