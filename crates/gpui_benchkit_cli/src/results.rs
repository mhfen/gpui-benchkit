use std::path::Path;
use std::process::Command;

pub const RESULTS_SCHEMA: u64 = 1;

/// gpui's identity from `Cargo.lock`: the git commit, or `<version> (crates.io)`.
pub fn gpui_rev(lock: &str) -> Result<String, String> {
    let mut in_gpui = false;
    let mut version = None;
    for line in lock.lines() {
        if line == "[[package]]" {
            in_gpui = false;
            version = None;
        } else if line == "name = \"gpui\"" {
            in_gpui = true;
        } else if let (true, Some(v)) = (in_gpui, line.strip_prefix("version = ")) {
            version = Some(v.trim_matches('"').to_string());
        } else if let (true, Some(source)) = (in_gpui, line.strip_prefix("source = ")) {
            let source = source.trim_matches('"');
            if source.starts_with("registry+") {
                return version
                    .map(|v| format!("{v} (crates.io)"))
                    .ok_or_else(|| "gpui registry package has no version".to_string());
            }
            return source
                .rsplit_once('#')
                .map(|(_, rev)| rev.to_string())
                .ok_or_else(|| format!("gpui source has no `#<rev>` fragment: {source}"));
        }
    }
    Err("no gpui package with a source in Cargo.lock".into())
}

pub fn git_rev(dir: &Path) -> Result<String, String> {
    let out = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(dir)
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-parse failed in {} (use --no-git to skip): {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn machine_model() -> String {
    let model = if cfg!(target_os = "macos") {
        Command::new("sysctl")
            .args(["-n", "hw.model"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    } else if cfg!(target_os = "linux") {
        std::fs::read_to_string("/sys/devices/virtual/dmi/id/product_name").ok()
    } else {
        None
    };
    model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpui_rev_reads_fragment_of_gpui_package_only() {
        let lock = "[[package]]\nname = \"gpui_macros\"\nsource = \"git+https://x/gpui?rev=aaa#aaa111\"\n\n[[package]]\nname = \"gpui\"\nversion = \"0.3.0\"\nsource = \"git+https://x/gpui?rev=bbb#bbb222\"\n";
        assert_eq!(gpui_rev(lock).unwrap(), "bbb222");
    }

    #[test]
    fn gpui_rev_missing_is_error() {
        assert!(gpui_rev("[[package]]\nname = \"serde\"\n").is_err());
    }

    #[test]
    fn gpui_rev_from_registry_is_version() {
        let lock = "[[package]]\nname = \"gpui\"\nversion = \"0.3.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"x\"\n";
        assert_eq!(gpui_rev(lock).unwrap(), "0.3.0 (crates.io)");
    }

    #[test]
    fn gpui_rev_version_does_not_leak_across_packages() {
        let lock = "[[package]]\nname = \"gpui_util\"\nversion = \"9.9.9\"\n\n[[package]]\nname = \"gpui\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        assert!(gpui_rev(lock).is_err());
    }

    // Registry or git: the nightly job patches gpui to a git rev.
    #[test]
    fn real_lockfile_yields_gpui_identity() {
        let lock = include_str!("../../../Cargo.lock");
        assert!(gpui_rev(lock).is_ok());
    }
}
