//! `bmc` — management-controller maintenance: Cold/Warm Reset (cmds
//! 0x02/0x03) and Get Self Test Results (cmd 0x04) on the App netfn.

use ipmi_rs::connection::NetFn;

use crate::cli::{BmcAction, BmcArgs};
use crate::cmd::confirm;
use crate::conn::Conn;
use crate::ui;

const CMD_COLD_RESET: u8 = 0x02;
const CMD_WARM_RESET: u8 = 0x03;
const CMD_GET_SELF_TEST_RESULTS: u8 = 0x04;

pub fn run(conn: &mut Conn, args: &BmcArgs) -> Result<(), String> {
    match args.action {
        BmcAction::Reset { warm, yes } => reset(conn, warm, yes),
        BmcAction::Selftest => selftest(conn),
    }
}

fn reset(conn: &mut Conn, warm: bool, yes: bool) -> Result<(), String> {
    let (cmd, kind) = if warm {
        (CMD_WARM_RESET, "warm")
    } else {
        (CMD_COLD_RESET, "cold")
    };

    if !yes
        && !confirm(&format!(
            "This will {kind}-reset the BMC. The host keeps running, but the BMC \
             goes offline for a minute or two. Continue?"
        ))
    {
        println!("Aborted.");
        return Ok(());
    }

    match conn.send_raw(NetFn::App, cmd, vec![]) {
        Ok(resp) if resp.cc() == 0 => {
            println!(
                "{} {kind} reset issued; BMC is restarting",
                ui::green("OK:")
            );
            Ok(())
        }
        Ok(resp) => Err(format!(
            "{kind} reset rejected: completion code 0x{:02X}",
            resp.cc()
        )),
        // Only Cold Reset permits the device to restart without replying (§20.2).
        Err(e)
            if !warm
                && matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
        {
            eprintln!(
                "{} cold reset unconfirmed (no reply from BMC)",
                ui::yellow("note:")
            );
            Ok(())
        }
        Err(e) => Err(format!("BMC {kind} reset failed: {e}")),
    }
}

/// IPMI table 20-5, self-test detail for result 57h.
const SELF_TEST_FAULTS: [(u8, &str); 8] = [
    (0x80, "cannot access SEL device"),
    (0x40, "cannot access SDR repository"),
    (0x20, "cannot access BMC FRU device"),
    (0x10, "IPMB signal lines do not respond"),
    (0x08, "SDR repository is empty"),
    (0x04, "internal use area of BMC FRU corrupted"),
    (0x02, "controller update (boot block) firmware corrupted"),
    (0x01, "controller operational firmware corrupted"),
];

fn self_test_faults(detail: u8) -> impl Iterator<Item = &'static str> {
    SELF_TEST_FAULTS
        .into_iter()
        .filter_map(move |(mask, text)| (detail & mask != 0).then_some(text))
}

fn selftest(conn: &mut Conn) -> Result<(), String> {
    let resp = conn
        .send_raw(NetFn::App, CMD_GET_SELF_TEST_RESULTS, vec![])
        .map_err(|e| format!("Get Self Test Results failed: {e}"))?;
    if resp.cc() != 0 {
        return Err(format!(
            "Get Self Test Results: completion code 0x{:02X}",
            resp.cc()
        ));
    }

    let &[result, detail, ..] = resp.data() else {
        return Err("Get Self Test Results returned a short response".into());
    };

    match result {
        0x55 => {
            println!("{} self test passed", ui::green("OK:"));
            Ok(())
        }
        0x56 => {
            println!("self test not implemented on this BMC");
            Ok(())
        }
        0x57 => {
            println!("{} self test found problems:", ui::red("FAIL:"));
            for fault in self_test_faults(detail) {
                println!("  - {fault}");
            }
            Err("BMC self test failed".to_string())
        }
        0x58 => Err(format!(
            "self test: fatal hardware error (device-specific code 0x{detail:02X})"
        )),
        other => Err(format!(
            "self test: device-specific failure (0x{other:02X} 0x{detail:02X})"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conn::mock;

    #[test]
    fn reports_self_test_bits_in_wire_order() {
        for (bit, word) in [
            "operational",
            "boot block",
            "internal",
            "empty",
            "signal lines",
            "access BMC FRU",
            "access SDR",
            "access SEL",
        ]
        .iter()
        .enumerate()
        {
            let faults = self_test_faults(1 << bit).collect::<Vec<_>>();
            assert_eq!(faults.len(), 1);
            assert!(faults[0].contains(word));
        }
        assert_eq!(self_test_faults(0x81).count(), 2);
        assert_eq!(self_test_faults(0).count(), 0);
    }

    #[test]
    fn incomplete_replies_and_failed_transfers_are_not_success() {
        mock::run(
            &[(&[6, 4], &[0, 0x55]), (&[6, 3], &[]), (&[6, 2], &[])],
            |conn| {
                assert!(selftest(conn).is_err());
                assert!(reset(conn, true, true).is_err());
                assert!(reset(conn, false, true).is_err());
            },
        );
    }
}
