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
// main() + gl_FragColor + 数组 + 循环（GLSL ES 1.00 风格）
float bands[4];
void main() {
    vec2 uv = gl_FragCoord.xy / iResolution.xy;
    bands[0] = 0.1; bands[1] = 0.4; bands[2] = 0.7; bands[3] = 1.0;
    vec3 c = vec3(0.0);
    for (int i = 0; i < 4; i++) {
        float w = smoothstep(0.0, 1.0, 1.0 - abs(uv.x - bands[i]) * 4.0);
        c += w * vec3(1.0 - bands[i], bands[i], 0.5);
    }
    c *= 0.5 + 0.5 * sin(iTime + uv.y * 20.0);
    gl_FragColor = vec4(c, 1.0);
}
