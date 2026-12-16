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

fn offline_output(args: &[&str]) -> String {
    let out = run(args, &[]);
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{args:?} {out:?}"
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn vendor_help_is_consistent_and_includes_safe_examples() {
    for vendor in ["dell", "fujitsu"] {
        for leaf in ["bios", "thermal", "power"] {
            let guide = offline_output(&[vendor, leaf, "--help"]);
            assert_eq!(offline_output(&[vendor, leaf, "help"]), guide);
            assert_eq!(offline_output(&["help", vendor, leaf]), guide);
            assert!(guide.contains(&format!("Usage: ipmicfg {vendor} {leaf}")));
            assert!(guide.contains("Examples"));
            assert_eq!(guide.contains("--host"), vendor == "fujitsu");
            if leaf == "bios" {
                assert!(guide.contains("bios list") && guide.contains("--dry-run"));
                assert!(guide.contains("manual reboot"));
            }
        }
    }
    let dell = offline_output(&["dell", "BIOS.SysProfileSettings", "help"]);
    assert!(dell.contains("ALL pending BIOS changes"));
    let fujitsu = offline_output(&["irmc", "bios", "help"]);
    assert!(fujitsu.contains("--irmc") && fujitsu.contains("eLCM"));
    assert!(fujitsu.contains("ipmicfg fujitsu bios --get all"));
}

#[test]
fn trailing_help_exits_before_connecting_or_opening_input() {
    for args in [
        &["status", "help"][..],
        &["raw", "help"],
        &["sel", "delete", "help"],
        &["user", "name", "help"],
        &["dell", "bios", "--no-color", "help"],
        &["fujitsu", "thermal", "help", "--no-color"],
        &["fujitsu", "bios", "--from", "missing.json", "help"],
        &["-H", "invalid", "fujitsu", "power", "help"],
    ] {
        assert!(offline_output(args).contains("Usage: ipmicfg"), "{args:?}");
    }
}

#[test]
fn bios_lists_are_offline_and_show_individual_controls() {
    for (vendor, model, profile) in [
        ("fujitsu", "RX2540 M1", "balanced-energy"),
        ("dell", "R730xd", "dapc"),
    ] {
        let text = offline_output(&[vendor, "bios", "list"]);
        assert_eq!(
            offline_output(&["-d", "/missing", vendor, "bios", "--no-color", "list"]),
            text
        );
        for term in [
            model,
            "Offline",
            profile,
            "hyper-threading",
            "--set NAME=VALUE",
        ] {
            assert!(text.contains(term), "{term} in {text}");
        }
        assert!(text.lines().all(|line| line.chars().count() <= 80));
    }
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

#[test]
fn fujitsu_previews_work_offline_without_replaying_other_settings() {
    let data = include_bytes!("fixtures/fujitsu-system-config.json");
    for (group, expected, unrelated) in [
        ("bios", "OptimizedPerformance", "PowerSetting"),
        ("power", "BestPerformance", "CpuConfig"),
    ] {
        let out = run(
            &[
                "irmc",
                group,
                "--from",
                "-",
                "--profile",
                "performance",
                "--dry-run",
            ],
            data,
        );
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains(expected) && text.contains("No change submitted"));
        assert!(
            !text.contains(unrelated)
                && !text.contains("TurboModeEnabled")
                && !text.contains("MonitoringEnabled")
        );
        assert!(out.stderr.is_empty());
    }
}

#[test]
fn fujitsu_ipmiview_only_shows_the_power_mode_and_elcm_prerequisites() {
    let input =
        b"\xef\xbb\xbf[IPMI]\r\nManufacturerID=0x02880\r\nPowerControlMode=LowNoiseMode\r\n\
        LicenseStatuseLCM=PermanentLicense\r\nSDCardStatus=Present_Mounted\r\nDNSName=private\r\n\
        [Other]\r\nPowerControlMode=Disabled\n";
    let out = run(&["fujitsu", "power", "--from", "-"], input);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("LowNoise") && text.contains("Mounted") && text.contains("Permanent"));
    assert!(!text.contains("private") && !text.contains("Disabled"));
    for args in [
        &["fujitsu", "bios", "--from", "-"][..],
        &[
            "fujitsu",
            "power",
            "--from",
            "-",
            "--profile",
            "performance",
            "--dry-run",
        ],
    ] {
        assert!(!run(args, input).status.success());
    }
    for bad in [
        "ManufacturerID=674\nPowerControlMode=Automatic",
        "ManufacturerID=10368\nPowerControlMode=Disabled\nPowerControlMode=Automatic",
        "ManufacturerID=10368\nPowerControlMode=bad\x1b[31m",
    ] {
        let out = run(
            &["fujitsu", "power", "--from", "-"],
            format!("[IPMI]\n{bad}").as_bytes(),
        );
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.contains(&0x1b));
    }
}

#[test]
fn fujitsu_source_conflicts_fail_before_login_or_file_access() {
    let host = "example:fixture@127.0.0.1";
    for args in [
        &["-H", host, "fujitsu", "bios", "--from", "missing.json"][..],
        &[
            "-d",
            "/dev/ipmi0",
            "fujitsu",
            "power",
            "--from",
            "missing.json",
        ],
        &[
            "fujitsu",
            "bios",
            "--irmc",
            "example.invalid",
            "--user",
            "mock",
            "-H",
            host,
        ],
        &[
            "fujitsu",
            "power",
            "--from",
            "missing.json",
            "-d",
            "/dev/ipmi1",
        ],
        &[
            "fujitsu",
            "bios",
            "--from",
            "missing.json",
            "--profile",
            "performance",
        ],
        &[
            "fujitsu",
            "bios",
            "--irmc",
            "example.invalid",
            "--user",
            "mock",
            "--password-stdin",
            "--profile",
            "performance",
        ],
    ] {
        let out = run(args, &[]);
        assert!(!out.status.success());
        let msg = String::from_utf8(out.stderr).unwrap();
        assert!(
            msg.contains("omit --host") || msg.contains("--dry-run"),
            "{msg}"
        );
        assert!(!msg.contains("missing.json") && !msg.contains("fixture"));
    }
}

#[test]
fn fujitsu_rejects_oversized_and_malformed_profiles_without_printing_them() {
    for bad in [
        vec![b'x'; 1024 * 1024 + 1],
        br#"{"Server":{"@Version":"fixture","#.to_vec(),
    ] {
        let out = run(&["fujitsu", "bios", "--from", "-"], &bad);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let msg = String::from_utf8(out.stderr).unwrap();
        assert!(msg.contains("1 MiB") || msg.contains("invalid eLCM"));
        assert!(!msg.contains("fixture"));
    }
}

#[test]
fn dell_individual_settings_accept_saved_groups_without_touching_a_device() {
    let data = b"SysProfile=Custom\nLogicalProc=Enabled\n#ProcCStates=Disabled\n\
        ProcTurboMode=Disabled (Pending Value=Enabled)\nPassword=ignored\n";
    let get = run(&["dell", "bios", "--get", "all", "--from", "-"], data);
    assert!(get.status.success(), "{get:?}");
    let text = String::from_utf8(get.stdout).unwrap();
    assert!(
        text.contains("hyper-threading") && text.contains("Custom") && text.contains("read-only")
    );
    assert!(text
        .lines()
        .any(|l| l.split_whitespace().eq(["turbo", "off", "on"])));
    assert!(!text.contains("ignored"));
    let get = run(
        &["dell", "bios", "--get", "LogicalProc", "--from", "-"],
        data,
    );
    let text = String::from_utf8(get.stdout).unwrap();
    assert!(
        get.status.success()
            && text.contains("BIOS.ProcSettings.LogicalProc")
            && !text.contains("turbo")
    );
    let preview = run(
        &[
            "dell",
            "bios",
            "--from",
            "-",
            "--set",
            "hyper-threading=off",
            "--queue",
            "--dry-run",
        ],
        data,
    );
    assert!(preview.status.success(), "{preview:?}");
    let text = String::from_utf8(preview.stdout).unwrap();
    assert!(text.contains("racadm set BIOS.ProcSettings.LogicalProc 'Disabled'"));
    assert!(text.contains("ALL pending BIOS") && text.contains("No write or job sent"));
}

#[test]
fn fujitsu_individual_settings_accept_typed_snapshots_and_preview_only_requested_data() {
    let data = include_bytes!("fixtures/fujitsu-system-config.json");
    let get = run(&["irmc", "bios", "--from", "-", "--get", "all"], data);
    let text = String::from_utf8(get.stdout).unwrap();
    assert!(
        get.status.success() && text.contains("hyper-threading") && text.contains("c6-retention")
    );
    assert!(text.contains("ddr-performance") && !text.contains("MonitoringEnabled"));
    for (arg, expected, absent) in [
        (
            "TurboModeEnabled=off",
            r#""TurboModeEnabled": false"#,
            "MemoryConfig",
        ),
        (
            "ddr-performance=EnergyOptimized",
            r#""DdrPerformance": "EnergyOptimized""#,
            "CpuConfig",
        ),
    ] {
        let out = run(
            &["fujitsu", "bios", "--from", "-", "--set", arg, "--dry-run"],
            data,
        );
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.contains(expected)
                && text.contains("inhibit_reboot")
                && text.contains("No change submitted")
        );
        assert!(!text.contains(absent) && !text.contains("MonitoringEnabled"));
    }
}

#[test]
fn bios_set_and_get_reject_ambiguous_requests_before_any_io() {
    for vendor in ["fujitsu", "dell"] {
        for extra in [
            "list --get all",
            "list --set turbo=on",
            "--get turbo --set turbo=off",
            "--get turbo --yes",
            "--get turbo --dry-run",
            "--set turbo=on --dry-run --yes",
            "--set turbo=off --set c1e=off",
            "--set turbo=invalid",
            "--set unknown=on",
            "--set turbo=off --profile performance",
        ] {
            let mut args = vec![vendor, "bios", "--from", "should-not-open"];
            args.extend(extra.split_whitespace());
            let out = run(&args, &[]);
            assert_eq!(out.status.code(), Some(2), "{args:?} {out:?}");
            assert!(out.stdout.is_empty());
        }
        let out = run(
            &[
                vendor,
                "bios",
                "--from",
                "should-not-open",
                "--set",
                "turbo=on",
            ],
            &[],
        );
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            !out.status.success() && err.contains("--dry-run") && !err.contains("should-not-open")
        );
    }
    for args in [
        &["fujitsu", "bios", "--set", "turbo=on"][..],
        &["fujitsu", "bios", "--get", "all", "--configure-policy"],
        &["fujitsu", "bios", "--get", "all", "--yes"],
        &[
            "fujitsu",
            "bios",
            "--get",
            "all",
            "--profile",
            "performance",
        ],
        &["fujitsu", "bios", "--get", "all", "--set", "turbo=off"],
        &["fujitsu", "bios", "--get", "unknown"],
        &[
            "fujitsu",
            "bios",
            "--from",
            "-",
            "--set",
            "c1e=on",
            "--configure-policy",
        ],
        &["dell", "bios", "--from", "-", "--get", "all", "--queue"],
        &["dell", "thermal", "--set", "turbo=off"],
        &["fujitsu", "power", "--set", "turbo=off"],
    ] {
        assert_eq!(run(args, &[]).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn bare_fujitsu_get_uses_the_selected_ipmi_device_and_never_asks_for_a_profile() {
    for args in [
        &["fujitsu", "bios", "--get", "all"][..],
        &[
            "irmc",
            "bios",
            "--sockets",
            "1",
            "--get",
            "ActiveProcessorCores",
        ],
        &["fujitsu", "bios", "--get", "turbo"],
    ] {
        let mut query = Vec::from(args);
        query.extend(["--device", "/no-such-device/ipmi-test"]);
        let out = run(&query, &[]);
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?} {err}");
        assert!(err.contains("/no-such-device/ipmi-test"), "{err}");
        assert!(!err.contains("--irmc") && !err.contains("password"));
        assert!(out.stdout.is_empty());
    }
}
