//! Subcommand implementations.

pub mod bmc;
pub mod boot;
mod cisco;
pub mod cooling;
pub mod dell;
pub mod fujitsu;
pub mod identify;
pub mod inventory;
pub mod lan;
pub mod power;
pub mod raw;
pub mod sel;
pub mod sensors;
pub mod status;
mod timestamp;
pub mod user;

use ipmi_rs::app::{DeviceId, GetDeviceId};
use ipmi_rs::connection::NetFn;

use crate::conn::Conn;

pub const NETFN_CHASSIS: u8 = 0x00;
pub const DELL_IANA: u32 = 674;
const CMD_GET_CHASSIS_STATUS: u8 = 0x01;

/// Decoded "Get Chassis Status" response.
pub struct ChassisStatus {
    pub power_on: bool,
    pub power_overload: bool,
    pub power_fault: bool,
    pub restore_policy: u8,
    pub intrusion: bool,
    pub cooling_fault: bool,
}

/// Issue Get Chassis Status (Chassis netfn, cmd 0x01).
pub fn chassis_status(conn: &mut Conn) -> Result<ChassisStatus, String> {
    let resp = conn
        .send_raw(NetFn::from(NETFN_CHASSIS), CMD_GET_CHASSIS_STATUS, vec![])
        .map_err(|e| format!("Get Chassis Status failed: {e}"))?;
    if resp.cc() != 0 {
        return Err(format!(
            "Get Chassis Status: completion code 0x{:02X}",
            resp.cc()
        ));
    }
    let &[b0, _, b2, ..] = resp.data() else {
        return Err("Get Chassis Status returned a short response".into());
    };
    Ok(ChassisStatus {
        power_on: b0 & 0x01 != 0,
        power_overload: b0 & 0x02 != 0,
        power_fault: b0 & 0x08 != 0,
        restore_policy: (b0 >> 5) & 0x03,
        intrusion: b2 & 0x01 != 0,
        cooling_fault: b2 & 0x08 != 0,
    })
}

/// Power restore policy as a human-readable string.
pub fn restore_policy_name(policy: u8) -> &'static str {
    match policy {
        0b00 => "always off",
        0b01 => "previous state",
        0b10 => "always on",
        _ => "unknown",
    }
}

/// The BMC's IANA manufacturer ID, or `None` when it cannot be read.
///
/// Vendor decoding is always optional, so a controller that will not answer
/// Get Device ID costs the caller its vendor tables, never the command.
pub fn bmc_manufacturer_id(conn: &mut Conn) -> Option<u32> {
    conn.send_recv(GetDeviceId)
        .ok()
        .map(|device| device.manufacturer_id)
}

/// iRMC S4 reports its running firmware in the auxiliary revision.
pub fn firmware_version(device: &DeviceId) -> String {
    if device.manufacturer_id == fujitsu::IRMC_IANA {
        if let Some(rev) = device.aux_revision.and_then(fujitsu::revision) {
            return rev;
        }
    }
    format!(
        "{}.{:02}",
        device.major_fw_revision, device.minor_fw_revision
    )
}

/// Map an IANA enterprise number to a vendor name (common server vendors).
pub fn manufacturer_name(id: u32) -> Option<&'static str> {
    Some(match id {
        0x000002 => "IBM",
        0x000009 => "Cisco",
        cisco::UCS_MANUFACTURER_ID => "Cisco",
        0x00000B => "HP",
        DELL_IANA => "Dell",
        fujitsu::IRMC_IANA => "Fujitsu",
        0x000157 => "Intel",
        0x002A7C => "Supermicro",
        _ => return None,
    })
}

/// Ask the user a yes/no question on the terminal.
pub fn confirm(prompt: &str) -> bool {
    use std::io::Write;
    print!("{prompt} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_uses_registered_vendor_ids() {
        for id in [14, 40, 93, 176, 311, 412, 429, 41655] {
            assert_eq!(manufacturer_name(id), None);
        }
        assert_eq!(manufacturer_name(674), Some("Dell"));
        assert_eq!(manufacturer_name(10368), Some("Fujitsu"));
    }

    #[test]
    fn rejects_incomplete_chassis_status() {
        crate::conn::mock::run(&[(&[0, 1], &[0, 0, 0])], |conn| {
            assert!(chassis_status(conn).is_err());
        });
    }
}
