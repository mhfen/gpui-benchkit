use std::path::Path;
use std::process::Command;

pub const RESULTS_SCHEMA: u64 = 1;

/// Fragment of the gpui `source` in `Cargo.lock`, i.e. the pinned commit.
pub fn gpui_rev(lock: &str) -> Result<String, String> {
    let mut in_gpui = false;
    for line in lock.lines() {
        if line == "[[package]]" {
            in_gpui = false;
        } else if line == "name = \"gpui\"" {
            in_gpui = true;
        } else if let (true, Some(source)) = (in_gpui, line.strip_prefix("source = ")) {
            return source
                .trim_matches('"')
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
    fn real_lockfile_yields_pinned_rev() {
        let lock = include_str!("../../../Cargo.lock");
        assert_eq!(
            gpui_rev(lock).unwrap(),
            "dae5f99965b8da7f845223060411f6ad9058de72"
        );
    }
}
