// Linux viewer display encode: the presentation raster (premultiplied,
// linear Display P3 on the SDR/EDR views, BT.2100 PQ/HLG signal on the HDR
// masters) becomes straight display-referred sRGB in 8 bits, the form the
// GPUI compositor samples. Running it on the GPU keeps the CPU side of the
// presentation to one row copy.
struct Params {
    // mode (0 EDR, 1 PQ, 2 HLG, 3 SDR), source peak, target peak, SDR white.
    output: vec4<f32>,
    // x: 1 premultiplies the encoded colour by alpha (a compositor texture).
    flags: vec4<f32>,
};
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> u: Params;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let q = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(q * 2.0 - 1.0, 0.0, 1.0);
}

fn unpq(e: f32) -> f32 {
    let p = pow(max(e, 0.0), 32.0 / 2523.0);
    return 10000.0 * pow(max(p - 3424.0 / 4096.0, 0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * p), 16384.0 / 2610.0);
}
fn unhlg(e: f32) -> f32 {
    if e <= 0.5 {
        return e * e / 3.0;
    }
    return (exp((e - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
}
fn enc(v: f32) -> f32 {
    let c = clamp(v, 0.0, 1.0);
    return select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
}
fn bt2020_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.6604910 * c.r - 0.5876411 * c.g - 0.0728499 * c.b,
        -0.1245505 * c.r + 1.1328999 * c.g - 0.0083494 * c.b,
        -0.0181508 * c.r - 0.1005789 * c.g + 1.1187297 * c.b,
    );
}
fn p3_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.2249401 * c.r - 0.2249404 * c.g,
        -0.0420569 * c.r + 1.0420571 * c.g,
        -0.0196376 * c.r - 0.0786361 * c.g + 1.0982735 * c.b,
    );
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(src, vec2<i32>(pos.xy), 0);
    let a = clamp(c.a, 0.0, 1.0);
    if a <= 0.0 {
        return vec4<f32>(0.0);
    }
    let p = c.rgb / vec3<f32>(a);
    var l: vec3<f32>;
    if u.output.x == 1.0 {
        let nits = vec3<f32>(unpq(p.r), unpq(p.g), unpq(p.b));
        l = bt2020_to_srgb(nits / vec3<f32>(u.output.w));
    } else if u.output.x == 2.0 {
        let s = vec3<f32>(unhlg(p.r), unhlg(p.g), unhlg(p.b));
        let y = dot(s, vec3<f32>(0.2627, 0.6780, 0.0593));
        let gamma = 1.2 + 0.42 * log2(u.output.z / 1000.0) / log2(10.0);
        var d = vec3<f32>(0.0);
        if y > 0.0 {
            d = s * pow(y, gamma - 1.0) * u.output.z;
        }
        l = bt2020_to_srgb(d / vec3<f32>(u.output.w));
    } else {
        l = p3_to_srgb(p);
    }
    let o = vec3<f32>(enc(l.r), enc(l.g), enc(l.b));
    return vec4<f32>(select(o, o * a, u.flags.x == 1.0), a);
}
