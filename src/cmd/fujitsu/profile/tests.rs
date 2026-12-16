//! All mutating operations use this simulated transport.
use super::*;
use serde_json::json;

const SAMPLE: &[u8] = include_bytes!("../../../../tests/fixtures/fujitsu-system-config.json");
const VERSIONS: &[u8] = br#"{"Server":{"@Version":"1.01","SystemConfig":{
    "BiosConfig":{"@Version":"1.03"},"IrmcConfig":{"@Version":"1.04"}
}}}"#;
const POWER: Selection = Selection::Power(Some(IrmcPowerProfile::Performance));
const BIOS: Selection = Selection::Bios(Some(IrmcBiosProfile::Performance), false);

fn options() -> FujitsuProfileOptions {
    FujitsuProfileOptions {
        from: None,
        irmc: Some("fixture.invalid".into()),
        user: Some("fixture".into()),
        ca_cert: None,
        dry_run: false,
        yes: false,
        password_stdin: false,
    }
}

fn session(id: u32, status: &str) -> Vec<u8> {
    json!({"Session":{"Id":id, "WorkSequence":"applyProfile", "Status":status}})
        .to_string()
        .into_bytes()
}

fn changed(field: &str, value: Value) -> Vec<u8> {
    let mut doc: Value = serde_json::from_slice(SAMPLE).unwrap();
    *doc["Server"]["SystemConfig"].pointer_mut(field).unwrap() = value;
    doc.to_string().into_bytes()
}

#[test]
fn previews_cancellation_and_unchanged_modes_cannot_submit() {
    for (selection, dry_run, prompt) in [
        (Selection::Power(None), false, false),
        (Selection::Bios(None, false), false, false),
        (BIOS, true, false),
        (POWER, true, false),
        (BIOS, false, true),
        (POWER, false, true),
        (
            Selection::Power(Some(IrmcPowerProfile::Automatic)),
            false,
            false,
        ),
        (
            Selection::Bios(Some(IrmcBiosProfile::BalancedPerformance), false),
            false,
            false,
        ),
    ] {
        let mut asked = false;
        let mut gets = 0;
        let result = execute(
            selection,
            &FujitsuProfileOptions {
                dry_run,
                ..options()
            },
            |req| {
                gets += 1;
                match req {
                    Request::Stored => Ok(SAMPLE.to_vec()),
                    Request::Version if dry_run => Ok(VERSIONS.to_vec()),
                    _ => panic!("unexpected request"),
                }
            },
            |_| {
                asked = true;
                false
            },
            || panic!("unexpected wait"),
        );
        assert_eq!(result.is_err(), prompt);
        assert_eq!(asked, prompt);
        assert_eq!(gets, if dry_run { 2 } else { 1 });
    }
}

#[test]
fn applies_only_the_requested_section_and_tracks_its_session() {
    for selection in [POWER, BIOS] {
        let mut requests = vec![];
        let mut polls = 0;
        let mut waits = 0;
        let mut confirmations = 0;
        execute(
            selection,
            &options(),
            |req| {
                requests.push(req.path());
                Ok(match req {
                    Request::Stored => SAMPLE.to_vec(),
                    Request::Version => VERSIONS.to_vec(),
                    Request::Set { bios, payload } => {
                        assert_eq!(bios, selection.is_bios());
                        let settings = if bios {
                            json!({"BiosConfig":{"@Version":"1.03","@Processing":"execute",
                            "CpuConfig":{"EnergyPerformanceMode":"OptimizedPerformance"}}})
                        } else {
                            json!({"IrmcConfig":{"@Version":"1.04","@Processing":"execute",
                            "PowerSetting":{"ControlMode":"BestPerformance"}}})
                        };
                        assert_eq!(
                            payload,
                            &json!({"Server":{"@Version":"1.01","SystemConfig":settings}})
                        );
                        session(7, "activated")
                    }
                    Request::Status(7) => {
                        polls += 1;
                        session(
                            7,
                            if polls == 1 {
                                "running"
                            } else {
                                "terminated regularly"
                            },
                        )
                    }
                    _ => panic!("unexpected session ID"),
                })
            },
            |_| {
                confirmations += 1;
                true
            },
            || waits += 1,
        )
        .unwrap();
        assert_eq!((confirmations, waits), (1, 2));
        let endpoint = if selection.is_bios() {
            "/rest/v1/Oem/eLCM/ProfileManagement/set?inhibit_reboot"
        } else {
            "/rest/v1/Oem/eLCM/ProfileManagement/set"
        };
        assert_eq!(
            requests,
            [
                "/rest/v1/Oem/eLCM/ProfileManagement/SystemConfig",
                "/rest/v1/Oem/eLCM/ProfileManagement/version",
                "/rest/v1/Oem/eLCM/ProfileManagement/SystemConfig",
                endpoint,
                "/sessionInformation/7/status",
                "/sessionInformation/7/status",
            ]
        );
    }
}

#[test]
fn power_and_energy_enumerations_are_distinct() {
    let sample = Profile::parse(SAMPLE).unwrap();
    for (mode, text) in [
        (IrmcPowerProfile::Disabled, "Disabled"),
        (IrmcPowerProfile::MinimumPower, "MinimumPower"),
        (IrmcPowerProfile::LowNoise, "LowNoise"),
        (IrmcPowerProfile::Performance, "BestPerformance"),
    ] {
        let plan = sample.plan(Selection::Power(Some(mode))).unwrap().unwrap();
        assert_eq!(
            plan["Server"]["SystemConfig"]["IrmcConfig"]["PowerSetting"]["ControlMode"],
            text
        );
    }
    for (mode, text) in [
        (IrmcBiosProfile::EnergyEfficient, "EnergyEfficient"),
        (IrmcBiosProfile::BalancedEnergy, "BalancedEnergy"),
        (IrmcBiosProfile::Performance, "OptimizedPerformance"),
    ] {
        let plan = sample
            .plan(Selection::Bios(Some(mode), false))
            .unwrap()
            .unwrap();
        assert_eq!(
            plan["Server"]["SystemConfig"]["BiosConfig"]["CpuConfig"]["EnergyPerformanceMode"],
            text
        );
    }
}

#[test]
fn bios_dependencies_are_opt_in_and_do_not_change_other_fields() {
    let data = changed(
        "/BiosConfig/CpuConfig",
        json!({
            "PowerTechnology":"EnergyEfficient", "OsEnergyPerformanceOverrideEnabled":false,
            "EnergyPerformanceMode":"BalancedPerformance", "TurboModeEnabled":false
        }),
    );
    let stored = Profile::parse(&data).unwrap();
    assert!(stored
        .plan(BIOS)
        .unwrap_err()
        .contains("--configure-policy"));
    let edit = Selection::Bios(Some(IrmcBiosProfile::Performance), true);
    let body = stored.plan(edit).unwrap().unwrap();
    assert_eq!(
        body["Server"]["SystemConfig"]["BiosConfig"]["CpuConfig"],
        json!({
            "PowerTechnology":"Custom","OsEnergyPerformanceOverrideEnabled":true,
            "EnergyPerformanceMode":"OptimizedPerformance"
        })
    );
}

#[test]
fn missing_settings_conflicts_and_unsupported_versions_fail_before_submission() {
    for (selection, field, value) in [
        (
            BIOS,
            "/IrmcConfig/ServerManagement/PermanentBiosConfigStorageEnabled",
            json!(false),
        ),
        (BIOS, "/IrmcConfig/ServerManagement", Value::Null),
        (BIOS, "/BiosConfig/CpuConfig/PowerTechnology", Value::Null),
        (
            BIOS,
            "/BiosConfig/CpuConfig/OsEnergyPerformanceOverrideEnabled",
            json!("true"),
        ),
        (
            BIOS,
            "/BiosConfig/CpuConfig/EnergyPerformanceMode",
            json!("Unknown"),
        ),
        (BIOS, "/IrmcConfig/@Version", json!("1.01")),
        (BIOS, "/BiosConfig/@Version", json!("2.00")),
        (POWER, "/IrmcConfig/@Version", json!("1.06")),
        (
            POWER,
            "/IrmcConfig/PowerSetting/ControlMode",
            json!("Scheduled"),
        ),
        (
            POWER,
            "/IrmcConfig/PowerSetting/ControlMode",
            json!("Limitation"),
        ),
        (
            POWER,
            "/IrmcConfig/PowerSetting/ControlMode",
            json!("PowerLimit"),
        ),
        (
            POWER,
            "/IrmcConfig/PowerSetting/ControlMode",
            json!("OSControlled"),
        ),
    ] {
        let doc = changed(field, value);
        assert!(execute(
            selection,
            &options(),
            |req| {
                assert!(matches!(req, Request::Stored));
                Ok(doc.clone())
            },
            |_| panic!("unexpected prompt"),
            || panic!("unexpected wait")
        )
        .is_err());
    }
}

#[test]
fn malformed_or_duplicate_fields_are_rejected() {
    for data in [
        &b"{}"[..], b"not JSON", br#"{"Server":{"@Version":"1.01","SystemConfig":{},"SystemConfig":{}}}"#,
        br#"{"Server":{"@Version":"1.01","SystemConfig":{"IrmcConfig":{"@Version":"1.04","PowerSetting":{"ControlMode":"Automatic","ControlMode":"Disabled"}}}}}"#,
    ] {
        assert!(Profile::parse(data).is_err());
    }
}

#[test]
fn changed_snapshot_and_version_mismatch_stop_after_confirmation() {
    for replaced in [true, false] {
        let mut first = true;
        let result = execute(
            POWER,
            &FujitsuProfileOptions {
                yes: true,
                ..options()
            },
            |req| {
                Ok(match req {
                    Request::Stored if first => {
                        first = false;
                        SAMPLE.to_vec()
                    }
                    Request::Stored if replaced => changed(
                        "/IrmcConfig/PowerSetting/ControlMode",
                        json!("MinimumPower"),
                    ),
                    Request::Version if replaced => VERSIONS.to_vec(),
                    Request::Version => changed("/IrmcConfig/@Version", json!("1.05")),
                    _ => panic!("must not submit a change"),
                })
            },
            |_| panic!("--yes skips the prompt"),
            || panic!("unexpected wait"),
        );
        assert!(result.is_err());
    }
}

#[test]
fn ambiguous_job_results_are_never_retried_as_writes() {
    for result in [
        Err("transport failure".to_owned()),
        Ok(b"{}".to_vec()),
        Ok(session(12, "failed")),
        Ok(session(9, "terminated regularly")),
        Ok(session(12, "running")),
        Ok(
            br#"{"Session":{"Id":12,"WorkSequence":"anotherJob","Status":"terminated regularly"}}"#
                .to_vec(),
        ),
    ] {
        let mut writes = 0;
        let mut polls = 0;
        let error = execute(
            BIOS,
            &options(),
            |req| match req {
                Request::Stored => Ok(SAMPLE.to_vec()),
                Request::Version => Ok(VERSIONS.to_vec()),
                Request::Set { .. } => {
                    writes += 1;
                    Ok(session(12, "activated"))
                }
                Request::Status(12) => {
                    polls += 1;
                    result.clone()
                }
                _ => panic!("session switched"),
            },
            |_| true,
            || (),
        )
        .unwrap_err();
        assert!(error.contains("12"));
        assert_eq!(writes, 1);
        assert!(polls == 1 || polls == MAX_POLLS);
    }
}

fn setting(arg: &str) -> Selection {
    Selection::SetBios(crate::cli::bios::FUJITSU.edit(arg).unwrap())
}

#[test]
fn individual_bios_settings_submit_only_one_typed_field_with_deferred_activation() {
    let changes = [
        ("hyper-threading=off", "HyperThreadingEnabled", json!(false)),
        ("virtualization=off", "VtEnabled", json!(false)),
        ("vt-d=off", "VtdEnabled", json!(false)),
        (
            "hardware-prefetch=off",
            "HardwarePrefetcherEnabled",
            json!(false),
        ),
        (
            "adjacent-prefetch=off",
            "AdjacentCacheLinePrefetchEnabled",
            json!(false),
        ),
        (
            "dcu-streamer=off",
            "DcuStreamerPrefetchEnabled",
            json!(false),
        ),
        ("dcu-ip=off", "DcuIpPrefetchEnabled", json!(false)),
        ("active-cores=6", "ActiveProcessorCores", json!("6")),
        ("qpi-speed=8.0gts", "QpiLinkSpeed", json!("8.0GTs")),
        (
            "power-technology=EnergyEfficient",
            "PowerTechnology",
            json!("EnergyEfficient"),
        ),
        ("turbo=off", "TurboModeEnabled", json!(false)),
        ("speedstep=off", "EnhancedSpeedStepEnabled", json!(false)),
        (
            "os-energy-override=off",
            "OsEnergyPerformanceOverrideEnabled",
            json!(false),
        ),
        (
            "utilization=unbalanced",
            "UtilizationProfile",
            json!("Unbalanced"),
        ),
        ("c1e=off", "C1ESupportEnabled", json!(false)),
        ("c3-report=on", "C3ReportEnabled", json!(true)),
        ("c6-report=off", "C6ReportEnabled", json!(false)),
        ("c-state-limit=c0", "CStateLimit", json!("C0")),
        ("numa=off", "NumaEnabled", json!(false)),
        (
            "ddr-performance=energyoptimized",
            "DdrPerformance",
            json!("EnergyOptimized"),
        ),
    ];
    assert_eq!(changes.len(), crate::cli::bios::FUJITSU.fields.len());
    for (input, key, next) in changes {
        let section = match key {
            "NumaEnabled" | "DdrPerformance" => "MemoryConfig",
            _ => "CpuConfig",
        };
        let mut steps = vec![];
        let mut confirmed = false;
        execute(
            setting(input),
            &options(),
            |req| {
                steps.push(req.path());
                Ok(match req {
                    Request::Stored => SAMPLE.to_vec(),
                    Request::Version => VERSIONS.to_vec(),
                    Request::Set { bios, payload } => {
                        assert!(bios);
                        assert_eq!(
                            payload,
                            &json!({"Server":{"@Version":"1.01",
                            "SystemConfig":{"BiosConfig":{"@Version":"1.03",
                            "@Processing":"execute", (section):{(key):next}}}}}),
                            "{input}"
                        );
                        session(24, "running")
                    }
                    Request::Status(24) => session(24, "terminated regularly"),
                    _ => panic!("unexpected session"),
                })
            },
            |_| {
                confirmed = true;
                true
            },
            || (),
        )
        .unwrap();
        assert!(confirmed);
        assert_eq!(
            steps,
            [
                "/rest/v1/Oem/eLCM/ProfileManagement/SystemConfig",
                "/rest/v1/Oem/eLCM/ProfileManagement/version",
                "/rest/v1/Oem/eLCM/ProfileManagement/SystemConfig",
                "/rest/v1/Oem/eLCM/ProfileManagement/set?inhibit_reboot",
                "/sessionInformation/24/status",
            ]
        );
    }
}

#[test]
fn individual_setting_reads_and_previews_do_not_post() {
    use crate::cli::bios::FUJITSU;
    for (selection, dry_run, cancel) in [
        (
            Selection::Inspect(FUJITSU.query("all").unwrap()),
            false,
            false,
        ),
        (
            Selection::Inspect(FUJITSU.query("turbo").unwrap()),
            false,
            false,
        ),
        (setting("turbo=on"), false, false),
        (setting("c-state-limit=c6-retention"), false, false),
        (setting("turbo=off"), true, false),
        (setting("numa=off"), false, true),
    ] {
        let mut gets = 0;
        let mut asked = false;
        let result = execute(
            selection,
            &FujitsuProfileOptions {
                dry_run,
                ..options()
            },
            |request| {
                gets += 1;
                match request {
                    Request::Stored => Ok(SAMPLE.to_vec()),
                    Request::Version if dry_run => Ok(VERSIONS.to_vec()),
                    _ => panic!("unexpected request"),
                }
            },
            |_| {
                asked = true;
                false
            },
            || panic!("unexpected polling"),
        );
        assert_eq!(result.is_err(), cancel);
        assert_eq!(asked, cancel);
        assert_eq!(gets, if dry_run { 2 } else { 1 });
    }
}

#[test]
fn individual_setting_writes_require_confirmed_fields_storage_and_policy() {
    for (key, value) in [
        ("/BiosConfig/CpuConfig/TurboModeEnabled", Value::Null),
        ("/BiosConfig/CpuConfig/TurboModeEnabled", json!("true")),
        (
            "/BiosConfig/CpuConfig/PowerTechnology",
            json!("EnergyEfficient"),
        ),
        ("/BiosConfig/CpuConfig/PowerTechnology", Value::Null),
        (
            "/IrmcConfig/ServerManagement/PermanentBiosConfigStorageEnabled",
            json!(false),
        ),
        ("/IrmcConfig/@Version", json!("1.01")),
        ("/BiosConfig/@Version", json!("1.05")),
    ] {
        let sample = changed(key, value);
        let result = execute(
            setting("turbo=off"),
            &options(),
            |request| {
                assert!(matches!(request, Request::Stored));
                Ok(sample.clone())
            },
            |_| panic!("unexpected confirmation"),
            || panic!("unexpected polling"),
        );
        assert!(result.is_err(), "{key}");
    }
    let other = Profile::parse(&changed(
        "/BiosConfig/CpuConfig/PowerTechnology",
        json!("EnergyEfficient"),
    ))
    .unwrap();
    let change = other
        .plan(setting("power-technology=custom"))
        .unwrap()
        .unwrap();
    assert_eq!(
        change["Server"]["SystemConfig"]["BiosConfig"]["CpuConfig"],
        json!({"PowerTechnology":"Custom"})
    );
    assert!(other.plan(setting("numa=off")).unwrap().is_some());
    let unknown = Profile::parse(&changed(
        "/BiosConfig/MemoryConfig/DdrPerformance",
        json!("other"),
    ))
    .unwrap();
    assert!(unknown
        .plan(setting("ddr-performance=EnergyOptimized"))
        .is_err());
}

#[test]
fn changed_individual_settings_during_review_abort_before_submission() {
    for path in [
        "/BiosConfig/CpuConfig/TurboModeEnabled",
        "/BiosConfig/MemoryConfig/NumaEnabled",
    ] {
        let mut first = true;
        let err = execute(
            setting("turbo=off"),
            &options(),
            |request| {
                Ok(match request {
                    Request::Stored if first => {
                        first = false;
                        SAMPLE.to_vec()
                    }
                    Request::Stored => changed(path, json!(false)),
                    Request::Version => VERSIONS.to_vec(),
                    _ => panic!("write after concurrent change"),
                })
            },
            |_| true,
            || panic!("unexpected polling"),
        )
        .unwrap_err();
        assert!(err.contains("changed during review"));
    }
}
