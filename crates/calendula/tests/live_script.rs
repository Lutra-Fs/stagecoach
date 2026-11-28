#[test]
fn operator_script_uses_only_scoped_conditional_writes_and_stops_on_uncertainty() {
    let output = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/live_script.py"))
        .output()
        .expect("python3 is required to validate the operator script with a local fake");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
