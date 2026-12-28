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
// ES 3.00 风格：循环 + fwidth 导数
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec3 acc = vec3(0.0);
    for (int i = 0; i < 16; i++) {
        float fi = float(i);
        vec2 p = uv + vec2(sin(iTime + fi), cos(iTime * 0.7 + fi)) * 0.05;
        acc += vec3(0.5 + 0.5 * sin(p.x * 10.0 + fi), p.y, 0.5 + 0.5 * cos(p.x * 6.0));
    }
    acc /= 16.0;
    float d = fwidth(uv.x);
    fragColor = vec4(acc * (0.9 + 0.1 * sin(d * 1000.0)), 1.0);
}

void main() {
    vec4 wst_color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(wst_color, gl_FragCoord.xy);
    wst_out = wst_color;
}
