use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Analysis {
    pub findings: Vec<Finding>,
    /// Normal-edge gpui_platform features per package that depends on it on this host.
    pub platform_features: BTreeMap<String, BTreeSet<String>>,
}

/// `tree` yields the `cargo tree` text for (package, crate, edges).
pub fn analyze(
    packages: &[Package],
    host: &str,
    check_font_source: bool,
    verbose: bool,
    mut tree: impl FnMut(&str, &str, Edges) -> Result<String, TreeError>,
) -> Result<Analysis, String> {
    let mut findings = Vec::new();
    let mut platform_features = BTreeMap::new();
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
                    Ok(text) => {
                        let features = parse_tree_features(&text, krate);
                        if krate == "gpui_platform" {
                            platform_features.insert(pkg.name.clone(), features.clone());
                        }
                        features
                    }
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
    Ok(Analysis {
        findings,
        platform_features,
    })
}

const SYSTEM_PACKAGE: &str = "system";

const LOADER_DIRS: [&str; 10] = [
    "/usr/lib",
    "/usr/lib64",
    "/lib",
    "/lib64",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/lib/x86_64-linux-gnu",
    "/lib/aarch64-linux-gnu",
    "/usr/local/lib",
    "/usr/local/lib64",
];

/// Substring of an ICD manifest file name, and the driver it names.
const KNOWN_ICDS: [(&str, &str); 6] = [
    ("lvp_icd", "lavapipe (software)"),
    ("intel", "intel"),
    ("radeon", "radv (amd)"),
    ("nvidia", "nvidia"),
    ("virtio", "venus (virtio-gpu)"),
    ("freedreno", "turnip (adreno)"),
];

const BACKENDS: [&str; 2] = ["x11", "wayland"];

/// System libraries gpui_platform 0.3.0 links on Linux: pkg-config module, Debian package, the
/// backend feature that needs it (`None`: any backend) and the crate that links it.
/// x11rb and wayland-sys (dlopen) link nothing at build time; freetype-sys falls back to bundled.
const SYSTEM_LIBS: [(&str, &str, Option<&str>, &str); 3] = [
    // xkbcommon: `#[link(name = "xkbcommon")]`
    ("xkbcommon", "libxkbcommon-dev", None, "xkbcommon"),
    // yeslogic-fontconfig-sys (via zed-font-kit): build.rs pkg-config probe
    (
        "fontconfig",
        "libfontconfig1-dev",
        None,
        "yeslogic-fontconfig-sys",
    ),
    // xkbcommon `x11` feature: `#[link(name = "xkbcommon-x11")]`
    (
        "xkbcommon-x11",
        "libxkbcommon-x11-dev",
        Some("x11"),
        "xkbcommon",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PkgConfig {
    Present,
    Absent,
    /// pkg-config could not be run; carries why.
    Unavailable(String),
}

/// The machine facts the Linux checks read, injectable so the checks are testable anywhere.
pub trait Probe {
    fn env(&self, key: &str) -> Option<String>;
    fn is_file(&self, path: &Path) -> bool;
    fn read_to_string(&self, path: &Path) -> io::Result<String>;
    fn list_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>>;
    fn pkg_config(&self, module: &str) -> PkgConfig;
}

pub struct SystemProbe;

impl Probe for SystemProbe {
    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        std::fs::read_dir(path)?
            .map(|e| e.map(|e| e.path()))
            .collect()
    }

    fn pkg_config(&self, module: &str) -> PkgConfig {
        match Command::new("pkg-config")
            .arg("--exists")
            .arg(module)
            .status()
        {
            Ok(s) if s.success() => PkgConfig::Present,
            Ok(_) => PkgConfig::Absent,
            Err(e) => PkgConfig::Unavailable(format!("running `pkg-config`: {e}")),
        }
    }
}

pub fn is_linux_host(host: &str) -> bool {
    host.contains("-linux-")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Icds {
    /// Manifests that are regular files with a non-empty `ICD.library_path`.
    pub manifests: Vec<PathBuf>,
    /// Why a candidate was rejected or a search location could not be read.
    pub problems: Vec<String>,
}

impl Icds {
    fn problem(&mut self, message: String) {
        if !self.problems.contains(&message) {
            self.problems.push(message);
        }
    }

    fn add_manifest(&mut self, probe: &dyn Probe, path: &Path) {
        if self.manifests.iter().any(|m| m == path) {
            return;
        }
        let checked = probe
            .read_to_string(path)
            .map_err(|e| format!("unreadable: {e}"))
            .and_then(|text| check_manifest(&text));
        match checked {
            Ok(()) => self.manifests.push(path.to_path_buf()),
            Err(why) => self.problem(format!(
                "{} is not a usable ICD manifest ({why})",
                path.display()
            )),
        }
    }

    /// `*.json` regular files of `dir`; a missing dir is skipped silently when `quiet_missing`.
    fn add_dir(&mut self, probe: &dyn Probe, dir: &Path, quiet_missing: bool) -> bool {
        match probe.list_dir(dir) {
            Ok(entries) => {
                for entry in entries
                    .iter()
                    .filter(|p| p.extension().is_some_and(|e| e == "json") && probe.is_file(p))
                {
                    self.add_manifest(probe, entry);
                }
                true
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && quiet_missing => true,
            Err(e) => {
                self.problem(format!("could not read {}: {e}", dir.display()));
                false
            }
        }
    }
}

fn check_manifest(text: &str) -> Result<(), String> {
    let manifest: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    match manifest
        .pointer("/ICD/library_path")
        .and_then(Value::as_str)
    {
        Some(path) if !path.is_empty() => Ok(()),
        _ => Err("no `ICD.library_path`".into()),
    }
}

fn path_list(value: &str) -> impl Iterator<Item = PathBuf> + '_ {
    value
        .split(':')
        .filter(|e| !e.is_empty())
        .map(PathBuf::from)
}

/// The loader's default search: `$XDG_CONFIG_HOME` (~/.config) and `$XDG_CONFIG_DIRS` (/etc/xdg),
/// `/etc`, then `$XDG_DATA_HOME` (~/.local/share) and `$XDG_DATA_DIRS` (/usr/local/share:/usr/share),
/// each plus `vulkan/icd.d` (Vulkan-Loader docs, LoaderDriverInterface).
pub fn default_icd_dirs(probe: &dyn Probe) -> Vec<PathBuf> {
    let home = probe.env("HOME").map(PathBuf::from);
    let user_dir = |var: &str, under_home: &str| {
        probe
            .env(var)
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(under_home)))
    };
    let system_dirs = |var: &str, default: &str| -> Vec<PathBuf> {
        path_list(&probe.env(var).unwrap_or_else(|| default.into())).collect()
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    roots.extend(user_dir("XDG_CONFIG_HOME", ".config"));
    roots.extend(system_dirs("XDG_CONFIG_DIRS", "/etc/xdg"));
    roots.push("/etc".into());
    roots.extend(user_dir("XDG_DATA_HOME", ".local/share"));
    roots.extend(system_dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in roots.into_iter().map(|r| r.join("vulkan/icd.d")) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// `VK_DRIVER_FILES` (or legacy `VK_ICD_FILENAMES`) replaces the search; otherwise
/// `VK_ADD_DRIVER_FILES` entries join the default dirs. Entries are manifest files or dirs.
pub fn find_icds(probe: &dyn Probe) -> Icds {
    let mut icds = Icds::default();
    let overridden = ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"]
        .into_iter()
        .find_map(|k| probe.env(k).map(|v| (k, v)));
    let (var, entries) = match overridden {
        Some((var, value)) => (var, path_list(&value).collect::<Vec<_>>()),
        None => {
            for dir in default_icd_dirs(probe) {
                icds.add_dir(probe, &dir, true);
            }
            let added = probe.env("VK_ADD_DRIVER_FILES").unwrap_or_default();
            ("VK_ADD_DRIVER_FILES", path_list(&added).collect())
        }
    };
    for entry in entries {
        if probe.is_file(&entry) {
            icds.add_manifest(probe, &entry);
            continue;
        }
        let before = icds.manifests.len();
        if icds.add_dir(probe, &entry, false) && icds.manifests.len() == before {
            icds.problem(format!(
                "{var} entry {} has no usable ICD manifest",
                entry.display()
            ));
        }
    }
    icds
}

pub fn icd_label(manifest: &Path) -> String {
    let name = manifest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let driver = KNOWN_ICDS
        .iter()
        .find(|(needle, _)| name.contains(needle))
        .map_or_else(
            || name.trim_end_matches(".json").to_string(),
            |(_, d)| d.to_string(),
        );
    format!("{driver} ({})", manifest.display())
}

pub fn find_loader(probe: &dyn Probe) -> Option<PathBuf> {
    let from_env: Vec<PathBuf> = probe
        .env("LD_LIBRARY_PATH")
        .map(|v| {
            v.split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    from_env
        .into_iter()
        .chain(LOADER_DIRS.iter().map(PathBuf::from))
        .map(|d| d.join("libvulkan.so.1"))
        .find(|p| probe.is_file(p))
}

fn system_finding(id: &'static str, level: Level, message: String, fix: String) -> Finding {
    Finding {
        id,
        level,
        package: SYSTEM_PACKAGE.into(),
        message,
        fix,
        features: Vec::new(),
    }
}

const VULKAN_FALLBACK: &str =
    "gpui falls back to OpenGL/EGL, which may be slower or unavailable headless";

pub fn vulkan_findings(probe: &dyn Probe, verbose: bool) -> Vec<Finding> {
    let mut findings = Vec::new();
    let icds = find_icds(probe);
    if icds.manifests.is_empty() {
        let mut message = format!("no Vulkan driver (ICD) found; {VULKAN_FALLBACK}");
        for problem in &icds.problems {
            message.push_str(&format!("; {problem}"));
        }
        findings.push(system_finding(
            "vulkan-icd",
            Level::Warn,
            message,
            "for headless CI install `mesa-vulkan-drivers` (lavapipe); otherwise your GPU \
             vendor's Vulkan driver"
                .into(),
        ));
    } else if verbose {
        let labels: Vec<String> = icds.manifests.iter().map(|m| icd_label(m)).collect();
        let mut message = format!("Vulkan ICDs: {}", labels.join(", "));
        for problem in &icds.problems {
            message.push_str(&format!("; ignored: {problem}"));
        }
        findings.push(system_finding(
            "vulkan-icd",
            Level::Info,
            message,
            String::new(),
        ));
    }
    match find_loader(probe) {
        None => findings.push(system_finding(
            "vulkan-loader",
            Level::Warn,
            format!("libvulkan.so.1 not found in the standard library dirs or LD_LIBRARY_PATH; {VULKAN_FALLBACK}"),
            "install the Vulkan loader (`libvulkan1` on Debian/Ubuntu, `vulkan-loader` on Fedora)"
                .into(),
        )),
        Some(path) if verbose => findings.push(system_finding(
            "vulkan-loader",
            Level::Info,
            format!("Vulkan loader: {}", path.display()),
            String::new(),
        )),
        Some(_) => {}
    }
    findings
}

/// `tool_unavailable` receives why pkg-config could not be run, once per run.
pub fn display_findings(
    pkg: &Package,
    platform_features: &BTreeSet<String>,
    probe: &dyn Probe,
    verbose: bool,
    tool_unavailable: &mut Option<String>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let finding = |id, level, message: String, fix: String, features: Vec<String>| Finding {
        id,
        level,
        package: pkg.name.clone(),
        message,
        fix,
        features,
    };
    let enabled: Vec<&str> = BACKENDS
        .into_iter()
        .filter(|f| platform_features.contains(*f))
        .collect();
    let sessions: Vec<&str> = [("wayland", "WAYLAND_DISPLAY"), ("x11", "DISPLAY")]
        .into_iter()
        .filter(|(_, var)| probe.env(var).is_some())
        .map(|(f, _)| f)
        .collect();
    if enabled.is_empty() {
        findings.push(finding(
            "display-backend",
            Level::Warn,
            "gpui_platform has neither the `x11` nor the `wayland` feature; on Linux windows \
             cannot open (headless benches still run)"
                .into(),
            "add `features = [\"x11\", \"wayland\"]` to the gpui_platform dependency".into(),
            Vec::new(),
        ));
        return findings;
    }
    // XWayland sets DISPLAY inside a Wayland session, so one matching backend is enough.
    let unmatched: Vec<&str> = sessions
        .iter()
        .copied()
        .filter(|s| !enabled.contains(s))
        .collect();
    if !sessions.is_empty() && unmatched.len() == sessions.len() {
        let missing = unmatched.join(", ");
        findings.push(finding(
            "display-backend",
            Level::Warn,
            format!(
                "this session needs gpui_platform feature `{missing}`, but only {} enabled; \
                 windows cannot open here",
                enabled.join(", ")
            ),
            format!(
                "add `features = [\"{}\"]` to the gpui_platform dependency",
                unmatched[0]
            ),
            unmatched.iter().map(|s| s.to_string()).collect(),
        ));
    } else if verbose {
        findings.push(finding(
            "display-backend",
            Level::Info,
            format!(
                "gpui_platform display backends: {}; sessions: {}",
                enabled.join(", "),
                if sessions.is_empty() {
                    "none".into()
                } else {
                    sessions.join(", ")
                }
            ),
            String::new(),
            enabled.iter().map(|s| s.to_string()).collect(),
        ));
    }
    let mut missing = Vec::new();
    let needed = SYSTEM_LIBS
        .iter()
        .filter(|(_, _, backend, _)| backend.is_none_or(|b| enabled.contains(&b)));
    for (module, deb, _, krate) in needed {
        if tool_unavailable.is_some() {
            break;
        }
        match probe.pkg_config(module) {
            PkgConfig::Present => {}
            PkgConfig::Absent => missing.push((*module, *deb, *krate)),
            PkgConfig::Unavailable(why) => *tool_unavailable = Some(why),
        }
    }
    if missing.is_empty() {
        return findings;
    }
    let modules: Vec<String> = missing
        .iter()
        .map(|(m, _, c)| format!("{m} ({c})"))
        .collect();
    let debs: Vec<&str> = missing.iter().map(|(_, d, _)| *d).collect();
    findings.push(finding(
        "display-libs",
        Level::Warn,
        format!(
            "pkg-config cannot find {}; linking gpui_platform will likely fail",
            modules.join(", ")
        ),
        format!("install {} (Debian/Ubuntu)", debs.join(" ")),
        enabled.iter().map(|s| s.to_string()).collect(),
    ));
    findings
}

/// Vulkan plus display backend checks for each binary package with known gpui_platform features.
pub fn linux_findings(
    packages: &[Package],
    platform_features: &BTreeMap<String, BTreeSet<String>>,
    probe: &dyn Probe,
    verbose: bool,
) -> Vec<Finding> {
    let mut findings = vulkan_findings(probe, verbose);
    let mut tool_unavailable = None;
    for pkg in packages.iter().filter(|p| p.has_bin) {
        let Some(features) = platform_features.get(&pkg.name) else {
            continue;
        };
        findings.extend(display_findings(
            pkg,
            features,
            probe,
            verbose,
            &mut tool_unavailable,
        ));
    }
    if let Some(why) = tool_unavailable {
        findings.push(system_finding(
            "pkg-config",
            Level::Info,
            format!("system libraries for display backends not checked: {why}"),
            "install `pkg-config`".into(),
        ));
    }
    findings
}

pub(crate) fn run_cargo_raw(
    args: &[&str],
    manifest: Option<&PathBuf>,
    cwd: Option<&Path>,
) -> Result<String, (String, String)> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(&cargo);
    // Parsed output must be plain text even when the caller forces color (common in CI).
    cmd.env("CARGO_TERM_COLOR", "never").args(args);
    if let Some(m) = manifest {
        cmd.arg("--manifest-path").arg(m);
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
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
    run_cargo_raw(args, manifest, None).map_err(|(message, _)| message)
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
    let linux = is_linux_host(&host);
    if !linux {
        skipped.push("linux checks (vulkan, display): skipped (not Linux)".to_string());
    }
    let tree = |pkg: &str, krate: &str, edges: Edges| {
        let edge_kinds = match edges {
            Edges::Normal => "normal,features",
            Edges::WithDev => "normal,dev,features",
        };
        run_cargo_raw(
            &[
                "tree", "-p", pkg, "-e", edge_kinds, "-i", krate, "--target", &host,
            ],
            manifest,
            None,
        )
        .map_err(|(message, stderr)| {
            if classify_tree_failure(&stderr) {
                TreeError::NotADependency
            } else {
                TreeError::Failed(message)
            }
        })
    };
    let Analysis {
        mut findings,
        platform_features,
    } = analyze(&packages, &host, check_font_source, opts.verbose, tree)?;
    if linux {
        findings.extend(linux_findings(
            &packages,
            &platform_features,
            &SystemProbe,
            opts.verbose,
        ));
    }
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
        .findings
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
        .unwrap()
        .findings;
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

    const MANIFEST: &str = r#"{"file_format_version": "1.0.0", "ICD": {"library_path": "libvulkan_x.so", "api_version": "1.3.0"}}"#;

    #[derive(Default)]
    struct FakeProbe {
        env: std::collections::HashMap<String, String>,
        files: std::collections::HashMap<PathBuf, String>,
        dirs: std::collections::HashMap<PathBuf, io::Result<Vec<PathBuf>>>,
        modules: BTreeSet<String>,
        pkg_config_error: Option<String>,
        pkg_config_calls: std::cell::RefCell<Vec<String>>,
    }

    impl FakeProbe {
        fn env(mut self, k: &str, v: &str) -> Self {
            self.env.insert(k.into(), v.into());
            self
        }

        fn file(self, p: &str) -> Self {
            self.file_with(p, MANIFEST)
        }

        fn file_with(mut self, p: &str, content: &str) -> Self {
            self.files.insert(p.into(), content.into());
            self
        }

        /// A directory whose entries are valid manifest files.
        fn dir(mut self, d: &str, entries: &[&str]) -> Self {
            for e in entries {
                self.files
                    .entry(Path::new(d).join(e))
                    .or_insert_with(|| MANIFEST.into());
            }
            self.listing(d, entries)
        }

        /// A directory listing whose entries are not registered as files.
        fn listing(mut self, d: &str, entries: &[&str]) -> Self {
            let paths = entries.iter().map(|e| Path::new(d).join(e)).collect();
            self.dirs.insert(d.into(), Ok(paths));
            self
        }

        fn module(mut self, m: &str) -> Self {
            self.modules.insert(m.into());
            self
        }

        fn all_modules(self) -> Self {
            self.module("xkbcommon-x11")
                .module("fontconfig")
                .module("xkbcommon")
        }
    }

    impl Probe for FakeProbe {
        fn env(&self, key: &str) -> Option<String> {
            self.env.get(key).cloned()
        }

        fn is_file(&self, path: &Path) -> bool {
            self.files.contains_key(path)
        }

        fn read_to_string(&self, path: &Path) -> io::Result<String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| io::ErrorKind::NotFound.into())
        }

        fn list_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
            match self.dirs.get(path) {
                Some(Ok(v)) => Ok(v.clone()),
                Some(Err(e)) => Err(io::Error::new(e.kind(), e.to_string())),
                None => Err(io::ErrorKind::NotFound.into()),
            }
        }

        fn pkg_config(&self, module: &str) -> PkgConfig {
            self.pkg_config_calls.borrow_mut().push(module.into());
            if let Some(why) = &self.pkg_config_error {
                return PkgConfig::Unavailable(why.clone());
            }
            if self.modules.contains(module) {
                PkgConfig::Present
            } else {
                PkgConfig::Absent
            }
        }
    }

    const LOADER: &str = "/usr/lib/x86_64-linux-gnu/libvulkan.so.1";

    fn healthy() -> FakeProbe {
        FakeProbe::default()
            .dir(
                "/usr/share/vulkan/icd.d",
                &["lvp_icd.x86_64.json", "README"],
            )
            .file(LOADER)
    }

    fn gui_pkg() -> Package {
        Package {
            name: "app".into(),
            has_bin: true,
            deps: vec![("gpui_platform".into(), true)],
        }
    }

    fn display(features: &[&str], probe: &FakeProbe) -> Vec<Finding> {
        display_findings(&gui_pkg(), &set(features), probe, false, &mut None)
    }

    #[test]
    fn linux_host_is_detected_from_the_triple() {
        assert!(is_linux_host("x86_64-unknown-linux-gnu"));
        assert!(is_linux_host("aarch64-unknown-linux-musl"));
        assert!(!is_linux_host("aarch64-apple-darwin"));
        assert!(!is_linux_host("x86_64-pc-windows-msvc"));
    }

    fn manifests(probe: &FakeProbe) -> Vec<String> {
        find_icds(probe)
            .manifests
            .iter()
            .map(|m| fixture_path(m.to_string_lossy().as_ref()))
            .collect()
    }

    // The fake Linux paths are displayed using the test host's separator.
    fn fixture_path(text: &str) -> String {
        text.replace(std::path::MAIN_SEPARATOR, "/")
    }

    #[test]
    fn healthy_vulkan_has_no_findings_quiet_and_names_icds_verbose() {
        assert!(vulkan_findings(&healthy(), false).is_empty());
        let verbose = vulkan_findings(&healthy(), true);
        assert!(
            verbose.iter().all(|f| f.level == Level::Info),
            "{verbose:?}"
        );
        let icd = verbose.iter().find(|f| f.id == "vulkan-icd").unwrap();
        assert!(icd.message.contains("lavapipe"), "{}", icd.message);
        assert!(fixture_path(&icd.message).contains("/usr/share/vulkan/icd.d/lvp_icd.x86_64.json"));
        assert!(!icd.message.contains("README"));
        let loader = verbose.iter().find(|f| f.id == "vulkan-loader").unwrap();
        assert!(fixture_path(&loader.message).contains(LOADER));
    }

    #[test]
    fn missing_icd_warns_about_the_gl_fallback_with_the_mesa_fix() {
        let probe = FakeProbe::default().file(LOADER);
        let findings = vulkan_findings(&probe, false);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "vulkan-icd");
        assert_eq!(findings[0].level, Level::Warn);
        assert!(findings[0].message.contains("falls back to OpenGL/EGL"));
        assert!(findings[0].message.contains("unavailable headless"));
        assert!(findings[0].fix.contains("headless CI"));
        assert!(findings[0].fix.contains("mesa-vulkan-drivers"));
    }

    #[test]
    fn missing_loader_warns_about_the_gl_fallback() {
        let probe = FakeProbe::default().dir("/usr/share/vulkan/icd.d", &["lvp_icd.x86_64.json"]);
        let findings = vulkan_findings(&probe, false);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "vulkan-loader");
        assert_eq!(findings[0].level, Level::Warn);
        assert!(findings[0].message.contains("falls back to OpenGL/EGL"));
        assert!(findings[0].fix.contains("libvulkan1"));
    }

    #[test]
    fn missing_vulkan_never_fails_the_run() {
        let findings = linux_findings(&[], &Default::default(), &FakeProbe::default(), false);
        let ids: Vec<_> = findings.iter().map(|f| f.id).collect();
        assert_eq!(ids, ["vulkan-icd", "vulkan-loader"]);
        assert!(findings
            .iter()
            .all(|f| f.package == "system" && f.level == Level::Warn));
    }

    #[test]
    fn default_search_follows_xdg_with_spec_defaults() {
        let probe = FakeProbe::default().env("HOME", "/home/u");
        let dirs: Vec<String> = default_icd_dirs(&probe)
            .iter()
            .map(|d| fixture_path(d.to_string_lossy().as_ref()))
            .collect();
        assert_eq!(
            dirs,
            [
                "/home/u/.config/vulkan/icd.d",
                "/etc/xdg/vulkan/icd.d",
                "/etc/vulkan/icd.d",
                "/home/u/.local/share/vulkan/icd.d",
                "/usr/local/share/vulkan/icd.d",
                "/usr/share/vulkan/icd.d",
            ]
        );
    }

    #[test]
    fn xdg_variables_replace_their_defaults() {
        let probe = FakeProbe::default()
            .env("HOME", "/home/u")
            .env("XDG_CONFIG_HOME", "/c")
            .env("XDG_CONFIG_DIRS", "/c1:/c2")
            .env("XDG_DATA_HOME", "/d")
            .env("XDG_DATA_DIRS", "/d1:/d2");
        let dirs: Vec<String> = default_icd_dirs(&probe)
            .iter()
            .map(|d| fixture_path(d.to_string_lossy().as_ref()))
            .collect();
        assert_eq!(
            dirs,
            [
                "/c/vulkan/icd.d",
                "/c1/vulkan/icd.d",
                "/c2/vulkan/icd.d",
                "/etc/vulkan/icd.d",
                "/d/vulkan/icd.d",
                "/d1/vulkan/icd.d",
                "/d2/vulkan/icd.d",
            ]
        );
    }

    #[test]
    fn icds_are_found_in_every_default_source() {
        for dir in [
            "/home/u/.config/vulkan/icd.d",
            "/etc/xdg/vulkan/icd.d",
            "/etc/vulkan/icd.d",
            "/home/u/.local/share/vulkan/icd.d",
            "/usr/local/share/vulkan/icd.d",
            "/usr/share/vulkan/icd.d",
        ] {
            let probe = FakeProbe::default()
                .env("HOME", "/home/u")
                .dir(dir, &["lvp_icd.json"]);
            assert_eq!(manifests(&probe), [format!("{dir}/lvp_icd.json")], "{dir}");
        }
    }

    #[test]
    fn icds_are_found_through_custom_xdg_dirs() {
        let probe = FakeProbe::default()
            .env("XDG_CONFIG_HOME", "/cfg")
            .env("XDG_DATA_DIRS", "/opt/share")
            .dir("/cfg/vulkan/icd.d", &["a.json"])
            .dir("/opt/share/vulkan/icd.d", &["b.json"])
            .dir("/usr/share/vulkan/icd.d", &["ignored.json"]);
        assert_eq!(
            manifests(&probe),
            ["/cfg/vulkan/icd.d/a.json", "/opt/share/vulkan/icd.d/b.json"]
        );
    }

    #[test]
    fn same_manifest_from_two_sources_counts_once() {
        let probe = FakeProbe::default()
            .env("XDG_DATA_DIRS", "/usr/share:/usr/share")
            .dir("/usr/share/vulkan/icd.d", &["a.json"]);
        assert_eq!(manifests(&probe).len(), 1);
    }

    #[test]
    fn icds_are_labeled_by_driver() {
        let probe = FakeProbe::default()
            .dir("/usr/share/vulkan/icd.d", &["intel_icd.x86_64.json"])
            .dir(
                "/etc/vulkan/icd.d",
                &["nvidia_icd.json", "weird_driver.json"],
            );
        let labels: Vec<String> = find_icds(&probe)
            .manifests
            .iter()
            .map(|m| icd_label(m))
            .collect();
        assert_eq!(labels.len(), 3);
        assert!(labels[0].starts_with("nvidia ("), "{labels:?}");
        assert!(labels[1].starts_with("weird_driver ("), "{labels:?}");
        assert!(labels[2].starts_with("intel ("), "{labels:?}");
    }

    #[test]
    fn driver_files_env_replaces_the_default_search() {
        let probe = healthy().env("VK_DRIVER_FILES", "/opt/icd/custom.json:/opt/icds");
        let icds = find_icds(&probe);
        assert!(icds.manifests.is_empty(), "{icds:?}");
        assert_eq!(icds.problems.len(), 2, "{icds:?}");
        let findings = vulkan_findings(&probe, false);
        assert!(
            findings[0].message.contains("/opt/icd/custom.json"),
            "{findings:?}"
        );

        let probe = healthy()
            .env("VK_DRIVER_FILES", "/opt/icd/radeon_icd.json")
            .file("/opt/icd/radeon_icd.json");
        assert_eq!(manifests(&probe), ["/opt/icd/radeon_icd.json"]);
    }

    #[test]
    fn driver_files_env_accepts_directories() {
        let probe = FakeProbe::default()
            .env("VK_DRIVER_FILES", "/opt/icds")
            .dir("/opt/icds", &["a.json", "notes.txt"]);
        assert_eq!(manifests(&probe), ["/opt/icds/a.json"]);
    }

    #[test]
    fn legacy_icd_filenames_replaces_and_driver_files_wins() {
        let probe = healthy()
            .env("VK_ICD_FILENAMES", "/a/old.json")
            .file("/a/old.json");
        assert_eq!(manifests(&probe), ["/a/old.json"]);

        let probe = probe
            .env("VK_DRIVER_FILES", "/a/new.json")
            .file("/a/new.json");
        assert_eq!(manifests(&probe), ["/a/new.json"]);
    }

    #[test]
    fn add_driver_files_joins_the_default_search() {
        let probe = healthy()
            .env("VK_ADD_DRIVER_FILES", "/extra/icd.json:/extra/dir")
            .file("/extra/icd.json")
            .dir("/extra/dir", &["more.json"]);
        assert_eq!(
            manifests(&probe),
            [
                "/usr/share/vulkan/icd.d/lvp_icd.x86_64.json",
                "/extra/icd.json",
                "/extra/dir/more.json",
            ]
        );
    }

    #[test]
    fn add_driver_files_alone_satisfies_the_check() {
        let probe = FakeProbe::default()
            .env("VK_ADD_DRIVER_FILES", "/extra/icd.json")
            .file("/extra/icd.json")
            .file(LOADER);
        assert!(vulkan_findings(&probe, false).is_empty());
    }

    #[test]
    fn add_driver_files_does_not_survive_a_replacing_override() {
        let probe = healthy()
            .env("VK_DRIVER_FILES", "/a/new.json")
            .env("VK_ADD_DRIVER_FILES", "/extra/icd.json")
            .file("/a/new.json")
            .file("/extra/icd.json");
        assert_eq!(manifests(&probe), ["/a/new.json"]);
    }

    #[test]
    fn non_manifest_files_do_not_count_and_are_named() {
        let probe = FakeProbe::default()
            .env("VK_DRIVER_FILES", "/etc/hosts")
            .file_with("/etc/hosts", "127.0.0.1 localhost\n")
            .file(LOADER);
        let icds = find_icds(&probe);
        assert!(icds.manifests.is_empty(), "{icds:?}");
        assert!(
            icds.problems[0].contains("/etc/hosts") && icds.problems[0].contains("invalid JSON"),
            "{icds:?}"
        );
        let findings = vulkan_findings(&probe, false);
        assert_eq!(findings[0].level, Level::Warn);
        assert!(findings[0].message.contains("/etc/hosts"), "{findings:?}");
    }

    #[test]
    fn json_without_library_path_does_not_count() {
        for body in [
            "{}",
            r#"{"ICD": {}}"#,
            r#"{"ICD": {"library_path": ""}}"#,
            r#"{"ICD": {"library_path": 3}}"#,
            r#"{"library_path": "lib.so"}"#,
        ] {
            let probe = FakeProbe::default()
                .env("VK_DRIVER_FILES", "/a/bad.json")
                .file_with("/a/bad.json", body);
            let icds = find_icds(&probe);
            assert!(icds.manifests.is_empty(), "{body}: {icds:?}");
            assert!(
                icds.problems[0].contains("ICD.library_path"),
                "{body}: {icds:?}"
            );
        }
    }

    #[test]
    fn directory_named_like_a_manifest_does_not_count() {
        let probe = FakeProbe::default()
            .listing("/usr/share/vulkan/icd.d", &["fake.json"])
            .file(LOADER);
        assert!(manifests(&probe).is_empty());

        let probe = FakeProbe::default()
            .env("VK_DRIVER_FILES", "/opt/fake.json")
            .listing("/opt/fake.json", &[])
            .file(LOADER);
        let icds = find_icds(&probe);
        assert!(icds.manifests.is_empty());
        assert!(icds.problems[0].contains("/opt/fake.json"), "{icds:?}");
    }

    #[test]
    fn invalid_manifest_beside_a_valid_one_is_listed_as_ignored_in_verbose() {
        let probe = healthy().file_with("/usr/share/vulkan/icd.d/broken.json", "{");
        let probe = probe.dir(
            "/usr/share/vulkan/icd.d",
            &["lvp_icd.x86_64.json", "broken.json"],
        );
        assert!(vulkan_findings(&probe, false).is_empty());
        let verbose = vulkan_findings(&probe, true);
        let icd = verbose.iter().find(|f| f.id == "vulkan-icd").unwrap();
        assert!(icd.message.contains("lavapipe"), "{}", icd.message);
        assert!(
            icd.message.contains("ignored") && icd.message.contains("broken.json"),
            "{}",
            icd.message
        );
    }

    #[test]
    fn unreadable_icd_dir_is_reported_not_swallowed() {
        let mut probe = FakeProbe::default().file(LOADER);
        probe.dirs.insert(
            "/usr/share/vulkan/icd.d".into(),
            Err(io::ErrorKind::PermissionDenied.into()),
        );
        let findings = vulkan_findings(&probe, false);
        assert!(
            fixture_path(&findings[0].message).contains("could not read /usr/share/vulkan/icd.d"),
            "{findings:?}"
        );
    }

    #[test]
    fn loader_is_found_through_ld_library_path() {
        let probe = healthy().env("LD_LIBRARY_PATH", "/opt/x:/opt/vk");
        assert_eq!(find_loader(&probe), Some(PathBuf::from(LOADER)));
        let probe = FakeProbe::default()
            .env("LD_LIBRARY_PATH", "/opt/x:/opt/vk")
            .file("/opt/vk/libvulkan.so.1");
        assert_eq!(find_loader(&probe), Some("/opt/vk/libvulkan.so.1".into()));
    }

    #[test]
    fn no_display_backend_warns_windows_cannot_open() {
        let findings = display(&["font-kit"], &FakeProbe::default().env("DISPLAY", ":0"));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "display-backend");
        assert_eq!(findings[0].level, Level::Warn);
        assert!(findings[0].message.contains("headless benches still run"));
        assert!(findings[0].fix.contains("x11") && findings[0].fix.contains("wayland"));
    }

    #[test]
    fn session_without_its_backend_warns() {
        let wayland_only = display(
            &["x11"],
            &FakeProbe::default()
                .env("WAYLAND_DISPLAY", "wayland-0")
                .all_modules(),
        );
        assert_eq!(wayland_only.len(), 1, "{wayland_only:?}");
        assert_eq!(wayland_only[0].features, ["wayland"]);
        assert!(wayland_only[0].fix.contains("wayland"));

        let x11_only = display(
            &["wayland"],
            &FakeProbe::default().env("DISPLAY", ":0").all_modules(),
        );
        assert_eq!(x11_only.len(), 1, "{x11_only:?}");
        assert_eq!(x11_only[0].features, ["x11"]);
    }

    #[test]
    fn xwayland_display_does_not_demand_x11_when_wayland_is_enabled() {
        let probe = FakeProbe::default()
            .env("WAYLAND_DISPLAY", "wayland-0")
            .env("DISPLAY", ":0")
            .all_modules();
        assert!(display(&["wayland"], &probe).is_empty());
        assert!(display(&["x11"], &probe).is_empty());
    }

    #[test]
    fn headless_session_with_a_backend_is_clean() {
        assert!(display(&["x11"], &FakeProbe::default().all_modules()).is_empty());
    }

    #[test]
    fn missing_libs_are_named_with_crate_and_debian_package() {
        let probe = FakeProbe::default().module("xkbcommon");
        let findings = display(&["x11"], &probe);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "display-libs");
        assert_eq!(findings[0].level, Level::Warn);
        let m = &findings[0].message;
        assert!(m.contains("fontconfig (yeslogic-fontconfig-sys)"), "{m}");
        assert!(m.contains("xkbcommon-x11 (xkbcommon)"), "{m}");
        assert!(findings[0].fix.contains("libfontconfig1-dev"));
        assert!(findings[0].fix.contains("libxkbcommon-x11-dev"));
        assert!(!findings[0].fix.contains("libxkbcommon-dev"));
    }

    #[test]
    fn wayland_needs_no_x11_libs_and_x11_needs_no_wayland_libs() {
        let probe = FakeProbe::default()
            .module("xkbcommon")
            .module("fontconfig");
        assert!(display(&["wayland"], &probe).is_empty());
        let findings = display(&["x11"], &probe);
        assert!(findings[0].message.contains("xkbcommon-x11"));
        assert!(!findings[0].message.contains("wayland"));
        assert!(!findings[0].message.contains("xcb"));
    }

    #[test]
    fn wayland_missing_libs_name_the_common_set() {
        let findings = display(&["wayland"], &FakeProbe::default());
        assert!(
            findings[0].fix.contains("libxkbcommon-dev")
                && findings[0].fix.contains("libfontconfig1-dev")
        );
        assert!(!findings[0].fix.contains("x11"));
    }

    fn x11_features() -> BTreeMap<String, BTreeSet<String>> {
        BTreeMap::from([("app".to_string(), set(&["x11"]))])
    }

    #[test]
    fn unavailable_pkg_config_is_noted_once_and_stops_querying() {
        let mut probe = healthy();
        probe.pkg_config_error = Some("running `pkg-config`: not found".into());
        let packages = [
            gui_pkg(),
            Package {
                name: "app2".into(),
                ..gui_pkg()
            },
        ];
        let mut features = x11_features();
        features.insert("app2".into(), set(&["x11"]));
        let findings = linux_findings(&packages, &features, &probe, false);
        let notes: Vec<_> = findings.iter().filter(|f| f.id == "pkg-config").collect();
        assert_eq!(notes.len(), 1, "{findings:?}");
        assert_eq!(notes[0].level, Level::Info);
        assert!(notes[0].message.contains("not found"));
        assert_eq!(probe.pkg_config_calls.borrow().len(), 1);
        assert!(
            findings.iter().all(|f| f.level != Level::Error),
            "{findings:?}"
        );
    }

    #[test]
    fn verbose_reports_backends_and_sessions() {
        let probe = FakeProbe::default().env("DISPLAY", ":0").all_modules();
        let findings = display_findings(
            &gui_pkg(),
            &set(&["x11", "wayland"]),
            &probe,
            true,
            &mut None,
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].level, Level::Info);
        assert!(
            findings[0].message.contains("x11, wayland"),
            "{}",
            findings[0].message
        );
        assert!(
            findings[0].message.contains("sessions: x11"),
            "{}",
            findings[0].message
        );
    }

    #[test]
    fn linux_findings_checks_only_gui_bins_with_known_features() {
        let lib = Package {
            name: "lib".into(),
            has_bin: false,
            deps: gui_pkg().deps,
        };
        let other_bin = Package {
            name: "other".into(),
            ..gui_pkg()
        };
        let features = BTreeMap::from([
            ("app".to_string(), set(&["font-kit"])),
            ("lib".to_string(), set(&["font-kit"])),
        ]);
        let findings = linux_findings(
            &[lib, gui_pkg(), other_bin],
            &features,
            &healthy().all_modules(),
            false,
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "display-backend");
        assert_eq!(findings[0].package, "app");
    }

    #[test]
    fn analyze_collects_normal_platform_features_without_extra_tree_calls() {
        let packages = parse_metadata(&captured("x11_only.metadata.json")).unwrap();
        let mut calls = Vec::new();
        let analysis = analyze(
            &packages,
            "x86_64-unknown-linux-gnu",
            false,
            false,
            |p, k, e| {
                calls.push((p.to_string(), k.to_string(), e));
                Ok(captured("x11_only.gpui_platform.normal.txt"))
            },
        )
        .unwrap();
        assert_eq!(
            analysis.platform_features["doctor_fixture_x11_only"],
            set(&["font-kit", "x11"])
        );
        let normal_calls = calls.iter().filter(|c| c.2 == Edges::Normal).count();
        assert_eq!(normal_calls, 1, "{calls:?}");
    }

    #[test]
    fn analyze_omits_packages_whose_platform_tree_is_not_for_this_host() {
        let packages = parse_metadata(&captured("x11_only.metadata.json")).unwrap();
        let analysis = analyze(&packages, "h", false, false, |_, _, _| {
            Err(TreeError::NotADependency)
        })
        .unwrap();
        assert!(analysis.platform_features.is_empty());
    }

    #[test]
    fn x11_only_fixture_in_a_wayland_session_flags_the_mismatch() {
        let packages = parse_metadata(&captured("x11_only.metadata.json")).unwrap();
        let analysis = analyze(
            &packages,
            "x86_64-unknown-linux-gnu",
            false,
            false,
            |_, _, _| Ok(captured("x11_only.gpui_platform.normal.txt")),
        )
        .unwrap();
        let probe = healthy().env("WAYLAND_DISPLAY", "wayland-0").all_modules();
        let findings = linux_findings(&packages, &analysis.platform_features, &probe, false);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].id, "display-backend");
        assert_eq!(findings[0].level, Level::Warn);
        assert_eq!(findings[0].package, "doctor_fixture_x11_only");
        assert_eq!(findings[0].features, ["wayland"]);

        let x11_session = healthy().env("DISPLAY", ":0").all_modules();
        assert!(
            linux_findings(&packages, &analysis.platform_features, &x11_session, false).is_empty()
        );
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
