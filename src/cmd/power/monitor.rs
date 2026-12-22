//! Read-only system power queries. A missing optional source must not erase
//! a successful reading or turn an unavailable measurement into zero watts.
mod dcmi;
mod dell;

use std::io;
use std::time::Duration;

use ipmi_rs::connection::Response;

use crate::cli::PowerSource;
use crate::cmd::timestamp::BmcTime;
use crate::cmd::{bmc_manufacturer_id, DELL_IANA};
use crate::conn::Conn;
use crate::ui;

#[derive(Clone, Copy)]
pub(super) enum View {
    All,
    Consumption,
    History,
    Budget,
}

pub(super) fn run(
    conn: &mut Conn,
    view: View,
    source: PowerSource,
    watch: Option<u64>,
) -> Result<(), String> {
    let vendor = if source.dcmi {
        None
    } else {
        bmc_manufacturer_id(conn)
    };
    let mut controller = None;
    let mut meter = Meter {
        vendor,
        send: &mut |netfn, cmd, data| {
            // Capabilities and Dell OEM commands stay on the BMC. Locate
            // the DCMI power endpoint once, even in watch mode.
            if netfn == dcmi::NETFN && matches!(cmd, dcmi::GET_READING | dcmi::GET_LIMIT) {
                let target = match controller {
                    Some(target) => target,
                    None => {
                        let target = dcmi::Controller::discover(conn)?;
                        controller = Some(target);
                        target
                    }
                };
                if let dcmi::Controller::Satellite(address, channel) = target {
                    return conn.send_raw_to(
                        netfn.into(),
                        cmd,
                        data.to_vec(),
                        address,
                        channel,
                        ipmi_rs::connection::LogicalUnit::Zero,
                    );
                }
            }
            conn.send_raw(netfn.into(), cmd, data.to_vec())
        },
    };
    loop {
        meter.show(view)?;
        println!();
        let Some(seconds) = watch else { return Ok(()) };
        std::thread::sleep(Duration::from_secs(seconds));
    }
}

type SendRequest<'a> = dyn FnMut(u8, u8, &[u8]) -> io::Result<Response> + 'a;

struct Meter<'a> {
    vendor: Option<u32>,
    send: &'a mut SendRequest<'a>,
}

impl Meter<'_> {
    fn show(&mut self, view: View) -> Result<(), String> {
        match view {
            View::Consumption => self.consumption(),
            View::History => self.history(),
            View::Budget => self.budget(),
            View::All => {
                let mut results = vec![self.consumption()];
                if self.vendor == Some(DELL_IANA) {
                    results.push(self.dell_tracking());
                }
                results.push(self.history());
                results.push(self.budget());
                let any = results.iter().any(Result::is_ok);
                let errors = results
                    .into_iter()
                    .filter_map(Result::err)
                    .collect::<Vec<_>>();
                if !any {
                    return Err(errors.join(". "));
                }
                for error in errors {
                    warning(&error);
                }
                Ok(())
            }
        }
    }

    fn consumption(&mut self) -> Result<(), String> {
        let standard = self.dcmi_reading(None);
        let dell = if self.vendor == Some(DELL_IANA) {
            Some(self.dell_instant())
        } else {
            None
        };
        match (&standard, &dell) {
            (Err(e), None) => return Err(e.clone()),
            (Err(e), Some(Err(other))) => return Err(format!("{e}. {other}")),
            _ => {}
        }
        ui::header("System power");
        if let Ok(sample) = &standard {
            sample.show();
        }
        if let Some(reading) = dell {
            match reading {
                Ok((power, current)) => {
                    if standard.is_err() {
                        field("Current (Dell)", format!("{power} W"));
                    }
                    field("Current draw", amps(current));
                }
                Err(error) => warning(&error),
            }
            match self.dell_headroom() {
                Ok((now, peak)) => {
                    field("Headroom now", format!("{now} W"));
                    field("Headroom at peak", format!("{peak} W"));
                }
                Err(error) => warning(&error),
            }
        }
        Ok(())
    }

    fn history(&mut self) -> Result<(), String> {
        if self.vendor == Some(DELL_IANA) {
            self.dell_history().or_else(|dell| {
                self.dcmi_history()
                    .map_err(|dcmi| format!("{dell}. {dcmi}"))
            })
        } else {
            self.dcmi_history()
        }
    }

    fn budget(&mut self) -> Result<(), String> {
        if self.vendor == Some(DELL_IANA) {
            self.dell_budget()
                .or_else(|dell| self.dcmi_budget().map_err(|dcmi| format!("{dell}. {dcmi}")))
        } else {
            self.dcmi_budget()
        }
    }

    /// Check the reply before decoding any fields. The two IPMI transports
    /// expose the completion code separately from the response payload.
    fn get(
        &mut self,
        name: &str,
        netfn: u8,
        cmd: u8,
        data: &[u8],
        minimum: usize,
    ) -> Result<Response, String> {
        if netfn != dcmi::NETFN && self.vendor != Some(DELL_IANA) {
            return Err(format!("{name} requires a verified Dell BMC"));
        }
        let response = (self.send)(netfn, cmd, data).map_err(|e| format!("{name} failed: {e}"))?;
        if response.netfn_raw() != netfn + 1 || response.cmd() != cmd {
            return Err(format!("{name} returned an unrelated IPMI response"));
        }
        let cc = response.cc();
        // DCMI Get Power Limit has a defined second success state. Some
        // implementations return only that completion code when inactive.
        let inactive = (netfn, cmd, cc) == (dcmi::NETFN, dcmi::GET_LIMIT, 0x80);
        if cc != 0 && !inactive {
            let hint = match cc {
                0xc1 | 0xcb => " (unsupported)",
                0x6f if netfn != dcmi::NETFN => " (check the iDRAC license)",
                _ => "",
            };
            return Err(format!("{name} returned completion code 0x{cc:02X}{hint}"));
        }
        let bytes = response.data();
        if inactive && bytes.is_empty() {
            return Ok(response);
        }
        if netfn == dcmi::NETFN && bytes.first() != Some(&dcmi::GROUP) {
            return Err(format!("{name} returned an invalid DCMI group ID"));
        }
        if bytes.len() < minimum && !(inactive && bytes.len() == 1) {
            return Err(format!(
                "{name} returned {} bytes, expected at least {minimum}",
                bytes.len()
            ));
        }
        Ok(response)
    }
}

fn field(label: &str, value: impl AsRef<str>) {
    ui::kv(label, value.as_ref(), 22);
}

fn warning(error: &str) {
    eprintln!("{} {error}", ui::yellow("Warning:"));
}

fn amps(tenths: u16) -> String {
    format!("{}.{} A", tenths / 10, tenths % 10)
}

fn timestamp(seconds: u32) -> String {
    BmcTime::from(seconds).to_string()
}

// Callers specify the entire required prefix length in Meter::get.
fn word(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn dword(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests;
