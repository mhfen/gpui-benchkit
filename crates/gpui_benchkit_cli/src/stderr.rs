use std::collections::BTreeMap;

const REPORT_HEADER: &str = "GPUI bench report (all observed iterations): ";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StderrStats {
    pub gpu_mean_ns: Option<f64>,
    pub allocs_per_frame: Option<f64>,
    pub bytes_per_frame: Option<f64>,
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
        } else if trimmed == "GPU frame time:" {
            saw_gpu_section = true;
            let base = indent(line);
            let mean = lines[i + 1..]
                .iter()
                .take_while(|l| indent(l) > base)
                .find_map(|l| l.trim_start().strip_prefix("mean:"))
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

/// GPU timing may only be absent off macOS.
pub fn parse(log: &str) -> Result<BTreeMap<String, StderrStats>, String> {
    parse_with(log, !cfg!(target_os = "macos"))
}

fn parse_with(log: &str, gpu_optional: bool) -> Result<BTreeMap<String, StderrStats>, String> {
    let lines: Vec<&str> = log.lines().collect();
    let mut out = BTreeMap::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(name) = line.strip_prefix(REPORT_HEADER) else {
            continue;
        };
        let end = lines[i + 1..]
            .iter()
            .position(|l| indent(l) == 0)
            .map_or(lines.len(), |n| i + 1 + n);
        out.insert(
            normalize(name),
            parse_block(name.trim(), &lines[i + 1..end], gpu_optional)?,
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = include_str!("../tests/fixtures/demo-plain-2000.log");

    #[test]
    fn stderr_parses_real_gpui_report() {
        let map = parse(REAL).unwrap();
        let s = &map["Demo/plain-2000"];
        assert!(s.gpu_mean_ns.unwrap() > 0.0);
        assert_eq!(s.gpu_mean_ns, Some(248_000.0));
        assert_eq!(s.allocs_per_frame, Some(7.102));
        assert_eq!(s.bytes_per_frame, Some(878.688));
    }

    #[test]
    fn stderr_parses_every_scenario_in_full_log() {
        let map = parse(include_str!("../tests/fixtures/demo-full.log")).unwrap();
        for key in ["Demo/plain-2000", "Demo/plain-10000", "Demo/rounded-2000"] {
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
        let err = parse(&log).unwrap_err();
        assert!(
            err.contains("GPU frame time") && err.contains("Demo/scenario/x"),
            "{err}"
        );
    }

    #[test]
    fn stderr_mean_of_other_histogram_is_not_used() {
        let log = format!("{HEAD}{ALLOCS}  window draw:\n    mean: 0.5ms\n  GPU frame time:\n    samples: 3\n  other:\n    mean: 0.9ms\n");
        assert!(parse(&log).unwrap_err().contains("GPU frame time"));
    }

    #[test]
    fn stderr_renamed_headers_are_errors() {
        let renamed = REAL
            .replace("allocations per iteration:", "heap allocs per iteration:")
            .replace("foreground heap allocs", "foreground allocations");
        let err = parse(&renamed).unwrap_err();
        assert!(
            err.contains("Demo/scenario/plain-2000") && err.contains("allocations per iteration"),
            "{err}"
        );
        let renamed = REAL.replace("allocated bytes per iteration:", "bytes per iteration:");
        assert!(parse(&renamed)
            .unwrap_err()
            .contains("allocated bytes per iteration"));
        let renamed = REAL.replace("GPU frame time:", "GPU time:");
        assert!(parse_with(&renamed, false)
            .unwrap_err()
            .contains("GPU frame time"));
    }

    #[test]
    fn stderr_gpu_section_absence_depends_on_host() {
        let log = format!("{HEAD}{ALLOCS}");
        assert!(parse_with(&log, false)
            .unwrap_err()
            .contains("GPU frame time"));
        assert_eq!(parse_with(&log, true).unwrap()["Demo/x"].gpu_mean_ns, None);
    }

    #[test]
    fn stderr_unknown_unit_is_error() {
        let log = format!("{HEAD}{GPU}  allocated bytes per iteration: median 8 bytes (min 1, max 2, samples 2)\n  allocations per iteration: median 1.5 T allocations (min 1, max 2, samples 3)\n");
        let err = parse(&log).unwrap_err();
        assert!(
            err.contains("allocations per iteration") && err.contains("unknown unit"),
            "{err}"
        );
        let log = log.replace("1.5 T allocations", "1.5 widgets");
        assert!(parse(&log).unwrap_err().contains("unknown unit"));
    }

    #[test]
    fn stderr_scales_prefixed_values() {
        let log = format!("{HEAD}{GPU}  allocations per iteration: median 1.500 K allocations (min 1, max 2, samples 3)\n  allocated bytes per iteration: median 2.000 M bytes (min 1, max 2, samples 3)\n");
        let s = &parse(&log).unwrap()["Demo/x"];
        assert_eq!(s.allocs_per_frame, Some(1500.0));
        assert_eq!(s.bytes_per_frame, Some(2e6));
    }
}
