// A line: one flat colour, drawn over whatever stands in front of it, solid or
// in dashes counted outward from the line's origin.
//
// The mesh is a tube whose v runs from 0 at the origin to 1 at the far end,
// so every half of a line dashes the same way out from the shared origin and
// a line running both ways is symmetric about it. The same v fades the line
// out toward its end, so it trails off rather than stopping on a hard edge;
// one smoothstep per fragment, nothing more drawn.
//
// A line sized in pixels keeps its width on screen all along it: the tube is
// widened at each point by that point's clip-space w, which a point's metres
// per pixel go as, so the near end of a long line is not drawn fat nor the far
// end thin.

import bevy_pbr::render::{
    forward_io::{Vertex, VertexOutput, decompress_vertex},
    mesh_functions,
    view_transformations::position_world_to_clip,
};

struct AxisLine {
    colour: vec4<f32>,
    // How many dash periods fit along the half, and how much of each period
    // is drawn: all of it for a solid line.
    dashes: f32,
    duty: f32,
    // Where along the half the fade begins, as a fraction of its length; 1 or
    // more for no fade.
    fade_from: f32,
    // The width at a point as a share of its clip-space w; zero for a line
    // sized in metres, whose tube is drawn as it is placed.
    width_per_w: f32,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> line: AxisLine;

@vertex
fn vertex(vertex_in: Vertex) -> VertexOutput {
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);
    // The tube is a unit circle around its local Y: the point on the line
    // this vertex rings, and the way out from it.
    let centre = (world_from_local * vec4(0.0, vertex.position.y, 0.0, 1.0)).xyz;
    let out_from = (world_from_local * vec4(vertex.position.x, 0.0, vertex.position.z, 0.0)).xyz;
    var position = centre + out_from;
    if line.width_per_w > 0.0 {
        // w is affine along the line, so a radius in proportion to it,
        // interpolated between the tube's two rings, is in proportion to it
        // at every point between. That holds only while w is left as it is:
        // past the eye it is negative and the tube turns inside out there,
        // which is clipped; held at zero, the part in front would taper
        // toward the eye instead.
        let w = position_world_to_clip(centre).w;
        position = centre + normalize(out_from) * 0.5 * line.width_per_w * w;
    }
    var out: VertexOutput;
    out.world_position = vec4(position, 1.0);
    out.position = position_world_to_clip(position);
    out.world_normal = normalize(out_from);
    out.uv = vertex.uv;
    return out;
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    if fract(in.uv.y * line.dashes) > line.duty {
        discard;
    }
    // A fade from the very end is none: smoothstep's edges must differ.
    var fade = 1.0;
    if line.fade_from < 1.0 {
        fade = 1.0 - smoothstep(line.fade_from, 1.0, in.uv.y);
    }
    return vec4<f32>(line.colour.rgb, line.colour.a * fade);
}
