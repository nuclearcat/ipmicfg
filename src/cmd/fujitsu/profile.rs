//! iRMC S4 RESTful API, Profile Management (§3.7) and Session Management.
//! IPMI is never used to write a profile. eLCM snapshots can be stale and
//! applying a profile does not refresh the store.
mod config;
mod https;
mod scd;
#[cfg(test)]
mod tests;

use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::cli::bios::{Edit, Query};
use crate::cli::{ConnOpts, FujitsuArgs, FujitsuProfileOptions, IrmcBiosProfile, IrmcPowerProfile};
use crate::cmd::confirm;
use crate::ui;
use config::Profile;

const LIMIT: u64 = 1024 * 1024;
const MAX_POLLS: usize = 60;

#[derive(Clone, Copy)]
enum Selection {
    Power(Option<IrmcPowerProfile>),
    Bios(Option<IrmcBiosProfile>, bool),
    Inspect(Query),
    SetBios(Edit),
}

impl Selection {
    fn is_bios(self) -> bool {
        !matches!(self, Self::Power(_))
    }

    fn change_requested(self) -> bool {
        matches!(
            self,
            Self::Power(Some(_)) | Self::Bios(Some(_), _) | Self::SetBios(_)
        )
    }
}

#[derive(Clone, Copy)]
enum Request<'a> {
    Stored,
    Version,
    Set { bios: bool, payload: &'a Value },
    Status(u32),
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let input: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin().lock())
    } else {
        Box::new(
            std::fs::File::open(path)
                .map_err(|e| format!("cannot open {}: {e}", path.display()))?,
        )
    };
    let mut bytes = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if bytes.len() as u64 > LIMIT {
        return Err("input exceeds 1 MiB".into());
    }
    Ok(bytes)
}

/// Return None for a normal IPMI hardware report. A stored profile or an
/// HTTPS target must never implicitly fall back to the local IPMI device.
pub(crate) fn run(
    args: &FujitsuArgs,
    conn: &ConnOpts,
    timeout: Duration,
) -> Option<Result<(), String>> {
    let (selection, opts) = match args {
        FujitsuArgs::Power { profile, options } => (Selection::Power(*profile), options),
        FujitsuArgs::Bios {
            get: Some(query),
            options,
            ..
        } => (Selection::Inspect(*query), options),
        FujitsuArgs::Bios {
            set: Some(edit),
            options,
            ..
        } => (Selection::SetBios(*edit), options),
        FujitsuArgs::Bios {
            profile,
            configure_policy,
            options,
            ..
        } => (Selection::Bios(*profile, *configure_policy), options),
        FujitsuArgs::Thermal { .. } => return None,
    };
    if opts.irmc.is_none()
        && opts.from.is_none()
        && matches!(selection, Selection::Bios(None, _) | Selection::Power(None))
    {
        return None;
    }
    if conn.host.is_some() || conn.device.is_some() {
        return Some(Err(
            "omit --host and --device when using --from or --irmc".into()
        ));
    }
    Some(dispatch(selection, opts, timeout))
}

fn dispatch(
    selection: Selection,
    opts: &FujitsuProfileOptions,
    timeout: Duration,
) -> Result<(), String> {
    if let Some(path) = &opts.from {
        if selection.change_requested() && !opts.dry_run {
            return Err(
                "a saved profile supports --dry-run only. Use --irmc to submit changes.".into(),
            );
        }
        let input = read_file(path)?;
        let bytes = input.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&input);
        if !bytes.trim_ascii_start().starts_with(b"{") && scd::is_report(bytes) {
            if !matches!(selection, Selection::Power(None)) {
                return Err("IPMIVIEW.SCD supports power inspection only. Profile previews require eLCM JSON.".into());
            }
            return scd::show(bytes);
        }
        let saved = Profile::parse(bytes)?;
        if preview(&saved, selection, "saved eLCM profile")?.is_some() {
            println!("  Offline dry run. No change submitted.");
        }
        return Ok(());
    }
    if opts.password_stdin && selection.change_requested() && !opts.dry_run && !opts.yes {
        return Err("use --dry-run or --yes with --password-stdin for a profile change".into());
    }
    let client = https::Client::new(opts.irmc.as_deref().ok_or("missing --irmc")?, opts, timeout)?;
    execute(
        selection,
        opts,
        |req| client.send(req),
        confirm,
        || std::thread::sleep(Duration::from_secs(1)),
    )
}

fn preview(stored: &Profile, selection: Selection, source: &str) -> Result<Option<Value>, String> {
    ui::header("Fujitsu profile snapshot");
    ui::kv("Source", source, 26);
    println!("  The snapshot may differ from active settings.");
    let plan = stored.plan(selection)?;
    if let Some(payload) = &plan {
        ui::header("Proposed eLCM request");
        println!(
            "{}",
            serde_json::to_string_pretty(payload).map_err(|e| e.to_string())?
        );
        if selection.is_bios() {
            println!("  Request deferred activation (inhibit_reboot). A later manual reboot is required.");
        } else {
            println!("  Power control can change immediately.");
        }
    } else if selection.change_requested() {
        println!("  The snapshot already matches. No changes submitted.");
    }
    Ok(plan)
}

fn execute(
    selection: Selection,
    opts: &FujitsuProfileOptions,
    mut send: impl FnMut(Request<'_>) -> Result<Vec<u8>, String>,
    ask: impl FnOnce(&str) -> bool,
    mut wait: impl FnMut(),
) -> Result<(), String> {
    let stored = Profile::parse(&send(Request::Stored)?)?;
    let Some(payload) = preview(&stored, selection, "iRMC SystemConfig store")? else {
        return Ok(());
    };
    if !opts.dry_run && !opts.yes && !ask("Submit this profile change to the displayed iRMC?") {
        return Err("cancelled before submission".into());
    }
    // Include the read-only controller and version checks in HTTPS dry runs.
    let advertised = Profile::parse(&send(Request::Version)?)?;
    stored.check_versions(&advertised, selection)?;
    if opts.dry_run {
        println!("  Dry run. Profile versions match. No change submitted.");
        return Ok(());
    }
    // A stored profile may have been replaced during operator review.
    if stored != Profile::parse(&send(Request::Stored)?)? {
        return Err("the stored settings changed during review. Preview them again.".into());
    }
    let body = send(Request::Set {
        bios: selection.is_bios(),
        payload: &payload,
    })
    .and_then(|b| Session::parse(&b, None))
    .map_err(|e| format!("{e}. Check iRMC jobs before retrying."))?;
    let id = body.id;
    println!("  iRMC applyProfile session {id}");
    let mut current = body;
    let mut polls = 0;
    loop {
        match current.status.as_str() {
            "terminated regularly" => {
                if selection.is_bios() {
                    println!(
                        "  eLCM completed the staging job. Verify the BIOS after a manual reboot."
                    );
                } else {
                    println!("  eLCM completed the power control job. Refresh the profile to verify the active setting.");
                }
                return Ok(());
            }
            "activated" | "running" if polls == MAX_POLLS => {
                return Err(format!(
                    "session {id} is still pending. Check iRMC jobs before retrying."
                ));
            }
            "activated" | "running" => wait(),
            _ => {
                return Err(format!(
                    "session {id} did not report success. Inspect the iRMC session log."
                ))
            }
        }
        polls += 1;
        current = send(Request::Status(id))
            .and_then(|b| Session::parse(&b, Some(id)))
            .map_err(|e| {
                format!("cannot verify iRMC session {id}: {e}. Check its status before retrying.")
            })?;
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Session {
    #[serde(alias = "id")]
    id: u32,
    work_sequence: String,
    status: String,
}

impl Session {
    fn parse(bytes: &[u8], expected: Option<u32>) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Envelope {
            #[serde(rename = "Session")]
            session: Session,
        }
        let s = serde_json::from_slice::<Envelope>(bytes)
            .map_err(|_| "invalid iRMC job response")?
            .session;
        if s.work_sequence != "applyProfile" || expected.is_some_and(|id| s.id != id) {
            return Err("unrelated eLCM session".into());
        }
        Ok(s)
    }
}
