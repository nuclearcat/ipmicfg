//! Read-only observations. Never use them to build or validate an eLCM change.
mod linux;
#[cfg(test)]
mod tests;

use super::{Query, Read, Response, Target};
use crate::cli::bios::FUJITSU;
use crate::ui::{self, Align, Cell, Table};

#[derive(Debug, PartialEq, Eq)]
struct Reading {
    name: &'static str,
    value: String,
    source: String,
}

impl Reading {
    fn new(name: &'static str, value: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
            source: source.into(),
        }
    }
}

fn requested(query: Query, name: &str) -> bool {
    matches!(query, Query::All) || matches!(query, Query::One(field) if field.name == name)
}

fn switch(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

const POST: [&str; 3] = ["hyper-threading", "active-cores", "qpi-speed"];

// iRMC S4 F1 15, response bytes 11–12 and 30–33. The completion code and
// enterprise ID occupy the first four bytes. Speed and counts cannot tell
// us whether the BIOS selector was Auto, All or a specific value.
fn post_value(name: &str, data: &[u8]) -> Option<String> {
    let count = |i: usize| data.get(i).copied().filter(|n| (1..255).contains(n));
    match name {
        "hyper-threading" => {
            let (max, active) = (count(27)?, count(28)?);
            if max == 1 || active > max || data.get(31).is_some_and(|v| *v == 2) {
                return None;
            }
            Some(switch(active > 1).into())
        }
        "active-cores" => {
            let active = count(26)?;
            match count(25) {
                Some(max) if active > max => None,
                Some(max) => Some(format!("{active} of {max}")),
                None => Some(active.to_string()),
            }
        }
        "qpi-speed" => {
            let rate = u16::from_le_bytes(data.get(6..8)?.try_into().ok()?);
            if matches!(rate, 0 | u16::MAX) {
                return None;
            }
            Some(format!("{} GT/s", f64::from(rate) / 1000.0))
        }
        _ => None,
    }
}

fn collect(
    target: &Target,
    sockets: u8,
    query: Query,
    mut send: impl FnMut(Read) -> Result<Response, String>,
    local: impl FnOnce(Query) -> Vec<Reading>,
) -> Result<Vec<Reading>, String> {
    let mut rows: Vec<Reading> = Vec::new();
    if POST.iter().any(|name| requested(query, name)) {
        for i in 0..sockets {
            let op = Read::Cpu(i);
            let reply = send(op).map_err(|e| format!("reading CPU{}: {e}", i + 1))?;
            let data = match op.payload(&reply) {
                Ok(Some(data)) => data,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("{} CPU{} at POST: {e}", ui::yellow("Warning:"), i + 1);
                    continue;
                }
            };
            for name in POST.into_iter().filter(|name| requested(query, name)) {
                let Some(value) = post_value(name, data) else {
                    continue;
                };
                if let Some(same) = rows.iter_mut().find(|r| r.name == name && r.value == value) {
                    same.source.push_str(&format!(", CPU{}", i + 1));
                } else {
                    rows.push(Reading::new(
                        name,
                        value,
                        format!("iRMC POST, CPU{}", i + 1),
                    ));
                }
            }
        }
    }
    if target.is_primary_local() && !matches!(query, Query::One(f) if POST.contains(&f.name)) {
        rows.extend(local(query));
    }
    if rows.is_empty() {
        let name = match query {
            Query::All => "BIOS settings",
            Query::One(field) => field.name,
        };
        let via = if target.is_primary_local() {
            "on this host"
        } else {
            "over IPMI"
        };
        return Err(format!(
            "{name} unavailable {via}. For stored settings add --from SystemConfig.json or --irmc HOST --user NAME."
        ));
    }
    Ok(rows)
}

pub(super) fn inspect(
    target: &Target,
    sockets: u8,
    query: Query,
    send: impl FnMut(Read) -> Result<Response, String>,
) -> Result<(), String> {
    let rows = collect(target, sockets, query, send, linux::read)?;
    ui::header(if target.is_primary_local() {
        "Fujitsu BIOS settings (local readings)"
    } else {
        "Fujitsu BIOS settings (IPMI readings)"
    });
    let mut table = Table::new(&["NAME", "OBSERVED", "SOURCE"], &[Align::Left; 3]);
    let mut missing = Vec::new();
    for field in FUJITSU.fields.iter().filter(|field| query.includes(field)) {
        let mut found = rows.iter().filter(|r| r.name == field.name).peekable();
        if found.peek().is_none() {
            missing.push(field.name);
            continue;
        }
        for row in found {
            table.row(vec![
                Cell::new(row.name),
                Cell::new(&row.value),
                Cell::new(&row.source),
            ]);
        }
    }
    table.print();
    if let Query::One(field) = query {
        ui::kv("eLCM field", &field.path(), 14);
        ui::kv("Set values", &field.allowed(), 14);
    }
    if !missing.is_empty() {
        println!();
        for (i, names) in missing.chunks(3).enumerate() {
            ui::kv(
                if i == 0 { "Unavailable" } else { "" },
                &names.join(", "),
                12,
            );
        }
    }
    println!();
    println!("  Saved values can differ. Add --from FILE or --irmc HOST --user NAME for eLCM.");
    Ok(())
}
