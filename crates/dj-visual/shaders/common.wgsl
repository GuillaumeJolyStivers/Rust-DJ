// Ajouté en tête des autres shaders. Même disposition que `Globals` dans renderer_wgpu.rs.
struct Globals {
    scene_px: vec2f,   // zone réellement calculée dans la texture de scène
    scene_uv: vec2f,   // la même, en fraction de la texture
    target_px: vec2f,  // image affichée
    time: f32,         // avance plus vite quand la musique est forte
    beat: f32,         // position en temps, modulo 64
    bass: f32,
    mid: f32,
    treble: f32,
    level: f32,
    kick: f32,         // 1 à l'attaque, puis retombe
    ai_mix: f32,       // interpolation entre les deux images stylisées
    ai_amount: f32,    // 0 = shaders seuls
    ai_px: f32,
    layer_a: u32,
    layer_b: u32,
    pad: vec2f,
    spectrum: array<vec4f, 8>,
}
@group(0) @binding(0) var<uniform> g: Globals;

struct Varying {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
}

// Un seul triangle couvrant l'écran : ni tampon de sommets, ni couture diagonale.
@vertex
fn vs(@builtin(vertex_index) i: u32) -> Varying {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Varying(vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0), uv);
}
