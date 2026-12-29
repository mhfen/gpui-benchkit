#![cfg(feature = "scene")]

use std::time::Instant;

use gpui_benchkit::scene::SceneStats;

#[test]
fn scene_stats_on_100k_quads_is_cheap() {
    let mut scene = gpui::Scene::default();
    for i in 0..100_000 {
        let bounds = gpui::Bounds {
            origin: gpui::point(gpui::ScaledPixels(i as f32 * 20.), gpui::ScaledPixels(0.)),
            size: gpui::size(gpui::ScaledPixels(10.), gpui::ScaledPixels(10.)),
        };
        scene.insert_primitive(gpui::Quad {
            bounds,
            content_mask: gpui::ContentMask { bounds },
            ..Default::default()
        });
    }
    scene.finish();

    let start = Instant::now();
    let stats = SceneStats::from(&scene);
    let cost = start.elapsed();
    eprintln!("SceneStats::from, 100k quads: {cost:?}");
    assert_eq!(stats.primitives["quads"], 100_000);
    assert!(cost.as_millis() < 50, "{cost:?}");
}
