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

/// Query both fields in one PowerShell process. Either CIM class may be unavailable.
pub fn machine() -> (String, Result<Gpu, String>) {
    if !cfg!(target_os = "windows") {
        return (machine_model(), machine_gpu());
    }
    let script = r#"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
@{
    Model = (Get-CimInstance Win32_ComputerSystem -Property Model -ErrorAction SilentlyContinue).Model
    Controllers = @(Get-CimInstance Win32_VideoController -Property Name,DriverVersion -ErrorAction SilentlyContinue |
        Select-Object Name,DriverVersion)
} | ConvertTo-Json -Depth 3 -Compress
"#;
    match run_stdout(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    ) {
        Ok(json) => parse_cim(&json),
        Err(e) => ("unknown".into(), Err(e)),
    }
}

fn machine_model() -> String {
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

/// The GPU a run was measured on, as recorded in `machine.gpu`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gpu {
    pub name: String,
    pub driver: String,
}

impl Gpu {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"name": self.name, "driver": self.driver})
    }
}

/// Queries the OS for the GPU; gpui 0.3 exposes no adapter info for bench windows.
fn machine_gpu() -> Result<Gpu, String> {
    if cfg!(target_os = "macos") {
        let json = run_stdout("system_profiler", &["SPDisplaysDataType", "-json"])?;
        return parse_system_profiler(&json);
    }
    if cfg!(target_os = "linux") {
        return linux_gpu();
    }
    Err(format!("no GPU query for {}", std::env::consts::OS))
}

fn run_stdout(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run `{program}`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`{program}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn linux_gpu() -> Result<Gpu, String> {
    let vulkan = run_stdout("vulkaninfo", &["--summary"]).and_then(|t| parse_vulkaninfo(&t));
    let Err(vulkan_err) = vulkan else {
        return vulkan;
    };
    drm_gpu(Path::new("/sys/class/drm"))
        .map_err(|drm_err| format!("{vulkan_err}; sysfs fallback: {drm_err}"))
}

fn parse_cim(json: &str) -> (String, Result<Gpu, String>) {
    fn text(value: &serde_json::Value) -> Option<&str> {
        value.as_str().map(str::trim).filter(|s| !s.is_empty())
    }

    let doc: serde_json::Value = match serde_json::from_str(json) {
        Ok(doc) => doc,
        Err(e) => {
            return (
                "unknown".into(),
                Err(format!("Get-CimInstance output: {e}")),
            )
        }
    };
    let model = text(&doc["Model"]).unwrap_or("unknown").to_string();
    let mut cards = Vec::new();
    for card in doc["Controllers"].as_array().into_iter().flatten() {
        if let Some(name) = text(&card["Name"]) {
            cards.push((name, text(&card["DriverVersion"]).unwrap_or("unknown")));
        }
    }
    if cards.is_empty() {
        return (model, Err("Get-CimInstance lists no GPU".into()));
    }
    // Keep comparisons stable when Windows enumerates the same adapters in a different order.
    cards.sort_unstable();
    let (names, drivers): (Vec<_>, Vec<_>) = cards.into_iter().unzip();
    let gpu = Gpu {
        name: names.join(" + "),
        driver: drivers.join(" + "),
    };
    (model, Ok(gpu))
}

/// Apple GPUs report the Metal family as the driver; the OS version is the real driver.
fn parse_system_profiler(json: &str) -> Result<Gpu, String> {
    let doc: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("system_profiler output: {e}"))?;
    let cards = doc["SPDisplaysDataType"]
        .as_array()
        .ok_or("system_profiler output has no SPDisplaysDataType")?;
    let mut names = Vec::new();
    let mut drivers: Vec<String> = Vec::new();
    for card in cards {
        let Some(name) = card["sppci_model"].as_str() else {
            continue;
        };
        let driver = card["spdisplays_mtlgpufamilysupport"]
            .as_str()
            .map_or("unknown", |d| d.trim_start_matches("spdisplays_"));
        names.push(name.to_string());
        if !drivers.iter().any(|d| d == driver) {
            drivers.push(driver.to_string());
        }
    }
    if names.is_empty() {
        return Err("system_profiler lists no GPU".into());
    }
    Ok(Gpu {
        name: names.join(" + "),
        driver: drivers.join(" + "),
    })
}

#[derive(Default)]
struct VkDevice {
    cpu: bool,
    name: Option<String>,
    driver: Option<String>,
    version: Option<String>,
    info: Option<String>,
}

impl VkDevice {
    fn into_gpu(self) -> Option<(bool, Gpu)> {
        let driver = [self.driver, self.version, self.info]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Some((
            self.cpu,
            Gpu {
                name: self.name?,
                driver,
            },
        ))
    }
}

/// First non-CPU device of `vulkaninfo --summary`, else the first device (lavapipe).
pub(crate) fn parse_vulkaninfo(text: &str) -> Result<Gpu, String> {
    let mut devices = Vec::new();
    let mut current = VkDevice::default();
    for line in text.lines().map(str::trim) {
        if line.starts_with("GPU") && line.ends_with(':') {
            devices.extend(std::mem::take(&mut current).into_gpu());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().to_string();
        match key.trim() {
            "deviceType" => current.cpu = value.ends_with("_CPU"),
            "deviceName" => current.name = Some(value),
            "driverName" => current.driver = Some(value),
            "driverVersion" => current.version = Some(value),
            "driverInfo" => current.info = Some(value),
            _ => {}
        }
    }
    devices.extend(current.into_gpu());
    if devices.is_empty() {
        return Err("vulkaninfo lists no device".into());
    }
    let index = devices.iter().position(|(cpu, _)| !cpu).unwrap_or(0);
    Ok(devices.swap_remove(index).1)
}

/// Without vulkaninfo only PCI ids and the kernel driver are known; the first card with readable ids wins.
fn drm_gpu(root: &Path) -> Result<Gpu, String> {
    let mut cards: Vec<_> = std::fs::read_dir(root)
        .map_err(|e| format!("{}: {e}", root.display()))?
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_prefix("card")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|e| e.path().join("device"))
        .collect();
    cards.sort();
    if cards.is_empty() {
        return Err("no DRM card".into());
    }
    let mut skipped = Vec::new();
    for card in &cards {
        let read = |f: &str| {
            std::fs::read_to_string(card.join(f))
                .map(|s| s.trim().trim_start_matches("0x").to_string())
                .ok()
                .filter(|s| !s.is_empty())
        };
        let (Some(vendor), Some(device)) = (read("vendor"), read("device")) else {
            skipped.push(card.display().to_string());
            continue;
        };
        let driver = std::fs::read_link(card.join("driver"))
            .ok()
            .and_then(|l| l.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "unknown".into());
        return Ok(Gpu {
            name: format!("pci {vendor}:{device}"),
            driver,
        });
    }
    Err(format!(
        "no DRM card with readable PCI ids ({})",
        skipped.join(", ")
    ))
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

    #[test]
    fn cim_model_and_single_gpu() {
        let (model, gpu) = parse_cim(
            r#"{"Model":"  Série 9  ","Controllers":[{"Name":" Display A ","DriverVersion":" 1.0 "}]}"#,
        );
        assert_eq!(model, "Série 9");
        let gpu = gpu.unwrap();
        assert_eq!(gpu.name, "Display A");
        assert_eq!(gpu.driver, "1.0");
    }

    #[test]
    fn cim_sorts_controllers_with_their_drivers() {
        let (_, gpu) = parse_cim(
            r#"{"Controllers":[
            {"Name":"Integrated","DriverVersion":"1.0"},
            {"Name":"Discrete","DriverVersion":"2.0"},
            {"Name":" ","DriverVersion":"3.0"}
        ]}"#,
        );
        let gpu = gpu.unwrap();
        assert_eq!(gpu.name, "Discrete + Integrated");
        assert_eq!(gpu.driver, "2.0 + 1.0");
    }

    #[test]
    fn cim_partial_results_are_useful() {
        let (model, gpu) = parse_cim(r#"{"Model":null,"Controllers":[{"Name":"Display A"}]}"#);
        assert_eq!(model, "unknown");
        let gpu = gpu.unwrap();
        assert_eq!(gpu.name, "Display A");
        assert_eq!(gpu.driver, "unknown");

        let (model, gpu) = parse_cim(r#"{"Model":"Notebook","Controllers":[]}"#);
        assert_eq!(model, "Notebook");
        assert!(gpu.is_err());
    }

    #[test]
    fn cim_malformed_output_is_unavailable() {
        let (model, gpu) = parse_cim("not JSON");
        assert_eq!(model, "unknown");
        assert!(gpu.is_err());
    }

    const SYSTEM_PROFILER: &str = r#"{"SPDisplaysDataType":[{"_name":"kHW_AppleM1Item","spdisplays_mtlgpufamilysupport":"spdisplays_metal4","sppci_model":"Apple M1"}]}"#;

    #[test]
    fn system_profiler_apple_gpu() {
        let gpu = parse_system_profiler(SYSTEM_PROFILER).unwrap();
        assert_eq!(
            (gpu.name.as_str(), gpu.driver.as_str()),
            ("Apple M1", "metal4")
        );
    }

    #[test]
    fn system_profiler_joins_multiple_gpus_and_tolerates_missing_driver() {
        let json = r#"{"SPDisplaysDataType":[{"sppci_model":"Intel UHD 630"},{"sppci_model":"AMD Radeon Pro 560X","spdisplays_mtlgpufamilysupport":"spdisplays_metal3"}]}"#;
        let gpu = parse_system_profiler(json).unwrap();
        assert_eq!(gpu.name, "Intel UHD 630 + AMD Radeon Pro 560X");
        assert_eq!(gpu.driver, "unknown + metal3");
    }

    #[test]
    fn system_profiler_without_gpu_or_json_is_error() {
        assert!(parse_system_profiler(r#"{"SPDisplaysDataType":[]}"#).is_err());
        assert!(parse_system_profiler(r#"{"other":1}"#).is_err());
        assert!(parse_system_profiler("not json").is_err());
    }

    const VULKANINFO_LAVAPIPE: &str = "Devices:\n========\nGPU0:\n\tapiVersion         = 1.3.274\n\tdriverVersion      = 24.0.9\n\tvendorID           = 0x10005\n\tdeviceType         = PHYSICAL_DEVICE_TYPE_CPU\n\tdeviceName         = llvmpipe (LLVM 17.0.6, 256 bits)\n\tdriverID           = DRIVER_ID_MESA_LLVMPIPE\n\tdriverName         = llvmpipe\n\tdriverInfo         = Mesa 24.0.9-0ubuntu0.1 (LLVM 17.0.6)\n";

    #[test]
    fn vulkaninfo_lavapipe() {
        let gpu = parse_vulkaninfo(VULKANINFO_LAVAPIPE).unwrap();
        assert_eq!(gpu.name, "llvmpipe (LLVM 17.0.6, 256 bits)");
        assert_eq!(
            gpu.driver,
            "llvmpipe 24.0.9 Mesa 24.0.9-0ubuntu0.1 (LLVM 17.0.6)"
        );
    }

    #[test]
    fn vulkaninfo_prefers_hardware_over_cpu_device() {
        let igpu = "GPU1:\n\tdeviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\n\tdeviceName = Intel(R) Iris(R) Xe Graphics (TGL GT2)\n\tdriverName = Intel open-source Mesa driver\n\tdriverInfo = Mesa 23.2.1\n";
        let text = format!("{VULKANINFO_LAVAPIPE}{igpu}");
        let gpu = parse_vulkaninfo(&text).unwrap();
        assert_eq!(gpu.name, "Intel(R) Iris(R) Xe Graphics (TGL GT2)");
        assert_eq!(gpu.driver, "Intel open-source Mesa driver Mesa 23.2.1");
    }

    #[test]
    fn vulkaninfo_driver_version_distinguishes_otherwise_equal_gpus() {
        let summary = |version: &str| {
            format!("GPU0:\n\tdriverVersion = {version}\n\tdeviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\n\tdeviceName = Intel(R) Graphics\n\tdriverName = Intel\n\tdriverInfo =\n")
        };
        let (a, b) = (
            parse_vulkaninfo(&summary("23.2.1")).unwrap(),
            parse_vulkaninfo(&summary("24.0.0")).unwrap(),
        );
        assert_eq!(a.driver, "Intel 23.2.1");
        assert_ne!(a, b);
        assert!(!a.driver.ends_with(' '));
    }

    #[test]
    fn drm_skips_card_without_ids_and_picks_the_next() {
        let root = std::env::temp_dir().join(format!("benchkit-drm-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("card0/device")).unwrap();
        let dev = root.join("card1/device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("vendor"), "0x8086\n").unwrap();
        std::fs::write(dev.join("device"), "0x9a49\n").unwrap();
        assert_eq!(drm_gpu(&root).unwrap().name, "pci 8086:9a49");
        std::fs::remove_dir_all(root.join("card1")).unwrap();
        let err = drm_gpu(&root).unwrap_err();
        assert!(err.contains("card0"), "{err}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn vulkaninfo_without_devices_is_error() {
        assert!(parse_vulkaninfo("Devices:\n========\n").is_err());
    }

    #[test]
    fn drm_reads_pci_ids_and_kernel_driver() {
        let root = std::env::temp_dir().join(format!("benchkit-drm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dev = root.join("card0/device");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(root.join("card0-HDMI-A-1")).unwrap();
        std::fs::write(dev.join("vendor"), "0x8086\n").unwrap();
        std::fs::write(dev.join("device"), "0x9a49\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../../../bus/pci/drivers/i915", dev.join("driver")).unwrap();
        let gpu = drm_gpu(&root).unwrap();
        let driver = if cfg!(unix) { "i915" } else { "unknown" };
        assert_eq!(
            (gpu.name.as_str(), gpu.driver.as_str()),
            ("pci 8086:9a49", driver)
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn drm_without_cards_is_error() {
        let root = std::env::temp_dir().join(format!("benchkit-drm-empty-{}", std::process::id()));
        std::fs::create_dir_all(root.join("card0-eDP-1")).unwrap();
        assert!(drm_gpu(&root).unwrap_err().contains("no DRM card"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
