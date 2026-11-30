//! Optional passes a `.glb` goes through when an asset is imported, before
//! any renderer loads it.
//!
//! A mesh pass rewrites the file's mesh data in place and reports what it
//! did, leaving the JSON chunk byte-for-byte, so it never changes the
//! document's structure, names or extensions. A repair rewrites the JSON
//! chunk, and only for the defects it was asked to fix.
//!
//! - [`optimize_morph_triangles`] chooses, for each part modelled as one
//!   large polygon, the triangles that stay unfolded across its morph
//!   targets ([`morph_triangles`] explains why exported triangles fold).
//! - [`diagnose`] reports defects that make renderers disagree about a
//!   file, and [`repair`] fixes the ones chosen in its [`RepairOptions`]:
//!   node transforms written with `null` components ([`node_transforms`]),
//!   and vertex colours that are zero everywhere ([`vertex_colours`]).
//!   Loaders call them too, since stored models carry these defects, so a
//!   host can offer the fix for a model that draws wrongly.
//!
//! ```no_run
//! use arora_import::Mode;
//! let bytes = std::fs::read("asset.glb")?;
//! let optimized = arora_import::optimize_morph_triangles(&bytes, Mode::Safe)?;
//! if let Some(rewritten) = optimized.bytes {
//!     std::fs::write("asset.glb", rewritten)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod glb;
mod gltf;
pub mod morph_triangles;
pub mod node_transforms;
pub mod vertex_colours;

use glb::{Glb, CHUNK_BIN};
use thiserror::Error;

pub use glb::GlbError;
pub use morph_triangles::{Mode, Report};
pub use node_transforms::BrokenNode;
pub use vertex_colours::ZeroColours;

/// Why a file could not go through a pass at all. Problems confined to one
/// mesh are reported in that pass's report instead, and the mesh is left
/// as it was.
#[derive(Debug, Error)]
pub enum ImportError {
    #[error(transparent)]
    Glb(#[from] GlbError),
    #[error("JSON chunk: {0}")]
    Json(#[from] serde_json::Error),
}

/// The result of a pass: the rewritten file when the pass changed
/// anything, and what it did.
#[derive(Debug, Clone)]
pub struct Optimized {
    pub bytes: Option<Vec<u8>>,
    pub report: Report,
}

/// Replaces the triangles of every part modelled as one large polygon with
/// the triangulation of the same outline that folds least across the
/// mesh's morph targets. Vertices, the JSON chunk and every other mesh are
/// unchanged; see [`morph_triangles`] for which parts qualify.
pub fn optimize_morph_triangles(glb: &[u8], mode: Mode) -> Result<Optimized, ImportError> {
    let mut container = Glb::parse(glb)?;
    let json: serde_json::Value = serde_json::from_slice(&container.json)?;
    let Some(bin) = container.tail.iter_mut().find(|c| c.kind == CHUNK_BIN) else {
        return Ok(Optimized {
            bytes: None,
            report: Report::default(),
        });
    };
    let report = morph_triangles::optimize(&json, &mut bin.data, mode);
    let bytes = report.changed().then(|| container.to_bytes());
    Ok(Optimized { bytes, report })
}

/// What [`diagnose`] found in a file: each defect a repair option fixes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnosis {
    /// Nodes whose transform is not valid glTF; fixed by
    /// [`RepairOptions::node_transforms`].
    pub node_transforms: Vec<BrokenNode>,
    /// Primitives whose `COLOR_0` is zero on every vertex; fixed by
    /// [`RepairOptions::zero_vertex_colours`].
    pub zero_vertex_colours: Vec<ZeroColours>,
}

impl Diagnosis {
    pub fn is_clean(&self) -> bool {
        self.node_transforms.is_empty() && self.zero_vertex_colours.is_empty()
    }
}

/// Which repairs [`repair`] applies. Each is off by default: a file is
/// changed only for a defect someone chose to fix, so a renderer drawing a
/// file differently from another is something a person sees and decides on,
/// never a rewrite that happened unasked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepairOptions {
    /// Rebuild node transforms written with `null` components
    /// ([`node_transforms`]).
    pub node_transforms: bool,
    /// Drop `COLOR_0` attributes that are zero on every vertex
    /// ([`vertex_colours`]).
    pub zero_vertex_colours: bool,
}

/// The result of [`repair`]: the rewritten file when an option fixed
/// anything, and everything the file had, fixed or not.
#[derive(Debug, Clone)]
pub struct Repaired {
    pub bytes: Option<Vec<u8>>,
    pub diagnosis: Diagnosis,
}

/// Finds every defect a repair option fixes, changing nothing.
pub fn diagnose(glb: &[u8]) -> Result<Diagnosis, ImportError> {
    let container = Glb::parse(glb)?;
    let json: serde_json::Value = serde_json::from_slice(&container.json)?;
    Ok(find(&container, &json))
}

/// Applies the chosen repairs. The JSON chunk is rewritten only when a
/// chosen option found something; otherwise `bytes` is `None` and the file
/// is as it was.
pub fn repair(glb: &[u8], options: RepairOptions) -> Result<Repaired, ImportError> {
    let mut container = Glb::parse(glb)?;
    let mut json: serde_json::Value = serde_json::from_slice(&container.json)?;
    let diagnosis = find(&container, &json);
    let mut changed = false;
    if options.node_transforms && !diagnosis.node_transforms.is_empty() {
        node_transforms::rebuild(&mut json, &diagnosis.node_transforms);
        changed = true;
    }
    if options.zero_vertex_colours && !diagnosis.zero_vertex_colours.is_empty() {
        vertex_colours::drop(&mut json, &diagnosis.zero_vertex_colours);
        changed = true;
    }
    if !changed {
        return Ok(Repaired {
            bytes: None,
            diagnosis,
        });
    }
    container.json = rewrite(&container.json, &json, &diagnosis, options)?;
    Ok(Repaired {
        bytes: Some(container.to_bytes()),
        diagnosis,
    })
}

/// A JSON object whose values are kept as the text they were written as.
type RawObject = std::collections::BTreeMap<String, Box<serde_json::value::RawValue>>;

/// JSON text, kept as written.
fn raw(text: String) -> Result<Box<serde_json::value::RawValue>, serde_json::Error> {
    serde_json::value::RawValue::from_string(text)
}

/// The original JSON chunk with only the repaired fields replaced, taken from
/// `fixed`. Everything else is carried over as the text it was written as,
/// so a value a repair does not touch is not read into a number and written
/// back: an integer past what a float holds keeps its digits. Key order
/// within a rewritten object and whitespace may change; no value does.
fn rewrite(
    original: &[u8],
    fixed: &serde_json::Value,
    diagnosis: &Diagnosis,
    options: RepairOptions,
) -> Result<Vec<u8>, serde_json::Error> {
    let mut top: RawObject = serde_json::from_slice(original)?;
    if options.node_transforms && !diagnosis.node_transforms.is_empty() {
        if let Some(nodes) = top.get("nodes") {
            let mut nodes: Vec<RawObject> = serde_json::from_str(nodes.get())?;
            for broken in &diagnosis.node_transforms {
                let Some(node) = nodes.get_mut(broken.node) else {
                    continue;
                };
                for (field, is_broken) in [
                    ("rotation", broken.rotation),
                    ("translation", broken.translation),
                    ("scale", broken.scale),
                ] {
                    if !is_broken {
                        continue;
                    }
                    match fixed["nodes"][broken.node].get(field) {
                        Some(value) => {
                            node.insert(field.to_owned(), raw(serde_json::to_string(value)?)?);
                        }
                        None => {
                            node.remove(field);
                        }
                    }
                }
            }
            top.insert("nodes".to_owned(), raw(serde_json::to_string(&nodes)?)?);
        }
    }
    if options.zero_vertex_colours && !diagnosis.zero_vertex_colours.is_empty() {
        if let Some(meshes) = top.get("meshes") {
            let mut meshes: Vec<RawObject> = serde_json::from_str(meshes.get())?;
            // Each mesh's primitives are read and written once, however many
            // of them lose their colours.
            let mut by_mesh: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
            for found in &diagnosis.zero_vertex_colours {
                by_mesh.entry(found.mesh).or_default().push(found.primitive);
            }
            for (index, found) in by_mesh {
                let Some(mesh) = meshes.get_mut(index) else {
                    continue;
                };
                let Some(primitives) = mesh.get("primitives") else {
                    continue;
                };
                let mut primitives: Vec<RawObject> = serde_json::from_str(primitives.get())?;
                for primitive in found {
                    let Some(primitive) = primitives.get_mut(primitive) else {
                        continue;
                    };
                    if let Some(attributes) = primitive.get("attributes") {
                        let mut attributes: RawObject = serde_json::from_str(attributes.get())?;
                        attributes.remove("COLOR_0");
                        primitive.insert(
                            "attributes".to_owned(),
                            raw(serde_json::to_string(&attributes)?)?,
                        );
                    }
                }
                mesh.insert(
                    "primitives".to_owned(),
                    raw(serde_json::to_string(&primitives)?)?,
                );
            }
            top.insert("meshes".to_owned(), raw(serde_json::to_string(&meshes)?)?);
        }
    }
    serde_json::to_vec(&top)
}

fn find(container: &Glb, json: &serde_json::Value) -> Diagnosis {
    let bin = container
        .tail
        .iter()
        .find(|c| c.kind == CHUNK_BIN)
        .map(|c| c.data.as_slice());
    Diagnosis {
        node_transforms: node_transforms::find(json),
        zero_vertex_colours: vertex_colours::find(json, bin),
    }
}
