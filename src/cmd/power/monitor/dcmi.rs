//! DCMI 1.1 sections 6.1 and 6.6. Mode 1 reports milliseconds. Mode 2
//! uses a rolling window advertised in capability parameter 5.
use std::io;

use ipmi_rs::connection::{Address, Channel};

use super::{dword, field, timestamp, warning, word, Meter};
use crate::conn::Conn;
use crate::ui::{self, Align, Cell, Table};

pub(super) const NETFN: u8 = 0x2c;
pub(super) const GROUP: u8 = 0xdc;
pub(super) const GET_READING: u8 = 0x02;
pub(super) const GET_LIMIT: u8 = 0x03;

#[derive(Clone, Copy)]
pub(super) enum Controller {
    Bmc,
    Satellite(Address, Channel),
}

impl Controller {
    /// DCMI 1.1 table 6-3, optional platform attributes (selector 3).
    pub(super) fn discover(conn: &mut Conn) -> io::Result<Self> {
        let reply = conn.send_raw(NETFN.into(), 1, vec![GROUP, 3])?;
        if reply.netfn_raw() != NETFN + 1 || reply.cmd() != 1 {
            return Err(io::Error::other("unrelated DCMI capabilities response"));
        }
        match reply.cc() {
            0 => {}
            // Some controllers implement only the power commands.
            0x80 | 0xc1 | 0xcb | 0xcc => return Ok(Self::Bmc),
            cc => {
                return Err(io::Error::other(format!(
                    "power controller discovery failed (0x{cc:02X})"
                )))
            }
        }
        let &[GROUP, _, _, _, address, channel_revision, ..] = reply.data() else {
            return Err(io::Error::other("invalid DCMI power controller attributes"));
        };
        let channel = Channel::new(channel_revision >> 4)
            .ok_or_else(|| io::Error::other("invalid DCMI power controller channel"))?;
        match (address, channel) {
            (0x20, Channel::Primary) => Ok(Self::Bmc),
            (0, _) | (_, Channel::Current | Channel::System) => Err(io::Error::other(
                "invalid DCMI power controller destination",
            )),
            _ if address & 1 != 0 => Err(io::Error::other("invalid DCMI power controller address")),
            _ => Ok(Self::Satellite(Address(address), channel)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Sample {
    current: u16,
    min: u16,
    max: u16,
    average: u16,
    end: u32,
    period: u32,
}

impl Sample {
    pub(super) fn show(&self) {
        field("Current (DCMI)", format!("{} W", self.current));
        field("Minimum", format!("{} W", self.min));
        field("Average", format!("{} W", self.average));
        field("Maximum", format!("{} W", self.max));
        field("Sampling period", format!("{} ms", self.period));
        field("Sample time (BMC)", timestamp(self.end));
    }
}

impl Meter<'_> {
    pub(super) fn dcmi_reading(&mut self, window: Option<u8>) -> Result<Sample, String> {
        let request = match window {
            None => [GROUP, 1, 0, 0],
            Some(period) => [GROUP, 2, period, 0],
        };
        let response = self.get("DCMI Get Power Reading", NETFN, GET_READING, &request, 18)?;
        let data = response.data();
        if data[17] & 0x40 == 0 {
            return Err("DCMI power measurement is inactive".into());
        }
        let period = dword(data, 13);
        // Some BMCs echo the encoded window. iDRAC8 returns just the
        // duration in the requested unit (e.g. 7 for 0xc7 = 7 days).
        if window.is_some_and(|w| period != u32::from(w) && period != u32::from(w & 0x3f)) {
            return Err(format!(
                "DCMI returned a different sampling window (0x{period:X})"
            ));
        }
        Ok(Sample {
            current: word(data, 1),
            min: word(data, 3),
            max: word(data, 5),
            average: word(data, 7),
            end: dword(data, 9),
            period,
        })
    }

    pub(super) fn dcmi_history(&mut self) -> Result<(), String> {
        let response = self.get(
            "DCMI power history capabilities",
            NETFN,
            0x01,
            &[GROUP, 5],
            5,
        )?;
        let data = response.data();
        let count = usize::from(data[4]);
        let windows = data
            .get(5..5 + count)
            .ok_or("truncated DCMI power history window list")?;
        let mut table = Table::new(
            &["WINDOW", "MIN", "AVG", "MAX", "END (BMC)"],
            &[
                Align::Left,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Left,
            ],
        );
        let mut failures = Vec::new();
        for (i, &period) in windows.iter().enumerate() {
            let amount = period & 0x3f;
            // Duration 0 means "now", not a history interval.
            if amount == 0 || windows[..i].contains(&period) {
                continue;
            }
            let unit = ["s", "min", "h", "d"][usize::from(period >> 6)];
            let label = format!("{amount} {unit}");
            match self.dcmi_reading(Some(period)) {
                Ok(sample) => table.row(vec![
                    Cell::new(label),
                    Cell::new(format!("{} W", sample.min)),
                    Cell::new(format!("{} W", sample.average)),
                    Cell::new(format!("{} W", sample.max)),
                    Cell::new(timestamp(sample.end)),
                ]),
                Err(e) => failures.push(format!("{label}: {e}")),
            }
        }
        if table.is_empty() {
            return Err(if failures.is_empty() {
                "DCMI advertises no power history windows".into()
            } else {
                failures.join(", ")
            });
        }
        ui::header("Power history (DCMI)");
        table.print();
        for error in failures {
            warning(&error);
        }
        Ok(())
    }

    pub(super) fn dcmi_budget(&mut self) -> Result<(), String> {
        let response = self.get("DCMI Get Power Limit", NETFN, GET_LIMIT, &[GROUP, 0, 0], 14)?;
        let data = response.data();
        ui::header("Power budget (DCMI)");
        field(
            "Power limit",
            if response.cc() == 0 {
                "Active"
            } else {
                "Inactive"
            },
        );
        if data.len() >= 14 {
            field("Configured cap", format!("{} W", word(data, 4)));
            field("Correction time", format!("{} ms", dword(data, 6)));
            field("Sampling period", format!("{} s", word(data, 12)));
            let action = match data[3] {
                0 => "None".into(),
                1 => "Hard power off and log to SEL".into(), // DCMI 1.1 Errata 1, E10
                0x11 => "Log to SEL".into(),
                other => format!("OEM or reserved (0x{other:02X})"),
            };
            field("Exception action", action);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{reply, SAMPLE};
    use super::*;

    #[test]
    fn decodes_little_endian_system_statistics() {
        let mut meter = Meter {
            vendor: None,
            send: &mut |n, c, _| reply(n, c, 0, &SAMPLE),
        };
        assert_eq!(
            meter.dcmi_reading(None).unwrap(),
            Sample {
                current: 274,
                min: 120,
                max: 512,
                average: 222,
                end: 0x60000000,
                period: 1000
            }
        );
    }

    #[test]
    fn rolling_duration_accepts_idrac8_units_and_encoded_window_only() {
        for period in [7u32, 0xc7, 0x87, 1000, 0] {
            let mut data = SAMPLE;
            data[13..17].copy_from_slice(&period.to_le_bytes());
            let mut meter = Meter {
                vendor: None,
                send: &mut |n, c, _| reply(n, c, 0, &data),
            };
            assert_eq!(
                meter.dcmi_reading(Some(0xc7)).is_ok(),
                matches!(period, 7 | 0xc7)
            );
        }
    }
}
