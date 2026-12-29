//! Sur un vrai GPU, sans modèle d'IA. Sans carte graphique, le test s'arrête sans échouer.

use dj_visual::renderer_wgpu::{self, Draw, Globals, Renderer};
use dj_visual::{AiPaths, Gpu, HardwareProfiler, Profile, Quality, VisualEngine};
use std::time::{Duration, Instant};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn gpu() -> Option<Gpu> {
    let g = Gpu::open(&Gpu::instance(), None);
    if let Err(e) = &g {
        eprintln!("test ignoré : {e}");
    }
    g.ok()
}

#[test]
fn draws_captures_and_blends() {
    let Some(gpu) = gpu() else { return };
    let mut r = Renderer::new(&gpu, FORMAT);
    let target = renderer_wgpu::offscreen(&gpu, FORMAT, 640, 360);
    let view = target.create_view(&Default::default());
    r.configure_ai(&gpu, 256, 2);
    let base = Globals {
        time: 3.0,
        bass: 0.8,
        level: 0.8,
        layer_b: 1,
        ..Default::default()
    };
    let image = |r: &mut Renderer, globals, capture| {
        r.draw_and_time(
            &gpu,
            Draw {
                target: &view,
                target_size: (640, 360),
                globals,
                capture,
            },
        )
        .expect("rendu");
        renderer_wgpu::read_rgba(&gpu, &target).expect("relecture")
    };

    let scene = image(&mut r, base, Some((7, base)));
    assert!(
        scene.iter().map(|x| *x as u64).sum::<u64>() > 640 * 360 * 255 * 11 / 10,
        "image noire"
    );
    let (len, tag) = r.take_capture(|b, tag| (b.len(), tag)).expect("capture");
    assert_eq!((len, tag), (256 * 256 * 4, 7));

    // Couche stylisée rouge : visible seulement si on la demande.
    r.upload_ai(&gpu, 0, &[255, 0, 0, 255].repeat(256 * 256));
    r.upload_ai(&gpu, 1, &[255, 0, 0, 255].repeat(256 * 256));
    r.upload_ai(&gpu, 0, &[0; 12]); // mauvaise taille : ignorée
    assert_eq!(
        image(&mut r, base, None),
        scene,
        "sans dosage, rien ne change"
    );
    let red = image(
        &mut r,
        Globals {
            ai_amount: 1.0,
            ..base
        },
        None,
    );
    let sum = |c: usize| {
        red.iter()
            .skip(c)
            .step_by(4)
            .map(|x| *x as u64)
            .sum::<u64>()
    };
    assert!(sum(0) > 4 * sum(1), "rouge {} vert {}", sum(0), sum(1));

    // Définition réduite : même image, à l'interpolation près.
    r.set_height(540);
    // L'image demandée pour l'IA est celle d'un autre instant : l'écran ne doit pas changer.
    let future = Globals {
        time: 90.0,
        kick: 1.0,
        ..base
    };
    let low = image(&mut r, base, Some((8, future)));
    assert_eq!(
        low,
        image(&mut r, base, None),
        "la scène anticipée a débordé"
    );
    let gap = low
        .iter()
        .zip(&scene)
        .map(|(a, b)| a.abs_diff(*b) as u64)
        .sum::<u64>()
        / low.len() as u64;
    assert!(gap < 8, "écart moyen {gap}");
    assert!(!gpu.failed());
}

#[test]
fn engine_survives_without_ai_and_changes_tiers_live() {
    let Some(gpu) = gpu() else { return };
    let dir = std::env::temp_dir().join(format!("dj-visual-gpu-{}", std::process::id()));
    let paths = AiPaths {
        runtime: dir.join("absent"),
        models: dir.clone(),
        cache: dir.clone(),
    };
    let profiler = HardwareProfiler::new(&dir, paths);
    let mut v = VisualEngine::new(&gpu, FORMAT, profiler).expect("moteur");
    assert_eq!(
        v.quality().profile,
        Profile::PureShaders,
        "sans ONNX Runtime, pas d'IA"
    );
    assert!(v.calibration().note.is_some());
    assert!(
        v.calibration().bench_ms < 3000,
        "calibration de {} ms",
        v.calibration().bench_ms
    );

    let view = renderer_wgpu::offscreen(&gpu, FORMAT, 320, 180).create_view(&Default::default());
    // Demander l'impossible : le moteur doit revenir seul aux shaders, sans jamais s'arrêter.
    v.set_quality(
        &gpu,
        Quality {
            profile: Profile::Ultra,
            height: 1080,
        },
    );
    let end = Instant::now() + Duration::from_secs(5);
    while v.quality().profile != Profile::PureShaders {
        assert!(Instant::now() < end, "toujours en {:?}", v.quality());
        v.frame(&gpu, &view, (320, 180), 1.0).expect("image");
        std::thread::sleep(Duration::from_millis(5));
    }
    v.recalibrate(&gpu).expect("recalibration");
    v.frame(&gpu, &view, (320, 180), 1.0).expect("image");
    drop(v);
    let _ = std::fs::remove_dir_all(dir);
}
