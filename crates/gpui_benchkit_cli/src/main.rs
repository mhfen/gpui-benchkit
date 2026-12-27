mod criterion;
mod report;
mod results;
mod stderr;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: gpui-benchkit report [--target DIR] [--log FILE] [--out FILE] [--allow-mixed] [--no-git]

  --allow-mixed  accept side files from different runs; per-scenario staleness is still
                 checked, but old criterion data newer than its own side file is reported as is";

fn parse_report_args(args: impl Iterator<Item = String>) -> Result<report::Options, String> {
    let mut opts = report::Options {
        target: PathBuf::from("target"),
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
            "--target" => opts.target = value("--target")?,
            "--log" => opts.log = Some(value("--log")?),
            "--out" => opts.out = Some(value("--out")?),
            "--allow-mixed" => opts.allow_mixed = true,
            "--no-git" => opts.no_git = true,
            "--help" | "-h" => return Err(USAGE.to_string()),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    Ok(opts)
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let result = match args.next().as_deref() {
        Some("report") => parse_report_args(args).and_then(|o| report::run(&o)),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(code as u8),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}
