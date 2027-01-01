// Scale the completed guest image once. Do not rerun VDP2 per physical pixel.
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var linear: sampler;
struct Corner {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}
@vertex fn vertex(@builtin(vertex_index) i:u32) -> Corner {
    let xy = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Corner(vec4f(xy*2.0-1.0,0.0,1.0),vec2f(xy.x,1.0-xy.y));
}
@fragment fn fragment(c:Corner) -> @location(0) vec4f {
    return textureSample(picture, linear, c.uv);
}
