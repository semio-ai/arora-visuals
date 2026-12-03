//! The selection outline: one line around the whole of what is selected,
//! drawn over everything in front of it — the outline the Studio scene draws.
//!
//! A host marks a camera with [`OutlineView`], and that camera's view gets the
//! outline of every [`Selections`] entry.
//!
//! # How it is drawn
//!
//! **The selected meshes are drawn a second time, by a mask camera that sees
//! nothing else**, into a texture the size of the view. A quad held just in
//! front of the view camera reads that mask and paints wherever the mask is
//! empty but some of the selection lies within the outline's width.
//!
//! Because the mask holds only the selection, the line follows the
//! selection's own silhouette even where other geometry stands in front of
//! it, and it is painted over that geometry. That is deliberate and it is
//! Studio's: its outline draws hidden edges in the same colour as visible ones.
//! Because the mask camera draws each mesh as the GPU does, a mesh a morph has
//! moved is outlined where it now is.
//!
//! The mask camera finds the selection through its view's `mask` layer
//! ([`ViewLayers`]), which a selected mesh joins and leaves as the selection
//! changes. A mesh joins the mask of each outlined view that draws it, and
//! no other, so a view outlines only what it shows even when another view's
//! content stands in the same place. Whatever layers the mesh had before are
//! kept, so it stays visible everywhere it was.
//!
//! A view's outline takes its colour, width and fill from the selection it
//! shows: a highlight one of those selected elements brings applies to that
//! view alone.
//!
//! # Preparing ahead of a first selection
//!
//! The GPU pipelines the outline draws with — each selected mesh's material
//! as the mask camera sees it, and the quad's — are built the first time they
//! are drawn. In a browser that build happens inside the frame, so the first
//! selection stalls. A host that inserts [`PrepareOutline`] on an outlined
//! view has the outline drawn for a few frames with every mesh of its indexed
//! instances in the mask and a composite that paints nothing, which builds
//! those pipelines while nothing is selected and nothing visible changes.

use std::collections::{HashMap, HashSet};

use bevy::asset::{embedded_asset, embedded_path, AssetPath};
use bevy::camera::visibility::RenderLayers;
use bevy::camera::visibility::VisibilitySystems;
use bevy::camera::{CameraUpdateSystems, ImageRenderTarget, RenderTarget};
use bevy::core_pipeline::tonemapping::Tonemapping;
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::pbr::{Material, MaterialPipeline, MaterialPipelineKey, MaterialPlugin};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, CompareFunction, Extent3d, RenderPipelineDescriptor, ShaderType,
    SpecializedMeshPipelineError, TextureFormat,
};
use bevy::shader::ShaderRef;

use crate::active_area::FramingSystems;
use crate::instance::{EntityInstance, Superseded};
use crate::select::{covered, highlight_of, Highlight, Selection, Selections};
use crate::view_layer::{
    give_layers, keep_joined, only, without_masks, ViewLayerPlugin, ViewLayers, WantsViewLayers,
};

/// The mask's format. It is an sRGB one because Bevy gives a camera drawing
/// into a plain `Rgba8Unorm` target main textures that also need an sRGB view
/// of themselves, which WebGL2 cannot make: the mask camera's frame would fail
/// there, and the view's with it. Only the mask's alpha is read, and sRGB
/// encoding leaves alpha as it is.
const MASK_FORMAT: TextureFormat = TextureFormat::Rgba8UnormSrgb;

/// Sampling work for a selected outline. Both keep the same line width and
/// colour; an empty selection never draws the composite, except invisibly
/// while a view prepares its outline ([`PrepareOutline`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutlineSamples {
    /// Three rings of sixteen samples, plus the centre.
    #[default]
    Full,
    /// Eight samples at the line's outer radius, plus the centre.
    Reduced,
}

impl OutlineSamples {
    fn rings(self) -> u32 {
        match self {
            Self::Full => 3,
            Self::Reduced => 1,
        }
    }

    fn steps(self) -> u32 {
        match self {
            Self::Full => 16,
            Self::Reduced => 8,
        }
    }

    /// The maximum mask reads per fragment, including the centre.
    pub fn count(self) -> u32 {
        1 + self.rings() * self.steps()
    }
}

/// Outline this camera's view of the selection.
#[derive(Component, Clone, Copy, Debug)]
pub struct OutlineView {
    /// The colour of a selection that brings none of its own; see
    /// [`Selections::highlight`] for when one does. The same holds for the
    /// width and the fill.
    pub colour: Color,
    /// The line's width, in logical pixels.
    pub width: f32,
    /// How strongly the selection itself is filled with the outline colour,
    /// from not at all to solid, for when a line alone is not emphasis enough.
    /// Like the line, the fill shows through whatever stands in front of the
    /// selection.
    pub fill: f32,
    /// Sampling work; full sampling unless the host asks for reduced.
    pub samples: OutlineSamples,
}

impl Default for OutlineView {
    /// A white line and no fill, as Studio draws a selection that brings no
    /// colour of its own.
    fn default() -> Self {
        Self {
            colour: Color::WHITE,
            width: 3.0,
            fill: 0.0,
            samples: OutlineSamples::Full,
        }
    }
}

/// Asks an outlined view to prepare its outline now, so that a first
/// selection later finds its pipelines already built. For a few frames the
/// mask holds every mesh of the view's indexed instances and the composite
/// paints nothing; then the view returns to idle. A real selection is never
/// altered by it: a view with something selected outlines exactly that, and
/// its selection's own drawing builds what it needs.
///
/// Stays on the view while it prepares and is taken away in the frame it
/// returns to idle, so a host that draws only on demand can keep drawing
/// while it is present. Inserting it again afterwards prepares again, which
/// is worth doing only when meshes with materials not yet outlined have
/// appeared. Covers what the view draws at the time: a mesh hidden or
/// outside the view then is not prepared.
#[derive(Component, Clone, Copy, Debug, Default)]
pub struct PrepareOutline;

/// How many frames a view prepares for.
///
/// A pipeline is queued in the first render frame whose views need it. On
/// wasm and macOS Bevy then builds it synchronously in that frame's render
/// step; elsewhere it starts a task that finishes whether or not the view
/// still asks for it. So one extracted frame queues everything that is ready
/// to be specialised then. Two things can push a pipeline's queuing a frame
/// later: the quad's material is attached by a command, which Bevy's check
/// for entities needing specialisation may already have run past; and a mask
/// camera that has just become active may have no view key cached yet. That
/// makes two frames what the mechanism needs. The third is margin: an extra
/// frame costs one invisible mask pass, while a missed pipeline costs the
/// stall this exists to remove.
const PREPARE_FRAMES: u32 = 3;

/// The quad the outline is painted on. A host that counts or frames the
/// meshes in its scene should leave this out: it rides the camera and is not
/// part of what the camera is looking at.
#[derive(Component)]
pub struct OutlineOverlay;

/// Marks the camera that draws the selection mask.
#[derive(Component)]
struct OutlineMask;

/// What an outlined view owns: its mask camera, the mask and the quad, which
/// is on the view's `aids` layer so that no other camera draws it. And what
/// the view's selection currently is: whether it holds anything, and the
/// highlight it asks for.
#[derive(Component)]
struct OutlineParts {
    mask_camera: Entity,
    overlay: Entity,
    mask: Handle<Image>,
    material: Handle<OutlineMaterial>,
    /// The quad's material while preparing: the same material type, so the
    /// same pipeline, with a uniform that paints nothing. A material of its
    /// own rather than the shown one rewritten, so the quad never draws a
    /// frame with one material's colour over the other's mask.
    quiet: Handle<OutlineMaterial>,
    selecting: bool,
    highlight: Option<Highlight>,
    /// Frames of preparing left, this one included.
    preparing: u32,
}

impl OutlineParts {
    /// Whether the mask is drawn from everything outlinable this frame
    /// rather than from a selection.
    fn prepares(&self) -> bool {
        self.preparing > 0 && !self.selecting
    }
}

/// On a mesh currently in some view's mask: whether it had no layers of its
/// own when it joined, so it can be given none again when it leaves.
///
/// What else it is on is read from its layers as they are, less the masks,
/// not remembered from when it joined: a host may move a selected mesh to
/// another layer, and that change stands.
#[derive(Component)]
struct Outlined {
    bare: bool,
}

/// A mesh's own layers — what it is drawn on apart from any mask — or `None`
/// for a mesh with no layers of its own.
fn own_layers(now: Option<&RenderLayers>, marked: Option<&Outlined>) -> Option<RenderLayers> {
    let Some(marked) = marked else {
        return now.cloned();
    };
    let own = without_masks(&now.cloned().unwrap_or_default());
    (!(marked.bare && own == RenderLayers::default())).then_some(own)
}

#[derive(ShaderType, Clone, Debug, Default, PartialEq)]
pub struct OutlineUniform {
    pub colour: Vec4,
    /// In physical pixels.
    pub width: f32,
    pub fill: f32,
    pub rings: u32,
    pub steps: u32,
}

/// The overlay's material; see `outline.wesl`.
#[derive(Asset, TypePath, AsBindGroup, Clone, Debug)]
pub struct OutlineMaterial {
    #[uniform(0)]
    pub outline: OutlineUniform,
    #[texture(1)]
    #[sampler(2)]
    pub mask: Handle<Image>,
}

impl Material for OutlineMaterial {
    fn fragment_shader() -> ShaderRef {
        ShaderRef::Path(
            AssetPath::from_path_buf(embedded_path!("outline.wesl")).with_source("embedded"),
        )
    }

    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Blend
    }

    /// Painted over everything, never hidden by it: the quad sits just in
    /// front of the camera, and the line it carries belongs on top.
    fn specialize(
        _pipeline: &MaterialPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        _layout: &MeshVertexBufferLayoutRef,
        _key: MaterialPipelineKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        if let Some(depth) = descriptor.depth_stencil.as_mut() {
            depth.depth_compare = Some(CompareFunction::Always);
            depth.depth_write_enabled = Some(false);
        }
        Ok(())
    }
}

pub struct OutlinePlugin;

impl Plugin for OutlinePlugin {
    /// Both consumers sharing an app may add it; it installs once.
    fn is_unique(&self) -> bool {
        false
    }

    fn build(&self, app: &mut App) {
        if !crate::installed::first_install::<Self>(app) {
            return;
        }
        embedded_asset!(app, "outline.wesl");
        app.add_plugins((
            MaterialPlugin::<OutlineMaterial>::default(),
            ViewLayerPlugin,
        ))
        .init_resource::<Selections>()
        .add_systems(
            Update,
            (
                // A view outlined this frame is given its layers here,
                // not left for the view layers' own pass later in the
                // frame, so it is outlined in the frame it asked.
                ask_for_layers,
                give_layers,
                keep_joined,
                detach_outline,
                attach_outline,
                mark_selection,
            )
                .chain(),
        )
        // The mask follows the view's framing before Bevy computes either
        // camera's projection; the quad is fitted to the projection Bevy
        // then computed, sub-view and all.
        .add_systems(
            PostUpdate,
            (
                // The overlay is shown or hidden here, before visibility
                // propagates, so it changes in the frame its selection does.
                sync_mask
                    .after(FramingSystems)
                    .before(CameraUpdateSystems)
                    .before(VisibilitySystems::VisibilityPropagate),
                fit_overlay
                    .after(CameraUpdateSystems)
                    .after(TransformSystems::Propagate),
            ),
        );
    }
}

/// Asks for the layers of each outlined view that has none yet.
#[allow(clippy::type_complexity)]
fn ask_for_layers(
    mut commands: Commands,
    views: Query<
        Entity,
        (
            With<OutlineView>,
            Without<ViewLayers>,
            Without<WantsViewLayers>,
        ),
    >,
) {
    for view in &views {
        commands.entity(view).insert(WantsViewLayers);
    }
}

/// Gives each newly outlined view its mask camera, mask and overlay, once
/// the view has its layers.
#[allow(clippy::type_complexity)]
fn attach_outline(
    mut commands: Commands,
    views: Query<(Entity, &Camera, &OutlineView, &ViewLayers), Without<OutlineParts>>,
    mut images: ResMut<Assets<Image>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<OutlineMaterial>>,
) {
    for (view, camera, settings, given) in &views {
        // Resized to the view as soon as the view knows its size.
        let mask = images.add(Image::new_target_texture(1, 1, MASK_FORMAT, None));
        let material = materials.add(OutlineMaterial {
            outline: uniform(settings, None, 1.0),
            mask: mask.clone(),
        });
        let quiet = materials.add(OutlineMaterial {
            outline: quiet(uniform(settings, None, 1.0)),
            mask: mask.clone(),
        });
        let mask_camera = commands
            .spawn((
                Camera3d::default(),
                Camera {
                    // Before the view, so the mask is drawn before it is read.
                    order: camera.order - 1,
                    clear_color: ClearColorConfig::Custom(Color::NONE),
                    is_active: false,
                    ..default()
                },
                // At the view's scale factor, so a projection Bevy sizes
                // from its target — an orthographic one sized to the window —
                // sizes the mask as it sizes the view.
                RenderTarget::Image(ImageRenderTarget {
                    handle: mask.clone(),
                    scale_factor: camera.target_scaling_factor().unwrap_or(1.0),
                }),
                only(given.mask),
                Msaa::Off,
                Tonemapping::None,
                Transform::IDENTITY,
                ChildOf(view),
                OutlineMask,
            ))
            .id();
        let overlay = commands
            .spawn((
                Mesh3d(meshes.add(Rectangle::new(1.0, 1.0))),
                // No material until there is something to outline: an empty
                // selection must not enter the transparent render phase.
                Visibility::Hidden,
                Transform::IDENTITY,
                only(given.aids),
                NotShadowCaster,
                NotShadowReceiver,
                ChildOf(view),
                OutlineOverlay,
                // It covers the whole view just past the near plane; a mesh
                // picking backend that could pick it would take every press
                // off the scene behind it.
                Pickable::IGNORE,
            ))
            .id();
        commands.entity(view).insert(OutlineParts {
            mask_camera,
            overlay,
            mask,
            material,
            quiet,
            selecting: false,
            highlight: None,
            preparing: 0,
        });
    }
}

/// Takes an outline away from a view no longer asking for one: its mask
/// camera and quad go. The view keeps its layers, which anything else drawn
/// for it may still be on.
fn detach_outline(
    mut commands: Commands,
    views: Query<(Entity, &OutlineParts), Without<OutlineView>>,
) {
    for (view, parts) in &views {
        commands.entity(parts.mask_camera).despawn();
        commands.entity(parts.overlay).despawn();
        commands.entity(view).remove::<OutlineParts>();
    }
}

/// What the shader is given: whatever the selection's highlight sets, the
/// view's own for whatever it leaves unset, and the width scaled to physical
/// pixels.
fn uniform(settings: &OutlineView, highlight: Option<Highlight>, scale: f32) -> OutlineUniform {
    let highlight = highlight.unwrap_or_default();
    OutlineUniform {
        colour: LinearRgba::from(highlight.colour.unwrap_or(settings.colour)).to_vec4(),
        width: highlight.width.unwrap_or(settings.width) * scale,
        fill: highlight.fill.unwrap_or(settings.fill),
        rings: settings.samples.rings(),
        steps: settings.samples.steps(),
    }
}

/// `shown` made to paint nothing. Blended as `AlphaMode::Blend` blends, a
/// fragment of alpha zero leaves both the colour and the alpha beneath it
/// exactly as they were; and with no fill, the shader discards every
/// fragment inside the mask. So neither the line nor the fill can show.
fn quiet(shown: OutlineUniform) -> OutlineUniform {
    OutlineUniform {
        colour: Vec4::ZERO,
        fill: 0.0,
        ..shown
    }
}

/// Moves each selected mesh into the mask of every outlined view that draws
/// it, and everything else out of the masks; and records, per view, whether
/// it has anything to outline and the highlight its selection asks for.
///
/// A view preparing its outline, with nothing of its own selected, takes
/// every mesh of the indexed instances it draws into its mask instead.
#[allow(clippy::type_complexity)]
fn mark_selection(
    mut commands: Commands,
    selections: Res<Selections>,
    instances: Query<&EntityInstance, Without<Superseded>>,
    parents: Query<&ChildOf>,
    mut views: Query<(
        Entity,
        &ViewLayers,
        Option<&RenderLayers>,
        &mut OutlineParts,
        Has<PrepareOutline>,
    )>,
    layers: Query<(Option<&RenderLayers>, Option<&Outlined>)>,
    outlined: Query<(Entity, &Outlined)>,
) {
    // Each selected mesh, with what it was on before any mask, and the
    // selection it is selected through.
    let mut selected: Vec<(Entity, Option<RenderLayers>, &Selection)> = Vec::new();
    for instance in &instances {
        if !instance.bindings.indexed {
            continue;
        }
        let Some(chosen) = selections.0.get(&instance.id) else {
            continue;
        };
        for selection in chosen {
            for mesh in covered(instance, &selection.element, &parents)
                .into_iter()
                .filter_map(|element| element.mesh)
            {
                let Ok((now, marked)) = layers.get(mesh) else {
                    continue;
                };
                selected.push((mesh, own_layers(now, marked), selection));
            }
        }
    }

    let mut views: Vec<_> = views
        .iter_mut()
        .map(|(view, given, layers, mut parts, asked)| {
            if parts.preparing > 0 {
                parts.preparing -= 1;
                if parts.preparing == 0 {
                    commands.entity(view).remove::<PrepareOutline>();
                }
            } else if asked {
                parts.preparing = PREPARE_FRAMES;
            }
            (*given, layers.cloned().unwrap_or_default(), parts)
        })
        .collect();
    let mut shown: Vec<Vec<&Selection>> = vec![Vec::new(); views.len()];
    let mut counted: Vec<HashSet<*const Selection>> = vec![HashSet::new(); views.len()];
    for (_, own, selection) in &selected {
        let drawn_on = own.clone().unwrap_or_default();
        for (index, (_, content, _)) in views.iter().enumerate() {
            if drawn_on.intersects(content) && counted[index].insert(std::ptr::from_ref(*selection))
            {
                shown[index].push(selection);
            }
        }
    }
    for ((_, _, parts), shown) in views.iter_mut().zip(&shown) {
        let selecting = !shown.is_empty();
        let highlight = highlight_of(shown.iter().copied());
        if parts.selecting != selecting {
            parts.selecting = selecting;
        }
        if parts.highlight != highlight {
            parts.highlight = highlight;
        }
    }

    // What each preparing view's mask takes: every outlinable mesh, not only
    // the selected ones. Only for a view with nothing selected, so preparing
    // never widens a real selection's outline.
    let preparing: Vec<bool> = views.iter().map(|(_, _, parts)| parts.prepares()).collect();
    let mut everything: Vec<(Entity, Option<RenderLayers>)> = Vec::new();
    if preparing.contains(&true) {
        let mut seen = HashSet::new();
        for instance in &instances {
            if !instance.bindings.indexed {
                continue;
            }
            for mesh in instance.bindings.elements.values().filter_map(|e| e.mesh) {
                if !seen.insert(mesh) {
                    continue;
                }
                let Ok((now, marked)) = layers.get(mesh) else {
                    continue;
                };
                everything.push((mesh, own_layers(now, marked)));
            }
        }
    }

    // Keyed, not searched: a held group selection can cover thousands of
    // meshes, and this runs every frame.
    let mut wanted: HashMap<Entity, (Option<RenderLayers>, RenderLayers)> = HashMap::new();
    let candidates = selected
        .iter()
        .map(|(mesh, own, _)| (*mesh, own, true))
        .chain(everything.iter().map(|(mesh, own)| (*mesh, own, false)));
    for (mesh, own, chosen) in candidates {
        let drawn_on = own.clone().unwrap_or_default();
        let mut joined = drawn_on.clone();
        for (index, (given, content, _)) in views.iter().enumerate() {
            if (chosen || preparing[index]) && drawn_on.intersects(content) {
                joined = joined.with(given.mask);
            }
        }
        if joined != drawn_on {
            wanted
                .entry(mesh)
                .and_modify(|(_, held)| *held = held.union(&joined))
                .or_insert((own.clone(), joined));
        }
    }

    for (mesh, marked) in &outlined {
        if wanted.contains_key(&mesh) {
            continue;
        }
        let Ok((now, _)) = layers.get(mesh) else {
            continue;
        };
        let mut entity = commands.entity(mesh);
        match own_layers(now, Some(marked)) {
            Some(own) => entity.insert(own),
            None => entity.remove::<RenderLayers>(),
        };
        entity.remove::<Outlined>();
    }
    for (mesh, (own, joined)) in wanted {
        let Ok((now, marked)) = layers.get(mesh) else {
            continue;
        };
        if marked.is_some() && now == Some(&joined) {
            continue;
        }
        let bare = match marked {
            Some(marked) => marked.bare,
            None => own.is_none(),
        };
        commands.entity(mesh).insert((joined, Outlined { bare }));
    }
}

/// Keeps the mask the size of the view and the mask camera looking through
/// the view's lens — its projection and its sub-view, so a view framed beside
/// a panel masks what it draws.
#[allow(clippy::type_complexity)]
fn sync_mask(
    mut commands: Commands,
    views: Query<(&Camera, &Projection, &OutlineView, &OutlineParts)>,
    mut cameras: Query<
        (&mut Camera, &mut Projection, &mut RenderTarget),
        (With<OutlineMask>, Without<OutlineParts>),
    >,
    mut overlays: Query<
        (&mut Visibility, Option<&MeshMaterial3d<OutlineMaterial>>),
        With<OutlineOverlay>,
    >,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<OutlineMaterial>>,
) {
    for (camera, projection, settings, parts) in &views {
        // With nothing of its own selected a view has nothing to outline, and
        // the mask pass and the quad's dozens of samples a pixel would be
        // paid for nothing; both stand down until a selection appears. The
        // one exception is the few frames a host asks the view to prepare
        // its outline for, which draw both to build their pipelines.
        let drawing = parts.selecting || parts.prepares();
        if let Ok((mut visibility, material)) = overlays.get_mut(parts.overlay) {
            visibility.set_if_neq(if drawing {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
            // Visibility keeps the mask and overlay in step in this frame.
            // Withholding the material as well means an empty composite has
            // no draw to queue, including the frame the parts are created.
            // Swapping materials, rather than rewriting one, changes the
            // quad's look in the same frame its mask changes.
            let wanted = if parts.selecting {
                &parts.material
            } else {
                &parts.quiet
            };
            if drawing && material.is_none_or(|held| held.0 != *wanted) {
                commands
                    .entity(parts.overlay)
                    .insert(MeshMaterial3d(wanted.clone()));
            } else if !drawing && material.is_some() {
                commands
                    .entity(parts.overlay)
                    .remove::<MeshMaterial3d<OutlineMaterial>>();
            }
        }
        if let Ok((mut mask_camera, mut lens, mut target)) = cameras.get_mut(parts.mask_camera) {
            let scale = camera.target_scaling_factor().unwrap_or(1.0);
            if let RenderTarget::Image(image) = &mut *target {
                if image.scale_factor != scale {
                    image.scale_factor = scale;
                }
            }
            *lens = projection.clone();
            if mask_camera.is_active != drawing {
                mask_camera.is_active = drawing;
            }
            // Just before the view, wherever the view now stands, so the mask
            // is drawn before the view reads it.
            if mask_camera.order != camera.order - 1 {
                mask_camera.order = camera.order - 1;
            }
            if mask_camera.sub_camera_view != camera.sub_camera_view {
                mask_camera.sub_camera_view = camera.sub_camera_view;
            }
        }
        let Some(size) = camera.physical_viewport_size() else {
            continue;
        };
        let extent = Extent3d {
            width: size.x.max(1),
            height: size.y.max(1),
            depth_or_array_layers: 1,
        };
        let resized = images
            .get(&parts.mask)
            .is_some_and(|image| image.texture_descriptor.size != extent);
        if resized {
            if let Some(mut image) = images.get_mut(&parts.mask) {
                image.resize(extent);
            }
        }
        // Only when something changed: touching a material re-uploads it. A
        // resize counts, because it replaces the mask the material binds.
        let wanted = uniform(
            settings,
            parts.highlight,
            camera.target_scaling_factor().unwrap_or(1.0),
        );
        let quietly = quiet(wanted.clone());
        for (handle, wanted) in [(&parts.material, wanted), (&parts.quiet, quietly)] {
            let stale = materials
                .get(handle)
                .is_some_and(|material| material.outline != wanted);
            if stale || resized {
                if let Some(mut material) = materials.get_mut(handle) {
                    material.outline = wanted;
                }
            }
        }
    }
}

/// How far into the view the quad stands, in normalised device depth: with a
/// reversed depth range, halfway — twice the near plane's distance under a
/// perspective, midway between the planes under an orthographic projection.
/// The quad is drawn over everything whatever its depth; it only has to be
/// inside the view.
const OVERLAY_DEPTH: f32 = 0.5;

/// Fits the quad over the whole view, from the projection Bevy computed for
/// it this frame: the corners of the view at one depth, carried back into the
/// camera's space. That holds for an orthographic projection as for a
/// perspective one, and for an off-centre sub-view, where the view's centre
/// is not the camera's axis. The shader reads the mask by screen position,
/// so the quad need only cover the view; it is made a little larger, so
/// rounding never leaves an edge uncovered.
///
/// Fitted after propagation, and its world transform set here too, so the
/// quad stands where this frame's projection says rather than a frame
/// behind it.
#[allow(clippy::type_complexity)]
fn fit_overlay(
    views: Query<(&Camera, &GlobalTransform, &OutlineParts)>,
    mut overlays: Query<
        (&mut Transform, &mut GlobalTransform),
        (With<OutlineOverlay>, Without<OutlineParts>),
    >,
) {
    for (camera, at, parts) in &views {
        let Ok((mut transform, mut global)) = overlays.get_mut(parts.overlay) else {
            continue;
        };
        let wanted = overlay_over(camera.clip_from_view());
        if *transform != wanted {
            *transform = wanted;
        }
        global.set_if_neq(at.mul_transform(wanted));
    }
}

/// The quad's place in the camera's space under `clip_from_view`.
fn overlay_over(clip_from_view: Mat4) -> Transform {
    let view_from_clip = clip_from_view.inverse();
    let corner = |x: f32, y: f32| view_from_clip.project_point3(Vec3::new(x, y, OVERLAY_DEPTH));
    let (low, high) = (corner(-1.0, -1.0), corner(1.0, 1.0));
    let centre = (low + high) / 2.0;
    let size = (high - low).abs() * 1.02;
    Transform::from_translation(centre).with_scale(Vec3::new(size.x, size.y, 1.0))
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;

    use super::*;
    use crate::binding::{ElementTargets, SceneBindings};
    use crate::meta::AssetMeta;
    use bevy::camera::{CameraProjection, SubCameraView};

    fn outline_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), ViewLayerPlugin))
            .init_asset::<Image>()
            .init_asset::<Mesh>()
            .init_asset::<OutlineMaterial>()
            .add_systems(
                Update,
                (
                    ask_for_layers,
                    give_layers,
                    keep_joined,
                    detach_outline,
                    attach_outline,
                )
                    .chain(),
            );
        app
    }

    #[test]
    fn full_outline_samples_preserve_the_original_kernel() {
        assert_eq!(OutlineSamples::default(), OutlineSamples::Full);
        assert_eq!(OutlineSamples::Full.count(), 49);
        let full = uniform(&OutlineView::default(), None, 1.0);
        assert_eq!((full.rings, full.steps), (3, 16));
    }

    #[test]
    fn reduced_sampling_keeps_the_selected_composite_and_line_width() {
        let (mut app, view) = selectable_outline();
        app.world_mut()
            .get_mut::<OutlineView>(view)
            .unwrap()
            .samples = OutlineSamples::Reduced;
        app.world_mut()
            .resource_mut::<Selections>()
            .0
            .insert("asset".into(), vec![Selection::of("part")]);
        app.update();
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        assert!(parts.selecting);
        assert!(app
            .world()
            .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
            .is_some());
        let material = app
            .world()
            .resource::<Assets<OutlineMaterial>>()
            .get(&parts.material)
            .unwrap();
        assert_eq!((material.outline.rings, material.outline.steps), (1, 8));
        assert_eq!(OutlineSamples::Reduced.count(), 9);
        assert_eq!(material.outline.width, OutlineView::default().width);
        assert!(material.outline.colour.w > 0.0);
        assert_eq!(
            app.world().get::<Visibility>(parts.overlay),
            Some(&Visibility::Inherited)
        );

        app.world_mut().resource_mut::<Selections>().0.clear();
        app.update();
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        assert!(app
            .world()
            .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
            .is_none());
    }

    /// An outlined view's quad is on its `aids` layer and its mask camera
    /// draws its `mask` layer, so neither reaches another view.
    #[test]
    fn an_outlined_views_parts_are_on_its_own_layers() {
        let mut app = outline_app();
        let view = app
            .world_mut()
            .spawn((Camera::default(), OutlineView::default()))
            .id();
        // Outlined in the frame it asks.
        app.update();
        let given = *app.world().get::<ViewLayers>(view).expect("layers");
        let parts = app.world().get::<OutlineParts>(view).expect("outlined");
        let (overlay, mask_camera) = (parts.overlay, parts.mask_camera);
        assert_eq!(
            app.world().get::<RenderLayers>(overlay),
            Some(&RenderLayers::layer(given.aids)),
        );
        assert_eq!(
            app.world().get::<RenderLayers>(mask_camera),
            Some(&RenderLayers::layer(given.mask)),
        );
    }

    /// An empty view never presents a composite to the material queue, even
    /// before its first mask synchronisation.
    #[test]
    fn an_empty_outline_starts_without_a_composite_draw() {
        let mut app = outline_app();
        let view = app
            .world_mut()
            .spawn((Camera3d::default(), OutlineView::default()))
            .id();
        app.update();
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        assert!(app
            .world()
            .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
            .is_none());
        assert_eq!(
            app.world().get::<Visibility>(parts.overlay),
            Some(&Visibility::Hidden),
        );
        assert!(
            !app.world()
                .get::<Camera>(parts.mask_camera)
                .unwrap()
                .is_active
        );
    }

    fn selectable_outline() -> (App, Entity) {
        let mut app = outline_app();
        app.init_resource::<Selections>()
            .add_systems(Update, mark_selection.after(attach_outline))
            .add_systems(PostUpdate, sync_mask);
        let view = app
            .world_mut()
            .spawn((Camera3d::default(), OutlineView::default()))
            .id();
        let mesh = app.world_mut().spawn(Mesh3d::default()).id();
        let mut bindings = SceneBindings {
            indexed: true,
            ..default()
        };
        bindings.elements.insert(
            "part".into(),
            ElementTargets {
                node: mesh,
                mesh: Some(mesh),
                morph: None,
            },
        );
        app.world_mut().spawn(EntityInstance {
            id: "asset".into(),
            asset_path: String::new(),
            meta: AssetMeta::default(),
            bindings,
            camera: view,
            draw_order: 0,
            ready: true,
        });
        (app, view)
    }

    /// A selection enables both halves together and keeps the authored line
    /// material: skipping the empty pass must not hide a selected outline.
    #[test]
    fn a_selection_enables_the_mask_and_composite_in_the_same_frame() {
        let (mut app, view) = selectable_outline();
        app.world_mut()
            .resource_mut::<Selections>()
            .0
            .insert("asset".into(), vec![Selection::of("part")]);
        app.update();
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        assert!(parts.selecting);
        assert!(
            app.world()
                .get::<Camera>(parts.mask_camera)
                .unwrap()
                .is_active
        );
        assert_eq!(
            app.world().get::<Visibility>(parts.overlay),
            Some(&Visibility::Inherited),
        );
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
                .map(|material| &material.0),
            Some(&parts.material),
        );
        let material = app
            .world()
            .resource::<Assets<OutlineMaterial>>()
            .get(&parts.material)
            .unwrap();
        assert!(material.outline.width > 0.0);
        assert!(material.outline.colour.w > 0.0);
    }

    /// Clearing a selection removes the queueable material immediately,
    /// while a subsequent selection can use the same outline again.
    #[test]
    fn clearing_a_selection_removes_its_composite_draw_and_reselecting_restores_it() {
        let (mut app, view) = selectable_outline();
        let choose = |app: &mut App, ids: &[&str]| {
            app.world_mut()
                .resource_mut::<Selections>()
                .0
                .insert("asset".into(), of(ids));
            app.update();
        };
        choose(&mut app, &["part"]);
        choose(&mut app, &[]);
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        let material = parts.material.clone();
        assert!(!parts.selecting);
        assert!(
            !app.world()
                .get::<Camera>(parts.mask_camera)
                .unwrap()
                .is_active
        );
        assert_eq!(
            app.world().get::<Visibility>(parts.overlay),
            Some(&Visibility::Hidden),
        );
        assert!(app
            .world()
            .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
            .is_none());
        choose(&mut app, &["part"]);
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
                .map(|material| &material.0),
            Some(&material),
        );
        assert!(
            app.world()
                .get::<Camera>(parts.mask_camera)
                .unwrap()
                .is_active
        );
    }

    /// Adds a second outlinable element, `other`, to the instance of
    /// [`selectable_outline`], and returns its mesh and `part`'s.
    fn with_another_part(app: &mut App) -> (Entity, Entity) {
        let other = app.world_mut().spawn(Mesh3d::default()).id();
        let mut instances = app.world_mut().query::<&mut EntityInstance>();
        let mut instance = instances.single_mut(app.world_mut()).unwrap();
        let part = instance.bindings.elements["part"].node;
        instance.bindings.elements.insert(
            "other".into(),
            ElementTargets {
                node: other,
                mesh: Some(other),
                morph: None,
            },
        );
        (part, other)
    }

    /// What the view is drawing: whether its mask camera is active, whether
    /// its quad is visible, and the material on the quad.
    fn drawn(app: &App, view: Entity) -> (bool, bool, Option<Handle<OutlineMaterial>>) {
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        (
            app.world()
                .get::<Camera>(parts.mask_camera)
                .unwrap()
                .is_active,
            app.world().get::<Visibility>(parts.overlay) == Some(&Visibility::Inherited),
            app.world()
                .get::<MeshMaterial3d<OutlineMaterial>>(parts.overlay)
                .map(|material| material.0.clone()),
        )
    }

    fn outline_of(app: &App, handle: &Handle<OutlineMaterial>) -> OutlineUniform {
        app.world()
            .resource::<Assets<OutlineMaterial>>()
            .get(handle)
            .unwrap()
            .outline
            .clone()
    }

    /// Preparing draws the mask from every outlinable mesh and the quad with
    /// a material that paints nothing, for a bounded number of frames, and
    /// then leaves the view exactly as idle as it was: mask camera off, quad
    /// hidden with no material to queue, and every mesh on its own layers.
    #[test]
    fn preparing_draws_the_outline_invisibly_then_returns_to_idle() {
        let (mut app, view) = selectable_outline();
        let (part, other) = with_another_part(&mut app);
        app.update();
        assert_eq!(drawn(&app, view), (false, false, None));

        app.world_mut().entity_mut(view).insert(PrepareOutline);
        for frame in 0..PREPARE_FRAMES {
            app.update();
            let parts = app.world().get::<OutlineParts>(view).unwrap();
            let (quiet, material) = (parts.quiet.clone(), parts.material.clone());
            let mask = app.world().get::<ViewLayers>(view).unwrap().mask;
            assert!(!mask_is_selecting(&app, view), "frame {frame}");
            assert_eq!(
                drawn(&app, view),
                (true, true, Some(quiet.clone())),
                "frame {frame}"
            );
            for mesh in [part, other] {
                assert_eq!(
                    app.world().get::<RenderLayers>(mesh),
                    Some(&RenderLayers::default().with(mask)),
                    "frame {frame}: every mesh is in the mask",
                );
            }
            let painted = outline_of(&app, &quiet);
            assert_eq!(painted.colour.w, 0.0, "the composite paints no line");
            assert_eq!(painted.fill, 0.0, "the composite paints no fill");
            assert!(
                outline_of(&app, &material).colour.w > 0.0,
                "the shown material keeps its colour"
            );
            assert!(
                app.world().get::<PrepareOutline>(view).is_some(),
                "frame {frame}: present while preparing, so a host keeps drawing",
            );
        }

        app.update();
        assert_eq!(drawn(&app, view), (false, false, None));
        assert!(app.world().get::<PrepareOutline>(view).is_none());
        for mesh in [part, other] {
            assert!(app.world().get::<RenderLayers>(mesh).is_none());
            assert!(app.world().get::<Outlined>(mesh).is_none());
        }
    }

    fn mask_is_selecting(app: &App, view: Entity) -> bool {
        app.world().get::<OutlineParts>(view).unwrap().selecting
    }

    /// A selection made while a view prepares is outlined exactly as it
    /// would be otherwise: its own material and colour, and only its own
    /// meshes in the mask. When it is cleared before preparing ends, the
    /// remaining frames are quiet again, and then the view is idle.
    #[test]
    fn a_selection_while_preparing_keeps_its_own_look() {
        let (mut app, view) = selectable_outline();
        let (part, other) = with_another_part(&mut app);
        app.update();
        app.world_mut().entity_mut(view).insert(PrepareOutline);
        app.update();
        let mask = app.world().get::<ViewLayers>(view).unwrap().mask;
        let parts = app.world().get::<OutlineParts>(view).unwrap();
        let (quiet, material) = (parts.quiet.clone(), parts.material.clone());

        app.world_mut()
            .resource_mut::<Selections>()
            .0
            .insert("asset".into(), vec![Selection::of("part")]);
        app.update();
        assert!(mask_is_selecting(&app, view));
        assert_eq!(drawn(&app, view), (true, true, Some(material.clone())));
        let shown = outline_of(&app, &material);
        assert_eq!(shown, uniform(&OutlineView::default(), None, 1.0));
        assert_eq!(
            app.world().get::<RenderLayers>(part),
            Some(&RenderLayers::default().with(mask)),
        );
        assert!(
            app.world().get::<RenderLayers>(other).is_none(),
            "an unselected mesh leaves the mask while a selection is shown",
        );
        assert!(app.world().get::<Outlined>(other).is_none());

        app.world_mut().resource_mut::<Selections>().0.clear();
        app.update();
        assert_eq!(
            drawn(&app, view),
            (true, true, Some(quiet)),
            "the last frame of preparing is quiet again",
        );
        assert!(app.world().get::<Outlined>(other).is_some());

        app.update();
        assert_eq!(drawn(&app, view), (false, false, None));
        for mesh in [part, other] {
            assert!(app.world().get::<RenderLayers>(mesh).is_none());
        }
    }

    /// A view prepares from what it draws, and only its own mask takes it:
    /// a mesh on a layer the preparing view does not draw is left alone, and
    /// another view's mask is not touched.
    #[test]
    fn preparing_fills_only_the_preparing_views_mask() {
        let (mut world, layered, bare, [on_default, _]) = world();
        world.entity_mut(on_default).insert(PrepareOutline);
        world.run_system_once(mark_selection).unwrap();
        assert_eq!(
            world.get::<RenderLayers>(bare),
            Some(&RenderLayers::default().with(ON_DEFAULT.mask)),
        );
        assert_eq!(
            world.get::<RenderLayers>(layered),
            Some(&RenderLayers::layer(2)),
        );
        assert!(world.get::<Outlined>(layered).is_none());
        for _ in 1..PREPARE_FRAMES {
            world.run_system_once(mark_selection).unwrap();
        }
        assert!(world.get::<Outlined>(bare).is_some(), "still preparing");
        world.run_system_once(mark_selection).unwrap();
        assert!(world.get::<RenderLayers>(bare).is_none());
        assert!(world.get::<Outlined>(bare).is_none());
    }

    /// The mask is a target WebGL2 can draw into: one whose main textures
    /// need no second view format.
    #[test]
    fn the_mask_is_a_target_webgl2_can_draw() {
        let mut app = outline_app();
        let view = app
            .world_mut()
            .spawn((Camera::default(), OutlineView::default()))
            .id();
        app.update();
        let mask = app
            .world()
            .get::<OutlineParts>(view)
            .expect("outlined")
            .mask
            .clone();
        let image = app
            .world()
            .resource::<Assets<Image>>()
            .get(&mask)
            .expect("the mask");
        assert!(
            image.texture_descriptor.format.is_srgb(),
            "{:?} gives the mask camera main textures with an sRGB view format",
            image.texture_descriptor.format
        );
    }

    /// Taking an outline away leaves the view the layers it has, the host's
    /// included, and the parts go.
    #[test]
    fn removing_an_outline_keeps_the_views_layers() {
        let mut app = outline_app();
        let view = app
            .world_mut()
            .spawn((
                Camera::default(),
                OutlineView::default(),
                RenderLayers::layer(0),
            ))
            .id();
        app.update();
        app.update();
        let overlay = app
            .world()
            .get::<OutlineParts>(view)
            .expect("outlined")
            .overlay;
        let given = app
            .world()
            .get::<RenderLayers>(view)
            .cloned()
            .unwrap()
            .with(5);
        app.world_mut().entity_mut(view).insert(given.clone());
        app.world_mut().entity_mut(view).remove::<OutlineView>();
        app.update();
        assert_eq!(app.world().get::<RenderLayers>(view), Some(&given));
        assert!(app.world().get::<OutlineParts>(view).is_none());
        assert!(app.world().get_entity(overlay).is_err(), "the quad went");
    }

    /// The quad's corners, carried through `clip_from_view`, land just past
    /// the view's edges on every side: for a perspective, for an orthographic
    /// projection, and for a view framed off-centre by a sub-view.
    #[test]
    fn the_quad_covers_the_view_under_any_projection() {
        let mut perspective = PerspectiveProjection::default();
        perspective.update(1280.0, 800.0);
        let mut orthographic = OrthographicProjection::default_3d();
        orthographic.update(1280.0, 800.0);
        let beside_a_panel = SubCameraView {
            full_size: UVec2::new(900, 800),
            offset: Vec2::new(0.0, 0.0),
            size: UVec2::new(1280, 800),
        };
        for (name, clip_from_view) in [
            ("perspective", perspective.get_clip_from_view()),
            ("orthographic", orthographic.get_clip_from_view()),
            (
                "perspective, off-centre",
                perspective.get_clip_from_view_for_sub(&beside_a_panel),
            ),
            (
                "orthographic, off-centre",
                orthographic.get_clip_from_view_for_sub(&beside_a_panel),
            ),
        ] {
            let quad = overlay_over(clip_from_view);
            for (x, y) in [(-0.5, -0.5), (0.5, -0.5), (-0.5, 0.5), (0.5, 0.5)] {
                let corner =
                    clip_from_view.project_point3(quad.transform_point(Vec3::new(x, y, 0.0)));
                let wanted = Vec2::new(x, y) * 2.0 * 1.02;
                assert!(
                    corner.truncate().abs_diff_eq(wanted, 1e-3),
                    "{name}: corner {x},{y} lands at {corner:?}"
                );
            }
        }
    }

    /// The layers of the two views in [`world`]: one drawing the default
    /// layer, one drawing layer 2.
    const ON_DEFAULT: ViewLayers = ViewLayers { aids: 31, mask: 32 };
    const ON_TWO: ViewLayers = ViewLayers { aids: 33, mask: 34 };

    fn parts() -> OutlineParts {
        OutlineParts {
            mask_camera: Entity::PLACEHOLDER,
            overlay: Entity::PLACEHOLDER,
            mask: Handle::default(),
            material: Handle::default(),
            quiet: Handle::default(),
            selecting: false,
            highlight: None,
            preparing: 0,
        }
    }

    /// A world with one indexed instance of two elements, each with a mesh:
    /// one on layer 2, one on no layer at all. And two outlined views, one
    /// drawing the default layer and one drawing layer 2, as two consumers
    /// sharing an app would, their content standing in the same place.
    fn world() -> (World, Entity, Entity, [Entity; 2]) {
        let mut world = World::new();
        world.init_resource::<Selections>();
        let layered = world.spawn(RenderLayers::layer(2)).id();
        let bare = world.spawn_empty().id();
        let camera = world.spawn_empty().id();
        let views = [
            world
                .spawn((
                    ON_DEFAULT,
                    RenderLayers::layer(0).with(ON_DEFAULT.aids),
                    parts(),
                ))
                .id(),
            world
                .spawn((ON_TWO, RenderLayers::layer(2).with(ON_TWO.aids), parts()))
                .id(),
        ];

        let mut bindings = SceneBindings::default();
        for (id, mesh) in [("layered", layered), ("bare", bare)] {
            bindings.elements.insert(
                id.to_string(),
                ElementTargets {
                    node: mesh,
                    mesh: Some(mesh),
                    morph: None,
                },
            );
        }
        bindings.indexed = true;
        world.spawn(EntityInstance {
            id: "robot".to_string(),
            asset_path: String::new(),
            meta: AssetMeta::default(),
            bindings,
            camera,
            draw_order: 0,
            ready: true,
        });
        (world, layered, bare, views)
    }

    fn select(world: &mut World, chosen: Vec<Selection>) {
        world
            .resource_mut::<Selections>()
            .0
            .insert("robot".to_string(), chosen);
        world.run_system_once(mark_selection).unwrap();
    }

    fn of(ids: &[&str]) -> Vec<Selection> {
        ids.iter().map(|id| Selection::of(*id)).collect()
    }

    /// A selected mesh joins the mask of the view that draws it and no
    /// other, and leaving puts back exactly what was there — including
    /// nothing. A mesh left on the wrong layers either vanishes from views it
    /// belonged to, stays outlined after it is deselected, or is outlined in
    /// a view that does not show it, and none of those shows as an error.
    #[test]
    fn a_selected_mesh_joins_only_the_masks_of_the_views_that_draw_it() {
        let (mut world, layered, bare, _) = world();

        select(&mut world, of(&["layered", "bare"]));
        assert_eq!(
            world.get::<RenderLayers>(layered),
            Some(&RenderLayers::layer(2).with(ON_TWO.mask)),
        );
        assert_eq!(
            world.get::<RenderLayers>(bare),
            Some(&RenderLayers::default().with(ON_DEFAULT.mask)),
            "a mesh on no layer is on the default one, and keeps it",
        );

        select(&mut world, of(&["bare"]));
        assert_eq!(
            world.get::<RenderLayers>(layered),
            Some(&RenderLayers::layer(2)),
            "deselected, it is back on its own layer alone",
        );
        assert!(world.get::<Outlined>(layered).is_none());
        assert!(world.get::<Outlined>(bare).is_some(), "still selected");

        select(&mut world, of(&[]));
        assert!(
            world.get::<RenderLayers>(bare).is_none(),
            "a mesh that had no layers has none again",
        );
    }

    /// A host moving a selected mesh to another layer is obeyed: the mesh
    /// follows into the view that draws its new layer, leaves the old one's
    /// mask, and keeps the new layer once deselected.
    #[test]
    fn a_host_may_move_a_selected_mesh_to_another_layer() {
        let (mut world, layered, ..) = world();
        select(&mut world, of(&["layered"]));
        let moved = RenderLayers::layer(0).with(ON_TWO.mask);
        world.entity_mut(layered).insert(moved);
        select(&mut world, of(&["layered"]));
        assert_eq!(
            world.get::<RenderLayers>(layered),
            Some(&RenderLayers::layer(0).with(ON_DEFAULT.mask)),
        );
        select(&mut world, of(&[]));
        assert_eq!(
            world.get::<RenderLayers>(layered),
            Some(&RenderLayers::layer(0))
        );
    }

    /// A selected mesh no outlined view draws is left exactly as it was: no
    /// mask to join, so nothing to restore later.
    #[test]
    fn a_selected_mesh_no_view_draws_is_left_alone() {
        let (mut world, ..) = world();
        let unseen = world.spawn(RenderLayers::layer(7)).id();
        let mut instances = world.query::<&mut EntityInstance>();
        instances
            .single_mut(&mut world)
            .unwrap()
            .bindings
            .elements
            .insert(
                "unseen".to_string(),
                ElementTargets {
                    node: unseen,
                    mesh: Some(unseen),
                    morph: None,
                },
            );
        select(&mut world, of(&["unseen"]));
        assert_eq!(
            world.get::<RenderLayers>(unseen),
            Some(&RenderLayers::layer(7))
        );
        assert!(world.get::<Outlined>(unseen).is_none());
    }

    /// Each view outlines what it shows, with the highlight of what it shows:
    /// a highlight brought by an element one view draws does not recolour
    /// another view's outline.
    #[test]
    fn each_view_takes_the_highlight_of_its_own_selection() {
        let (mut world, _, _, [on_default, on_two]) = world();
        let red = Highlight {
            colour: Some(Color::srgb(1.0, 0.0, 0.0)),
            ..default()
        };
        select(
            &mut world,
            vec![
                Selection {
                    element: "layered".into(),
                    highlight: Some(red),
                },
                Selection::of("bare"),
            ],
        );
        let shown = |world: &World, view| {
            let parts = world.get::<OutlineParts>(view).unwrap();
            (parts.selecting, parts.highlight)
        };
        assert_eq!(shown(&world, on_two), (true, Some(red)));
        assert_eq!(shown(&world, on_default), (true, None));

        select(&mut world, of(&["layered"]));
        assert_eq!(
            shown(&world, on_default),
            (false, None),
            "a view with none of the selection has nothing to outline",
        );
    }

    /// A highlight that sets only a colour keeps the view's width and fill:
    /// what a selection leaves unset is the view's, not a default of its own.
    #[test]
    fn a_highlight_overrides_only_what_it_sets() {
        let view = OutlineView {
            colour: Color::WHITE,
            width: 3.0,
            fill: 0.2,
            samples: OutlineSamples::Full,
        };
        let red = Color::srgb(1.0, 0.0, 0.0);
        let shown = uniform(
            &view,
            Some(Highlight {
                colour: Some(red),
                ..default()
            }),
            2.0,
        );
        assert_eq!(shown.colour, LinearRgba::from(red).to_vec4());
        assert_eq!(
            shown.width, 6.0,
            "the view's width, scaled to physical pixels"
        );
        assert_eq!(shown.fill, 0.2);

        let own = uniform(&view, None, 1.0);
        assert_eq!(own.colour, LinearRgba::WHITE.to_vec4());
        assert_eq!(own.width, 3.0);
    }

    /// Reselecting what is already selected changes nothing, so a selection
    /// that holds still costs no work and never flickers.
    #[test]
    fn a_held_selection_is_left_alone() {
        let (mut world, layered, _, _) = world();
        select(&mut world, of(&["layered"]));
        let before = world.get::<RenderLayers>(layered).cloned();
        let tick = world.change_tick();
        select(&mut world, of(&["layered"]));
        assert_eq!(world.get::<RenderLayers>(layered).cloned(), before);
        assert!(world.get::<Outlined>(layered).is_some());
        assert!(
            !world
                .entity(layered)
                .get_ref::<RenderLayers>()
                .unwrap()
                .last_changed()
                .is_newer_than(tick, world.change_tick()),
            "the mesh's layers were not written again",
        );
    }
}
