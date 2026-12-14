//! API-001: the separate example program builds against the public library and runs a plan and
//! an apply with an in-process fake backend (no network, no worker).

use std::process::Command;

#[test]
fn example_plans_and_applies_a_fixture_project() {
    let out = Command::new(env!("CARGO"))
        .args(["run", "--quiet", "--example", "library"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for needle in [
        "plan: 2 scene(s)",
        "built harbor -> output/harbor.png",
        "built lighthouse -> output/lighthouse.png",
        "exit code 0",
    ] {
        assert!(stdout.contains(needle), "missing {needle:?} in:\n{stdout}");
    }
}
