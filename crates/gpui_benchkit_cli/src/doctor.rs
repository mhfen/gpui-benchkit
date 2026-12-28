use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use serde_json::{json, Value};

const CRATES: [&str; 2] = ["gpui", "gpui_platform"];

/// Dev-only features whose absence in the shipped binary fails silently, with the consequence.
const SILENT_FAILURE_FEATURES: [(&str, &str); 1] = [(
    "font-kit",
    "on macOS every glyph renders blank with no error",
)];

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub manifest_path: Option<PathBuf>,
    pub json: bool,
    pub verbose: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub id: &'static str,
    pub level: Level,
    pub package: String,
    pub message: String,
    pub fix: String,
    /// Features the finding is about, when it concerns specific ones.
    pub features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub has_bin: bool,
    /// `(dependency name, is a normal dependency)`; build deps are dropped.
    pub deps: Vec<(String, bool)>,
}

impl Package {
    fn depends_on(&self, krate: &str) -> bool {
        self.deps.iter().any(|(n, _)| n == krate)
    }

    fn depends_normally_on(&self, krate: &str) -> bool {
        self.deps.iter().any(|(n, normal)| n == krate && *normal)
    }
}

pub fn parse_metadata(text: &str) -> Result<Vec<Package>, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("parsing cargo metadata output: {e}"))?;
    let packages = v
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no `packages` array")?;
    packages
        .iter()
        .map(|p| {
            let name = p
                .get("name")
                .and_then(Value::as_str)
                .ok_or("package without a name in cargo metadata output")?;
            let has_bin = p
                .get("targets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|t| t.get("kind").and_then(Value::as_array))
                .flatten()
                .any(|k| k == "bin");
            let deps = p
                .get("dependencies")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|d| {
                    let name = d.get("name")?.as_str()?.to_string();
                    match d.get("kind").and_then(Value::as_str) {
                        None => Some((name, true)),
                        Some("dev") => Some((name, false)),
                        Some(_) => None,
                    }
                })
                .collect();
            Ok(Package {
                name: name.to_string(),
                has_bin,
                deps,
            })
        })
        .collect()
}

/// Features of `krate` listed as direct children of the root of `cargo tree -e features -i krate`.
pub fn parse_tree_features(tree: &str, krate: &str) -> BTreeSet<String> {
    let prefix = format!("{krate} feature \"");
    tree.lines()
        .filter_map(|l| {
            l.strip_prefix("├── ")
                .or_else(|| l.strip_prefix("└── "))?
                .strip_prefix(&prefix)?
                .split('"')
                .next()
        })
        .map(str::to_string)
        .collect()
}

/// Which feature sets to compute for a `cargo tree` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edges {
    Normal,
    WithDev,
}

pub fn font_source_finding(pkg: &Package, platform_features: &BTreeSet<String>) -> Option<Finding> {
    if platform_features.contains("font-kit") {
        return None;
    }
    Some(Finding {
        id: "font-source",
        level: Level::Error,
        package: pkg.name.clone(),
        message: "gpui_platform is built without the `font-kit` feature; on macOS the binary has \
                  no font source and every glyph renders blank with no error"
            .into(),
        fix: "add `features = [\"font-kit\"]` to the gpui_platform dependency".into(),
        features: Vec::new(),
    })
}

pub fn feature_split_findings(
    pkg: &Package,
    krate: &str,
    normal: &BTreeSet<String>,
    with_dev: &BTreeSet<String>,
    verbose: bool,
) -> Vec<Finding> {
    let only: Vec<String> = with_dev.difference(normal).cloned().collect();
    let mut findings = Vec::new();
    for (feature, consequence) in SILENT_FAILURE_FEATURES {
        if !only.iter().any(|f| f == feature) {
            continue;
        }
        findings.push(Finding {
            id: "feature-split",
            level: Level::Warn,
            package: pkg.name.clone(),
            message: format!(
                "{krate} feature `{feature}` is enabled only for tests/benches; tests pass \
                 while the shipped binary lacks it ({consequence})"
            ),
            fix: format!("add `features = [\"{feature}\"]` to the normal {krate} dependency"),
            features: vec![feature.to_string()],
        });
    }
    if verbose && !only.is_empty() {
        findings.push(Finding {
            id: "feature-split",
            level: Level::Info,
            package: pkg.name.clone(),
            message: format!(
                "{krate} features enabled only for tests/benches: {}",
                only.join(", ")
            ),
            fix: String::new(),
            features: only,
        });
    }
    findings
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeError {
    /// The crate is not in the package's dependency graph for the host target.
    NotADependency,
    Failed(String),
}

impl From<TreeError> for String {
    fn from(e: TreeError) -> String {
        match e {
            TreeError::NotADependency => "crate is not a dependency".to_string(),
            TreeError::Failed(m) => m,
        }
    }
}

pub fn classify_tree_failure(stderr: &str) -> bool {
    stderr.contains("did not match any packages")
}

/// `tree` yields the `cargo tree` text for (package, crate, edges).
pub fn analyze(
    packages: &[Package],
    host: &str,
    check_font_source: bool,
    verbose: bool,
    mut tree: impl FnMut(&str, &str, Edges) -> Result<String, TreeError>,
) -> Result<Vec<Finding>, String> {
    let mut findings = Vec::new();
    let skip = |pkg: &Package, krate: &str| Finding {
        id: "skipped",
        level: Level::Info,
        package: pkg.name.clone(),
        message: format!("skipped {}: {krate} not a dependency on {host}", pkg.name),
        fix: String::new(),
        features: Vec::new(),
    };
    for pkg in packages {
        if check_font_source && pkg.has_bin && pkg.depends_normally_on("gpui_platform") {
            match tree(&pkg.name, "gpui_platform", Edges::Normal) {
                Ok(text) => {
                    let features = parse_tree_features(&text, "gpui_platform");
                    findings.extend(font_source_finding(pkg, &features));
                }
                Err(TreeError::NotADependency) => findings.push(skip(pkg, "gpui_platform")),
                Err(e) => return Err(e.into()),
            }
        }
        for krate in CRATES.into_iter().filter(|k| pkg.depends_on(k)) {
            let normal = if pkg.depends_normally_on(krate) {
                match tree(&pkg.name, krate, Edges::Normal) {
                    Ok(text) => parse_tree_features(&text, krate),
                    Err(TreeError::NotADependency) => BTreeSet::new(),
                    Err(e) => return Err(e.into()),
                }
            } else {
                BTreeSet::new()
            };
            match tree(&pkg.name, krate, Edges::WithDev) {
                Ok(text) => {
                    let with_dev = parse_tree_features(&text, krate);
                    findings.extend(feature_split_findings(
                        pkg, krate, &normal, &with_dev, verbose,
                    ));
                }
                Err(TreeError::NotADependency) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(findings)
}

fn run_cargo_raw(args: &[&str], manifest: Option<&PathBuf>) -> Result<String, (String, String)> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(&cargo);
    // Parsed output must be plain text even when the caller forces color (common in CI).
    cmd.env("CARGO_TERM_COLOR", "never").args(args);
    if let Some(m) = manifest {
        cmd.arg("--manifest-path").arg(m);
    }
    let out = cmd.output().map_err(|e| {
        (
            format!("running `{cargo} {}`: {e}", args.join(" ")),
            String::new(),
        )
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
        return Err((
            format!("`cargo {}` failed:\n{stderr}", args.join(" ")),
            stderr,
        ));
    }
    String::from_utf8(out.stdout)
        .map_err(|e| (format!("cargo output is not UTF-8: {e}"), String::new()))
}

fn run_cargo(args: &[&str], manifest: Option<&PathBuf>) -> Result<String, String> {
    run_cargo_raw(args, manifest).map_err(|(message, _)| message)
}

fn host_triple() -> Result<String, String> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let out = Command::new(&rustc)
        .arg("-vV")
        .output()
        .map_err(|e| format!("running `{rustc} -vV`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`rustc -vV` failed:\n{}",
            String::from_utf8_lossy(&out.stderr).trim_end()
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .map(str::to_string)
        .ok_or_else(|| "`rustc -vV` printed no host triple".to_string())
}

pub fn render_json(findings: &[Finding], skipped: &[String]) -> String {
    let items: Vec<Value> = findings
        .iter()
        .map(|f| {
            json!({
                "id": f.id,
                "level": f.level.as_str(),
                "package": f.package,
                "message": f.message,
                "fix": f.fix,
                "features": f.features,
            })
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&json!({ "findings": items, "skipped": skipped }))
        .expect("a serde_json::Value always serializes");
    text.push('\n');
    text
}

pub fn render_text(findings: &[Finding], skipped: &[String]) -> String {
    let mut out = String::new();
    for f in findings {
        out.push_str(&format!(
            "{} [{}] {}: {}\n",
            f.level.as_str(),
            f.id,
            f.package,
            f.message
        ));
        if !f.fix.is_empty() {
            out.push_str(&format!("  fix: {}\n", f.fix));
        }
    }
    for s in skipped {
        out.push_str(&format!("skipped: {s}\n"));
    }
    if findings.is_empty() {
        out.push_str("no findings\n");
    }
    out
}

pub fn run(opts: &Options) -> Result<i32, String> {
    let manifest = opts.manifest_path.as_ref();
    let metadata = run_cargo(
        &["metadata", "--format-version", "1", "--no-deps"],
        manifest,
    )?;
    let packages = parse_metadata(&metadata)?;
    let host = host_triple()?;
    let check_font_source = cfg!(target_os = "macos");
    let mut skipped = Vec::new();
    if !check_font_source {
        skipped.push("font-source: only checked on macOS hosts".to_string());
    }
    let findings = analyze(
        &packages,
        &host,
        check_font_source,
        opts.verbose,
        |pkg, krate, edges| {
            let edge_kinds = match edges {
                Edges::Normal => "normal,features",
                Edges::WithDev => "normal,dev,features",
            };
            run_cargo_raw(
                &[
                    "tree", "-p", pkg, "-e", edge_kinds, "-i", krate, "--target", &host,
                ],
                manifest,
            )
            .map_err(|(message, stderr)| {
                if classify_tree_failure(&stderr) {
                    TreeError::NotADependency
                } else {
                    TreeError::Failed(message)
                }
            })
        },
    )?;
    if opts.json {
        print!("{}", render_json(&findings, &skipped));
    } else {
        print!("{}", render_text(&findings, &skipped));
    }
    Ok(i32::from(findings.iter().any(|f| f.level == Level::Error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn captured(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/doctor/captured")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn analyze_fixture(case: &str) -> Vec<Finding> {
        analyze_fixture_with(case, true, false)
    }

    fn analyze_fixture_with(case: &str, font_source: bool, verbose: bool) -> Vec<Finding> {
        let packages = parse_metadata(&captured(&format!("{case}.metadata.json"))).unwrap();
        analyze(
            &packages,
            "host",
            font_source,
            verbose,
            |_, krate, edges| {
                let kind = match edges {
                    Edges::Normal => "normal",
                    Edges::WithDev => "dev",
                };
                Ok(captured(&format!("{case}.{krate}.{kind}.txt")))
            },
        )
        .unwrap()
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_metadata_packages_bins_and_dep_kinds() {
        let pkgs = parse_metadata(&captured("ok.metadata.json")).unwrap();
        assert_eq!(pkgs.len(), 1);
        assert_eq!(pkgs[0].name, "doctor_fixture_ok");
        assert!(pkgs[0].has_bin);
        assert!(pkgs[0].depends_normally_on("gpui_platform"));
        assert!(pkgs[0].depends_on("gpui"));
    }

    #[test]
    fn metadata_rejects_garbage() {
        assert!(parse_metadata("not json").is_err());
        assert!(parse_metadata("{}").is_err());
    }

    #[test]
    fn tree_features_read_only_root_children() {
        let normal = parse_tree_features(
            &captured("missing_font_kit.gpui_platform.normal.txt"),
            "gpui_platform",
        );
        assert_eq!(normal, set(&["default", "image", "multithreaded"]));
        let dev = parse_tree_features(
            &captured("missing_font_kit.gpui_platform.dev.txt"),
            "gpui_platform",
        );
        assert!(dev.contains("font-kit") && dev.contains("test-support"));
    }

    #[test]
    fn doctor_flags_missing_font_kit() {
        let findings = analyze_fixture("missing_font_kit");
        let errors: Vec<_> = findings
            .iter()
            .filter(|f| f.level == Level::Error)
            .collect();
        assert_eq!(errors.len(), 1, "{findings:?}");
        assert_eq!(errors[0].id, "font-source");
        assert_eq!(errors[0].package, "doctor_fixture_missing_font_kit");
        assert!(errors[0].fix.contains("features = [\"font-kit\"]"));
    }

    #[test]
    fn doctor_ok_has_no_errors() {
        let findings = analyze_fixture("ok");
        assert!(
            findings.iter().all(|f| f.level != Level::Error),
            "{findings:?}"
        );
    }

    #[test]
    fn feature_split_warns_on_dev_only_font_kit() {
        let findings = analyze_fixture("missing_font_kit");
        let warns: Vec<_> = findings.iter().filter(|f| f.level == Level::Warn).collect();
        assert_eq!(warns.len(), 1, "{findings:?}");
        assert_eq!(warns[0].id, "feature-split");
        assert_eq!(warns[0].features, ["font-kit"]);
        assert!(warns[0].message.contains("blank"), "{}", warns[0].message);
        assert!(warns[0].fix.contains("font-kit"), "{}", warns[0].fix);
    }

    #[test]
    fn ok_fixture_has_no_warnings_or_errors() {
        let findings = analyze_fixture("ok");
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn verbose_lists_all_dev_only_features_as_info() {
        let quiet = analyze_fixture_with("ok", true, false);
        assert!(quiet.iter().all(|f| f.level != Level::Info));
        let findings = analyze_fixture_with("ok", true, true);
        let info = findings
            .iter()
            .find(|f| f.level == Level::Info && f.package == "doctor_fixture_ok")
            .expect("info finding");
        assert!(info.features.iter().any(|f| f == "test-support"));
        assert!(!info.features.iter().any(|f| f == "font-kit"));
        assert!(findings.iter().all(|f| f.level == Level::Info));
    }

    #[test]
    fn missing_dependency_for_host_is_skipped_not_fatal() {
        let packages = parse_metadata(&captured("ok.metadata.json")).unwrap();
        let findings = analyze(
            &packages,
            "x86_64-unknown-linux-gnu",
            true,
            false,
            |_, _, _| Err(TreeError::NotADependency),
        )
        .unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].level, Level::Info);
        assert_eq!(
            findings[0].message,
            "skipped doctor_fixture_ok: gpui_platform not a dependency on x86_64-unknown-linux-gnu"
        );
    }

    #[test]
    fn other_tree_failures_stay_fatal() {
        let packages = parse_metadata(&captured("ok.metadata.json")).unwrap();
        let err = analyze(&packages, "h", true, false, |_, _, _| {
            Err(TreeError::Failed("boom".into()))
        })
        .unwrap_err();
        assert_eq!(err, "boom");
    }

    #[test]
    fn classifies_cargo_tree_not_a_dependency_stderr() {
        assert!(classify_tree_failure(
            "error: package ID specification `gpui_platform` did not match any packages"
        ));
        assert!(!classify_tree_failure("error: failed to load manifest"));
    }

    #[test]
    fn font_source_skipped_when_not_checked() {
        let findings = analyze_fixture_with("missing_font_kit", false, false);
        assert!(findings.iter().all(|f| f.id != "font-source"));
    }

    #[test]
    fn render_json_has_schema_and_skips() {
        let f = analyze_fixture("missing_font_kit");
        let v: Value = serde_json::from_str(&render_json(
            &f,
            &["font-source: only checked on macOS hosts".into()],
        ))
        .unwrap();
        let first = &v["findings"][0];
        for key in ["id", "level", "package", "message", "fix", "features"] {
            assert!(first.get(key).is_some(), "missing {key}");
        }
        assert_eq!(v["skipped"][0], "font-source: only checked on macOS hosts");
    }

    #[test]
    fn render_text_reports_skips_and_clean_runs() {
        let text = render_text(&[], &["font-source: only checked on macOS hosts".into()]);
        assert!(text.contains("skipped: font-source"));
        assert!(text.contains("no findings"));
    }

    #[cfg(target_os = "macos")]
    fn run_fixture(name: &str) -> Result<i32, String> {
        run(&Options {
            manifest_path: Some(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/doctor")
                    .join(name)
                    .join("Cargo.toml"),
            ),
            json: true,
            verbose: false,
        })
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn end_to_end_missing_font_kit_exits_1() {
        assert_eq!(run_fixture("missing_font_kit"), Ok(1));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn end_to_end_ok_exits_0() {
        assert_eq!(run_fixture("ok"), Ok(0));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn end_to_end_bad_manifest_is_an_error() {
        let bad = run(&Options {
            manifest_path: Some("/nonexistent/Cargo.toml".into()),
            json: false,
            verbose: false,
        });
        assert!(bad.is_err());
    }
}
