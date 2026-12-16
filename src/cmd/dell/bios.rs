//! Dell iDRAC8 processor settings and Custom system profile dependencies.
use super::{parse_fields, Group, Operation, Setting};
use crate::cli::bios::{Edit, Field, Query, Section, DELL};
use crate::ui::{self, Align, Cell, Table};

pub(super) fn group(field: &Field) -> Group {
    match field.section {
        Section::SystemProfile => Group::Bios,
        Section::Processor => Group::Processor,
        _ => unreachable!("not a Dell setting"),
    }
}

// Example: ProcTurboMode=Enabled (Pending Value=Disabled)
pub(super) fn split_pending(raw: &str) -> Result<(&str, Option<&str>), String> {
    let Some((current, rest)) = raw.split_once('(') else {
        return Ok((raw, None));
    };
    let (_, pending) = rest
        .strip_suffix(')')
        .and_then(|s| s.split_once('='))
        .filter(|(label, _)| label.trim().eq_ignore_ascii_case("Pending Value"))
        .ok_or("unrecognized pending setting syntax")?;
    Ok((current.trim(), Some(pending.trim())))
}

fn requires(rows: &[Setting<'_>], key: &str, expected: &str) -> Result<(), String> {
    let field = rows
        .iter()
        .find(|row| row.key == key)
        .ok_or_else(|| format!("cannot verify required {key} in this report"))?;
    let (active, pending) = split_pending(field.value)?;
    if pending.is_some_and(|p| !p.eq_ignore_ascii_case(expected)) {
        return Err(format!("a conflicting {key} is pending. Resolve it first."));
    }
    if !active.eq_ignore_ascii_case(expected) {
        if key == "SysProfile" {
            return Err("this setting requires an active Custom system profile. Preview it separately with ipmicfg dell bios --profile custom --queue --dry-run. Verify it after a manual reboot.".into());
        }
        return Err(format!("this change requires an active {key}={expected}"));
    }
    Ok(())
}

/// Check prerequisites on the initial read, after confirmation and while
/// verifying a staged value. Never silently change another BIOS parameter.
pub(super) fn validate(edit: Edit, rows: &[Setting<'_>]) -> Result<(), String> {
    if edit.field().custom {
        requires(rows, "SysProfile", "Custom")?;
    }
    match (edit.field().key, edit.token()) {
        ("MonitorMwait", "Disabled") => requires(rows, "ProcCStates", "Disabled")?,
        ("CollaborativeCpuPerfCtrl", "Enabled") => requires(rows, "ProcPwrPerf", "SysDbpm")?,
        ("ProcVirtualization", "Disabled") if rows.iter().any(|r| r.key == "ProcX2Apic") => {
            requires(rows, "ProcX2Apic", "Disabled")?;
        }
        ("ProcCores", count) if count != "All" => {
            let count = count
                .parse::<u8>()
                .map_err(|_| "invalid processor core count")?;
            for row in rows
                .iter()
                .filter(|r| matches!(r.key, "Proc1NumCores" | "Proc2NumCores"))
            {
                if row
                    .value
                    .parse::<u8>()
                    .is_ok_and(|max| max > 0 && count > max)
                {
                    return Err(format!(
                        "requested core count exceeds {} ({})",
                        row.key, row.value
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn inspect(
    query: Query,
    source: &str,
    mut execute: impl FnMut(Operation) -> Result<Vec<u8>, String>,
) -> Result<(), String> {
    let mut table = Table::new(&["NAME", "CURRENT", "PENDING", "NOTES"], &[Align::Left; 4]);
    let mut profile = None;
    for section in [Group::Processor, Group::Bios] {
        if matches!(query, Query::One(field) if group(field) != section) {
            continue;
        }
        let bytes = execute(Operation::Get(section))?;
        let rows = parse_fields(section, &bytes)?;
        if let Some(row) = rows.iter().find(|row| row.key == "SysProfile") {
            profile = Some(row.display());
        }
        for field in DELL
            .fields
            .iter()
            .filter(|f| group(f) == section && query.includes(f))
        {
            let Some(row) = rows.iter().find(|r| r.key == field.key) else {
                continue;
            };
            let (current, pending) = split_pending(row.value)?;
            let label = |raw| field.decode(raw).map(Edit::label).unwrap_or("unsupported");
            let note = if field.custom && profile.is_none() {
                "profile unknown"
            } else if field.custom && requires(&rows, "SysProfile", "Custom").is_err() {
                "needs Custom"
            } else if row.read_only {
                "read-only"
            } else {
                ""
            };
            table.row(vec![
                Cell::new(field.name),
                Cell::new(label(current)),
                Cell::new(pending.map(label).unwrap_or("-")),
                Cell::new(note),
            ]);
        }
    }
    if table.is_empty() {
        return Err("the requested BIOS settings are absent from this iDRAC report".into());
    }
    ui::header(&format!("Dell BIOS settings ({source})"));
    if let Some(name) = profile {
        ui::kv("SysProfile", &name, 14);
    }
    table.print();
    if let Query::One(field) = query {
        ui::kv("RACADM field", &field.path(), 14);
        ui::kv("Values", &field.allowed(), 14);
    }
    println!();
    Ok(())
}
