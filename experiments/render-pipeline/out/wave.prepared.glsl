#version 450
layout(set = 0, binding = 0) uniform WstGlobals {
    vec4 res;
    vec4 time;
    vec4 mouse;
} wst_g;
#define iResolution (wst_g.res.xyz)
#define iTime (wst_g.time.x)
#define iTimeDelta (wst_g.time.y)
#define iFrame (int(wst_g.time.z))
#define iMouse (wst_g.mouse)
layout(location = 0) out vec4 wst_out;
#define gl_FragColor wst_out
layout(set = 0, binding = 1) uniform texture2D wst_ch0_tex;
layout(set = 0, binding = 2) uniform sampler wst_ch0_sampler;
#define texture2D texture
#define iChannel0 sampler2D(wst_ch0_tex, wst_ch0_sampler)
// 典型 ShaderToy 风格：mainImage + iTime + iResolution（无 #version，GLSL ES 1.00 风格）
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float t = iTime * 0.7;
    float v = sin(uv.x * 8.0 + t) * cos(uv.y * 8.0 - t);
    vec3 col = 0.5 + 0.5 * cos(t + uv.xyx + vec3(0.0, 2.0, 4.0));
    col *= 0.6 + 0.4 * v;
    fragColor = vec4(col, 1.0);
}

void main() {
    vec4 wst_color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(wst_color, gl_FragCoord.xy);
    wst_out = wst_color;
}
