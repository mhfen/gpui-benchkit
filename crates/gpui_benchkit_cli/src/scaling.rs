use std::collections::BTreeMap;

use serde_json::{json, Value};

pub const DEFAULT_FACTOR: f64 = 1.5;

#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub scenario: String,
    pub entities: u64,
    pub frame_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    pub group: String,
    pub series: String,
    pub points: Vec<Point>,
    /// Marginal ms per 1k entities between consecutive points.
    pub slopes: Vec<f64>,
    pub superlinear: bool,
}

/// `frame_ms` per entity count, one curve per `(group, series)`.
pub struct Sample {
    pub group: String,
    pub series: String,
    pub scenario: String,
    pub entities: u64,
    pub frame_ms: f64,
}

pub fn analyze(samples: Vec<Sample>, factor: f64) -> Result<Vec<Series>, String> {
    let mut curves: BTreeMap<(String, String), Vec<Point>> = BTreeMap::new();
    for s in samples {
        curves.entry((s.group, s.series)).or_default().push(Point {
            scenario: s.scenario,
            entities: s.entities,
            frame_ms: s.frame_ms,
        });
    }
    let mut out = Vec::new();
    for ((group, series), mut points) in curves {
        points.sort_by_key(|p| p.entities);
        if let Some(w) = points.windows(2).find(|w| w[0].entities == w[1].entities) {
            return Err(format!(
                "scaling series `{group}/{series}`: {} and {} both declare {} entities",
                w[0].scenario, w[1].scenario, w[0].entities
            ));
        }
        let slopes: Vec<f64> = points
            .windows(2)
            .map(|w| (w[1].frame_ms - w[0].frame_ms) / (w[1].entities - w[0].entities) as f64 * 1e3)
            .collect();
        let superlinear = match (slopes.first(), slopes.last()) {
            (Some(&first), Some(&last)) if slopes.len() >= 2 => first > 0. && last > first * factor,
            _ => false,
        };
        out.push(Series {
            group,
            series,
            points,
            slopes,
            superlinear,
        });
    }
    Ok(out)
}

pub fn to_json(series: &[Series], factor: f64) -> Value {
    Value::Array(
        series
            .iter()
            .map(|s| {
                json!({
                    "group": s.group,
                    "series": s.series,
                    "points": s.points.iter().map(|p| json!({
                        "scenario": p.scenario,
                        "entities": p.entities,
                        "frame_ms": p.frame_ms,
                    })).collect::<Vec<_>>(),
                    "slopes_ms_per_1k": s.slopes,
                    "superlinear": s.superlinear,
                    "factor": factor,
                })
            })
            .collect(),
    )
}

pub fn render(series: &[Series], factor: f64) -> String {
    let mut text = String::new();
    for s in series {
        text.push_str(&format!("scaling {}/{}\n", s.group, s.series));
        text.push_str("  entities  frame_ms  ms/1k (from previous)\n");
        for (i, p) in s.points.iter().enumerate() {
            let slope = i
                .checked_sub(1)
                .map_or("-".to_string(), |j| format!("{:.4}", s.slopes[j]));
            text.push_str(&format!(
                "  {:>8}  {:>8.3}  {slope}\n",
                p.entities, p.frame_ms
            ));
        }
        if s.superlinear {
            text.push_str(&format!(
                "  warning: superlinear: last slope {:.4} ms/1k is over {factor}x the first {:.4}\n",
                s.slopes[s.slopes.len() - 1],
                s.slopes[0]
            ));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(series: &str, pts: &[(u64, f64)]) -> Vec<Sample> {
        pts.iter()
            .map(|&(entities, frame_ms)| Sample {
                group: "G".into(),
                series: series.into(),
                scenario: format!("s-{entities}"),
                entities,
                frame_ms,
            })
            .collect()
    }

    fn one(pts: &[(u64, f64)], factor: f64) -> Series {
        analyze(samples("s", pts), factor).unwrap().remove(0)
    }

    #[test]
    fn linear_series_has_equal_slopes_and_is_not_flagged() {
        let s = one(&[(1000, 1.0), (2000, 2.0), (4000, 4.0)], 1.5);
        assert_eq!(s.slopes, [1.0, 1.0]);
        assert!(!s.superlinear);
    }

    #[test]
    fn quadratic_series_is_flagged() {
        // f = n^2 / 1e6 ms: slopes 3 and 5 ms per 1k.
        let s = one(&[(1000, 1.0), (2000, 4.0), (3000, 9.0)], 1.5);
        assert_eq!(s.slopes, [3.0, 5.0]);
        assert!(s.superlinear);
    }

    #[test]
    fn threshold_is_strictly_greater_and_uses_first_and_last() {
        let pts = [(1000, 1.0), (2000, 3.0), (3000, 6.0)];
        assert_eq!(one(&pts, 1.5).slopes, [2.0, 3.0]);
        assert!(!one(&pts, 1.5).superlinear, "exactly at factor passes");
        assert!(one(&pts, 1.4).superlinear);
        // Middle segment is ignored: only first (1.0) vs last (2.0).
        let s = one(&[(1000, 1.0), (2000, 2.0), (3000, 5.0), (4000, 7.0)], 1.5);
        assert_eq!(s.slopes, [1.0, 3.0, 2.0]);
        assert!(s.superlinear);
    }

    #[test]
    fn non_positive_first_slope_is_never_flagged() {
        assert!(!one(&[(1000, 2.0), (2000, 1.0), (3000, 5.0)], 1.5).superlinear);
    }

    #[test]
    fn two_points_have_one_slope_and_no_flag() {
        let s = one(&[(2000, 3.0), (1000, 1.0)], 1.5);
        assert_eq!(s.points[0].entities, 1000, "sorted by entities");
        assert_eq!(s.slopes, [2.0]);
        assert!(!s.superlinear);
    }

    #[test]
    fn single_point_is_listed_without_slopes() {
        let s = one(&[(1000, 1.0)], 1.5);
        assert!(s.slopes.is_empty() && !s.superlinear);
        assert_eq!(s.points.len(), 1);
    }

    #[test]
    fn duplicate_entities_are_an_error_naming_both_scenarios() {
        let err = analyze(samples("s", &[(1000, 1.0), (1000, 2.0)]), 1.5).unwrap_err();
        assert!(err.contains("G/s") && err.contains("1000"), "{err}");
    }

    #[test]
    fn series_are_separate_per_name() {
        let mut v = samples("a", &[(1, 1.0), (2, 2.0)]);
        v.extend(samples("b", &[(1, 1.0)]));
        let out = analyze(v, 1.5).unwrap();
        let shape: Vec<_> = out
            .iter()
            .map(|s| (s.series.as_str(), s.points.len()))
            .collect();
        assert_eq!(shape, [("a", 2), ("b", 1)]);
    }

    #[test]
    fn json_and_table_carry_slopes_flag_and_factor() {
        let s = analyze(samples("s", &[(1000, 1.0), (2000, 4.0), (3000, 9.0)]), 1.5).unwrap();
        let v = to_json(&s, 1.5);
        assert_eq!(v[0]["superlinear"], true);
        assert_eq!(v[0]["factor"], 1.5);
        assert_eq!(v[0]["slopes_ms_per_1k"], json!([3.0, 5.0]));
        assert_eq!(v[0]["points"][1]["entities"], 2000);
        let t = render(&s, 1.5);
        assert!(
            t.contains("scaling G/s") && t.contains("warning: superlinear"),
            "{t}"
        );
    }
}
