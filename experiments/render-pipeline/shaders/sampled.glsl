// 纹理采样：iChannel0（用 texture()，ES 3.00 内置函数）
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    vec2 p = uv * 4.0 + vec2(iTime * 0.1);
    vec4 a = texture(iChannel0, fract(p));
    vec4 b = texture(iChannel0, fract(p.yx * 1.5));
    fragColor = vec4(a.rgb * 0.5 + b.rgb * 0.5, 1.0);
}
