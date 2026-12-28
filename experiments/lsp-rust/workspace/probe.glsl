#version 300 es
precision highp float;

struct Light {
    vec3 position;
    float intensity;
};

uniform vec3 lightColor;
uniform Light mainLight;

float brightness(vec3 color) {
    return dot(color, vec3(0.299, 0.587, 0.114));
}

vec3 shade(Light light, vec3 normal) {
    float d = max(dot(normalize(light.position), normal), 0.0);
    return lightColor * light.intensity * d;
}

out vec4 fragColor;

void main() {
    vec3 n = normalize(vec3(gl_FragCoord.xy, 1.0));
    vec3 color = shade(mainLight, n);
    float b = brightness(color);
    fragColor = vec4(color * b, 1.0);
}
