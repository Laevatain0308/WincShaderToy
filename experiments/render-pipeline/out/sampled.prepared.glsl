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
// 纹理采样：iChannel0（用 texture()，ES 3.00 内置函数）
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 p = uv * 4.0 + vec2(iTime * 0.1);
    vec4 a = texture(iChannel0, fract(p));
    vec4 b = texture(iChannel0, fract(p.yx * 1.5));
    fragColor = vec4(a.rgb * 0.5 + b.rgb * 0.5, 1.0);
}

void main() {
    vec4 wst_color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(wst_color, gl_FragCoord.xy);
    wst_out = wst_color;
}
