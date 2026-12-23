//! The built program, run as a user would, with commands that touch no drive.

use std::process::Command;

fn pyro(args: &[&str]) -> (Option<i32>, String) {
    let run = Command::new(env!("CARGO_BIN_EXE_pyro"))
        .args(args)
        .output()
        .unwrap();
    (
        run.status.code(),
        String::from_utf8_lossy(&run.stdout).into(),
    )
}

#[test]
fn arguments_reach_the_program_and_the_status_comes_back() {
    let (code, out) = pyro(&["--version"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("pyro "), "{out}");
    assert_eq!(pyro(&["fly"]).0, Some(2));
}
