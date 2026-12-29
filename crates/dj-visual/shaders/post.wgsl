// Lecture de la scène : réduction pour l'IA, puis composition et agrandissement final.
@group(1) @binding(0) var linear: sampler;
@group(1) @binding(1) var scene_tex: texture_2d<f32>;
@group(1) @binding(2) var ai_tex: texture_2d_array<f32>;

// La scène n'occupe parfois qu'une partie de sa texture : ne jamais lire au-delà.
fn scene_at(uv: vec2f) -> vec3f {
    let half_texel = 0.5 / g.scene_px;
    return textureSampleLevel(scene_tex, linear, clamp(uv, half_texel, 1.0 - half_texel) * g.scene_uv, 0.0).rgb;
}

fn tonemap(c: vec3f) -> vec3f {
    return clamp((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14), vec3f(0.0), vec3f(1.0));
}

// Scène vers l'entrée de l'IA : moyenne de 16 lectures, sans quoi le modèle verrait du bruit.
@fragment
fn shrink(v: Varying) -> @location(0) vec4f {
    var c = vec3f(0.0);
    for (var y = 0; y < 4; y++) {
        for (var x = 0; x < 4; x++) {
            c += scene_at(v.uv + (vec2f(f32(x), f32(y)) - 1.5) / (4.0 * g.ai_px));
        }
    }
    return vec4f(tonemap(c / 16.0), 1.0);
}

fn ai_at(uv: vec2f) -> vec3f {
    let a = textureSampleLevel(ai_tex, linear, uv, g.layer_a, 0.0).rgb;
    let b = textureSampleLevel(ai_tex, linear, uv, g.layer_b, 0.0).rgb;
    return mix(a, b, g.ai_mix);
}

fn luma(c: vec3f) -> f32 {
    return dot(c, vec3f(0.2126, 0.7152, 0.0722));
}

@fragment
fn compose(v: Varying) -> @location(0) vec4f {
    // Même épaisseur de contours en 4K qu'en 1080p.
    let px = max(1.0, g.scene_px.y / 1080.0) / g.scene_px;
    let centre = tonemap(scene_at(v.uv));
    let around = 0.25 * (tonemap(scene_at(v.uv + vec2f(px.x, 0.0))) + tonemap(scene_at(v.uv - vec2f(px.x, 0.0)))
                       + tonemap(scene_at(v.uv + vec2f(0.0, px.y))) + tonemap(scene_at(v.uv - vec2f(0.0, px.y))));
    // Netteté : utile surtout quand l'image est agrandie.
    var c = clamp(centre + (centre - around) * 0.5, vec3f(0.0), vec3f(1.0));

    if (g.ai_amount > 0.0) {
        let s = ai_at(v.uv);
        // Agrandissement guidé : couleurs de l'IA, contours et pulsation de la scène.
        let detail = luma(c) - luma(around);
        let pulse = 0.65 + 0.55 * luma(c) + 0.25 * g.kick;
        let ai = clamp(s * pulse + detail * 1.2, vec3f(0.0), vec3f(1.0));
        c = mix(c, ai, g.ai_amount);
    }
    // Tramage : supprime les bandes dans les dégradés sombres.
    let n = fract(52.9829189 * fract(dot(v.pos.xy, vec2f(0.06711056, 0.00583715)))) - 0.5;
    return vec4f(c + n / 255.0, 1.0);
}
