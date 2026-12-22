use super::*;
use ipmi_rs::connection::Message;

pub(super) fn reply(netfn: u8, cmd: u8, cc: u8, data: &[u8]) -> io::Result<Response> {
    let bytes = [&[cc], data].concat();
    Ok(Response::new(Message::new_response(netfn.into(), cmd, bytes), 0).unwrap())
}

pub(super) const SAMPLE: [u8; 18] = [
    0xdc, 0x12, 1, 120, 0, 0, 2, 222, 0, 0, 0, 0, 0x60, 0xe8, 3, 0, 0, 0x40,
];
const BUDGET: [u8; 14] = [0xdc, 0, 0, 0x11, 0x58, 2, 0x10, 0x27, 0, 0, 0, 0, 1, 0];

#[test]
fn complete_dell_monitor_uses_only_read_selectors() {
    let expected: &[(u8, u8, &[u8], &[u8])] = &[
        (0x2c, 2, &[0xdc, 1, 0, 0], &SAMPLE),
        (0x30, 0xb3, &[0x0a, 0], &[4, 1, 15, 0]),
        (0x30, 0xbb, &[], &[3, 4, 5, 0]),
        (0x30, 0x9c, &[7, 1], &[0x11; 24]),
        (6, 0x59, &[0, 0xeb, 0, 0], &[0x11; 9]),
        (6, 0x59, &[0, 0xec, 0, 0], &[0x11; 25]),
        (6, 0x59, &[0, 0xed, 0, 0], &[0x11; 25]),
        (6, 0x59, &[0, 0xea, 0, 0], &[0x11, 44, 1, 0, 0, 2, 99, 0]),
        (0x30, 0xba, &[1, 0xff], &[2]),
    ];
    let mut requests = expected.iter();
    Meter {
        vendor: Some(DELL_IANA),
        send: &mut |n, c, d| {
            let &(netfn, cmd, payload, response) = requests.next().unwrap();
            assert_eq!((n, c, d), (netfn, cmd, payload));
            reply(n, c, 0, response)
        },
    }
    .show(View::All)
    .unwrap();
    assert!(requests.next().is_none());
}

#[test]
fn unverified_manufacturers_receive_only_standard_dcmi_queries() {
    for vendor in [None, Some(0x28), Some(0x157)] {
        let mut requests = 0;
        let mut meter = Meter {
            vendor,
            send: &mut |n, c, d| {
                requests += 1;
                assert_eq!(n, 0x2c);
                match (c, d) {
                    (2, [0xdc, 1, 0, 0]) => reply(n, c, 0, &SAMPLE),
                    (1, [0xdc, 5]) => reply(n, c, 0, &[0xdc, 1, 5, 2, 4, 0, 0xc7, 0xc7, 0x80]),
                    (2, [0xdc, 2, 0xc7, 0]) => {
                        let mut data = SAMPLE;
                        data[13..17].copy_from_slice(&7u32.to_le_bytes());
                        reply(n, c, 0, &data)
                    }
                    (3, [0xdc, 0, 0]) => reply(n, c, 0x80, &BUDGET),
                    _ => panic!("unexpected request {n:02x} {c:02x} {d:02x?}"),
                }
            },
        };
        meter.show(View::All).unwrap();
        assert!(meter.dell_instant().is_err());
        assert!(meter.dell_budget().is_err());
        assert_eq!(requests, 4);
    }
}

#[test]
fn advertised_intervals_only_reject_truncation_and_keep_successful_samples() {
    for caps in [
        &[0xdc, 1, 5, 1, 0][..],
        &[0xdc, 1, 5, 1, 2, 0x81],
        &[0xdc, 1, 5, 1, 1, 0],
    ] {
        let error = Meter {
            vendor: None,
            send: &mut |n, c, _| {
                assert_eq!(c, 1);
                reply(n, c, 0, caps)
            },
        }
        .history()
        .unwrap_err();
        assert!(error.contains("window"));
    }
    let mut seen = Vec::new();
    Meter {
        vendor: None,
        send: &mut |n, c, d| {
            if c == 1 {
                return reply(n, c, 0, &[0xdc, 1, 5, 1, 6, 10, 0x41, 0x81, 0xc7, 0, 0x41]);
            }
            seen.push(d[2]);
            if d[2] == 10 {
                return reply(n, c, 0xc1, &[]);
            }
            let mut sample = SAMPLE;
            sample[13..17].copy_from_slice(&u32::from(d[2]).to_le_bytes());
            reply(n, c, 0, &sample)
        },
    }
    .history()
    .unwrap();
    assert_eq!(seen, [10, 0x41, 0x81, 0xc7]);
}

#[test]
fn missing_dell_sections_fall_back_to_dcmi_and_inactive_dcmi_to_dell() {
    let mut meter = Meter {
        vendor: Some(DELL_IANA),
        send: &mut |n, c, d| match (n, c, d) {
            (6, 0x59, _) => reply(n, c, 0x6f, &[]),
            (0x2c, 3, _) => reply(n, c, 0, &BUDGET),
            (0x2c, 1, _) => reply(n, c, 0, &[0xdc, 1, 5, 1, 1, 1]),
            (0x2c, 2, [0xdc, 2, 1, 0]) => {
                let mut sample = SAMPLE;
                sample[13..17].copy_from_slice(&1u32.to_le_bytes());
                reply(n, c, 0, &sample)
            }
            (0x2c, 2, [0xdc, 1, 0, 0]) => {
                let mut sample = SAMPLE;
                sample[17] = 0;
                reply(n, c, 0, &sample)
            }
            (0x30, 0xb3, _) => reply(n, c, 0, &[4, 1, 15, 0]),
            (0x30, 0xbb, _) => reply(n, c, 0xc1, &[]),
            _ => panic!(),
        },
    };
    assert_eq!(meter.dell_instant().unwrap(), (260, 15));
    meter.show(View::Consumption).unwrap();
    meter.show(View::Budget).unwrap();
    meter.show(View::History).unwrap();
}

#[test]
fn partial_results_succeed_but_all_failures_are_reported() {
    for supported in [false, true] {
        let mut meter = Meter {
            vendor: Some(DELL_IANA),
            send: &mut |n, c, d| {
                if supported && d == [0, 0xeb, 0, 0] {
                    return reply(n, c, 0, &[0x11; 9]);
                }
                reply(n, c, 0xc1, &[])
            },
        };
        let result = meter.show(View::All);
        if supported {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert!(
                error.contains("unsupported")
                    && error.contains("history")
                    && error.contains("Limit")
            );
        }
    }
}

#[test]
fn inactive_completion_is_specific_to_get_power_limit() {
    for data in [&[][..], &[0xdc], &BUDGET] {
        let mut meter = Meter {
            vendor: None,
            send: &mut |n, c, _| reply(n, c, 0x80, data),
        };
        meter.budget().unwrap();
        assert!(meter.consumption().unwrap_err().contains("0x80"));
    }
    for data in [&[0xdc, 0][..], &[0x99], &BUDGET[..13]] {
        assert!(Meter {
            vendor: None,
            send: &mut |n, c, _| reply(n, c, 0x80, data)
        }
        .budget()
        .is_err());
    }
}

#[test]
fn check_group_function_command_and_payload_before_use() {
    for (n, c, cc, bytes) in [
        (6, 2, 0, &SAMPLE[..]),
        (0x2c, 3, 0, &SAMPLE),
        (0x2c, 2, 0, &[0; 18]),
        (0x2c, 2, 0xc1, &SAMPLE),
    ] {
        assert!(Meter {
            vendor: None,
            send: &mut |_, _, _| reply(n, c, cc, bytes)
        }
        .dcmi_reading(None)
        .is_err());
    }
    for len in 0..SAMPLE.len() {
        assert!(Meter {
            vendor: None,
            send: &mut |n, c, _| reply(n, c, 0, &SAMPLE[..len])
        }
        .dcmi_reading(None)
        .is_err());
    }
    for len in 0..24 {
        let mut meter = Meter {
            vendor: Some(DELL_IANA),
            send: &mut |n, c, _| reply(n, c, 0, &[0; 24][..len]),
        };
        assert!(meter.dell_tracking().is_err());
        if len < 4 {
            assert!(meter.dell_instant().is_err());
            assert!(meter.dell_headroom().is_err());
        }
        if len < 8 {
            assert!(meter.dell_budget().is_err());
        }
        if len < 9 {
            assert!(meter.dell_history().is_err());
        }
    }
}

#[test]
fn oem_errors_dont_masquerade_as_zero_watts_or_an_active_cap() {
    let mut meter = Meter {
        vendor: Some(DELL_IANA),
        send: &mut |n, c, _| match (n, c) {
            (6, 0x59) => reply(n, c, 0, &[0x11, 0, 0, 0xfe, 1, 0, 0, 0]),
            (0x30, _) => reply(n, c, 0x6f, &[]),
            _ => Err(io::ErrorKind::TimedOut.into()),
        },
    };
    assert!(meter.dell_budget().unwrap_err().contains("unit"));
    let err = meter.consumption().unwrap_err();
    assert!(err.contains("DCMI") && err.contains("license"));
}

#[test]
fn integer_units_and_bmc_times() {
    assert_eq!(amps(9), "0.9 A");
    assert_eq!(amps(105), "10.5 A");
    assert_eq!(timestamp(0), "0s relative");
    assert_eq!(timestamp(u32::MAX), "unknown");
    assert_eq!(timestamp(17), "17s relative");
    assert_eq!(timestamp(0x80000000), "2038-01-19T03:14:08 (BMC local)");
}

#[test]
fn routes_only_power_commands_to_the_discovered_controller() {
    use ipmi_rs::connection::{Address, Channel, LogicalUnit, RequestTargetAddress};

    let sample = [&[0][..], &SAMPLE].concat();
    let mut history = sample.clone();
    history[14..18].copy_from_slice(&7u32.to_le_bytes());
    let targets = crate::conn::mock::run(
        &[
            (&[0x2c, 1, 0xdc, 3], &[0, 0xdc, 1, 1, 2, 0x22, 0x11]),
            (&[0x2c, 2, 0xdc, 1, 0, 0], &sample),
            (&[0x2c, 1, 0xdc, 5], &[0, 0xdc, 1, 1, 2, 1, 0xc7]),
            (&[0x2c, 2, 0xdc, 2, 0xc7, 0], &history),
            (&[0x2c, 3, 0xdc, 0, 0], &[0x80]),
        ],
        |conn| run(conn, View::All, PowerSource { dcmi: true }, None).unwrap(),
    );
    let bmc = RequestTargetAddress::Bmc(LogicalUnit::Zero);
    let satellite =
        RequestTargetAddress::BmcOrIpmb(Address(0x22), Channel::new(1).unwrap(), LogicalUnit::Zero);
    assert_eq!(targets, [bmc, satellite, bmc, satellite, satellite]);
}

#[test]
fn unsupported_discovery_and_explicit_primary_use_the_bmc() {
    use ipmi_rs::connection::{LogicalUnit, RequestTargetAddress};
    for caps in [&[0xc1][..], &[0, 0xdc, 1, 1, 2, 0x20, 1]] {
        let targets = crate::conn::mock::run(
            &[
                (&[0x2c, 1, 0xdc, 3], caps),
                (&[0x2c, 3, 0xdc, 0, 0], &[0x80]),
            ],
            |conn| run(conn, View::Budget, PowerSource { dcmi: true }, None).unwrap(),
        );
        assert_eq!(targets, [RequestTargetAddress::Bmc(LogicalUnit::Zero); 2]);
    }
}

#[test]
fn invalid_controller_details_never_fall_through_to_a_primary_read() {
    for caps in [
        &[0, 0xdc, 1, 1, 2, 0x22][..],
        &[0, 0xaa, 1, 1, 2, 0x22, 1],
        &[0, 0xdc, 1, 1, 2, 0x22, 0xc1],
        &[0, 0xdc, 1, 1, 2, 0x23, 1],
        &[0xc0],
    ] {
        crate::conn::mock::run(&[(&[0x2c, 1, 0xdc, 3], caps)], |conn| {
            assert!(run(conn, View::Consumption, PowerSource { dcmi: true }, None).is_err());
        });
    }
}
