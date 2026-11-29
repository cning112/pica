// Pica image shader.
//
// The input texture is Rgba8UnormSrgb, so sampling returns linear-light values.
// Adjustments run in linear light; the sRGB render target re-encodes on write.

struct Uniforms {
    // Physical viewport: width, height, unused, unused.
    screen: vec4<f32>,
    // Image rectangle in physical pixels: x, y, width, height.
    rect: vec4<f32>,
    // Normalized crop in source space: x, y, width, height.
    crop: vec4<f32>,
    // cos/sin of the inverse display rotation. Identical for all 90° steps.
    rot: vec4<f32>,
    // exposure_ev, contrast, encode_srgb (0/1), unused.
    params: vec4<f32>,
};

// One texture of an image that may be split between several.
struct Tile {
    // Image coordinates this tile draws: min x, min y, max x, max y.
    owned: vec4<f32>,
    // Image coordinates of the texture's origin, and the scale to its own.
    place: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var image_tex: texture_2d<f32>;
@group(0) @binding(2) var image_sampler: sampler;
@group(0) @binding(3) var<uniform> tile: Tile;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );

    let q = corners[index];
    let pixel = u.rect.xy + q * u.rect.zw;
    let ndc = vec2<f32>(
        pixel.x / u.screen.x * 2.0 - 1.0,
        1.0 - pixel.y / u.screen.y * 2.0,
    );

    var out: VsOut;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = q;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    // Rotate the sample position by the inverse of the display rotation, then
    // map the unit square into the crop rectangle.
    var p = in.uv - vec2<f32>(0.5);
    let c = u.rot.x;
    let s = u.rot.y;
    p = vec2<f32>(p.x * c - p.y * s, p.x * s + p.y * c);
    var uv = p + vec2<f32>(0.5);
    uv = u.crop.xy + uv * u.crop.zw;
    uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));

    if (any(uv < tile.owned.xy) || any(uv >= tile.owned.zw)) {
        discard;
    }
    // There are no mip levels; sampling level 0 needs no derivatives.
    let texel = textureSampleLevel(
        image_tex,
        image_sampler,
        (uv - tile.place.xy) * tile.place.zw,
        0.0,
    );

    // Linear-light exposure, then a contrast curve pivoted on 18% grey.
    var rgb = max(texel.rgb, vec3<f32>(0.0));
    rgb = rgb * exp2(u.params.x);
    rgb = (rgb - vec3<f32>(0.18)) * u.params.y + vec3<f32>(0.18);
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));

    // Transparent areas show a checkerboard fixed to the screen; adjustments
    // apply to the picture only.
    rgb = mix(checkerboard(in.position.xy), rgb, texel.a);

    // When the swapchain format is linear (Bgra8Unorm/Rgba8Unorm), encode the
    // sRGB transfer function here. When it is already *Srgb, hardware does it.
    if (u.params.z > 0.5) {
        rgb = linear_to_srgb(rgb);
    }

    return vec4<f32>(rgb, 1.0);
}

/// Two greys in 12-pixel squares, as linear light.
fn checkerboard(position: vec2<f32>) -> vec3<f32> {
    let cell = vec2<i32>(floor(position / 12.0));
    let light = ((cell.x + cell.y) & 1) == 0;
    return vec3<f32>(select(0.12, 0.22, light));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let low = c * 12.92;
    let high = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(high, low, c <= vec3<f32>(0.0031308));
}
