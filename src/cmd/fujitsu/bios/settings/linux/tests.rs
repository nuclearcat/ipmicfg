use super::*;
use crate::cli::bios::FUJITSU;
use std::cell::RefCell;

fn info(number: u32) -> String {
    format!("processor  : {number}\nvendor_id : GenuineIntel\ncpu family : 6\nmodel : 63\nflags : vmx msr est ida\n\n")
}

#[test]
fn unknown_cpus_and_guests_do_not_open_msr_devices() {
    for input in [
        "".into(),
        info(0).replace("63", "85"),
        info(0).replace("GenuineIntel", "AuthenticAMD"),
        info(0).replace("msr ", ""),
        info(0).replace("ida", "ida hypervisor"),
        info(0).replace("processor  : 0", "processor  : -1"),
    ] {
        let never_open = |_| -> Option<fn(u64) -> Option<u64>> { panic!("unsupported CPU") };
        assert!(cpu_readings(Query::All, &input, never_open).is_empty());
    }
    assert_eq!(processor(&info(6).replace("63", "79")), Some((6, true)));
}

#[test]
fn only_requested_registers_are_sampled_and_mixed_values_are_identified() {
    let reads = &RefCell::new(Vec::new());
    let query = FUJITSU.query("turbo").unwrap();
    let rows = cpu_readings(query, &(info(0) + &info(5)), |cpu| {
        Some(move |address| {
            reads.borrow_mut().push((cpu, address));
            Some(if cpu == 0 { 0 } else { 1 << 38 })
        })
    });
    assert_eq!(*reads.borrow(), [(0, 0x1a0), (5, 0x1a0)]);
    assert_eq!(rows, [Reading::new("turbo", "mixed", "CPU registers")]);
}

#[test]
fn reads_fixed_registers_once_and_decodes_positive_and_negative_controls() {
    let reads = RefCell::new(Vec::new());
    let rows = cpu_readings(Query::All, &info(2), |cpu| {
        assert_eq!(cpu, 2);
        Some(|reg| {
            reads.borrow_mut().push(reg);
            Some(match reg {
                0x3a => 5,
                0xe2 => 0x8001,
                0x1a0 => 1 << 16,
                0x1a4 => 0b1010,
                0x1fc => 0,
                _ => panic!("unexpected register"),
            })
        })
    });
    assert_eq!(*reads.borrow(), [0x3a, 0xe2, 0x1a0, 0x1a4, 0x1fc]);
    let expected = [
        ("virtualization", "on"),
        ("c-state-limit", "C2"),
        ("speedstep", "on"),
        ("turbo", "on"),
        ("hardware-prefetch", "on"),
        ("adjacent-prefetch", "off"),
        ("dcu-streamer", "on"),
        ("dcu-ip", "off"),
        ("c1e", "off"),
    ];
    assert_eq!(rows.len(), expected.len());
    for (name, value) in expected {
        assert!(FUJITSU.query(name).is_ok());
        assert!(
            rows.iter().any(|r| r.name == name && r.value == value),
            "{name}"
        );
    }
}

#[test]
fn missing_and_reserved_register_values_do_not_imply_on_or_off() {
    assert_eq!(decode("turbo", 0, false), None);
    assert_eq!(decode("turbo", 1 << 38, false), Some("off"));
    assert_eq!(decode("c-state-limit", 0xf, true), None);
    assert_eq!(decode("virtualization", 4, true), None);
    assert_eq!(decode("virtualization", 1, true), Some("off"));
    assert_eq!(decode("c1e", 2, true), Some("on"));
    let two = info(0) + &info(2);
    let rows = cpu_readings(Query::All, &two, |cpu| {
        Some(move |reg| (cpu == 0 || reg != 0x1a4).then_some(0))
    });
    assert!(!rows.iter().any(|row| row.name.contains("prefetch")));
    assert!(rows.iter().any(|row| row.name == "speedstep"));
    assert!(cpu_readings(Query::All, &two, |cpu| (cpu == 0).then_some(|_| Some(0))).is_empty());
}

#[test]
fn linux_turbo_policy_does_not_override_the_cpu_reading() {
    let mut rows = vec![Reading::new("turbo", "on", "CPU registers")];
    turbo_policy(&mut rows, "1\n");
    assert_eq!(
        rows,
        [Reading::new(
            "turbo",
            "on",
            "CPU registers, blocked by Linux"
        )]
    );
    let mut rows = vec![];
    turbo_policy(&mut rows, "2");
    assert!(rows.is_empty());
    turbo_policy(&mut rows, "0\n");
    assert_eq!(
        rows,
        [Reading::new("turbo", "allowed", "Linux intel_pstate")]
    );
}
