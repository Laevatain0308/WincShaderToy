#version 300 es
precision highp float;
// ShaderToy style probe: mainImage + implicit uniforms + a sampler channel.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float w = 0.5 + 0.5 * sin(iTime + uv.x * 10.0);
    vec4 tex = texture(iChannel0, uv);
    fragColor = vec4(uv, w, 1.0) * tex;
}
