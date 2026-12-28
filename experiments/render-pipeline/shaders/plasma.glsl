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
