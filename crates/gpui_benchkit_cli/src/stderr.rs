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
fn median(rest: &str) -> Option<f64> {
    let mut tokens = rest.trim().strip_prefix("median ")?.split_whitespace();
    let value: f64 = tokens.next()?.parse().ok()?;
    let scale = match tokens.next()? {
        "K" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        _ => 1.0,
    };
    Some(value * scale)
}

fn parse_block(name: &str, lines: &[&str]) -> Result<StderrStats, String> {
    let mut stats = StderrStats::default();
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("allocations per iteration:") {
            stats.allocs_per_frame = Some(
                median(rest)
                    .ok_or_else(|| format!("{name}: unparsable allocations line `{trimmed}`"))?,
            );
        } else if let Some(rest) = trimmed.strip_prefix("allocated bytes per iteration:") {
            stats.bytes_per_frame =
                Some(median(rest).ok_or_else(|| {
                    format!("{name}: unparsable allocated bytes line `{trimmed}`")
                })?);
        } else if trimmed == "GPU frame time:" {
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
    Ok(stats)
}

pub fn parse(log: &str) -> Result<BTreeMap<String, StderrStats>, String> {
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
            parse_block(name.trim(), &lines[i + 1..end])?,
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

    #[test]
    fn stderr_missing_mean_is_error() {
        let log = "GPUI bench report (all observed iterations): Demo/scenario/x\n  GPU frame time:\n    samples: 3\n    p50: 0.2ms\n";
        let err = parse(log).unwrap_err();
        assert!(
            err.contains("GPU frame time") && err.contains("Demo/scenario/x"),
            "{err}"
        );
    }

    #[test]
    fn stderr_mean_of_other_histogram_is_not_used() {
        let log = "GPUI bench report (all observed iterations): Demo/scenario/x\n  window draw:\n    mean: 0.5ms\n  GPU frame time:\n    samples: 3\n  other:\n    mean: 0.9ms\n";
        assert!(parse(log).unwrap_err().contains("GPU frame time"));
    }

    #[test]
    fn stderr_scales_prefixed_values() {
        let log = "GPUI bench report (all observed iterations): G/i/s\n  allocations per iteration: median 1.500 K allocations (min 1, max 2, samples 3)\n";
        let s = &parse(log).unwrap()["G/s"];
        assert_eq!(s.allocs_per_frame, Some(1500.0));
        assert_eq!(s.gpu_mean_ns, None);
    }
}
