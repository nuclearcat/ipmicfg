use super::*;
use crate::cli::{BiosProfile, DellInput, ProfileOptions, ThermalProfile};
use Operation::{Get, QueueBios, Set};

const BIOS: Profile = Profile::Bios(BiosProfile::Performance);
const THERMAL: Profile = Profile::Thermal(ThermalProfile::Performance);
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
    desired: Profile,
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
            Set(Profile::Bios(profile)).command(),
            format!("racadm set BIOS.SysProfileSettings.SysProfile '{token}'")
        );
    }
    for (profile, token) in [
        (ThermalProfile::Default, 0),
        (ThermalProfile::Performance, 1),
        (ThermalProfile::MinimumPower, 2),
    ] {
        assert_eq!(
            Set(Profile::Thermal(profile)).command(),
            format!("racadm set System.ThermalSettings.ThermalProfile '{token}'")
        );
    }
}
