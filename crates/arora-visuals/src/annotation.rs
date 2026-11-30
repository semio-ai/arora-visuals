//! Lines, arrows and markers a host draws in the scene, by keys of its own.
//!
//! An annotation marks something the scene shows — where a goal is against
//! where the tip reached, a force at a foot, a point of contact — without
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
//! A mount on an instance that is not there, or not yet indexed, or an
//! element it lacks, leaves its annotation hidden until it can be placed:
//! a host can set an annotation before the robot it marks has loaded.

use std::collections::HashMap;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use serde::Deserialize;

use crate::axis_line::{AxisLine, AxisLinePlugin, AxisLineSystems, LineStyle};
use crate::control::{ControlCamera, DefaultDriverFrame, DriverFrame};
use crate::instance::{EntityInstance, InstanceIndex};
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
    },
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

/// An arrow's head, under its root.
#[derive(Component)]
struct Head;

/// A marker's dot, under its root.
#[derive(Component)]
struct Dot;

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
        app.add_plugins(AxisLinePlugin);
        add_systems(app);
    }
}

/// Everything but the render stack, so a test can run it.
fn add_systems(app: &mut App) {
    app.init_resource::<AnnotationCommands>()
        .init_resource::<Annotations>()
        .init_resource::<DefaultDriverFrame>()
        .add_systems(Startup, make_shapes)
        .add_systems(Update, apply_commands)
        .add_systems(
            PostUpdate,
            place
                .in_set(AnnotationSystems)
                .after(TransformSystems::Propagate)
                .before(AxisLineSystems),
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
) {
    let Some(shapes) = shapes else {
        return;
    };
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
                let root = spawn(&mut commands, &shapes, &mut materials, annotation);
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
    };
    let shape = match &annotation {
        Annotation::Line { .. } => None,
        Annotation::Arrow { .. } => Some((shapes.head.clone(), true)),
        Annotation::Marker { .. } => Some((shapes.dot.clone(), false)),
    };
    let mut root = commands.spawn((
        Annotated(annotation),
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

/// Where the nodes an element mount is on stand: any entity but an
/// annotation's own, which [`place`] moves.
type Nodes<'w, 's> =
    Query<'w, 's, &'static GlobalTransform, (Without<Annotated>, Without<Head>, Without<Dot>)>;

/// Where a mount is in the world this frame, and how it is turned; `None`
/// while what it is on cannot be found.
fn locate(
    mount: &Mount,
    frame: &DriverFrame,
    index: &InstanceIndex,
    instances: &Query<&EntityInstance>,
    nodes: &Nodes,
) -> Option<(Vec3, Quat)> {
    match mount {
        Mount::World { position } => {
            Some((frame.0.inverse() * Vec3::from(*position), Quat::IDENTITY))
        }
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
            let (_, rotation, _) = node.to_scale_rotation_translation();
            Some((node.transform_point(Vec3::from(*offset)), rotation))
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
            Option<&mut AxisLine>,
            Option<&Children>,
        ),
        (Without<Head>, Without<Dot>),
    >,
    mut parts: Query<
        (&mut Transform, &mut GlobalTransform, Has<Head>),
        (Or<(With<Head>, With<Dot>)>, Without<Annotated>),
    >,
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

    for (annotated, mut transform, mut global, mut visibility, line, children) in &mut roots {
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
            } => find(at).and_then(|(origin, turn)| {
                let direction = Vec3::from(*direction);
                let along = match orient {
                    Orient::World => frame.0.inverse() * direction,
                    Orient::Mount => match at {
                        Mount::World { .. } => frame.0.inverse() * direction,
                        Mount::Element { .. } => turn * direction,
                    },
                };
                let length = along.length();
                let unit = measure(size.unwrap_or(GIZMO_SIZE), origin)?;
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
            Annotation::Marker { at, size, .. } => find(at).and_then(|(origin, _)| {
                let diameter = measure(size.unwrap_or(MARKER_SIZE), origin)?;
                Some((origin, Quat::IDENTITY, 0.0, Some((0.0, diameter / 2.0))))
            }),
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
            let camera = camera.map(|(entity, ..)| entity);
            if line.camera != camera {
                line.camera = camera;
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
