//! Dell's `delloem powermonitor` reads. Power history and budget use the
//! application net function's Get System Info Parameters command. Byte 0
//! in each of those replies is the parameter revision, not a reading.
//! Reference: https://github.com/ipmitool/ipmitool/blob/master/lib/ipmi_delloem.c
use ipmi_rs::connection::Response;

use super::{amps, dword, field, timestamp, warning, word, Meter};
use crate::ui::{self, Align, Cell, Table};

const OEM: u8 = 0x30;

impl Meter<'_> {
    fn system_info(&mut self, name: &str, selector: u8, len: usize) -> Result<Response, String> {
        self.get(name, 0x06, 0x59, &[0, selector, 0, 0], len)
    }

    pub(super) fn dell_instant(&mut self) -> Result<(u16, u16), String> {
        let reply = self.get("Dell instantaneous power", OEM, 0xb3, &[0x0a, 0], 4)?;
        let data = reply.data();
        Ok((word(data, 0), word(data, 2)))
    }

    pub(super) fn dell_headroom(&mut self) -> Result<(u16, u16), String> {
        let reply = self.get("Dell power headroom", OEM, 0xbb, &[], 4)?;
        let data = reply.data();
        Ok((word(data, 0), word(data, 2)))
    }

    pub(super) fn dell_tracking(&mut self) -> Result<(), String> {
        let reply = self.get("Dell power tracking", OEM, 0x9c, &[7, 1], 24)?;
        let data = reply.data();
        let wh = dword(data, 4);
        ui::header("Power tracking (Dell)");
        field(
            "Cumulative energy",
            format!("{}.{:03} kWh", wh / 1000, wh % 1000),
        );
        field("Energy since (BMC)", timestamp(dword(data, 0)));
        field("Tracking peaks since", timestamp(dword(data, 8)));
        field(
            "Peak power",
            format!("{} W at {}", word(data, 22), timestamp(dword(data, 18))),
        );
        field(
            "Peak current",
            format!("{} at {}", amps(word(data, 16)), timestamp(dword(data, 12))),
        );
        Ok(())
    }

    pub(super) fn dell_history(&mut self) -> Result<(), String> {
        let average = self.system_info("Dell average power history", 0xeb, 9);
        let max = self.system_info("Dell maximum power history", 0xec, 25);
        let min = self.system_info("Dell minimum power history", 0xed, 25);
        let failures: Vec<_> = [&average, &max, &min]
            .into_iter()
            .filter_map(|result| result.as_ref().err())
            .collect();
        if failures.len() == 3 {
            return Err(format!("Dell power history unavailable ({})", failures[0]));
        }
        for error in failures {
            warning(error);
        }
        let mut table = Table::new(
            &[
                "WINDOW",
                "MIN",
                "AVG",
                "MAX",
                "MIN AT (BMC)",
                "MAX AT (BMC)",
            ],
            &[
                Align::Left,
                Align::Right,
                Align::Right,
                Align::Right,
                Align::Left,
                Align::Left,
            ],
        );
        for (i, window) in ["1 min", "1 h", "1 d", "1 week"].into_iter().enumerate() {
            let watts = |r: &Result<Response, String>| {
                r.as_ref()
                    .map(|r| format!("{} W", word(r.data(), 1 + 2 * i)))
                    .unwrap_or_else(|_| "n/a".into())
            };
            let when = |r: &Result<Response, String>| {
                r.as_ref()
                    .map(|r| timestamp(dword(r.data(), 9 + 4 * i)))
                    .unwrap_or_else(|_| "n/a".into())
            };
            table.row(vec![
                Cell::new(window),
                Cell::new(watts(&min)),
                Cell::new(watts(&average)),
                Cell::new(watts(&max)),
                Cell::new(when(&min)),
                Cell::new(when(&max)),
            ]);
        }
        ui::header("Power history (Dell)");
        table.print();
        Ok(())
    }

    pub(super) fn dell_budget(&mut self) -> Result<(), String> {
        let cap = self.system_info("Dell power budget", 0xea, 8)?;
        let data = cap.data();
        let units = match data[3] {
            0 => "W",
            1 => "BTU/h",
            3 => "%",
            other => return Err(format!("unknown Dell power cap unit 0x{other:02X}")),
        };
        // 01 FF is the read selector. Other payloads on 0xBA can change the cap.
        let status = self.get("Dell power cap status", OEM, 0xba, &[1, 0xff], 1);
        ui::header("Power budget (Dell)");
        match status {
            Ok(reply) => {
                let flags = reply.data()[0];
                field(
                    "Power cap",
                    if flags & 1 != 0 {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                );
                field("Configurable", if flags & 2 != 0 { "Yes" } else { "No" });
            }
            Err(e) => field("Power cap", format!("Unknown ({e})")),
        }
        field("Configured cap", format!("{} {units}", word(data, 1)));
        field("Minimum", format!("{} W", word(data, 6)));
        field("Maximum", format!("{} W", word(data, 4)));
        Ok(())
    }
}
