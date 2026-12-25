use std::process::Command;

#[test]
fn program_starts_and_ends_without_an_error() {
    let status = Command::new(env!("CARGO_BIN_EXE_samtis")).status().unwrap();

    assert!(status.success());
}
