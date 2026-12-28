use std::process::Command;

fn compare(args: &[&str]) -> (String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_gpui-benchkit"))
        .arg("compare")
        .args(args)
        .output()
        .unwrap();
    (
        String::from_utf8(out.stdout).unwrap(),
        out.status.code().unwrap(),
    )
}

#[test]
fn markdown_refuses_non_numeric_threshold_with_exit_2() {
    let (stdout, code) = compare(&["a.json", "b.json", "--threshold", "bad", "--markdown"]);
    assert_eq!(code, 2);
    assert!(
        stdout.starts_with("### ⚠️ compare refused\n\n```\n--threshold `bad`: "),
        "{stdout}"
    );
    assert!(!stdout.contains("usage:"), "{stdout}");
}

#[test]
fn markdown_refuses_negative_threshold_with_exit_2() {
    let (stdout, code) = compare(&["a.json", "b.json", "--threshold", "-1", "--markdown"]);
    assert_eq!(code, 2);
    assert_eq!(
        stdout,
        "### ⚠️ compare refused\n\n```\ninvalid --threshold -1\n```\n"
    );
}

#[test]
fn plain_invalid_threshold_prints_nothing_to_stdout() {
    let (stdout, code) = compare(&["a.json", "b.json", "--threshold", "bad"]);
    assert_eq!((stdout.as_str(), code), ("", 2));
}
