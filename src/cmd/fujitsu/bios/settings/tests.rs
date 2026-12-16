use super::super::tests::{reply, CPU};
use super::*;

fn local() -> Target {
    Target::Device("/dev/ipmi0".into())
}

#[test]
fn post_observations_report_actual_counts_and_qpi_without_guessing_auto() {
    let mut data = CPU[3..].to_vec();
    assert_eq!(post_value("qpi-speed", &data).unwrap(), "9.6 GT/s");
    assert_eq!(post_value("hyper-threading", &data).unwrap(), "on");
    assert_eq!(post_value("active-cores", &data).unwrap(), "12 of 12");
    data[26] = 8;
    data[28] = 1;
    assert_eq!(post_value("active-cores", &data).unwrap(), "8 of 12");
    assert_eq!(post_value("hyper-threading", &data).unwrap(), "off");
    data[25] = 12;
    data[26] = 13;
    data[28] = 3;
    assert!(post_value("active-cores", &data).is_none());
    assert!(post_value("hyper-threading", &data).is_none());
    for fill in [0, 0xff] {
        for n in 0..=32 {
            for name in POST {
                assert_eq!(post_value(name, &[fill; 32][..n]), None, "{name} {n}");
            }
        }
    }
}

#[test]
fn reads_only_requested_post_sockets_and_never_reads_firmware_banks() {
    let mut commands = vec![];
    let rows = collect(
        &local(),
        3,
        FUJITSU.query("ActiveProcessorCores").unwrap(),
        |op| {
            commands.push(op.request());
            Ok(match commands.len() {
                1 => reply(0xf1, 0, &CPU),
                2 => reply(0xf1, 1, &[]),
                _ => {
                    let mut second = CPU;
                    second[29] = 8;
                    reply(0xf1, 0, &second)
                }
            })
        },
        |_| panic!("no host probes for POST fields"),
    )
    .unwrap();
    assert_eq!(
        commands,
        [0, 1, 2].map(|i| (0xf1, [0x80, 0x28, 0, 0x15, i]))
    );
    assert_eq!(
        rows,
        [
            Reading::new("active-cores", "12 of 12", "iRMC POST, CPU1"),
            Reading::new("active-cores", "8 of 12", "iRMC POST, CPU3"),
        ]
    );
}

#[test]
fn identical_post_values_share_one_row_without_hiding_the_socket_numbers() {
    let rows = collect(
        &local(),
        2,
        Query::All,
        |_| Ok(reply(0xf1, 0, &CPU)),
        |_| vec![],
    )
    .unwrap();
    assert_eq!(rows.len(), POST.len());
    assert!(rows.iter().all(|r| r.source == "iRMC POST, CPU1, CPU2"));
}

#[test]
fn remote_and_secondary_devices_never_use_local_host_values() {
    for target in [
        Target::Lan {
            address: "bmc.invalid".into(),
            username: String::new(),
            password: String::new(),
        },
        Target::Device("/dev/ipmi1".into()),
    ] {
        let rows = collect(
            &target,
            1,
            Query::All,
            |_| Ok(reply(0xf1, 0, &CPU)),
            |_| panic!("unrelated host"),
        )
        .unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| POST.contains(&r.name)));
        let err = collect(
            &target,
            1,
            FUJITSU.query("turbo").unwrap(),
            |_| panic!("not a POST setting"),
            |_| panic!("unrelated host"),
        )
        .unwrap_err();
        assert!(err.contains("--from") && err.contains("--irmc") && err.contains("turbo"));
    }
}

#[test]
fn local_query_distinguishes_unavailable_stored_and_observed_fields() {
    let turbo = FUJITSU.query("turbo").unwrap();
    let rows = collect(
        &local(),
        2,
        turbo,
        |_| panic!("not a POST setting"),
        |query| {
            assert_eq!(query, turbo);
            vec![Reading::new("turbo", "allowed", "Linux intel_pstate")]
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    let err = collect(
        &local(),
        2,
        FUJITSU.query("power-technology").unwrap(),
        |_| panic!("not a POST setting"),
        |_| vec![],
    )
    .unwrap_err();
    assert!(err.contains("power-technology") && err.contains("--irmc"));
}

#[test]
fn malformed_socket_is_skipped_but_transport_error_stops_the_read() {
    let mut calls = 0;
    let rows = collect(
        &local(),
        3,
        Query::All,
        |_| {
            calls += 1;
            Ok(match calls {
                1 => reply(0xf1, 0, &[0; 35]),
                2 => reply(0xf1, 0, &CPU[..12]),
                _ => reply(0xf1, 0, &CPU),
            })
        },
        |_| vec![Reading::new("numa", "2 nodes", "Linux topology")],
    )
    .unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].source, "iRMC POST, CPU3");
    let mut requests = 0;
    let err = collect(
        &local(),
        8,
        Query::All,
        |_| {
            requests += 1;
            Err("timed out".into())
        },
        |_| panic!("transport error must be returned"),
    )
    .unwrap_err();
    assert_eq!(requests, 1);
    assert!(err.contains("CPU1") && err.contains("timed out"));
}
