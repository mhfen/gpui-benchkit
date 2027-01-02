mod compare;
mod criterion;
mod doctor;
mod init;
mod report;
mod results;
mod scaling;
mod stderr;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: gpui-benchkit report [--target DIR] [--lockfile PATH] [--log FILE] [--out FILE] [--allow-mixed] [--no-git]
                              [--scaling-factor F=1.5]
       gpui-benchkit compare BASE NEW [--threshold PCT=5] [--noise-floor-ms MS=0.05] [--gpu] [--force] [--markdown]
       gpui-benchkit doctor [--manifest-path P] [--json] [--verbose]
       gpui-benchkit init [-p PACKAGE] [--name NAME=frame] [--dry-run] [--manifest-path P]
       gpui-benchkit --version

  --target       dir holding benchkit/ and criterion/; default $CARGO_TARGET_DIR, else <lockfile's
                 workspace>/target
  --lockfile     Cargo.lock to read gpui's revision from; default the nearest one above the current
                 directory. Only side files written for that lockfile's workspace are reported
  --allow-mixed  accept side files from different runs; per-scenario staleness is still
                 checked, but old criterion data newer than its own side file is reported as is
  --scaling-factor  flag a scaling series (ScenarioSpec::scaling) as superlinear when its last
                 ms-per-1k-entities slope exceeds the first by this factor; a warning, exit code unchanged
  --markdown     print compare's result as a GitHub-flavored markdown table (refusals too); verdicts and
                 exit codes are unchanged
  compare exit codes: 0 no regression, 1 regression, 2 refused or invalid input
  doctor exit codes: 0 no errors (warnings allowed), 1 error finding, 2 cargo failed or bad input
  init exit codes: 0 done, 2 refused or cargo failed";

/// `None` means help was requested.
fn parse_report_args(
    args: impl Iterator<Item = String>,
) -> Result<Option<report::Options>, String> {
    let mut opts = report::Options {
        target_env: std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from),
        ..report::Options::default()
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .map(PathBuf::from)
                .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "--target" => opts.target = Some(value("--target")?),
            "--lockfile" => opts.lockfile = Some(value("--lockfile")?),
            "--log" => opts.log = Some(value("--log")?),
            "--out" => opts.out = Some(value("--out")?),
            "--allow-mixed" => opts.allow_mixed = true,
            "--no-git" => opts.no_git = true,
            "--scaling-factor" => {
                let raw = args
                    .next()
                    .ok_or_else(|| format!("--scaling-factor needs a value\n{USAGE}"))?;
                opts.scaling_factor = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite() && *f > 0.)
                    .ok_or_else(|| format!("--scaling-factor `{raw}` must be a positive number"))?;
            }
            "--help" | "-h" => return Ok(None),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok(Some(opts))
}

fn parse_compare_args(
    args: impl Iterator<Item = String>,
) -> Result<Option<compare::Options>, String> {
    let mut args = args;
    let mut paths = Vec::new();
    let (mut threshold, mut floor, mut gpu, mut force) = (5.0, 0.05, false, false);
    let mut markdown = false;
    while let Some(arg) = args.next() {
        let mut number = |name: &str| {
            let raw = args
                .next()
                .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))?;
            raw.parse::<f64>()
                .map_err(|e| format!("{name} `{raw}`: {e}"))
        };
        match arg.as_str() {
            "--threshold" => threshold = number("--threshold")?,
            "--noise-floor-ms" => floor = number("--noise-floor-ms")?,
            "--gpu" => gpu = true,
            "--force" => force = true,
            "--markdown" => markdown = true,
            "--help" | "-h" => return Ok(None),
            other if other.starts_with("--") => {
                return Err(format!("unknown argument `{other}`\n{USAGE}"))
            }
            path => paths.push(PathBuf::from(path)),
        }
    }
    let [base, new] = <[PathBuf; 2]>::try_from(paths)
        .map_err(|p| format!("compare needs BASE and NEW, got {} paths\n{USAGE}", p.len()))?;
    Ok(Some(compare::Options {
        threshold_pct: threshold,
        noise_floor_ms: floor,
        gpu,
        force,
        markdown,
        ..compare::Options::new(base, new)
    }))
}

fn parse_doctor_args(
    args: impl Iterator<Item = String>,
) -> Result<Option<doctor::Options>, String> {
    let mut opts = doctor::Options::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--manifest-path" => {
                let path = args
                    .next()
                    .ok_or_else(|| format!("--manifest-path needs a value\n{USAGE}"))?;
                opts.manifest_path = Some(PathBuf::from(path));
            }
            "--json" => opts.json = true,
            "--verbose" => opts.verbose = true,
            "--help" | "-h" => return Ok(None),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok(Some(opts))
}

fn parse_init_args(args: impl Iterator<Item = String>) -> Result<Option<init::Options>, String> {
    let mut opts = init::Options {
        package: None,
        name: "frame".to_string(),
        dry_run: false,
        manifest_path: None,
    };
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))
        };
        match arg.as_str() {
            "-p" | "--package" => opts.package = Some(value("--package")?),
            "--name" => opts.name = value("--name")?,
            "--manifest-path" => {
                opts.manifest_path = Some(PathBuf::from(value("--manifest-path")?))
            }
            "--dry-run" => opts.dry_run = true,
            "--help" | "-h" => return Ok(None),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok(Some(opts))
}

fn dispatch(mut args: impl Iterator<Item = String>) -> Result<i32, String> {
    match args.next().as_deref() {
        Some("report") => match parse_report_args(args)? {
            Some(o) => report::run(&o),
            None => help(),
        },
        Some("compare") => {
            let args: Vec<String> = args.collect();
            let markdown = args.iter().any(|a| a == "--markdown");
            match parse_compare_args(args.into_iter()) {
                Ok(Some(o)) => compare::run(&o),
                Ok(None) => help(),
                Err(e) => {
                    if markdown {
                        print!("{}", compare::markdown_error(&e));
                    }
                    Err(e)
                }
            }
        }
        Some("doctor") => match parse_doctor_args(args)? {
            Some(o) => doctor::run(&o),
            None => help(),
        },
        Some("init") => match parse_init_args(args)? {
            Some(o) => init::run(&o),
            None => help(),
        },
        Some("--help" | "-h") => help(),
        Some("--version" | "-V") => {
            println!("gpui-benchkit {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        _ => Err(USAGE.to_string()),
    }
}

fn help() -> Result<i32, String> {
    println!("{USAGE}");
    Ok(0)
}

fn main() -> ExitCode {
    match dispatch(std::env::args().skip(1)) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> impl Iterator<Item = String> {
        s.iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn report_args_parse_scaling_factor() {
        let o = parse_report_args(args(&[])).unwrap().unwrap();
        assert_eq!(o.scaling_factor, 1.5);
        let o = parse_report_args(args(&["--scaling-factor", "2.25", "--no-git"]))
            .unwrap()
            .unwrap();
        assert_eq!(o.scaling_factor, 2.25);
        for bad in [
            &["--scaling-factor"][..],
            &["--scaling-factor", "x"],
            &["--scaling-factor", "0"],
            &["--scaling-factor", "-1"],
            &["--scaling-factor", "inf"],
        ] {
            assert!(parse_report_args(args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn compare_args_parse_flags_and_paths() {
        let o = parse_compare_args(args(&["a.json", "--gpu", "--threshold", "2.5", "b.json"]))
            .unwrap()
            .unwrap();
        assert_eq!((o.base, o.new), ("a.json".into(), "b.json".into()));
        assert!(o.gpu && !o.force && !o.markdown);
        assert_eq!((o.threshold_pct, o.noise_floor_ms), (2.5, 0.05));
    }

    #[test]
    fn compare_args_parse_markdown_flag() {
        let o = parse_compare_args(args(&["a.json", "b.json", "--markdown"]))
            .unwrap()
            .unwrap();
        assert!(o.markdown);
    }

    #[test]
    fn compare_args_reject_bad_input() {
        assert!(parse_compare_args(args(&["only-one"])).is_err());
        assert!(parse_compare_args(args(&["a", "b", "--threshold", "x"])).is_err());
        assert!(parse_compare_args(args(&["a", "b", "--bogus"])).is_err());
    }

    #[test]
    fn doctor_args_parse_flags() {
        let o = parse_doctor_args(args(&[
            "--json",
            "--verbose",
            "--manifest-path",
            "x/Cargo.toml",
        ]))
        .unwrap()
        .unwrap();
        assert!(o.json && o.verbose);
        assert_eq!(o.manifest_path, Some("x/Cargo.toml".into()));
        assert!(parse_doctor_args(args(&["--manifest-path"])).is_err());
        assert!(parse_doctor_args(args(&["--bogus"])).is_err());
    }

    #[test]
    fn init_args_parse_flags_and_defaults() {
        let o = parse_init_args(args(&[])).unwrap().unwrap();
        assert_eq!((o.name.as_str(), o.dry_run), ("frame", false));
        assert!(o.package.is_none() && o.manifest_path.is_none());
        let o = parse_init_args(args(&[
            "-p",
            "app",
            "--name",
            "hot",
            "--dry-run",
            "--manifest-path",
            "x/Cargo.toml",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(o.package.as_deref(), Some("app"));
        assert_eq!((o.name.as_str(), o.dry_run), ("hot", true));
        assert_eq!(o.manifest_path, Some("x/Cargo.toml".into()));
        assert!(parse_init_args(args(&["--name"])).is_err());
        assert!(parse_init_args(args(&["--bogus"])).is_err());
    }

    #[test]
    fn help_flags_succeed_for_every_command() {
        for cmd in [
            &["--help"][..],
            &["-h"],
            &["report", "-h"],
            &["compare", "--help"],
            &["doctor", "-h"],
            &["init", "--help"],
        ] {
            assert_eq!(dispatch(args(cmd)), Ok(0), "{cmd:?}");
        }
        assert!(dispatch(args(&[])).is_err());
    }
}
