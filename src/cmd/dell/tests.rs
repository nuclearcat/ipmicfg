use super::*;
use crate::cli::{BiosProfile, DellInput, ProfileOptions, ThermalProfile};
use Operation::{Get, QueueBios, Set};

const BIOS: Change = Change::Bios(BiosProfile::Performance);
const THERMAL: Change = Change::Thermal(ThermalProfile::Performance);
const OLD: &str = "SysProfile=PerfPerWattOptimizedDapc";
const STAGED: &str = "SysProfile=PerfPerWattOptimizedDapc (Pending Value=PerfOptimized)";
const THERMAL_OLD: &str = "ThermalProfile=Default Thermal Profile Settings";
const ACK: &str = "Object value modified successfully";
const JOB: &str = "Commit JID = JID_123456789012\n";

#[test]
fn local_requests_are_exclusive_until_the_first_reader_exits() {
    let path = std::env::current_exe().unwrap();
    let lock = lock_device(&path).unwrap();
    assert!(lock_device(&path).unwrap_err().contains("in progress"));
    drop(lock);
    lock_device(&path).unwrap();
}

#[test]
fn parses_racadm_fields_in_display_order_with_read_only_markers() {
    let data = b"[Key=System.Embedded.1#ThermalSettings.1]\r\n\
        #MFSMinimumLimit=12\r\nMinimumFanSpeed=255\r\n\
        UnknownAction=ignored\r\nThermalProfile=Minimum Power\r\n\0";
    let fields = parse(Group::Thermal, data).unwrap();
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0].key, "ThermalProfile");
    assert_eq!(fields[0].display(), "Minimum Power");
    assert!(!fields[1].read_only);
    assert_eq!(fields[1].display(), "Automatic (255)");
    assert!(fields[2].read_only);
    assert_eq!(fields[2].display(), "12% PWM");
    let fields = parse(
        Group::Power,
        b"#EnergyConsumption.Clear=******** (Write-Only)\n#realtime.power=280 W | 955 Btu/hr",
    )
    .unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].key, "Realtime.Power");
}

#[test]
fn rejects_failed_unrelated_ambiguous_and_unsafe_reports() {
    for invalid in [
        "SysProfile=Custom",
        "MinimumFanSpeed=",
        "MinimumFanSpeed=9\n#minimumfanspeed=5",
        "ThermalProfile=\x1b[31mRed",
        "ThermalProfile=Default\0spoof",
        "ERROR: invalid object\nMinimumFanSpeed=10",
        &format!("ThermalProfile={}", "X".repeat(257)),
    ] {
        assert!(parse(Group::Thermal, invalid.as_bytes()).is_err());
    }
    assert!(parse(Group::Bios, b"SysProfile=\xff").is_err());
}

#[derive(Clone, Copy)]
enum Mode {
    Preview,
    Cancel,
    Accept,
    Yes,
}

fn simulate(
    desired: Change,
    queue: bool,
    mode: Mode,
    expected: &[(Operation, &str)],
) -> Result<(), String> {
    let options = ProfileOptions {
        input: DellInput { from: None },
        dry_run: matches!(mode, Mode::Preview),
        yes: matches!(mode, Mode::Yes),
    };
    let mut script = expected.iter();
    let result = profile::change(
        desired,
        queue,
        &options,
        |op| {
            let &(request, reply) = script.next().expect("unexpected additional operation");
            assert_eq!(op, request);
            if reply == "timeout" {
                return Err(reply.into());
            }
            Ok(reply.as_bytes().to_vec())
        },
        |prompt| {
            assert_eq!(prompt.contains("ALL pending BIOS"), queue);
            match mode {
                Mode::Accept => true,
                Mode::Cancel => false,
                _ => panic!("unexpected confirmation"),
            }
        },
    );
    assert!(script.next().is_none(), "missing operation, got {result:?}");
    result
}

#[test]
fn preview_cancellation_and_unchanged_profiles_do_not_write_or_queue() {
    for (profile, queue, initial) in [(BIOS, true, OLD), (THERMAL, false, THERMAL_OLD)] {
        let steps = [(Get(profile.group()), initial)];
        simulate(profile, queue, Mode::Preview, &steps).unwrap();
        assert!(simulate(profile, queue, Mode::Cancel, &steps)
            .unwrap_err()
            .contains("cancelled"));
    }
    simulate(
        BIOS,
        true,
        Mode::Yes,
        &[(Get(Group::Bios), "SysProfile=PerfOptimized")],
    )
    .unwrap();
    simulate(
        THERMAL,
        false,
        Mode::Yes,
        &[(Get(Group::Thermal), "ThermalProfile=1")],
    )
    .unwrap();
    simulate(BIOS, false, Mode::Yes, &[(Get(Group::Bios), STAGED)]).unwrap();
}

#[test]
fn reject_unknown_read_only_or_conflicting_values_before_writing() {
    for bad in [
        "SysProfile=other",
        "#SysProfile=Custom",
        "PowerSaver=Enabled",
        "SysProfile=Custom (Pending Value=Other)",
        "SysProfile=PerfOptimized (Pending Value=Custom)",
        "SysProfile=Custom (Invalid=PerfOptimized)",
        "timeout",
    ] {
        assert!(simulate(BIOS, true, Mode::Yes, &[(Get(Group::Bios), bad)]).is_err());
    }
    assert!(simulate(THERMAL, true, Mode::Yes, &[]).is_err());
}

#[test]
fn recheck_after_confirmation_catches_a_concurrent_change() {
    let get = Get(Group::Bios);
    let error = simulate(
        BIOS,
        true,
        Mode::Accept,
        &[(get, OLD), (get, "SysProfile=Custom")],
    )
    .unwrap_err();
    assert!(error.contains("changed during confirmation"));
}

#[test]
fn stage_bios_verify_pending_and_only_queue_if_explicit() {
    let get = Get(Group::Bios);
    let stage = [(get, OLD), (Set(BIOS), ACK), (get, STAGED)];
    simulate(BIOS, false, Mode::Yes, &stage).unwrap();
    let mut queue = stage.to_vec();
    queue.push((QueueBios, JOB));
    simulate(BIOS, true, Mode::Yes, &queue).unwrap();
    simulate(BIOS, true, Mode::Yes, &[(get, STAGED), (QueueBios, JOB)]).unwrap();
    simulate(
        BIOS,
        true,
        Mode::Yes,
        &[
            (get, OLD),
            (Set(BIOS), ACK),
            (get, "SysProfile=PerfOptimized"),
        ],
    )
    .unwrap();
}

#[test]
fn uncertain_or_failed_writes_never_retry_or_queue() {
    let get = Get(Group::Bios);
    for failure in ["timeout", "ERROR: invalid value"] {
        assert!(simulate(BIOS, true, Mode::Yes, &[(get, OLD), (Set(BIOS), failure)]).is_err());
    }
    for bad in [
        OLD,
        "timeout",
        "SysProfile=Custom (Pending Value=PerfPerWattOptimizedOs)",
    ] {
        assert!(simulate(
            BIOS,
            true,
            Mode::Yes,
            &[(get, OLD), (Set(BIOS), ACK), (get, bad)]
        )
        .is_err());
    }
    for bad in [
        "timeout",
        "Job created",
        "JID_x",
        "JID_1 JID_2",
        "ERROR: Job JID_9 exists",
    ] {
        let err = simulate(BIOS, true, Mode::Yes, &[(get, STAGED), (QueueBios, bad)]).unwrap_err();
        assert!(err.contains("staged"));
    }
}

#[test]
fn thermal_change_is_verified_without_any_bios_job() {
    let get = Get(Group::Thermal);
    simulate(
        THERMAL,
        false,
        Mode::Accept,
        &[
            (get, THERMAL_OLD),
            (get, THERMAL_OLD),
            (Set(THERMAL), ACK),
            (get, "ThermalProfile=Maximum performance"),
        ],
    )
    .unwrap();
    assert!(simulate(
        THERMAL,
        false,
        Mode::Yes,
        &[
            (get, THERMAL_OLD),
            (Set(THERMAL), ACK),
            (get, "ThermalProfile=2")
        ]
    )
    .is_err());
}

#[test]
fn fixed_command_strings_match_local_racadm_framing() {
    assert_eq!(
        Get(Group::Bios).command(),
        "racadm get BIOS.SysProfileSettings"
    );
    assert_eq!(
        Get(Group::Thermal).command(),
        "racadm get System.ThermalSettings"
    );
    assert_eq!(Get(Group::Power).command(), "racadm get System.Power");
    assert_eq!(QueueBios.command(), "racadm jobqueue create BIOS.Setup.1-1");
    for (profile, token) in [
        (BiosProfile::Performance, "PerfOptimized"),
        (BiosProfile::Dapc, "PerfPerWattOptimizedDapc"),
        (BiosProfile::Os, "PerfPerWattOptimizedOs"),
        (BiosProfile::Dense, "DenseCfgOptimized"),
        (BiosProfile::Custom, "Custom"),
    ] {
        assert_eq!(
            Set(Change::Bios(profile)).command(),
            format!("racadm set BIOS.SysProfileSettings.SysProfile '{token}'")
        );
    }
    for (profile, token) in [
        (ThermalProfile::Default, 0),
        (ThermalProfile::Performance, 1),
        (ThermalProfile::MinimumPower, 2),
    ] {
        assert_eq!(
            Set(Change::Thermal(profile)).command(),
            format!("racadm set System.ThermalSettings.ThermalProfile '{token}'")
        );
    }
}

fn bios_edit(text: &str) -> Change {
    Change::BiosSetting(crate::cli::bios::DELL.edit(text).unwrap())
}

#[test]
fn all_dell_settings_stage_one_fixed_command_and_verify_pending() {
    use crate::cli::bios::DELL;
    // Independent expected key, previous value and wire token for each field.
    let cases = [
        ("hyper-threading=off", "LogicalProc", "Enabled", "Disabled"),
        (
            "virtualization=on",
            "ProcVirtualization",
            "Disabled",
            "Enabled",
        ),
        (
            "hardware-prefetch=on",
            "ProcHwPrefetcher",
            "Disabled",
            "Enabled",
        ),
        (
            "adjacent-prefetch=on",
            "ProcAdjCacheLine",
            "Disabled",
            "Enabled",
        ),
        (
            "dcu-streamer=off",
            "DcuStreamerPrefetcher",
            "Enabled",
            "Disabled",
        ),
        ("dcu-ip=off", "DcuIpPrefetcher", "Enabled", "Disabled"),
        ("active-cores=8", "ProcCores", "All", "8"),
        ("turbo=off", "ProcTurboMode", "Enabled", "Disabled"),
        (
            "energy-efficient-turbo=on",
            "EnergyEfficientTurbo",
            "Disabled",
            "Enabled",
        ),
        ("c1e=off", "ProcC1E", "Enabled", "Disabled"),
        ("c-states=on", "ProcCStates", "Disabled", "Enabled"),
        ("monitor-mwait=off", "MonitorMwait", "Enabled", "Disabled"),
        (
            "collaborative-cpu=on",
            "CollaborativeCpuPerfCtrl",
            "Disabled",
            "Enabled",
        ),
        ("cpu-power=maxperf", "ProcPwrPerf", "SysDbpm", "MaxPerf"),
        ("power-saver=on", "PowerSaver", "Disabled", "Enabled"),
        (
            "energy-bias=lowpower",
            "EnergyPerformanceBias",
            "BalancedPerformance",
            "LowPower",
        ),
        (
            "uncore-frequency=maxufs",
            "UncoreFrequency",
            "DynamicUFS",
            "MaxUFS",
        ),
        ("turbo-cores-1=4", "Proc1TurboCoreNum", "All", "4"),
        ("turbo-cores-2=2", "Proc2TurboCoreNum", "All", "2"),
        (
            "memory-frequency=maxreliability",
            "MemFrequency",
            "MaxPerf",
            "MaxReliability",
        ),
        (
            "patrol-scrub=extended",
            "MemPatrolScrub",
            "Standard",
            "Extended",
        ),
        ("memory-refresh=2x", "MemRefreshRate", "1x", "2x"),
        ("write-data-crc=on", "WriteDataCrc", "Disabled", "Enabled"),
    ];
    assert_eq!(cases.len(), DELL.fields.len());
    for (arg, key, current, next) in cases {
        let desired = bios_edit(arg);
        let (group, path) = if Group::Processor.keys().contains(&key) {
            (Group::Processor, "BIOS.ProcSettings")
        } else {
            (Group::Bios, "BIOS.SysProfileSettings")
        };
        let get = Get(group);
        assert_eq!(get.command(), format!("racadm get {path}"));
        assert_eq!(
            Set(desired).command(),
            format!("racadm set {path}.{key} '{next}'")
        );
        let mut old = String::new();
        if group == Group::Bios {
            for default in [
                "SysProfile=Custom",
                "ProcCStates=Disabled",
                "ProcPwrPerf=SysDbpm",
                "ProcTurboMode=Enabled",
            ] {
                if !default.starts_with(key) {
                    old.push_str(default);
                    old.push('\n');
                }
            }
        }
        old.push_str(&format!("{key}={current}"));
        let pending = format!("{old} (Pending Value={next})");
        simulate(
            desired,
            false,
            Mode::Accept,
            &[
                (get, &old),
                (get, &old),
                (Set(desired), ACK),
                (get, &pending),
            ],
        )
        .unwrap();
        simulate(
            desired,
            true,
            Mode::Yes,
            &[(get, &pending), (QueueBios, JOB)],
        )
        .unwrap();
        simulate(desired, true, Mode::Preview, &[(get, &old)]).unwrap();
    }
}

#[test]
fn individual_changes_require_active_dependencies_and_valid_current_values() {
    for (arg, data) in [
        (
            "turbo=off",
            "SysProfile=PerfPerWattOptimizedDapc\nProcTurboMode=Enabled",
        ),
        (
            "turbo=off",
            "SysProfile=Custom (Pending Value=PerfOptimized)\nProcTurboMode=Enabled",
        ),
        (
            "turbo=off",
            "SysProfile=PerfOptimized (Pending Value=Custom)\nProcTurboMode=Enabled",
        ),
        ("turbo=off", "SysProfile=Custom\n#ProcTurboMode=Enabled"),
        (
            "turbo=off",
            "SysProfile=Custom\nProcTurboMode=Enabled (Pending Value=Enabled)",
        ),
        (
            "turbo=off",
            "SysProfile=Custom\nProcTurboMode=Enabled (Other=Disabled)",
        ),
        ("turbo=off", "SysProfile=Custom\nProcTurboMode=on"),
        (
            "turbo=off",
            "SysProfile=Custom\nProcTurboMode=Enabled\nProcTurboMode=Disabled",
        ),
        ("turbo=off", "ProcTurboMode=Enabled"),
        ("turbo=off", "SysProfile=Custom"),
        (
            "monitor-mwait=off",
            "SysProfile=Custom\nProcCStates=Enabled\nMonitorMwait=Enabled",
        ),
        (
            "collaborative-cpu=on",
            "SysProfile=Custom\nProcPwrPerf=OsDbpm\nCollaborativeCpuPerfCtrl=Disabled",
        ),
        ("active-cores=12", "ProcCores=All\nProc1NumCores=8"),
        ("hyper-threading=on", "#LogicalProc=Disabled"),
        (
            "virtualization=off",
            "ProcVirtualization=Enabled\nProcX2Apic=Enabled",
        ),
    ] {
        let edit = bios_edit(arg);
        assert!(
            simulate(edit, true, Mode::Yes, &[(Get(edit.group()), data)]).is_err(),
            "{arg} {data}"
        );
    }
}

#[test]
fn setting_changes_skip_noops_recheck_dependencies_and_never_queue_after_failure() {
    let edit = bios_edit("turbo=off");
    let get = Get(Group::Bios);
    let old = "SysProfile=Custom\nProcTurboMode=Enabled";
    let changed = "SysProfile=PerfOptimized\nProcTurboMode=Enabled";
    let pending = "SysProfile=Custom\nProcTurboMode=Enabled (Pending Value=Disabled)";
    simulate(
        edit,
        true,
        Mode::Yes,
        &[(get, "SysProfile=Custom\nProcTurboMode=Disabled")],
    )
    .unwrap();
    simulate(edit, false, Mode::Yes, &[(get, pending)]).unwrap();
    assert!(simulate(edit, true, Mode::Cancel, &[(get, old)]).is_err());
    assert!(simulate(edit, true, Mode::Accept, &[(get, old), (get, changed)]).is_err());
    assert!(simulate(edit, true, Mode::Yes, &[(get, old), (Set(edit), "timeout")]).is_err());
    for invalid in [
        old,
        changed,
        "timeout",
        "SysProfile=Custom\nProcTurboMode=Disabled (Pending Value=Enabled)",
    ] {
        assert!(simulate(
            edit,
            true,
            Mode::Yes,
            &[(get, old), (Set(edit), ACK), (get, invalid)]
        )
        .is_err());
    }
    simulate(
        edit,
        true,
        Mode::Yes,
        &[
            (get, old),
            (Set(edit), ACK),
            (get, pending),
            (QueueBios, JOB),
        ],
    )
    .unwrap();
}
