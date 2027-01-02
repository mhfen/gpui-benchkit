use std::path::{Path, PathBuf};

use serde_json::Value;

pub const GPUI_REQ: &str = "0.3";

const MANUAL_STEPS: &str = "see the README for the manual setup steps";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitRef {
    Rev(String),
    Branch(String),
    Tag(String),
    DefaultBranch,
}

#[derive(Debug, PartialEq, Eq)]
pub enum GpuiSource {
    CratesIo {
        req: String,
    },
    Git {
        /// The metadata `source` string minus its `git+` prefix.
        source: String,
        url: String,
        reference: GitRef,
    },
}

#[derive(Debug)]
pub struct Target {
    pub package: String,
    pub package_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub manifest: PathBuf,
    pub gpui: GpuiSource,
}

pub fn validate_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "invalid --name `{name}`: must match [A-Za-z0-9][A-Za-z0-9_-]*"
        ))
    }
}

pub fn find_target(metadata_no_deps: &str, package: Option<&str>) -> Result<Target, String> {
    let v: Value = serde_json::from_str(metadata_no_deps)
        .map_err(|e| format!("parsing cargo metadata output: {e}"))?;
    let workspace_root = v
        .get("workspace_root")
        .and_then(Value::as_str)
        .ok_or("cargo metadata output has no `workspace_root`")?;
    let packages = v
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no `packages` array")?;
    let name_of = |p: &Value| {
        p.get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };

    let pkg = match package {
        Some(want) => packages
            .iter()
            .find(|p| name_of(p) == want)
            .ok_or_else(|| format!("package `{want}` not found in this workspace; check -p"))?,
        None => match packages.as_slice() {
            [only] => only,
            [] => return Err("cargo metadata lists no packages".to_string()),
            many => {
                let names: Vec<String> = many.iter().map(name_of).collect();
                return Err(format!(
                    "workspace has several packages ({}); pass -p <package>",
                    names.join(", ")
                ));
            }
        },
    };
    let package = name_of(pkg);
    let manifest = PathBuf::from(
        pkg.get("manifest_path")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("package `{package}` has no manifest_path"))?,
    );
    let package_dir = manifest
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("manifest path `{}` has no parent", manifest.display()))?;
    let gpui = gpui_source(pkg, &package)?;
    Ok(Target {
        package,
        package_dir,
        workspace_root: PathBuf::from(workspace_root),
        manifest,
        gpui,
    })
}

fn gpui_source(pkg: &Value, package: &str) -> Result<GpuiSource, String> {
    let gpui_deps: Vec<&Value> = pkg
        .get("dependencies")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|d| d.get("name").and_then(Value::as_str) == Some("gpui"))
        .collect();
    let kind_is = |d: &Value, kind: Option<&str>| d.get("kind").and_then(Value::as_str) == kind;
    let normal: Vec<&Value> = gpui_deps
        .iter()
        .copied()
        .filter(|d| kind_is(d, None))
        .collect();
    let dep = match normal
        .iter()
        .find(|d| d.get("rename").is_none_or(Value::is_null))
    {
        Some(d) => *d,
        None if !normal.is_empty() => {
            return Err(format!(
                "package `{package}` renames its gpui dependency; {MANUAL_STEPS}"
            ));
        }
        None if gpui_deps.iter().any(|d| kind_is(d, Some("dev"))) => {
            return Err(format!(
                "package `{package}` has gpui only as a dev-dependency; {MANUAL_STEPS}"
            ));
        }
        None => {
            return Err(format!(
                "package `{package}` has no gpui dependency; {MANUAL_STEPS}"
            ));
        }
    };

    let Some(source) = dep.get("source").and_then(Value::as_str) else {
        return Err(format!(
            "package `{package}` depends on gpui by path; {MANUAL_STEPS}"
        ));
    };
    if let Some(git) = source.strip_prefix("git+") {
        return Ok(git_source(git));
    }
    if source.starts_with("registry+") {
        let req = dep.get("req").and_then(Value::as_str).unwrap_or("");
        if !req_is_compatible(req) {
            return Err(format!(
                "package `{package}` requires gpui `{req}`, but benchkit targets gpui {GPUI_REQ}; \
                 {MANUAL_STEPS}"
            ));
        }
        return Ok(GpuiSource::CratesIo {
            req: req.to_string(),
        });
    }
    Err(format!(
        "package `{package}` has gpui from an unsupported source `{source}`; {MANUAL_STEPS}"
    ))
}

/// What a package already declares for one crate, from `cargo metadata`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CrateDeps {
    pub has_dev: bool,
    pub normal: Option<GpuiSource>,
}

pub fn crate_deps(metadata_no_deps: &Value, package: &str, krate: &str) -> CrateDeps {
    let deps = metadata_no_deps
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(package))
        .and_then(|p| p.get("dependencies").and_then(Value::as_array))
        .into_iter()
        .flatten()
        .filter(|d| d.get("name").and_then(Value::as_str) == Some(krate))
        .filter(|d| d.get("rename").is_none_or(Value::is_null));
    let mut out = CrateDeps::default();
    for d in deps {
        match d.get("kind").and_then(Value::as_str) {
            Some("dev") => out.has_dev = true,
            None => out.normal = dep_source(d),
            _ => {}
        }
    }
    out
}

fn dep_source(dep: &Value) -> Option<GpuiSource> {
    let source = dep.get("source").and_then(Value::as_str)?;
    if let Some(git) = source.strip_prefix("git+") {
        return Some(git_source(git));
    }
    source
        .starts_with("registry+")
        .then(|| GpuiSource::CratesIo {
            req: dep
                .get("req")
                .and_then(Value::as_str)
                .unwrap_or("*")
                .to_string(),
        })
}

/// Crate spec plus source args for `cargo add --dev`, chosen per crate so that an
/// existing requirement or inheritance is never overridden.
pub fn dev_dep_args(
    krate: &str,
    has_dev: bool,
    workspace_declares: bool,
    normal: Option<&GpuiSource>,
    gpui: &GpuiSource,
) -> Vec<String> {
    if has_dev || workspace_declares {
        return vec![krate.to_string()];
    }
    match normal {
        Some(source) => source_args(krate, source, None),
        None => source_args(krate, gpui, Some(GPUI_REQ)),
    }
}

fn source_args(krate: &str, source: &GpuiSource, req_override: Option<&str>) -> Vec<String> {
    match source {
        GpuiSource::CratesIo { req } => vec![format!("{krate}@{}", req_override.unwrap_or(req))],
        GpuiSource::Git { url, reference, .. } => {
            let mut args = vec![krate.to_string(), "--git".to_string(), url.clone()];
            if let Some((key, value)) = ref_pair(reference) {
                args.push(format!("--{key}"));
                args.push(value.to_string());
            }
            args
        }
    }
}

fn req_is_compatible(req: &str) -> bool {
    let req = req.trim_start_matches(['^', '=']);
    req.strip_prefix(GPUI_REQ)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

fn git_source(git: &str) -> GpuiSource {
    let declared = git.split('#').next().unwrap_or(git);
    let (url, query) = declared.split_once('?').unwrap_or((declared, ""));
    let reference = query
        .split('&')
        .find_map(|kv| {
            let (k, val) = kv.split_once('=')?;
            let val = val.to_string();
            match k {
                "rev" => Some(GitRef::Rev(val)),
                "branch" => Some(GitRef::Branch(val)),
                "tag" => Some(GitRef::Tag(val)),
                _ => None,
            }
        })
        .unwrap_or(GitRef::DefaultBranch);
    GpuiSource::Git {
        source: declared.to_string(),
        url: url.to_string(),
        reference,
    }
}

fn header_name(line: &str) -> Option<String> {
    let t = line.trim();
    if !t.starts_with('[') {
        return None;
    }
    let t = t.split('#').next().unwrap_or(t).trim();
    let inner = t.trim_start_matches('[').trim_end_matches(']');
    Some(inner.replace(['"', '\''], "").replace(' ', ""))
}

/// Splits `key = value`; the value is trimmed but trailing comments are kept.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim()))
}

/// True when `[workspace.dependencies]` declares `name` (also as a dotted key).
pub fn workspace_declares(root_manifest: &str, name: &str) -> bool {
    let mut in_table = false;
    for line in root_manifest.lines() {
        if let Some(header) = header_name(line) {
            in_table = header == "workspace.dependencies";
            continue;
        }
        if !in_table {
            continue;
        }
        let Some((key, _)) = key_value(line) else {
            continue;
        };
        let key = key
            .split('.')
            .next()
            .unwrap_or(key)
            .trim()
            .trim_matches(['"', '\'']);
        if key == name {
            return true;
        }
    }
    false
}

fn unquote(value: &str) -> &str {
    let v = value.trim();
    for q in ['"', '\''] {
        if let Some(inner) = v.strip_prefix(q).and_then(|r| r.strip_suffix(q)) {
            return inner.trim();
        }
    }
    v
}

pub fn has_bench_named(manifest: &str, name: &str) -> bool {
    let mut in_bench = false;
    for line in manifest.lines() {
        if let Some(h) = header_name(line) {
            in_bench = line.trim_start().starts_with("[[") && h == "bench";
            continue;
        }
        if !in_bench {
            continue;
        }
        if let Some(("name", value)) = key_value(line) {
            let value = value.split('#').next().unwrap_or(value);
            if unquote(value) == name {
                return true;
            }
        }
    }
    false
}

pub fn append_bench(manifest: &str, name: &str) -> String {
    let mut out = manifest.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "\n[[bench]]\nname = \"{name}\"\nharness = false\n"
    ));
    out
}

fn ref_pair(reference: &GitRef) -> Option<(&'static str, &str)> {
    match reference {
        GitRef::Rev(v) => Some(("rev", v)),
        GitRef::Branch(v) => Some(("branch", v)),
        GitRef::Tag(v) => Some(("tag", v)),
        GitRef::DefaultBranch => None,
    }
}

fn patch_entry(krate: &str, url: &str, reference: &GitRef) -> String {
    match ref_pair(reference) {
        Some((key, value)) => {
            format!("{krate} = {{ git = \"{url}\", {key} = \"{value}\" }}")
        }
        None => format!("{krate} = {{ git = \"{url}\" }}"),
    }
}

/// Parses the `k = "v"` pairs of a single-line inline table.
fn inline_pairs(value: &str) -> Option<Vec<(String, String)>> {
    let inner = value.split('#').next()?.trim();
    let inner = inner.strip_prefix('{')?.strip_suffix('}')?;
    inner
        .split(',')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            let (k, v) = key_value(part)?;
            Some((k.to_string(), unquote(v).to_string()))
        })
        .collect()
}

fn entry_matches(value: &str, url: &str, reference: &GitRef) -> bool {
    let Some(pairs) = inline_pairs(value) else {
        return false;
    };
    let mut want = vec![("git".to_string(), url.to_string())];
    if let Some((key, v)) = ref_pair(reference) {
        want.push((key.to_string(), v.to_string()));
    }
    let mut have = pairs;
    have.sort();
    want.sort();
    have == want
}

pub fn patch_crates_io(
    root_manifest: &str,
    url: &str,
    reference: &GitRef,
) -> Result<Option<String>, String> {
    let lines: Vec<&str> = root_manifest.split_inclusive('\n').collect();
    let mut header_at = None;
    let mut in_patch = false;
    let mut found = [false; 2];
    let crates = ["gpui", "gpui_platform"];
    for (i, line) in lines.iter().enumerate() {
        if let Some(h) = header_name(line) {
            in_patch = false;
            if h == "patch.crates-io" {
                if header_at.is_some() {
                    return Err(format!(
                        "multiple [patch.crates-io] tables in the workspace manifest; {MANUAL_STEPS}"
                    ));
                }
                header_at = Some(i);
                in_patch = true;
            } else if h == "patch" || h.starts_with("patch.crates-io.") {
                return Err(format!(
                    "unsupported [{h}] layout in the workspace manifest; {MANUAL_STEPS}"
                ));
            }
            continue;
        }
        let Some((key, value)) = key_value(line) else {
            continue;
        };
        let key_norm = key.replace(['"', '\''], "");
        if key_norm == "patch" || key_norm.starts_with("patch.") {
            return Err(format!(
                "unsupported inline or dotted `patch` key in the workspace manifest; {MANUAL_STEPS}"
            ));
        }
        if !in_patch {
            continue;
        }
        let Some(idx) = crates.iter().position(|c| *c == key_norm) else {
            continue;
        };
        if !entry_matches(value, url, reference) {
            return Err(format!(
                "[patch.crates-io] already has `{}`, which conflicts with wanted `{}`; {MANUAL_STEPS}",
                line.trim(),
                patch_entry(crates[idx], url, reference)
            ));
        }
        found[idx] = true;
    }
    if found.iter().all(|f| *f) {
        return Ok(None);
    }
    let missing: String = crates
        .iter()
        .zip(found)
        .filter(|(_, f)| !f)
        .map(|(c, _)| format!("{}\n", patch_entry(c, url, reference)))
        .collect();

    let Some(at) = header_at else {
        let mut out = root_manifest.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("\n[patch.crates-io]\n{missing}"));
        return Ok(Some(out));
    };
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        out.push_str(line);
        if i == at {
            if !line.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&missing);
        }
    }
    Ok(Some(out))
}

/// The bench file path relative to the workspace root, with `/` separators.
pub fn bench_rel(target: &Target, name: &str) -> Result<String, String> {
    let dir = target
        .package_dir
        .strip_prefix(&target.workspace_root)
        .map_err(|_| {
            format!(
                "package directory {} is outside the workspace root; {MANUAL_STEPS}",
                target.package_dir.display()
            )
        })?;
    let mut parts: Vec<String> = dir
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.push("benches".to_string());
    parts.push(format!("{name}.rs"));
    Ok(parts.join("/"))
}

/// The path ends up in a workflow file, so only plain path characters pass.
pub fn validate_bench_path(rel: &str) -> Result<(), String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-');
    if rel.chars().all(plain) {
        return Ok(());
    }
    Err(format!(
        "bench path `{rel}` has characters outside [A-Za-z0-9._/-] and cannot go into the \
         workflow safely; rename the directory or {MANUAL_STEPS}"
    ))
}

pub fn preflight(
    target: &Target,
    name: &str,
    exists: &dyn Fn(&Path) -> bool,
    manifest: &str,
) -> Result<(), String> {
    validate_bench_path(&bench_rel(target, name)?)?;
    let bench_file = target
        .package_dir
        .join("benches")
        .join(format!("{name}.rs"));
    if exists(&bench_file) {
        return Err(format!(
            "{} already exists; pass a different --name or remove it",
            bench_file.display()
        ));
    }
    let workflow = target.workspace_root.join(".github/workflows/bench.yml");
    if exists(&workflow) {
        return Err(format!(
            "{} already exists; remove it or follow the manual steps in the README",
            workflow.display()
        ));
    }
    if has_bench_named(manifest, name) {
        return Err(format!(
            "{} already declares [[bench]] `{name}`; pass a different --name",
            target.manifest.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn workspace_declares_checks_table_and_exact_key() {
        let m = "[workspace]\nmembers = []\n\n[workspace.dependencies]\ngpui_platform = \"0.3\"\nserde.workspace = true\n\n[dependencies]\ngpui = \"0.3\"\n";
        assert!(workspace_declares(m, "gpui_platform"));
        assert!(!workspace_declares(m, "gpui"), "prefix must not match");
        assert!(!workspace_declares(m, "tokio"));
        let dotted = "[workspace.dependencies]\ngpui.version = \"0.3\"\n";
        assert!(workspace_declares(dotted, "gpui"));
        assert!(!workspace_declares("[package]\nname = \"a\"\n", "gpui"));
        let other_table =
            "[workspace.dependencies]\nx = \"1\"\n[patch.crates-io]\ngpui = \"0.3\"\n";
        assert!(!workspace_declares(other_table, "gpui"));
    }

    use super::*;

    const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

    fn pkg(name: &str, deps: &str) -> String {
        format!(
            r#"{{"name":"{name}","manifest_path":"/w/{name}/Cargo.toml","dependencies":[{deps}]}}"#
        )
    }

    fn dep(source: &str, req: &str, kind: &str, rename: &str) -> String {
        let q = |s: &str| {
            if s == "null" {
                "null".to_string()
            } else {
                format!("\"{s}\"")
            }
        };
        format!(
            r#"{{"name":"gpui","source":{},"req":"{req}","kind":{},"rename":{},"optional":false,"target":null}}"#,
            q(source),
            q(kind),
            q(rename)
        )
    }

    fn meta(pkgs: &[String]) -> String {
        format!(
            r#"{{"workspace_root":"/w","packages":[{}]}}"#,
            pkgs.join(",")
        )
    }

    fn single(d: &str) -> String {
        meta(&[pkg("app", d)])
    }

    #[test]
    fn finds_single_package_crates_io() {
        let t = find_target(&single(&dep(CRATES_IO, "^0.3", "null", "null")), None).unwrap();
        assert_eq!(t.package, "app");
        assert_eq!(t.package_dir, PathBuf::from("/w/app"));
        assert_eq!(t.manifest, PathBuf::from("/w/app/Cargo.toml"));
        assert_eq!(t.workspace_root, PathBuf::from("/w"));
        assert_eq!(t.gpui, GpuiSource::CratesIo { req: "^0.3".into() });
    }

    #[test]
    fn git_source_keeps_declared_rev() {
        let s = "git+https://github.com/zed-industries/gpui?rev=dae5f99";
        let t = find_target(&single(&dep(s, "*", "null", "null")), None).unwrap();
        assert_eq!(
            t.gpui,
            GpuiSource::Git {
                source: "https://github.com/zed-industries/gpui?rev=dae5f99".into(),
                url: "https://github.com/zed-industries/gpui".into(),
                reference: GitRef::Rev("dae5f99".into()),
            }
        );
    }

    #[test]
    fn git_source_keeps_branch_and_bare_forms() {
        let get = |s: &str| match find_target(&single(&dep(s, "*", "null", "null")), None)
            .unwrap()
            .gpui
        {
            GpuiSource::Git { url, reference, .. } => (url, reference),
            other => panic!("expected git, got {other:?}"),
        };
        assert_eq!(
            get("git+https://h/g?branch=main"),
            ("https://h/g".into(), GitRef::Branch("main".into()))
        );
        assert_eq!(
            get("git+https://h/g?tag=v1"),
            ("https://h/g".into(), GitRef::Tag("v1".into()))
        );
        assert_eq!(
            get("git+https://h/g"),
            ("https://h/g".into(), GitRef::DefaultBranch)
        );
    }

    #[test]
    fn multi_member_needs_p() {
        let d = dep(CRATES_IO, "^0.3", "null", "null");
        let m = meta(&[pkg("one", &d), pkg("two", &d)]);
        let e = find_target(&m, None).unwrap_err();
        assert!(e.contains("one") && e.contains("two"), "{e}");
        assert_eq!(find_target(&m, Some("two")).unwrap().package, "two");
    }

    #[test]
    fn unknown_p_errors() {
        let e = find_target(&single(""), Some("nope")).unwrap_err();
        assert!(e.contains("nope"), "{e}");
    }

    #[test]
    fn no_gpui_errors() {
        let e = find_target(&single(""), None).unwrap_err();
        assert!(e.contains("no gpui") && e.contains("README"), "{e}");
    }

    #[test]
    fn renamed_gpui_errors() {
        let e = find_target(&single(&dep(CRATES_IO, "^0.3", "null", "ui")), None).unwrap_err();
        assert!(e.contains("renames") && e.contains("README"), "{e}");
    }

    #[test]
    fn path_gpui_errors() {
        let e = find_target(&single(&dep("null", "*", "null", "null")), None).unwrap_err();
        assert!(e.contains("path") && e.contains("README"), "{e}");
    }

    #[test]
    fn dev_only_gpui_errors() {
        let e = find_target(&single(&dep(CRATES_IO, "^0.3", "dev", "null")), None).unwrap_err();
        assert!(e.contains("dev-dependency") && e.contains("README"), "{e}");
    }

    #[test]
    fn normal_gpui_wins_over_dev() {
        let d = format!(
            "{},{}",
            dep(CRATES_IO, "^0.3", "dev", "null"),
            dep(CRATES_IO, "^0.3", "null", "null")
        );
        assert!(find_target(&single(&d), None).is_ok());
    }

    #[test]
    fn crates_io_wrong_version_errors() {
        for req in ["^0.2", "^0.30", "*", "^1.3"] {
            let e = find_target(&single(&dep(CRATES_IO, req, "null", "null")), None).unwrap_err();
            assert!(e.contains(req) && e.contains(GPUI_REQ), "{req}: {e}");
        }
    }

    #[test]
    fn crates_io_accepts_compatible_reqs() {
        for req in ["^0.3", "0.3", "^0.3.0", "=0.3.0"] {
            assert!(
                find_target(&single(&dep(CRATES_IO, req, "null", "null")), None).is_ok(),
                "{req}"
            );
        }
    }

    #[test]
    fn gpui_req_matches_workspace() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");
        let text = std::fs::read_to_string(path).unwrap();
        let declared = text
            .lines()
            .find_map(|l| l.strip_prefix("gpui = \""))
            .and_then(|l| l.strip_suffix('"'))
            .expect("workspace gpui line");
        assert_eq!(declared, GPUI_REQ);
    }

    #[test]
    fn validate_name_accepts_and_rejects() {
        for ok in ["frame", "a_b-1"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in ["../frame", "a;b", "-x", "", "a b"] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
    }

    const URL: &str = "https://github.com/zed-industries/gpui";

    fn rev() -> GitRef {
        GitRef::Rev("dae5f99".into())
    }

    const GPUI_LINE: &str =
        r#"gpui = { git = "https://github.com/zed-industries/gpui", rev = "dae5f99" }"#;
    const PLATFORM_LINE: &str =
        r#"gpui_platform = { git = "https://github.com/zed-industries/gpui", rev = "dae5f99" }"#;

    #[test]
    fn has_bench_named_finds_table() {
        let m = "[package]\nname = \"frame\"\n\n[[bench]]\nname = \"frame\"\nharness = false\n";
        assert!(has_bench_named(m, "frame"));
        assert!(!has_bench_named(m, "other"));
        assert!(has_bench_named("[[bench]]\nname=\"frame\"\n", "frame"));
        assert!(has_bench_named(
            "[[bench]]\n  name  =  'frame'  # c\n",
            "frame"
        ));
        assert!(!has_bench_named("[package]\nname = \"frame\"\n", "frame"));
    }

    #[test]
    fn append_bench_appends_table() {
        let want = "[package]\nname = \"a\"\n\n[[bench]]\nname = \"frame\"\nharness = false\n";
        assert_eq!(append_bench("[package]\nname = \"a\"\n", "frame"), want);
        assert_eq!(append_bench("[package]\nname = \"a\"", "frame"), want);
    }

    #[test]
    fn patch_appends_table_when_missing() {
        let out = patch_crates_io("[workspace]\nmembers = []\n", URL, &rev())
            .unwrap()
            .unwrap();
        assert_eq!(
            out,
            format!(
                "[workspace]\nmembers = []\n\n[patch.crates-io]\n{GPUI_LINE}\n{PLATFORM_LINE}\n"
            )
        );
    }

    #[test]
    fn patch_insert_keeps_existing_lines() {
        let m = "[patch.crates-io]\n# keep me\ngpui_benchkit = { path = \"../kit\" }\n\n[profile.dev]\nopt-level = 1\n";
        let out = patch_crates_io(m, URL, &rev()).unwrap().unwrap();
        assert_eq!(
            out,
            format!("[patch.crates-io]\n{GPUI_LINE}\n{PLATFORM_LINE}\n# keep me\ngpui_benchkit = {{ path = \"../kit\" }}\n\n[profile.dev]\nopt-level = 1\n")
        );
        assert_eq!(out.matches("[patch.crates-io]").count(), 1);
    }

    #[test]
    fn patch_inserts_only_missing_entry() {
        let m = format!("[patch.crates-io]\n{GPUI_LINE}\n");
        let out = patch_crates_io(&m, URL, &rev()).unwrap().unwrap();
        assert_eq!(
            out,
            format!("[patch.crates-io]\n{PLATFORM_LINE}\n{GPUI_LINE}\n")
        );
    }

    #[test]
    fn patch_matching_is_noop() {
        let m = format!(
            "[patch.crates-io]\n{GPUI_LINE}\ngpui_platform = {{ git='{URL}' , rev = ' dae5f99 ' }}\n"
        );
        assert_eq!(patch_crates_io(&m, URL, &rev()), Ok(None));
    }

    #[test]
    fn patch_conflict_errors() {
        let m = "[patch.crates-io]\ngpui = { git = \"https://github.com/zed-industries/gpui\", rev = \"other11\" }\n";
        let err = patch_crates_io(m, URL, &rev()).unwrap_err();
        assert!(err.contains("other11"), "{err}");
        assert!(err.contains("dae5f99"), "{err}");
        let other_key = "[patch.crates-io]\ngpui = { git = \"https://github.com/zed-industries/gpui\", branch = \"dae5f99\" }\n";
        assert!(patch_crates_io(other_key, URL, &rev()).is_err());
    }

    #[test]
    fn patch_rejects_inline_and_dotted() {
        let inline = "[workspace]\npatch = { crates-io = { gpui = { path = \"x\" } } }\n";
        let dotted = "[workspace]\npatch.crates-io.gpui = { path = \"x\" }\n";
        for m in [inline, dotted] {
            let err = patch_crates_io(m, URL, &rev()).unwrap_err();
            assert!(err.contains("manual"), "{err}");
        }
    }

    #[test]
    fn patch_uses_branch_and_tag_keys() {
        let branch = patch_crates_io("", URL, &GitRef::Branch("main".into()))
            .unwrap()
            .unwrap();
        assert!(branch.contains(&format!("gpui = {{ git = \"{URL}\", branch = \"main\" }}")));
        let tag = patch_crates_io("", URL, &GitRef::Tag("v1".into()))
            .unwrap()
            .unwrap();
        assert!(tag.contains("tag = \"v1\""));
        let default = patch_crates_io("", URL, &GitRef::DefaultBranch)
            .unwrap()
            .unwrap();
        assert!(default.contains(&format!("gpui = {{ git = \"{URL}\" }}")));
        let again = patch_crates_io(&default, URL, &GitRef::DefaultBranch);
        assert_eq!(again, Ok(None));
    }

    #[test]
    fn preflight_errors() {
        let target = Target {
            package: "app".into(),
            package_dir: PathBuf::from("/w/app"),
            workspace_root: PathBuf::from("/w"),
            manifest: PathBuf::from("/w/app/Cargo.toml"),
            gpui: GpuiSource::CratesIo { req: "0.3".into() },
        };
        let none = |_: &Path| false;
        assert_eq!(preflight(&target, "frame", &none, "[package]\n"), Ok(()));

        let bench = |p: &Path| p == Path::new("/w/app/benches/frame.rs");
        let err = preflight(&target, "frame", &bench, "").unwrap_err();
        assert!(err.contains("/w/app/benches/frame.rs"), "{err}");

        let wf = |p: &Path| p == Path::new("/w/.github/workflows/bench.yml");
        let err = preflight(&target, "frame", &wf, "").unwrap_err();
        assert!(err.contains("/w/.github/workflows/bench.yml"), "{err}");

        let err = preflight(&target, "frame", &none, "[[bench]]\nname = \"frame\"\n").unwrap_err();
        assert!(err.contains("[[bench]]"), "{err}");
    }

    #[test]
    fn preflight_rejects_unsafe_bench_path() {
        let target = Target {
            package: "app".into(),
            package_dir: PathBuf::from("/w/apps/$PROJECT"),
            workspace_root: PathBuf::from("/w"),
            manifest: PathBuf::from("/w/apps/$PROJECT/Cargo.toml"),
            gpui: GpuiSource::CratesIo { req: "0.3".into() },
        };
        let err = preflight(&target, "frame", &|_| false, "").unwrap_err();
        assert!(err.contains("apps/$PROJECT/benches/frame.rs"), "{err}");
        assert!(err.contains("README"), "{err}");
    }

    #[test]
    fn bench_rel_joins_with_slashes() {
        let mut target = Target {
            package: "app".into(),
            package_dir: PathBuf::from("/w/crates/app"),
            workspace_root: PathBuf::from("/w"),
            manifest: PathBuf::from("/w/crates/app/Cargo.toml"),
            gpui: GpuiSource::CratesIo { req: "0.3".into() },
        };
        assert_eq!(
            bench_rel(&target, "frame").unwrap(),
            "crates/app/benches/frame.rs"
        );
        target.package_dir = PathBuf::from("/w");
        assert_eq!(bench_rel(&target, "frame").unwrap(), "benches/frame.rs");
        target.package_dir = PathBuf::from("/elsewhere");
        assert!(bench_rel(&target, "frame").is_err());
    }

    #[test]
    fn validate_bench_path_allows_only_plain_characters() {
        assert!(validate_bench_path("crates/my-app_2/benches/frame.rs").is_ok());
        for bad in [
            "apps/$PROJECT/benches/frame.rs",
            "a$(x)/benches/frame.rs",
            "a b/benches/frame.rs",
            "a`x`/benches/frame.rs",
            "${{ x }}/benches/frame.rs",
            "it's/benches/frame.rs",
        ] {
            let err = validate_bench_path(bad).unwrap_err();
            assert!(err.contains(bad) && err.contains("README"), "{bad}: {err}");
        }
    }

    fn git_gpui(rev: &str) -> GpuiSource {
        GpuiSource::Git {
            source: format!("{URL}?rev={rev}"),
            url: URL.into(),
            reference: GitRef::Rev(rev.into()),
        }
    }

    #[test]
    fn dev_dep_args_existing_dev_dep_keeps_requirement() {
        let gpui = git_gpui("dae5f99");
        let normal = GpuiSource::CratesIo { req: "^0.3".into() };
        assert_eq!(
            dev_dep_args("gpui", true, false, Some(&normal), &gpui),
            ["gpui"]
        );
        assert_eq!(dev_dep_args("gpui", true, true, None, &gpui), ["gpui"]);
    }

    #[test]
    fn dev_dep_args_workspace_inherits() {
        let gpui = git_gpui("dae5f99");
        let normal = GpuiSource::CratesIo { req: "^0.3".into() };
        assert_eq!(
            dev_dep_args("gpui_platform", false, true, Some(&normal), &gpui),
            ["gpui_platform"]
        );
    }

    #[test]
    fn dev_dep_args_follows_own_normal_dependency() {
        let gpui = GpuiSource::CratesIo { req: "^0.3".into() };
        let own_git = git_gpui("dae5f99");
        assert_eq!(
            dev_dep_args("gpui_platform", false, false, Some(&own_git), &gpui),
            ["gpui_platform", "--git", URL, "--rev", "dae5f99"]
        );
        let own_reg = GpuiSource::CratesIo {
            req: "=0.3.1".into(),
        };
        assert_eq!(
            dev_dep_args("gpui", false, false, Some(&own_reg), &own_git),
            ["gpui@=0.3.1"]
        );
    }

    #[test]
    fn dev_dep_args_falls_back_to_gpui_source() {
        let reg = GpuiSource::CratesIo {
            req: "=0.3.1".into(),
        };
        assert_eq!(
            dev_dep_args("gpui_platform", false, false, None, &reg),
            [format!("gpui_platform@{GPUI_REQ}")]
        );
        let branch = GpuiSource::Git {
            source: String::new(),
            url: URL.into(),
            reference: GitRef::Branch("main".into()),
        };
        assert_eq!(
            dev_dep_args("gpui_platform", false, false, None, &branch),
            ["gpui_platform", "--git", URL, "--branch", "main"]
        );
        let bare = GpuiSource::Git {
            source: String::new(),
            url: URL.into(),
            reference: GitRef::DefaultBranch,
        };
        assert_eq!(
            dev_dep_args("gpui", false, false, None, &bare),
            ["gpui", "--git", URL]
        );
    }

    #[test]
    fn crate_deps_reads_kinds_and_sources() {
        let named = |name: &str, source: &str, kind: &str| {
            format!(
                r#"{{"name":"{name}","source":"{source}","req":"^0.3","kind":{kind},"rename":null}}"#
            )
        };
        let deps = [
            named("gpui", "git+https://h/g?rev=abc", "null"),
            named("gpui", CRATES_IO, "\"dev\""),
            named("gpui_platform", CRATES_IO, "\"dev\""),
        ]
        .join(",");
        let m: Value = serde_json::from_str(&meta(&[pkg("app", &deps)])).unwrap();
        let gpui = crate_deps(&m, "app", "gpui");
        assert!(gpui.has_dev);
        assert_eq!(
            gpui.normal,
            Some(GpuiSource::Git {
                source: "https://h/g?rev=abc".into(),
                url: "https://h/g".into(),
                reference: GitRef::Rev("abc".into()),
            })
        );
        let platform = crate_deps(&m, "app", "gpui_platform");
        assert!(platform.has_dev && platform.normal.is_none());
        assert_eq!(crate_deps(&m, "app", "other"), CrateDeps::default());
    }
}
