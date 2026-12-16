//! Dell KB 000135682, PowerEdge 13G. GET and SET use opposite selectors.
//! The wire flag means "disabled", the inverse of the RACADM value.
use crate::cli::{CoolingAction, PcieMode};
use crate::cmd::raw::hex_bytes;
use crate::ui;

const DELL_IANA: u32 = 674;
pub(super) const NETFN: u8 = 0x30;
pub(super) const CMD: u8 = 0xce;
const GET: [u8; 6] = [1, 0x16, 5, 0, 0, 0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Policy {
    Enabled,
    Disabled,
}

impl Policy {
    fn set_frame(self) -> [u8; 11] {
        let disabled = u8::from(self == Self::Disabled);
        [0, 0x16, 5, 0, 0, 0, 5, 0, disabled, 0, 0]
    }

    fn label(self) -> &'static str {
        match self {
            Self::Enabled => "Enabled",
            Self::Disabled => "Disabled",
        }
    }
}

type Reply = Result<(u8, Vec<u8>), String>;

fn read(reply: Reply) -> Result<Policy, String> {
    let (cc, data) = reply.map_err(|e| format!("Dell PCIe cooling GET failed: {e}"))?;
    if cc != 0 {
        return Err(format!(
            "Dell PCIe cooling GET returned completion code 0x{cc:02X}"
        ));
    }
    match data.as_slice() {
        [0x16, 5, 0, 0, 0, 5, 0, 0, 0, 0] => Ok(Policy::Enabled),
        [0x16, 5, 0, 0, 0, 5, 0, 1, 0, 0] => Ok(Policy::Disabled),
        _ => Err(format!(
            "unrecognized Dell PCIe cooling response ({})",
            hex_bytes(&data)
        )),
    }
}

pub(super) fn run(
    manufacturer: u32,
    action: Option<&CoolingAction>,
    mut exchange: impl FnMut(&[u8]) -> Reply,
    confirm: impl FnOnce(&str) -> bool,
) -> Result<(), String> {
    if manufacturer != DELL_IANA {
        return Err(format!(
            "PCIe cooling requires a Dell PowerEdge BMC (IANA {DELL_IANA}), found IANA {manufacturer}"
        ));
    }
    // A known GET response is a prerequisite for every write.
    let current = read(exchange(&GET))?;
    ui::header("Dell PCIe cooling");
    ui::kv("ThirdPartyPCIFanResponse", current.label(), 26);
    let Some(&CoolingAction::PcieResponse { mode, dry_run, yes }) = action else {
        return Ok(());
    };
    let desired = match mode {
        PcieMode::Status => return Ok(()),
        PcieMode::Enable => Policy::Enabled,
        PcieMode::Disable => Policy::Disabled,
    };
    if current == desired {
        println!("  Already {}. No write needed.", current.label());
        return Ok(());
    }
    let request = desired.set_frame();
    ui::kv("Requested", desired.label(), 26);
    if desired == Policy::Disabled {
        eprintln!(
            "{} This removes additional airflow for all third-party PCIe cards. \
             Verify cooling under load to prevent overheating.",
            ui::yellow("Warning:")
        );
    }
    if dry_run {
        println!(
            "  Dry run. No write sent. IPMI SET would be {NETFN:02X} {CMD:02X} {}",
            hex_bytes(&request)
        );
        return Ok(());
    }
    if !yes
        && !confirm(&format!(
            "Set the chassis-wide third-party PCIe cooling response to {}?",
            desired.label()
        ))
    {
        return Err("cancelled without writing".into());
    }

    let (cc, _) = exchange(&request).map_err(|e| format!(
        "PCIe cooling SET failed ({e}). State unknown. Check with 'ipmicfg cooling pcie-response status' before retrying."
    ))?;
    if cc != 0 {
        return Err(format!(
            "PCIe cooling SET rejected with completion code 0x{cc:02X}"
        ));
    }
    let actual = read(exchange(&GET)).map_err(|e| format!(
        "SET accepted but verification failed ({e}). Check with 'ipmicfg cooling pcie-response status'."
    ))?;
    if actual != desired {
        return Err(format!(
            "PCIe cooling verification failed, requested {} but read {}",
            desired.label(),
            actual.label()
        ));
    }
    ui::kv("Verified by IPMI", actual.label(), 26);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: [u8; 10] = [0x16, 5, 0, 0, 0, 5, 0, 0, 0, 0];
    const OFF: [u8; 10] = [0x16, 5, 0, 0, 0, 5, 0, 1, 0, 0];
    const ENABLE: [u8; 11] = [0, 0x16, 5, 0, 0, 0, 5, 0, 0, 0, 0];
    const DISABLE: [u8; 11] = [0, 0x16, 5, 0, 0, 0, 5, 0, 1, 0, 0];

    fn reply(data: &[u8]) -> Reply {
        Ok((0, data.to_vec()))
    }

    fn action(mode: PcieMode, dry_run: bool, yes: bool) -> CoolingAction {
        CoolingAction::PcieResponse { mode, dry_run, yes }
    }

    #[test]
    fn vendor_and_get_must_be_verified_before_any_write() {
        let disable = action(PcieMode::Disable, false, true);
        assert!(run(
            0x157,
            Some(&disable),
            |_| panic!("sent an OEM request"),
            |_| panic!()
        )
        .is_err());
        let mut bad = vec![
            Err("timeout".into()),
            Ok((0xc1, ON.to_vec())),
            reply(&ON[..9]),
            reply(&[0; 11]),
        ];
        for i in 0..ON.len() {
            let mut corrupt = ON;
            corrupt[i] ^= 2;
            bad.push(reply(&corrupt));
        }
        for invalid in bad {
            assert!(run(
                DELL_IANA,
                Some(&disable),
                |frame| {
                    assert_eq!(frame, GET);
                    invalid.clone()
                },
                |_| panic!()
            )
            .is_err());
        }
    }

    #[test]
    fn checks_and_dry_runs_never_send_set() {
        for request in [
            None,
            Some(action(PcieMode::Status, false, false)),
            Some(action(PcieMode::Enable, false, true)),
            Some(action(PcieMode::Disable, true, false)),
        ] {
            let mut calls = 0;
            run(
                DELL_IANA,
                request.as_ref(),
                |frame| {
                    calls += 1;
                    assert_eq!(frame, [1, 0x16, 5, 0, 0, 0]);
                    reply(&ON)
                },
                |_| panic!("unexpected prompt"),
            )
            .unwrap();
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn declined_change_leaves_bmc_untouched() {
        let request = action(PcieMode::Disable, false, false);
        let result = run(
            DELL_IANA,
            Some(&request),
            |frame| {
                assert_eq!(frame, GET);
                reply(&ON)
            },
            |_| false,
        );
        assert!(result.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn exact_dell_frames_in_both_directions_then_readback() {
        assert_eq!((NETFN, CMD), (0x30, 0xce));
        for (mode, before, set, after, yes) in [
            (PcieMode::Enable, OFF, ENABLE, ON, true),
            (PcieMode::Disable, ON, DISABLE, OFF, false),
        ] {
            let request = action(mode, false, yes);
            let mut calls = Vec::new();
            let mut prompt = false;
            let mut replies = [reply(&before), reply(&[]), reply(&after)].into_iter();
            run(
                DELL_IANA,
                Some(&request),
                |frame| {
                    calls.push(frame.to_vec());
                    replies.next().unwrap()
                },
                |_| {
                    prompt = true;
                    true
                },
            )
            .unwrap();
            assert_eq!(prompt, !yes);
            assert_eq!(calls, [GET.to_vec(), set.to_vec(), GET.to_vec()]);
        }
    }

    #[test]
    fn failed_or_unverified_writes_never_succeed_or_retry() {
        for (set, verification, error) in [
            (Err("timeout".into()), None, "State unknown"),
            (Ok((0xc1, vec![])), None, "0xC1"),
            (
                reply(&[]),
                Some(reply(&ON)),
                "requested Disabled but read Enabled",
            ),
            (
                reply(&[]),
                Some(Err("timeout".into())),
                "verification failed",
            ),
            (reply(&[]), Some(reply(&[])), "verification failed"),
        ] {
            let mut replies = [reply(&ON), set].into_iter().chain(verification);
            let mut writes = 0;
            let request = action(PcieMode::Disable, false, true);
            let result = run(
                DELL_IANA,
                Some(&request),
                |frame| {
                    if frame == DISABLE {
                        writes += 1;
                    } else {
                        assert_eq!(frame, GET);
                    }
                    replies.next().unwrap()
                },
                |_| panic!(),
            );
            assert!(result.unwrap_err().contains(error));
            assert_eq!(writes, 1);
            assert!(replies.next().is_none());
        }
    }
}
