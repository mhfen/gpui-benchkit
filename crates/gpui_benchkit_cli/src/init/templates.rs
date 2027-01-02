//! Sample bench and PR workflow written by `init`.

const BENCH: &str = include_str!("../../templates/bench.rs.tmpl");
const WORKFLOW: &str = include_str!("../../templates/bench.yml.tmpl");

/// The template has no per-bench placeholder; `_name` is kept for a stable signature.
pub fn render_bench(_name: &str) -> String {
    BENCH.to_string()
}

pub fn render_workflow(package: &str, bench: &str, bench_path: &str, version: &str) -> String {
    WORKFLOW
        .replace("{{package}}", package)
        .replace("{{bench}}", bench)
        .replace("{{bench_path}}", bench_path)
        .replace("{{version}}", version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_bench_substitutes() {
        let out = render_bench("frame");
        assert!(out.contains("group = \"App\""));
        assert!(out.contains("ScenarioSpec::new(\"App\""));
        assert!(!out.contains("group = \"frame\""));
        assert!(!out.contains("ScenarioSpec::new(\"frame\""));
        assert!(!out.contains("{{"));
    }

    #[test]
    fn render_workflow_substitutes() {
        let out = render_workflow("app", "frame", "crates/app/benches/frame.rs", "0.4.0");
        assert!(out.contains("-p app"));
        assert!(out.contains("--bench frame"));
        assert!(out.contains("--version =0.4.0"));
        assert!(out.contains("mhfen/gpui-benchkit@v0.4.0"));
        assert_eq!(out.matches("crates/app/benches/frame.rs").count(), 1);
        assert!(out.contains("BENCH_PATH: 'crates/app/benches/frame.rs'"));
        assert!(out.contains("test -f \"$BENCH_PATH\""));
        for placeholder in ["{{package}}", "{{bench}}", "{{bench_path}}", "{{version}}"] {
            assert!(!out.contains(placeholder), "left {placeholder}");
        }
        assert!(!out.contains("--features bench"));
        assert_eq!(out.matches("clean: false").count(), 1);
        let head = out.find("pull_request.head.sha").unwrap();
        let clean = out.find("clean: false").unwrap();
        assert!(clean > head && out[head..clean].lines().count() <= 2);
        assert_eq!(
            out.matches("if: steps.base.outputs.skip != 'true'").count(),
            2
        );
    }
}
