// Visuel abstrait : tunnel kaléidoscopique, fluide déformé, onde du spectre, étincelles.
const TAU = 6.2831853;

fn hash(p: vec2f) -> f32 {
    var q = fract(p * vec2f(123.34, 456.21));
    q += dot(q, q + 45.32);
    return fract(q.x * q.y);
}

fn noise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2f(1.0, 0.0)), u.x),
               mix(hash(i + vec2f(0.0, 1.0)), hash(i + vec2f(1.0, 1.0)), u.x), u.y);
}

fn fbm(p0: vec2f) -> f32 {
    var p = p0;
    var a = 0.5;
    var s = 0.0;
    for (var i = 0; i < 5; i++) {
        s += a * noise(p);
        p = mat2x2f(1.6, 1.2, -1.2, 1.6) * p;
        a *= 0.5;
    }
    return s;
}

fn band(x: f32) -> f32 {
    let f = clamp(x, 0.0, 1.0) * 31.0;
    let i = u32(f);
    let j = min(i + 1u, 31u);
    return mix(g.spectrum[i / 4u][i % 4u], g.spectrum[j / 4u][j % 4u], fract(f));
}

fn palette(t: f32) -> vec3f {
    return 0.5 + 0.5 * cos(TAU * (t + vec3f(0.0, 0.33, 0.62)));
}

@fragment
fn scene(v: Varying) -> @location(0) vec4f {
    let aspect = g.scene_px.x / g.scene_px.y;
    var p = (v.uv - 0.5) * vec2f(aspect, 1.0) * 2.0;
    let phase = fract(g.beat);
    // Respiration sur le temps, coup de zoom sur le kick.
    p *= 1.0 - 0.10 * g.kick - 0.04 * cos(phase * TAU);

    let r = length(p);
    let bar = g.beat * TAU / 32.0;
    // Kaléidoscope : 6 secteurs en miroir, qui tournent sur 32 temps.
    let sector = TAU / 6.0;
    var a = atan2(p.y, p.x) + bar + r * 0.35 * g.mid;
    a = abs(fract(a / sector + 0.5) - 0.5) * sector;
    let k = vec2f(cos(a), sin(a)) * r;

    // Fluide : un bruit déforme un autre bruit.
    let t = g.time * 0.18;
    let q = vec2f(fbm(k * 2.2 + vec2f(t, -t)), fbm(k * 2.2 + vec2f(5.2 - t, 1.3)));
    let f = fbm(k * 2.6 + q * (1.8 + 2.2 * g.bass) + vec2f(-t, t * 0.7));

    var c = palette(f * 0.9 + g.time * 0.02 + q.x * 0.4) * pow(f, 1.6) * (0.55 + 0.9 * g.level);

    // Anneaux qui partent du centre à chaque temps.
    let ring = abs(fract(r * 1.1 - phase) - 0.5) * 2.0;
    c += palette(r * 0.3 + 0.55) * pow(ring, 14.0) * (0.15 + 0.85 * g.bass) * exp(-r * 0.7);

    // Couronne du spectre.
    let e = band(a / sector * 2.0);
    let d = abs(r - 0.42 - 0.30 * e);
    c += palette(e * 0.5 + 0.1) * (0.010 + 0.012 * g.kick) / (d + 0.012) * (0.25 + e);

    // Étincelles : une particule par cellule, allumée par les aigus.
    let cell = k * 9.0 + vec2f(0.0, g.time * 0.6);
    let id = floor(cell);
    let h = hash(id);
    let s = length(fract(cell) - vec2f(0.2 + 0.6 * h, 0.2 + 0.6 * hash(id + 7.7)));
    c += vec3f(1.0, 0.95, 0.85) * smoothstep(0.10, 0.0, s) * step(0.72, h) * g.treble * 1.6;

    c += g.kick * 0.10 * palette(g.beat / 16.0);
    c *= smoothstep(2.3, 0.5, r);
    return vec4f(max(c, vec3f(0.0)), 1.0);
}
