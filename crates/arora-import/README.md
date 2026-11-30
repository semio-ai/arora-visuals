# arora-import

Optional passes a `.glb` goes through when an asset is imported, before any
renderer loads it, shared by every Semio product that loads GLB assets. The
crate has no Bevy dependency: a pass rewrites a file's bytes, so it stays out
of the workspace's Bevy lockstep. A mesh pass rewrites mesh data in place and
reports what it did, preserving the JSON chunk byte-for-byte. A repair
rewrites only the JSON fields of a defect it was asked to fix.

## Passes

### Repairs: `--diagnose`, `--repair-node-transforms`, `--repair-zero-vertex-colours`

Some files are read differently by different renderers: one draws them as
their author saw them, another rejects them or draws them wrongly. A repair
fixes one such defect, and only when it is asked for. Each is an option, off
by default, so a file is never rewritten unasked. A host that loads a model
diagnoses it and can offer the repair when a model draws wrongly; the same
options fix stored files from the command line.

- **Node transforms written with `null` components** (`--repair-node-transforms`).
  Some URDF exports write a joint origin's missing pitch or yaw as `null`,
  and the node rotation built from it as `[null, null, null, null]`. glTF
  requires numbers there: three.js takes the nulls as zeros and draws the
  node unrotated, losing the roll the origin does give, while Bevy's glTF
  loader rejects the whole file. The exporter places each
  joint under a node that carries the joint's origin and records that origin
  in the joint node's `RobotData`, so the repair rebuilds a broken rotation
  from that origin's roll, pitch and yaw (URDF's fixed-axis order) and a
  broken translation from its translation, a missing component taken as 0. A
  field with no joint beneath the node to go by is dropped, leaving the glTF
  default.
- **Vertex colours that are zero everywhere** (`--repair-zero-vertex-colours`).
  glTF multiplies a primitive's `COLOR_0` into its base colour, so a renderer
  following the specification draws a primitive whose vertex colours are all
  zero black. three.js draws it in its material's colour unless the material
  sets `vertexColors`, so models exported from three.js can carry such an
  attribute unnoticed. The repair drops the attribute; a primitive with any
  non-zero vertex colour keeps it, and so does one whose colours cannot be
  read as a renderer reads them (compressed, or outside the binary chunk),
  since its accessor's `min` and `max` can disagree with its data.

`--diagnose` lists every defect a repair fixes, with the flag that fixes it,
and changes nothing.

### `--morph-triangles`

Chooses triangles that stay unfolded across a mesh's morph targets.

A glTF mesh stores one set of triangles that every morph target reuses, and
an exporter picks them from the rest shape alone. A part modelled as one
large polygon — a mouth that rests as a nearly flat line, a pupil that
squashes into an arc to close — then keeps triangles that fold over each
other once a target bends its outline. Folded triangles cover ground outside
the outline, so the shape reads as filled in where it should be open.
Blender does not show this, because it re-triangulates a polygon from its
current outline whenever a shape key changes it; a glTF file has no
polygons to re-triangulate.

For each connected piece of a morphed mesh whose vertices all lie on one
boundary loop (the shape a single exported polygon leaves), the pass
searches every triangulation of that loop and keeps the one with the least
area drawn with reversed winding, summed over the rest shape, each target and each pair of targets at full and at half
weight, and the mesh's default pose when its default weights set any target. Vertices are not
added, moved or reordered and the triangle count is kept, so only index
data changes. A file the pass has already been through is left untouched.

Left alone, and reported:

- pieces that are not a single polygon — vertices inside their outline
  (a grid), a hole (a ring), or several outlines: their triangles were
  authored deliberately or cannot be re-chosen from one outline;
- pieces with no area in any shape;
- primitives without index data, other than triangle lists, compressed
  (Draco, or meshopt on any buffer view the pass reads, whose renderers decode
  another buffer than the one the pass would rewrite), with quantized or non-finite positions, with data outside the GLB binary
  chunk (buffer 0), or whose index bytes anything else also reads — another
  primitive or accessor, an attribute, an image — since a rewrite would
  change that data too;
- outlines with more vertices than the search takes (the report names the
  limit): the search grows with the cube of the vertex count and runs
  synchronously.

A shape with almost no net area — a target collapsed to a line, or one whose
outline crosses itself so its loops cancel — is still checked, measured
against the part's main facing direction, but the report gives it no fold
relative to its own area.

Some shapes still fold after the pass: an outline that crosses itself, or
that bends further than any triangulation of its vertices can follow (a
lip curling into a hook with few vertices along it). The report flags those
shapes (`morph_triangles::STILL_FOLDS`) so the part can be remodelled — more
vertices along the bend, or upper and lower edges whose vertices pair up in
every shape.

The shapes checked are the rest shape, each morph target and each pair of
targets at full and at half weight, and each default pose: the mesh's
default weights, and those of each node that overrides them for its
instance. Those are samples: a triangle can stay
unfolded at 0, ½ and 1 and still fold at a weight in between, and blends of
three or more targets are not checked. A part is rewritten only when the
improvement is large enough to see, and the mode sets what else must hold:

- `safe` (the default): no checked shape may come out visibly worse, and
  the part must be flat. Fixes less. A shape may still gain up to 1% of the
  part's largest area, too little to see.
- `overall`: the checked shapes must improve overall. Fixes more; blends that
  got worse are listed in the report.

A part is flat when its rest shape and each target lie in one plane, to
within 1% of the part's size (`morph_triangles::FLATNESS`). A part that is
not flat has triangles that make its surface, not only cover its outline,
so other triangles change that surface too. That does not show on a part
drawn head-on and unlit, such as a face, whose parts often move slightly in
depth; on a lit 3D part it does. Safe mode therefore leaves such a part as it
was, and overall mode rewrites it and reports it as not flat.

The search grows with the number of shapes as well as the outline, so a part
with very many targets may be skipped as too large to check every blend. A
primitive is checked for this before anything is built for its targets: past
about 316 targets, or ten million target vertices in all, it is skipped
whole.

## Usage

```
arora-import --diagnose *.glb                        # list the defects a repair fixes; exit 1 if any (CI)
arora-import --repair-node-transforms asset.glb      # fix one; original saved as asset.glb.bak
arora-import --morph-triangles asset.glb             # safe mode; rewrite in place, original saved as asset.glb.bak
arora-import --morph-triangles=overall asset.glb     # overall mode
arora-import --morph-triangles asset.glb -o out.glb  # write elsewhere; input untouched
arora-import --morph-triangles --dry-run a.glb b.glb # report what would change; write nothing
arora-import --morph-triangles --check a.glb b.glb   # like --dry-run, exit 1 if a file would change (CI)
```

At least one pass must be named. Exit status: `0` success (including
nothing to do), `1` `--check` found files that would change, `2` error.

The report lists each part the pass changed, skipped, declined (in safe mode,
a rewrite overall mode would make), or that still folds, and whether it is
flat. For each shape
checked it gives the area drawn with reversed winding before and after,
relative to that shape's own area; this exceeds 100% when the wrongly drawn
area is larger than the shape itself, as with a pupil squashed to a thin arc.
Blends of two targets are listed only when the rewrite made them visibly
worse, with a count of those made better and worse. From a face whose mouth
is one 65-sided polygon, in safe and then overall mode (excerpts):

```
$ arora-import --morph-triangles --dry-run face.glb
face.glb: left_pupil (primitive 0, 32 vertices): retriangulated
    wink_shape               folded 380.1% -> 0.0%
    sleeping_shape           folded 2160.2% -> 0.0%
face.glb: mouth (primitive 0, 65 vertices): kept (not flat: other triangles would change its surface; overall mode rewrites it)
    rest                     folded 46.4% -> 46.4%  still folds

$ arora-import --morph-triangles=overall --dry-run face.glb
face.glb: mouth (primitive 0, 65 vertices): retriangulated (not flat, so its surface changed too)
    smile_shape              folded 41.2% -> 1.3%  still folds
    approval_shape           folded 23.3% -> 5.8%  still folds
    blends of two targets: 139 better, 4 worse
```

## Library

`arora_import::diagnose(&bytes)` reports the defects a repair fixes, and
`arora_import::repair(&bytes, RepairOptions { .. })` applies the chosen ones,
returning the rewritten file (when a chosen repair changed anything) with
the diagnosis.

`arora_import::optimize_morph_triangles(&bytes, Mode::Safe)` runs the same pass and
returns the rewritten file (when anything changed) with its
`morph_triangles::Report`.
