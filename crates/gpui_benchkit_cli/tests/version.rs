use std::process::Command;

#[test]
fn version_flags_print_name_and_crate_version() {
    for flag in ["--version", "-V"] {
        let out = Command::new(env!("CARGO_BIN_EXE_gpui-benchkit"))
            .arg(flag)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{flag}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("gpui-benchkit {}\n", env!("CARGO_PKG_VERSION")),
            "{flag}"
        );
    }
}
