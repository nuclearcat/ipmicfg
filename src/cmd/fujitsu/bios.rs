//! iRMC S4 "Concepts and Interfaces", section 2.3. CPU data is saved by
//! BIOS during POST. Frequencies and TDP are specifications, not live usage.
use ipmi_rs::app::DeviceId;
use ipmi_rs::connection::Response;

use super::{CMD_IRMC, FUJITSU_IANA_LE, NETFN_OEM_GROUP};
use crate::conn::{Conn, Target};
use crate::ui;

#[derive(Clone, Copy)]
enum Read {
    Cpu(u8),
    Firmware(u8),
}

impl Read {
    fn request(self) -> (u8, [u8; 5]) {
        let (command, selector, index) = match self {
            Self::Cpu(socket) => (0xf1, 0x15, socket),
            Self::Firmware(bank) => (CMD_IRMC, 0x12, bank),
        };
        let [a, b, c] = FUJITSU_IANA_LE;
        (command, [a, b, c, selector, index])
    }

    fn decode(self, reply: &Response) -> Result<String, String> {
        if reply.netfn_raw() != NETFN_OEM_GROUP + 1 || reply.cmd() != self.request().0 {
            return Err("unexpected iRMC response command".into());
        }
        if matches!(self, Self::Cpu(_)) && reply.cc() == 1 {
            return Ok("unpopulated".into());
        }
        if reply.cc() != 0 {
            return Err(format!("completion code 0x{:02X}", reply.cc()));
        }
        let data = reply
            .data()
            .strip_prefix(&FUJITSU_IANA_LE)
            .ok_or("invalid Fujitsu enterprise ID")?;
        match self {
            Self::Cpu(_) => cpu(data),
            Self::Firmware(_) => firmware(data),
        }
    }
}

fn cpu(data: &[u8]) -> Result<String, String> {
    // Response bytes 5..19 are required, extension through byte 36 is optional.
    if data.len() < 15 {
        return Err("short iRMC CPU response".into());
    }
    let mut fields = Vec::new();
    let speed = u16::from_le_bytes([data[4], data[5]]);
    if !matches!(speed, 0 | u16::MAX) {
        fields.push(format!("{speed} MHz max"));
    }
    if let Some(&[lo, hi]) = data.get(17..19) {
        let eighths = u16::from_le_bytes([lo, hi]);
        if !matches!(eighths, 0 | u16::MAX) {
            fields.push(format!("{} W TDP", f32::from(eighths) / 8.0));
        }
    }
    if !matches!(data[10], 0 | u8::MAX) {
        fields.push(format!("{} °C Tj max", data[10]));
    }
    // The preceding bytes in each pair are maximums. POST also reports
    // the active counts, which may be lower with cores or SMT disabled.
    if let Some(&[cores, _, threads]) = data.get(26..29) {
        if !matches!(cores, 0 | u8::MAX) {
            fields.push(format!("{cores} cores"));
            if !matches!(threads, 0 | u8::MAX) {
                fields.push(format!("{} threads", u16::from(cores) * u16::from(threads)));
            }
        }
    }
    if fields.is_empty() {
        return Err("CPU information unavailable".into());
    }
    Ok(fields.join(", "))
}

pub(in crate::cmd) fn revision([major, minor, _, suffix]: [u8; 4]) -> Option<String> {
    if !(1..=99).contains(&major) || minor > 99 || !suffix.is_ascii_uppercase() {
        return None;
    }
    let suffix = char::from(suffix);
    Some(format!("{major}.{minor:02}{suffix}"))
}

fn firmware(data: &[u8]) -> Result<String, String> {
    // F5 12 response bytes 5..20 include runtime, SDR and boot firmware.
    if data.len() < 16 {
        return Err("short iRMC firmware response".into());
    }
    match data[0] {
        0 => Err("firmware checksum error".into()),
        1 => revision([data[3], data[4], data[5], data[6]])
            .ok_or_else(|| "invalid firmware revision".into()),
        _ => Err("unrecognized firmware status".into()),
    }
}

pub(super) fn show(
    conn: &mut Conn,
    target: &Target,
    device: &DeviceId,
    sockets: u8,
) -> Result<(), String> {
    const WIDTH: usize = 15;
    ui::header("Fujitsu iRMC and BIOS");
    if target.is_primary_local() {
        for (key, file) in [("Server", "product_name"), ("BIOS", "bios_version")] {
            if let Ok(s) = std::fs::read_to_string(format!("/sys/class/dmi/id/{file}")) {
                let s = s.trim();
                if !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control) {
                    ui::kv(key, s, WIDTH);
                }
            }
        }
    }
    if let Some(ver) = device.aux_revision.and_then(revision) {
        ui::kv("iRMC firmware", &ver, WIDTH);
    }
    let mut ok = false;
    let mut query = |name: String, op: Read| -> Result<(), String> {
        let (cmd, data) = op.request();
        // A late reply can no longer be matched to a subsequent request on
        // this device. Continue after a BMC error, stop on transport errors.
        let reply = conn
            .send_raw(NETFN_OEM_GROUP.into(), cmd, data.to_vec())
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
                    format!("{name} timed out. Try a larger --timeout-ms value.")
                }
                _ => format!("reading {name}: {e}"),
            })?;
        match op.decode(&reply) {
            Ok(value) => {
                ok = true;
                ui::kv(&name, &value, WIDTH);
            }
            Err(e) => ui::kv(&name, &format!("unavailable ({e})"), WIDTH),
        }
        Ok(())
    };
    for bank in 0..2 {
        query(format!("Firmware bank {}", bank + 1), Read::Firmware(bank))?;
    }
    for socket in 0..sockets {
        query(format!("CPU{} at POST", socket + 1), Read::Cpu(socket))?;
    }
    if !ok {
        return Err("no Fujitsu OEM firmware or CPU data available".into());
    }
    ui::kv(
        "Energy profile",
        "Use --from FILE or --irmc HOST --user NAME for eLCM.",
        WIDTH,
    );
    ui::kv("BIOS settings", "ipmicfg fujitsu bios list", WIDTH);
    ui::kv("Examples", "ipmicfg fujitsu bios help", WIDTH);
    println!();
    Ok(())
}

#[cfg(test)]
mod tests;
