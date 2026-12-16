//! PCI3018 lives in the Lifecycle Log, a separate source from the IPMI SEL.
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::Command;
use time::{format_description, PrimitiveDateTime};

use crate::cli::CoolingArgs;

pub(super) fn read(args: &CoolingArgs) -> Result<String, String> {
    if let Some(exe) = &args.racadm {
        if !exe.is_absolute() {
            return Err("--racadm requires an absolute path to a trusted RACADM executable".into());
        }
        // No shell, credentials, remote endpoint or user-supplied RACADM arguments.
        let output = Command::new(exe)
            .args(["lclog", "view", "-b", "PCI", "-n", "10"])
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("could not run {}: {e}", exe.display()))?;
        if !output.status.success() {
            return Err(format!(
                "RACADM Lifecycle Log query failed ({})",
                output.status
            ));
        }
        return summarize(output.stdout.as_slice()).map(|s| format!("{s} (RACADM)"));
    }
    let Some(path) = &args.lclog else {
        return Ok("Unchecked (use --lclog FILE or --racadm PATH)".into());
    };
    let result = if path == Path::new("-") {
        summarize(io::stdin().lock())
    } else {
        let file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        summarize(file)
    };
    result.map(|s| format!("{s} (supplied log)"))
}

fn summarize(reader: impl Read) -> Result<String, String> {
    const MAX_BYTES: u64 = 4 * 1024 * 1024;
    let mut text = String::new();
    reader
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read Lifecycle Log text: {e}"))?;
    if text.len() as u64 > MAX_BYTES {
        return Err("Lifecycle Log exceeds 4 MiB, filter with racadm lclog view -b PCI".into());
    }
    let timestamp =
        format_description::parse_borrowed::<2>("[year]-[month]-[day] [hour]:[minute]:[second]")
            .expect("static RACADM timestamp format");
    let mut ids = 0;
    let mut hits = 0;
    let mut matched = false;
    let mut newest = None;
    // RACADM prints Message ID before Timestamp. Only trust the ID field,
    // never a matching substring in an event description or error message.
    for line in text.lines() {
        if line.trim().is_empty() {
            matched = false;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Message ID" if !value.is_empty() => {
                ids += 1;
                matched = value == "PCI3018";
                if matched {
                    hits += 1;
                }
            }
            "Timestamp" if matched => {
                if value.len() == 19 && PrimitiveDateTime::parse(value, &timestamp).is_ok() {
                    newest = newest.max(Some(value));
                }
                matched = false;
            }
            _ => {}
        }
    }
    if ids == 0 {
        return Err("no RACADM Message ID fields found, PCI3018 status unknown".into());
    }
    if hits == 0 {
        return Ok(format!("No match in {ids} records reviewed"));
    }
    let when = newest.map(|s| format!(", latest {s}")).unwrap_or_default();
    Ok(format!(
        "Third-party PCI card detected ({hits}/{ids} records{when})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inspect(s: &str) -> Result<String, String> {
        summarize(s.as_bytes())
    }

    #[test]
    fn associates_only_matching_timestamps_in_any_record_order() {
        let log =
            "Message ID      = PCI3018\r\nCategory = System\r\nTimestamp = 2023-09-25 01:20:38\r\n\
                   Message ID = PCI1001\nTimestamp = 2026-12-11 00:01:00\n\
                   Message ID = PCI3018\nSeverity = Information\nTimestamp = 2026-09-29 01:57:16\n";
        let result = inspect(log).unwrap();
        assert!(result.contains("2/3 records"));
        assert!(result.contains("2026-09-29 01:57:16"));
    }

    #[test]
    fn no_false_confirmation_or_negative_from_unreadable_input() {
        for input in [
            "",
            "ERROR: query failed",
            "Message = PCI3018",
            "Message ID = ",
        ] {
            assert!(inspect(input).is_err());
        }
        let log = "Message ID = PCI30180\nMessage = See PCI3018\n";
        assert!(inspect(log).unwrap().starts_with("No match"));
    }

    #[test]
    fn invalid_or_missing_date_cannot_leak_arbitrary_log_text() {
        let log = "Message ID = PCI3018\nTimestamp = 2026-33-80 04:00:00\n\
                   Message ID = PCI3018\nTimestamp = \x1b[1msecret\n";
        assert_eq!(
            inspect(log).unwrap(),
            "Third-party PCI card detected (2/2 records)"
        );
    }
}
