use std::collections::{BTreeMap, BTreeSet};

const REPORT_HEADER: &str = "GPUI bench report (all observed iterations): ";
/// Printed by `bench_view` after each record: `gpui-benchkit: run <run_id> <group>/<name>`.
const RUN_MARKER: &str = "gpui-benchkit: run ";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StderrStats {
    pub gpu_mean_ns: Option<f64>,
    pub allocs_per_frame: Option<f64>,
    pub bytes_per_frame: Option<f64>,
    /// p95 of gpui's per-frame `window dirty-to-draw` histogram; `None` when it printed no samples.
    pub frame_p95_ns: Option<f64>,
    /// `run_id` of the last marker line for this scenario before its report block.
    pub run_id: Option<String>,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// `Group/input/scenario` becomes `Group/scenario`.
fn normalize(name: &str) -> String {
    let parts: Vec<&str> = name.trim().split('/').collect();
    match parts.as_slice() {
        [group, .., scenario] if parts.len() >= 3 => format!("{group}/{scenario}"),
        _ => name.trim().to_string(),
    }
}

fn duration_ns(text: &str) -> Option<f64> {
    let text = text.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let value: f64 = text[..split].parse().ok()?;
    let scale = match &text[split..] {
        "ns" => 1.0,
        "µs" | "us" => 1e3,
        "ms" => 1e6,
        "s" => 1e9,
        _ => return None,
    };
    Some(value * scale)
}

/// Parses `median 7.102 allocations (...)`, scaling a `K`/`M`/`G` prefix token.
fn median(rest: &str, unit: &str) -> Result<f64, String> {
    let mut tokens = rest
        .trim()
        .strip_prefix("median ")
        .ok_or("expected `median <value>`")?
        .split_whitespace();
    let value: f64 = tokens
        .next()
        .and_then(|t| t.parse().ok())
        .ok_or("unparsable median value")?;
    let scale = match tokens.next() {
        Some("K") => 1e3,
        Some("M") => 1e6,
        Some("G") => 1e9,
        Some(t) if t == unit => return Ok(value),
        other => return Err(format!("unknown unit token {other:?}, expected `{unit}`")),
    };
    match tokens.next() {
        Some(t) if t == unit => Ok(value * scale),
        other => Err(format!("unknown unit token {other:?}, expected `{unit}`")),
    }
}

/// The value after `key` in the lines indented under the section header at `lines[header]`.
fn histogram_line<'a>(lines: &[&'a str], header: usize, key: &str) -> Option<&'a str> {
    let base = indent(lines[header]);
    lines[header + 1..]
        .iter()
        .take_while(|l| indent(l) > base)
        .find_map(|l| l.trim_start().strip_prefix(key))
}

fn parse_block(name: &str, lines: &[&str], gpu_optional: bool) -> Result<StderrStats, String> {
    let mut stats = StderrStats::default();
    let mut saw_gpu_section = false;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("allocations per iteration:") {
            stats.allocs_per_frame = Some(
                median(rest, "allocations")
                    .map_err(|e| format!("{name}: allocations per iteration: {e}"))?,
            );
        } else if let Some(rest) = trimmed.strip_prefix("allocated bytes per iteration:") {
            stats.bytes_per_frame = Some(
                median(rest, "bytes")
                    .map_err(|e| format!("{name}: allocated bytes per iteration: {e}"))?,
            );
        } else if trimmed == "window dirty-to-draw:" {
            let p95 = histogram_line(lines, i, "p95:")
                .ok_or_else(|| format!("{name}: window dirty-to-draw block has no `p95:` line"))?;
            stats.frame_p95_ns =
                Some(duration_ns(p95).ok_or_else(|| {
                    format!("{name}: unparsable window dirty-to-draw p95 `{p95}`")
                })?);
        } else if trimmed == "GPU frame time:" {
            saw_gpu_section = true;
            let mean = histogram_line(lines, i, "mean:")
                .ok_or_else(|| format!("{name}: GPU frame time block has no `mean:` line"))?;
            stats.gpu_mean_ns = Some(
                duration_ns(mean)
                    .ok_or_else(|| format!("{name}: unparsable GPU frame time mean `{mean}`"))?,
            );
        }
    }
    if stats.allocs_per_frame.is_none() {
        return Err(format!("{name}: missing field `allocations per iteration`"));
    }
    if stats.bytes_per_frame.is_none() {
        return Err(format!(
            "{name}: missing field `allocated bytes per iteration`"
        ));
    }
    if !saw_gpu_section && !gpu_optional {
        return Err(format!("{name}: missing field `GPU frame time`"));
    }
    Ok(stats)
}

/// Parses only the report blocks named in `wanted` (`Group/scenario` keys); others, such as
/// `bench_iter` blocks without GPU timing, are skipped. GPU timing may only be absent off macOS.
pub fn parse(
    log: &str,
    wanted: &BTreeSet<String>,
) -> Result<BTreeMap<String, StderrStats>, String> {
    parse_with(log, wanted, !cfg!(target_os = "macos"))
}

fn parse_with(
    log: &str,
    wanted: &BTreeSet<String>,
    gpu_optional: bool,
) -> Result<BTreeMap<String, StderrStats>, String> {
    let lines: Vec<&str> = log.lines().collect();
    let mut markers: BTreeMap<&str, &str> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some((id, key)) = line
            .strip_prefix(RUN_MARKER)
            .and_then(|rest| rest.split_once(' '))
        {
            markers.insert(key.trim(), id);
            continue;
        }
        let Some(name) = line.strip_prefix(REPORT_HEADER) else {
            continue;
        };
        let key = normalize(name);
        if !wanted.contains(&key) {
            continue;
        }
        let end = lines[i + 1..]
            .iter()
            .position(|l| indent(l) == 0)
            .map_or(lines.len(), |n| i + 1 + n);
        let mut stats = parse_block(name.trim(), &lines[i + 1..end], gpu_optional)?;
        stats.run_id = markers.get(key.as_str()).map(|id| (*id).to_string());
        if out.insert(key.clone(), stats).is_some() {
            return Err(format!(
                "{key}: more than one GPUI report block in the log (concatenated logs?); \
                 pass the log of a single run"
            ));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = include_str!("../tests/fixtures/demo-plain-2000.log");

    fn want(keys: &[&str]) -> BTreeSet<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn stderr_parses_real_gpui_report() {
        let map = parse(REAL, &want(&["Demo/plain-2000"])).unwrap();
        let s = &map["Demo/plain-2000"];
        assert!(s.gpu_mean_ns.unwrap() > 0.0);
        assert_eq!(s.gpu_mean_ns, Some(248_000.0));
        assert_eq!(s.allocs_per_frame, Some(7.102));
        assert_eq!(s.bytes_per_frame, Some(878.688));
        assert_eq!(s.frame_p95_ns, Some(574_000.0));
    }

    #[test]
    fn stderr_frame_p95_comes_from_dirty_to_draw_only() {
        let dirty = "  window dirty-to-draw:\n    samples: 9\n    mean: 1ms\n    p95: 16.700ms\n";
        let draw = "  window draw:\n    samples: 9\n    p95: 2.000ms\n";
        let log = format!("{HEAD}{ALLOCS}{GPU}{draw}{dirty}");
        let s = &parse(&log, &want(&["Demo/x"])).unwrap()["Demo/x"];
        assert_eq!(s.frame_p95_ns, Some(16_700_000.0));
        let log = format!("{HEAD}{ALLOCS}{GPU}{draw}");
        assert_eq!(
            parse(&log, &want(&["Demo/x"])).unwrap()["Demo/x"].frame_p95_ns,
            None
        );
    }

    #[test]
    fn stderr_dirty_to_draw_without_p95_is_error() {
        let log =
            format!("{HEAD}{ALLOCS}{GPU}  window dirty-to-draw:\n    samples: 9\n    p99: 1ms\n");
        let err = parse(&log, &want(&["Demo/x"])).unwrap_err();
        assert!(
            err.contains("dirty-to-draw") && err.contains("p95"),
            "{err}"
        );
        let log = log.replace("p99: 1ms", "p95: soon");
        assert!(parse(&log, &want(&["Demo/x"]))
            .unwrap_err()
            .contains("unparsable"));
    }

    #[test]
    fn stderr_parses_every_scenario_in_full_log() {
        let keys = ["Demo/plain-2000", "Demo/plain-10000", "Demo/rounded-2000"];
        let map = parse(
            include_str!("../tests/fixtures/demo-full.log"),
            &want(&keys),
        )
        .unwrap();
        for key in keys {
            assert!(map[key].gpu_mean_ns.unwrap() > 0.0, "{key}");
            assert!(map[key].allocs_per_frame.unwrap() > 0.0, "{key}");
        }
    }

    const HEAD: &str = "GPUI bench report (all observed iterations): Demo/scenario/x\n";
    const ALLOCS: &str = "  allocations per iteration: median 7.102 allocations (min 7, max 8, samples 2)\n  allocated bytes per iteration: median 878.688 bytes (min 5, max 9, samples 2)\n";
    const GPU: &str = "  GPU frame time:\n    samples: 3\n    mean: 0.248ms\n";

    #[test]
    fn stderr_missing_mean_is_error() {
        let log = format!("{HEAD}{ALLOCS}  GPU frame time:\n    samples: 3\n    p50: 0.2ms\n");
        let err = parse(&log, &want(&["Demo/x"])).unwrap_err();
        assert!(
            err.contains("GPU frame time") && err.contains("Demo/scenario/x"),
            "{err}"
        );
    }

    #[test]
    fn stderr_mean_of_other_histogram_is_not_used() {
        let log = format!("{HEAD}{ALLOCS}  window draw:\n    mean: 0.5ms\n  GPU frame time:\n    samples: 3\n  other:\n    mean: 0.9ms\n");
        assert!(parse(&log, &want(&["Demo/x"]))
            .unwrap_err()
            .contains("GPU frame time"));
    }

    #[test]
    fn stderr_renamed_headers_are_errors() {
        let renamed = REAL
            .replace("allocations per iteration:", "heap allocs per iteration:")
            .replace("foreground heap allocs", "foreground allocations");
        let err = parse(&renamed, &want(&["Demo/plain-2000"])).unwrap_err();
        assert!(
            err.contains("Demo/scenario/plain-2000") && err.contains("allocations per iteration"),
            "{err}"
        );
        let renamed = REAL.replace("allocated bytes per iteration:", "bytes per iteration:");
        assert!(parse(&renamed, &want(&["Demo/plain-2000"]))
            .unwrap_err()
            .contains("allocated bytes per iteration"));
        let renamed = REAL.replace("GPU frame time:", "GPU time:");
        assert!(parse_with(&renamed, &want(&["Demo/plain-2000"]), false)
            .unwrap_err()
            .contains("GPU frame time"));
    }

    #[test]
    fn stderr_gpu_section_absence_depends_on_host() {
        let log = format!("{HEAD}{ALLOCS}");
        assert!(parse_with(&log, &want(&["Demo/x"]), false)
            .unwrap_err()
            .contains("GPU frame time"));
        assert_eq!(
            parse_with(&log, &want(&["Demo/x"]), true).unwrap()["Demo/x"].gpu_mean_ns,
            None
        );
    }

    #[test]
    fn stderr_unknown_unit_is_error() {
        let log = format!("{HEAD}{GPU}  allocated bytes per iteration: median 8 bytes (min 1, max 2, samples 2)\n  allocations per iteration: median 1.5 T allocations (min 1, max 2, samples 3)\n");
        let err = parse(&log, &want(&["Demo/x"])).unwrap_err();
        assert!(
            err.contains("allocations per iteration") && err.contains("unknown unit"),
            "{err}"
        );
        let log = log.replace("1.5 T allocations", "1.5 widgets");
        assert!(parse(&log, &want(&["Demo/x"]))
            .unwrap_err()
            .contains("unknown unit"));
    }

    #[test]
    fn stderr_scales_prefixed_values() {
        let log = format!("{HEAD}{GPU}  allocations per iteration: median 1.500 K allocations (min 1, max 2, samples 3)\n  allocated bytes per iteration: median 2.000 M bytes (min 1, max 2, samples 3)\n");
        let s = &parse(&log, &want(&["Demo/x"])).unwrap()["Demo/x"];
        assert_eq!(s.allocs_per_frame, Some(1500.0));
        assert_eq!(s.bytes_per_frame, Some(2e6));
    }

    #[test]
    fn stderr_skips_blocks_that_are_not_wanted() {
        // A bench_iter block has allocations but no GPU section; it must not fail the parse.
        let iter_block = "GPUI bench report (all observed iterations): Sim/step/enemies/500\n  allocations per iteration: median 3.000 allocations (min 3, max 3, samples 2)\n  allocated bytes per iteration: median 64.000 bytes (min 64, max 64, samples 2)\n";
        let log = format!("{iter_block}{HEAD}{ALLOCS}{GPU}");
        let map = parse_with(&log, &want(&["Demo/x"]), false).unwrap();
        assert_eq!(map.keys().collect::<Vec<_>>(), ["Demo/x"]);
        let err = parse_with(&log, &want(&["Demo/x", "Sim/500"]), false).unwrap_err();
        assert!(
            err.contains("Sim/step/enemies/500") && err.contains("GPU frame time"),
            "{err}"
        );
    }

    #[test]
    fn stderr_wanted_duplicate_is_error() {
        let one = format!("{HEAD}{ALLOCS}{GPU}");
        let err = parse_with(&format!("{one}{one}"), &want(&["Demo/x"]), false).unwrap_err();
        assert!(
            err.contains("Demo/x") && err.contains("more than one"),
            "{err}"
        );
        // Unwanted duplicates are not our business.
        assert!(parse_with(&format!("{one}{one}"), &want(&[]), false)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn stderr_binds_the_latest_run_marker_before_the_block() {
        let log = format!(
            "gpui-benchkit: run 11 Demo/x\ngpui-benchkit: run 22 Demo/y\ngpui-benchkit: run 33 Demo/x\nBenchmarking noise\n{HEAD}{ALLOCS}{GPU}"
        );
        let map = parse_with(&log, &want(&["Demo/x"]), false).unwrap();
        assert_eq!(map["Demo/x"].run_id.as_deref(), Some("33"));
        let bare = format!("{HEAD}{ALLOCS}{GPU}");
        assert_eq!(
            parse_with(&bare, &want(&["Demo/x"]), false).unwrap()["Demo/x"].run_id,
            None
        );
    }
}
