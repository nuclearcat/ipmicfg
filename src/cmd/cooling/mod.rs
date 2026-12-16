//! Dell PCIe cooling. The policy, host inventory and Lifecycle Log answer
//! different questions and must remain separate.
mod lclog;
mod pci;
mod policy;

use ipmi_rs::app::GetDeviceId;
use ipmi_rs::connection::NetFn;

use crate::cli::{CoolingArgs, SensorsArgs};
use crate::cmd::{confirm, sensors};
use crate::conn::{Conn, Target};
use crate::ui;

fn local_system(target: &Target) -> bool {
    matches!(target, Target::Device(path) if path == "/dev/ipmi0" || path == "/dev/ipmi/0")
}

pub fn run(conn: &mut Conn, target: &Target, args: &CoolingArgs) -> Result<(), String> {
    let local = local_system(target);
    if args.racadm.is_some() && !local {
        return Err("--racadm requires the primary local IPMI device".into());
    }
    let device = conn
        .send_recv(GetDeviceId)
        .map_err(|e| format!("Get Device ID failed: {e:?}"))?;
    policy::run(
        device.manufacturer_id,
        args.action.as_ref(),
        |data| {
            let response = conn
                .send_raw(NetFn::from(policy::NETFN), policy::CMD, data.to_vec())
                .map_err(|e| e.to_string())?;
            Ok((response.cc(), response.data().to_vec()))
        },
        confirm,
    )?;
    if args.action.is_some() {
        return Ok(());
    }

    let evidence = lclog::read(args)?;
    ui::kv("Lifecycle Log PCI3018", &evidence, 26);
    println!("  Extra fan speed and power attributable to the cards remain unknown.");
    if local {
        pci::show();
    } else {
        println!("  Local PCI inventory skipped for this target.");
    }
    if args.sensors {
        sensors::run(
            conn,
            &SensorsArgs {
                r#type: vec!["Fan".into(), "Temp".into()],
                all: true,
                ..Default::default()
            },
        )?;
    }
    println!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command, CoolingAction, PcieMode};
    use clap::Parser;

    #[test]
    fn never_mix_remote_or_secondary_bmcs_with_local_evidence() {
        assert!(local_system(&Target::Device("/dev/ipmi0".into())));
        assert!(!local_system(&Target::Device("/dev/ipmi1".into())));
        assert!(!local_system(&Target::Lan {
            address: "example.org:623".into(),
            username: String::new(),
            password: String::new(),
        }));
    }

    #[test]
    fn connection_options_work_with_explicit_policy_subcommand() {
        for opts in [
            ["-H", "u:p@example.org"],
            ["-d", "/dev/ipmi0"],
            ["--timeout-ms", "1000"],
        ] {
            let cli = Cli::try_parse_from([
                "ipmicfg",
                opts[0],
                opts[1],
                "cooling",
                "pcie-response",
                "enable",
                "--yes",
            ])
            .unwrap();
            assert!(matches!(
                cli.command,
                Command::Cooling(CoolingArgs {
                    action: Some(CoolingAction::PcieResponse {
                        mode: PcieMode::Enable,
                        yes: true,
                        dry_run: false
                    }),
                    ..
                })
            ));
        }
    }

    #[test]
    fn defaults_to_read_only_and_isolates_change_flags() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(
                ["ipmicfg", "cooling"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        for opts in [
            &[][..],
            &["--sensors"],
            &["--lclog", "-"],
            &["--racadm", "/bin/racadm"],
        ] {
            assert!(matches!(
                parse(opts).unwrap().command,
                Command::Cooling(CoolingArgs { action: None, .. })
            ));
        }
        assert!(matches!(
            parse(&["pcie-response"]).unwrap().command,
            Command::Cooling(CoolingArgs {
                action: Some(CoolingAction::PcieResponse {
                    mode: PcieMode::Status,
                    ..
                }),
                ..
            })
        ));
        assert!(matches!(
            parse(&["pcie-response", "disable", "--dry-run"])
                .unwrap()
                .command,
            Command::Cooling(CoolingArgs {
                action: Some(CoolingAction::PcieResponse {
                    mode: PcieMode::Disable,
                    dry_run: true,
                    yes: false
                }),
                ..
            })
        ));
        for opts in [
            &["--yes"][..],
            &["disable"],
            &["pcie-response", "typo"],
            &["--racadm", "/bin/racadm", "-H", "u:p@example.org"],
            &["--lclog", "-", "pcie-response", "enable"],
            &["pcie-response", "disable", "--yes", "--dry-run"],
            &["--lclog", "-", "--racadm", "/bin/racadm"],
        ] {
            assert!(parse(opts).is_err(), "{opts:?}");
        }
    }
}
