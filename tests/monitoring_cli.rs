//! Exercise the compiled CLI without opening any IPMI device.
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run(args: &[&str], stdin: &[u8]) -> Output {
    let mut process = Command::new(env!("CARGO_BIN_EXE_ipmicfg"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    process.stdin.take().unwrap().write_all(stdin).unwrap();
    process.wait_with_output().unwrap()
}

#[test]
fn saved_reports_work_offline_and_omit_unrelated_keys() {
    for (group, data, expected) in [
        (
            "System.ThermalSettings",
            "MinimumFanSpeed=255",
            "Automatic (255)",
        ),
        ("bios", "SysProfile=PerfOptimized", "PerfOptimized"),
        ("power", "#Realtime.Power=300 W", "300 W"),
    ] {
        let data = format!("{data}\r\nUnknown=ignored\r\n");
        let output = run(&["dell", group, "--from", "-"], data.as_bytes());
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("supplied RACADM output") && text.contains(expected));
        assert!(!text.contains("ignored"));
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn remote_or_secondary_targets_fail_before_connecting_or_opening_a_report() {
    let host = "user:fixture@127.0.0.1";
    for args in [
        &["-H", host, "dell", "thermal", "--from", "-"][..],
        &["dell", "thermal", "--from", "-", "--host", host],
        &["-d", "/dev/ipmi1", "dell", "bios", "--from", "missing.txt"],
        &[
            "dell",
            "bios",
            "--profile",
            "performance",
            "--dry-run",
            "-H",
            host,
        ],
        &["dell", "power", "-d", "/dev/ipmi1"],
    ] {
        let output = run(args, &[]);
        assert!(!output.status.success());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("primary local IPMI device"), "{error}");
        assert!(!error.contains("fixture"));
    }
}

#[test]
fn oversized_saved_reports_are_rejected_before_display() {
    let mut data = b"SysProfile=Custom\n".to_vec();
    data.resize(64 * 1024 + 1, b' ');
    let output = run(&["dell", "bios", "--from", "-"], &data);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8(output.stderr).unwrap().contains("64 KiB"));
}
