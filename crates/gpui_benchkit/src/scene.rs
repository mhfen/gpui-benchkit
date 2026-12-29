use std::collections::BTreeMap;

/// Primitive counts of a rendered scene.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SceneStats {
    /// Count per primitive kind.
    pub primitives: BTreeMap<&'static str, u64>,
    /// Sum of all primitive counts.
    pub total: u64,
    /// Draw batches by primitive kind, as the renderer would issue them.
    pub batches_by_kind: BTreeMap<&'static str, u64>,
    /// Sum of all batch counts.
    pub batches: u64,
}

impl SceneStats {
    fn from_counts(
        counts: [(&'static str, usize); 9],
        batches_by_kind: BTreeMap<&'static str, u64>,
    ) -> Self {
        let primitives: BTreeMap<&'static str, u64> =
            counts.into_iter().map(|(k, v)| (k, v as u64)).collect();
        let total = primitives.values().sum();
        let batches = batches_by_kind.values().sum();
        Self {
            primitives,
            total,
            batches_by_kind,
            batches,
        }
    }
}

fn batch_kind(batch: &gpui::PrimitiveBatch) -> &'static str {
    use gpui::PrimitiveBatch::*;
    match batch {
        Shadows(_) => "shadows",
        Quads(_) => "quads",
        Paths(_) => "paths",
        Underlines(_) => "underlines",
        MonochromeSprites { .. } => "monochrome_sprites",
        SubpixelSprites { .. } => "subpixel_sprites",
        PolychromeSprites { .. } => "polychrome_sprites",
        Surfaces(_) => "surfaces",
        NativeViews(_) => "native_views",
    }
}

// Reads `Scene`'s public fields: `primitive_counts()` is not in gpui 0.3.0. Batches come from
// `Scene::batches()`, the iterator the renderers draw from; the scene must be finished.
impl From<&gpui::Scene> for SceneStats {
    fn from(s: &gpui::Scene) -> Self {
        let mut batches = BTreeMap::new();
        for batch in s.batches() {
            *batches.entry(batch_kind(&batch)).or_insert(0) += 1;
        }
        Self::from_counts(
            [
                ("quads", s.quads.len()),
                ("shadows", s.shadows.len()),
                ("paths", s.paths.len()),
                ("underlines", s.underlines.len()),
                ("monochrome_sprites", s.monochrome_sprites.len()),
                ("subpixel_sprites", s.subpixel_sprites.len()),
                ("polychrome_sprites", s.polychrome_sprites.len()),
                ("surfaces", s.surfaces.len()),
                ("native_views", s.native_views.len()),
            ],
            batches,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{batches_at_most, quads_per_entity};

    #[test]
    fn scene_stats_from_counts() {
        let stats = SceneStats::from_counts(
            [
                ("quads", 1),
                ("shadows", 2),
                ("paths", 3),
                ("underlines", 4),
                ("monochrome_sprites", 5),
                ("subpixel_sprites", 6),
                ("polychrome_sprites", 7),
                ("surfaces", 8),
                ("native_views", 9),
            ],
            BTreeMap::from([("quads", 2), ("shadows", 1)]),
        );
        let expect = [
            ("quads", 1),
            ("shadows", 2),
            ("paths", 3),
            ("underlines", 4),
            ("monochrome_sprites", 5),
            ("subpixel_sprites", 6),
            ("polychrome_sprites", 7),
            ("surfaces", 8),
            ("native_views", 9),
        ];
        assert_eq!(stats.primitives, BTreeMap::from(expect));
        assert_eq!(stats.total, 45);
        assert_eq!(stats.batches, 3);
    }

    fn synthetic_quad(x: f32) -> gpui::Quad {
        let bounds = gpui::Bounds {
            origin: gpui::point(gpui::ScaledPixels(x), gpui::ScaledPixels(0.)),
            size: gpui::size(gpui::ScaledPixels(10.), gpui::ScaledPixels(10.)),
        };
        gpui::Quad {
            bounds,
            content_mask: gpui::ContentMask { bounds },
            ..Default::default()
        }
    }

    // Shadow's fields match across gpui 0.3.0 and main; Underline's do not.
    fn synthetic_shadow(x: f32) -> gpui::Shadow {
        let q = synthetic_quad(x);
        gpui::Shadow {
            order: q.order,
            blur_radius: gpui::ScaledPixels(1.),
            bounds: q.bounds,
            corner_radii: Default::default(),
            content_mask: q.content_mask,
            color: Default::default(),
            shape_bounds: q.bounds,
            shape_corner_radii: Default::default(),
            inset: Default::default(),
            pad: 0,
        }
    }

    #[test]
    fn disjoint_quads_are_one_batch() {
        let mut scene = gpui::Scene::default();
        for i in 0..50 {
            scene.insert_primitive(synthetic_quad(i as f32 * 20.));
        }
        scene.finish();
        let stats = SceneStats::from(&scene);
        assert_eq!(stats.primitives["quads"], 50);
        assert_eq!(stats.batches, 1);
        assert_eq!(stats.batches_by_kind, BTreeMap::from([("quads", 1)]));
    }

    #[test]
    fn interleaved_kinds_split_batches() {
        let mut scene = gpui::Scene::default();
        scene.insert_primitive(synthetic_quad(0.));
        scene.insert_primitive(synthetic_shadow(0.));
        scene.insert_primitive(synthetic_quad(0.));
        scene.finish();
        let stats = SceneStats::from(&scene);
        assert_eq!(stats.batches, 3);
        assert_eq!(
            stats.batches_by_kind,
            BTreeMap::from([("quads", 2), ("shadows", 1)])
        );
    }

    fn quads(n: u64) -> SceneStats {
        SceneStats {
            primitives: BTreeMap::from([("quads", n)]),
            total: n,
            batches_by_kind: BTreeMap::new(),
            batches: 0,
        }
    }

    #[test]
    fn quads_per_entity_flags_splits() {
        let err = quads_per_entity(&quads(50_000), 10_000, 2.0).unwrap_err();
        assert!(err.contains("gpui#1205"), "{err}");
        assert!(quads_per_entity(&quads(10_000), 10_000, 2.0).is_ok());
    }

    #[test]
    fn batches_at_most_passes_at_limit_and_names_kinds_over_it() {
        let stats = SceneStats::from_counts(
            [("quads", 9); 9].map(|(k, n)| (k, n)),
            BTreeMap::from([("quads", 3), ("underlines", 2)]),
        );
        assert!(batches_at_most(&stats, 5).is_ok());
        let err = batches_at_most(&stats, 4).unwrap_err();
        assert!(
            err.contains("5 batches, max 4") && err.contains("quads 3, underlines 2"),
            "{err}"
        );
    }
}
