//! Vérifications sans carte graphique : tournent partout, y compris sous WSL.

use dj_visual::renderer_wgpu::Globals;
use wgpu::naga::{TypeInner, front::wgsl, valid};

const COMMON: &str = include_str!("../shaders/common.wgsl");

#[test]
fn shaders_are_valid_and_share_the_rust_layout() {
    for (name, body) in [
        ("scene", include_str!("../shaders/scene.wgsl")),
        ("post", include_str!("../shaders/post.wgsl")),
    ] {
        let source = format!("{COMMON}\n{body}");
        let module =
            wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        valid::Validator::new(
            valid::ValidationFlags::all(),
            valid::Capabilities::default(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name} : {}", e.emit_to_string(&source)));

        let (_, globals) = module
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some("Globals"))
            .expect("Globals");
        let TypeInner::Struct { members, span } = &globals.inner else {
            panic!("pas une structure")
        };
        assert_eq!(*span as usize, size_of::<Globals>());
        let offset = |n: &str| {
            members
                .iter()
                .find(|m| m.name.as_deref() == Some(n))
                .expect("champ")
                .offset as usize
        };
        assert_eq!(offset("time"), std::mem::offset_of!(Globals, time));
        assert_eq!(offset("ai_mix"), std::mem::offset_of!(Globals, ai_mix));
        assert_eq!(offset("layer_a"), std::mem::offset_of!(Globals, layer_a));
        assert_eq!(offset("spectrum"), std::mem::offset_of!(Globals, spectrum));
    }
}
