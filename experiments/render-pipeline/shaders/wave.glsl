// 典型 ShaderToy 风格：mainImage + iTime + iResolution（无 #version，GLSL ES 1.00 风格）
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
    float t = iTime * 0.7;
    float v = sin(uv.x * 8.0 + t) * cos(uv.y * 8.0 - t);
    vec3 col = 0.5 + 0.5 * cos(t + uv.xyx + vec3(0.0, 2.0, 4.0));
    col *= 0.6 + 0.4 * v;
    fragColor = vec4(col, 1.0);
}
