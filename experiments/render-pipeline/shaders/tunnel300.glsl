#version 300 es
precision highp float;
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
