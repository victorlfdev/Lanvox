// RGB to limited-range BT.601 NV12, the conversion OpenH264 uses on the CPU path. One
// full-screen triangle per plane; the chroma target is half size, so the linear sampler
// reads the middle of each 2x2 block, which averages it.
struct Corner {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var linear: sampler;

@vertex
fn corner(@builtin(vertex_index) index: u32) -> Corner {
    let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    return Corner(vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}

@fragment
fn luma(in: Corner) -> @location(0) f32 {
    let rgb = textureSample(picture, linear, in.uv).rgb;
    return dot(rgb, vec3<f32>(0.299, 0.587, 0.114)) * (219.0 / 255.0) + 16.0 / 255.0;
}

@fragment
fn chroma(in: Corner) -> @location(0) vec2<f32> {
    let rgb = textureSample(picture, linear, in.uv).rgb;
    let blue = dot(rgb, vec3<f32>(-0.168736, -0.331264, 0.5));
    let red = dot(rgb, vec3<f32>(0.5, -0.418688, -0.081312));
    return vec2<f32>(blue, red) * (224.0 / 255.0) + 128.0 / 255.0;
}

// The picture as it is, scaled: for the local preview and the software encoder.
@fragment
fn copy(in: Corner) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(picture, linear, in.uv).rgb, 1.0);
}
