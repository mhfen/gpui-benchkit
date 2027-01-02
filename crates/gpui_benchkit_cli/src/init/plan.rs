use std::path::{Path, PathBuf};

use serde_json::Value;

pub const GPUI_REQ: &str = "0.3";

const MANUAL_STEPS: &str = "see the README for the manual setup steps";

#[derive(Debug, PartialEq, Eq)]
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

#[cfg(test)]
mod tests {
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
}
