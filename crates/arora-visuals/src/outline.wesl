// The selection outline, composited over the view.
//
// The mask holds the selection alone, drawn from the view camera's own eye.
// A fragment the selection covers takes only the fill, if there is one — the
// line sits outside it. A fragment within the outline's width of it takes the
// outline colour, weighted by how much of the selection that reach finds, so
// the line's outer edge is soft rather than stepped.

import bevy_pbr::render::{forward_io::VertexOutput, mesh_view_bindings::view};

struct Outline {
    colour: vec4<f32>,
    // In physical pixels.
    width: f32,
    // How strongly the selection itself is filled, from not at all to solid.
    fill: f32,
    rings: u32,
    steps: u32,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> outline: Outline;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var mask: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var mask_sampler: sampler;

const FULL_RINGS: u32 = 3u;
const FULL_STEPS: u32 = 16u;
const TAU: f32 = 6.28318530718;

// How much of the selection a sample finds. The mask draws the selection
// with its own materials, so a translucent part or a ghost leaves only a
// trace of alpha where it stands; any trace counts as fully there, so a
// see-through selection is outlined as a solid one is and its inside is never
// taken for outside. Below a trace is the filtering at the mask's edge, which
// keeps the line's outer edge soft.
const TRACE: f32 = 1.0 / 128.0;

fn coverage(uv: vec2<f32>) -> f32 {
    // An explicit level, because a sample inside a loop has no derivatives to
    // choose one from.
    return clamp(textureSampleLevel(mask, mask_sampler, uv, 0.0).a / TRACE, 0.0, 1.0);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let uv = (in.position.xy - view.viewport.xy) / view.viewport.zw;
    let here = coverage(uv);
    if here > 0.5 {
        // Inside the selection: the fill, if there is one, and never the line.
        if outline.fill <= 0.0 {
            discard;
        }
        return vec4(outline.colour.rgb, outline.colour.a * outline.fill * here);
    }
    let texel = 1.0 / vec2<f32>(textureDimensions(mask));
    var reach = 0.0;
    // The two standard kernels have fixed work. In particular, reduced
    // sampling needs no per-fragment trigonometry or dynamic loop limits.
    if outline.rings == 1u && outline.steps == 8u {
        let radius = outline.width * texel;
        reach = max(reach, coverage(uv + vec2(1.0, 0.0) * radius));
        reach = max(reach, coverage(uv + vec2(0.70710678, 0.70710678) * radius));
        reach = max(reach, coverage(uv + vec2(0.0, 1.0) * radius));
        reach = max(reach, coverage(uv + vec2(-0.70710678, 0.70710678) * radius));
        reach = max(reach, coverage(uv + vec2(-1.0, 0.0) * radius));
        reach = max(reach, coverage(uv + vec2(-0.70710678, -0.70710678) * radius));
        reach = max(reach, coverage(uv + vec2(0.0, -1.0) * radius));
        reach = max(reach, coverage(uv + vec2(0.70710678, -0.70710678) * radius));
    } else if outline.rings == FULL_RINGS && outline.steps == FULL_STEPS {
        for (var ring = 1u; ring <= FULL_RINGS; ring++) {
            let radius = outline.width * f32(ring) / f32(FULL_RINGS);
            for (var step = 0u; step < FULL_STEPS; step++) {
                let angle = TAU * f32(step) / f32(FULL_STEPS);
                let offset = vec2(cos(angle), sin(angle)) * radius * texel;
                reach = max(reach, coverage(uv + offset));
            }
        }
    } else {
        for (var ring = 1u; ring <= outline.rings; ring++) {
            let radius = outline.width * f32(ring) / f32(outline.rings);
            for (var step = 0u; step < outline.steps; step++) {
                let angle = TAU * f32(step) / f32(outline.steps);
                let offset = vec2(cos(angle), sin(angle)) * radius * texel;
                reach = max(reach, coverage(uv + offset));
            }
        }
    }
    if reach <= 0.0 {
        discard;
    }
    return vec4(outline.colour.rgb, outline.colour.a * reach);
}
