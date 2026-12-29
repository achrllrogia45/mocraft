// One full-screen pass blending a single source layer over the current target.
// All math is integer so results match the CPU blend path byte for byte.
struct LayerParams {
    // round(src_alpha * opacity) for every 8-bit alpha, packed four per vec4.
    sa: array<vec4<u32>, 64>,
    // x: 0 normal, 1 multiply, 2 screen, 3 erase; padding keeps 16-byte stride.
    control: vec4<u32>,
};

@group(0) @binding(0) var dst_tex: texture_2d<f32>;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: LayerParams;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // Oversized triangle covering clip space: (-1,-1), (3,-1), (-1,3).
    let x = select(f32(-1.0), f32(3.0), index == 1u);
    let y = select(f32(-1.0), f32(3.0), index == 2u);
    return vec4<f32>(x, y, 0.0, 1.0);
}

// Exact inverse of Rgba8Unorm's k / 255 normalization.
fn to_bytes(color: vec4<f32>) -> vec4<u32> {
    let scaled = color * 255.0 + vec4<f32>(0.5);
    return vec4<u32>(
        min(u32(floor(scaled.x)), 255u),
        min(u32(floor(scaled.y)), 255u),
        min(u32(floor(scaled.z)), 255u),
        min(u32(floor(scaled.w)), 255u),
    );
}

fn from_bytes(bytes: vec4<u32>) -> vec4<f32> {
    return vec4<f32>(
        f32(bytes.x) / 255.0,
        f32(bytes.y) / 255.0,
        f32(bytes.z) / 255.0,
        f32(bytes.w) / 255.0,
    );
}

fn sa_lookup(alpha: u32) -> u32 {
    let block = params.sa[alpha / 4u];
    let lane = alpha % 4u;
    var value = block.x;
    if (lane == 1u) {
        value = block.y;
    }
    if (lane == 2u) {
        value = block.z;
    }
    if (lane == 3u) {
        value = block.w;
    }
    return value;
}

fn normal_channel(s: u32, sa: u32, d: u32, da: u32, ia: u32, oa: u32) -> u32 {
    let premultiplied = s * sa + (d * da * ia) / 255u;
    return min((premultiplied + oa / 2u) / oa, 255u);
}

fn multiply_channel(s: u32, d: u32) -> u32 {
    return (s * d + 127u) / 255u;
}

fn screen_channel(s: u32, d: u32) -> u32 {
    let inv = (255u - s) * (255u - d);
    return 255u - (inv + 127u) / 255u;
}

fn blended_channel(s: u32, d: u32, sa: u32, da: u32, ia: u32, blended: u32, oa: u32) -> u32 {
    let num = s * sa * (255u - da) + blended * sa * da + d * da * ia;
    let den = 255u * oa;
    return min((num + den / 2u) / den, 255u);
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy));
    let dst_bytes = to_bytes(textureLoad(dst_tex, pixel, 0));
    let src_size = vec2<i32>(textureDimensions(src_tex));
    if (pixel.x >= src_size.x || pixel.y >= src_size.y) {
        return from_bytes(dst_bytes);
    }
    let src_bytes = to_bytes(textureLoad(src_tex, pixel, 0));
    let sa = sa_lookup(src_bytes.a);
    let da = dst_bytes.a;
    let ia = 255u - sa;
    let mode = params.control.x;
    if (mode == 3u) {
        let oa = (da * (255u - sa) + 127u) / 255u;
        if (oa == 0u) {
            return vec4<f32>(0.0);
        }
        return from_bytes(vec4<u32>(dst_bytes.r, dst_bytes.g, dst_bytes.b, oa));
    }
    let oa = sa + (da * ia + 127u) / 255u;
    if (oa == 0u) {
        return vec4<f32>(0.0);
    }
    var out = vec4<u32>(0u, 0u, 0u, oa);
    if (mode == 0u) {
        out.r = normal_channel(src_bytes.r, sa, dst_bytes.r, da, ia, oa);
        out.g = normal_channel(src_bytes.g, sa, dst_bytes.g, da, ia, oa);
        out.b = normal_channel(src_bytes.b, sa, dst_bytes.b, da, ia, oa);
    } else {
        let blended_r = select(
            screen_channel(src_bytes.r, dst_bytes.r),
            multiply_channel(src_bytes.r, dst_bytes.r),
            mode == 1u,
        );
        let blended_g = select(
            screen_channel(src_bytes.g, dst_bytes.g),
            multiply_channel(src_bytes.g, dst_bytes.g),
            mode == 1u,
        );
        let blended_b = select(
            screen_channel(src_bytes.b, dst_bytes.b),
            multiply_channel(src_bytes.b, dst_bytes.b),
            mode == 1u,
        );
        out.r = blended_channel(src_bytes.r, dst_bytes.r, sa, da, ia, blended_r, oa);
        out.g = blended_channel(src_bytes.g, dst_bytes.g, sa, da, ia, blended_g, oa);
        out.b = blended_channel(src_bytes.b, dst_bytes.b, sa, da, ia, blended_b, oa);
    }
    return from_bytes(out);
}
