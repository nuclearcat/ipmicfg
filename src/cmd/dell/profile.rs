//! BIOS changes are staged. Queueing a BIOS job covers every pending BIOS
//! setting and must be explicitly requested. Neither operation reboots the host.
use clap::ValueEnum;

use super::{parse, report, Group, Operation};
use crate::cli::{BiosProfile, ProfileOptions, ThermalProfile};
use crate::ui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Profile {
    Bios(BiosProfile),
    Thermal(ThermalProfile),
}

impl Profile {
    pub(super) fn group(self) -> Group {
        match self {
            Self::Bios(_) => Group::Bios,
            Self::Thermal(_) => Group::Thermal,
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Bios(_) => "SysProfile",
            Self::Thermal(_) => "ThermalProfile",
        }
    }

    pub(super) fn token(self) -> &'static str {
        match self {
            Self::Bios(BiosProfile::Performance) => "PerfOptimized",
            Self::Bios(BiosProfile::Dapc) => "PerfPerWattOptimizedDapc",
            Self::Bios(BiosProfile::Os) => "PerfPerWattOptimizedOs",
            Self::Bios(BiosProfile::Dense) => "DenseCfgOptimized",
            Self::Bios(BiosProfile::Custom) => "Custom",
            Self::Thermal(ThermalProfile::Default) => "0",
            Self::Thermal(ThermalProfile::Performance) => "1",
            Self::Thermal(ThermalProfile::MinimumPower) => "2",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Bios(_) => self.token(),
            Self::Thermal(ThermalProfile::Default) => "Default Thermal Profile Settings",
            Self::Thermal(ThermalProfile::Performance) => "Maximum Performance",
            Self::Thermal(ThermalProfile::MinimumPower) => "Minimum Power",
        }
    }

    fn decode(self, value: &str) -> Result<Self, String> {
        let matches = |p: &Self| {
            value.eq_ignore_ascii_case(p.label()) || value.eq_ignore_ascii_case(p.token())
        };
        match self {
            Self::Bios(_) => BiosProfile::value_variants()
                .iter()
                .copied()
                .map(Self::Bios)
                .find(matches),
            Self::Thermal(_) => ThermalProfile::value_variants()
                .iter()
                .copied()
                .map(Self::Thermal)
                .find(matches),
        }
        .ok_or_else(|| {
            format!(
                "unrecognized {} value. Inspect the settings before changing the profile.",
                self.key()
            )
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct State {
    current: Profile,
    pending: Option<Profile>,
    read_only: bool,
}

type Execute<'a> = dyn FnMut(Operation) -> Result<Vec<u8>, String> + 'a;

fn read(desired: Profile, execute: &mut Execute<'_>) -> Result<State, String> {
    let bytes = execute(Operation::Get(desired.group()))?;
    let field = parse(desired.group(), &bytes)?
        .into_iter()
        .find(|item| item.key == desired.key())
        .ok_or_else(|| format!("iDRAC8 did not return {}", desired.key()))?;
    // E.g. SysProfile=PerfPerWattOptimizedDapc (Pending Value=PerfOptimized)
    let (current, pending) = match field.value.split_once('(') {
        Some((value, rest)) => {
            let (_, staged) = rest
                .strip_suffix(')')
                .and_then(|v| v.split_once('='))
                .filter(|(name, _)| name.trim().eq_ignore_ascii_case("Pending Value"))
                .ok_or("unrecognized pending profile syntax")?;
            (value.trim(), Some(desired.decode(staged.trim())?))
        }
        None => (field.value, None),
    };
    Ok(State {
        current: desired.decode(current)?,
        pending,
        read_only: field.read_only,
    })
}

// Do not display arbitrary controller output or take an ambiguous job response
// as success. A new BIOS job has one numeric Lifecycle Controller job ID.
fn job_id(bytes: &[u8]) -> Result<&str, String> {
    let mut ids = report(bytes)?
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| {
            s.strip_prefix("JID_").is_some_and(|n| {
                (1..=32).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())
            })
        });
    match (ids.next(), ids.next()) {
        (Some(id), None) => Ok(id),
        _ => Err("expected one BIOS job ID".into()),
    }
}

pub(super) fn change(
    desired: Profile,
    queue: bool,
    options: &ProfileOptions,
    mut execute: impl FnMut(Operation) -> Result<Vec<u8>, String>,
    confirm: impl FnOnce(&str) -> bool,
) -> Result<(), String> {
    let bios = matches!(desired, Profile::Bios(_));
    if queue && !bios {
        return Err("only a BIOS profile can use --queue".into());
    }
    let before = read(desired, &mut execute)?;
    ui::header(desired.group().name());
    ui::kv(desired.key(), before.current.label(), 18);
    if let Some(pending) = before.pending {
        ui::kv("Pending", pending.label(), 18);
        if pending != desired {
            return Err(
                "a different profile is pending. Resolve it before submitting another change."
                    .into(),
            );
        }
        if !queue {
            println!("  The requested profile is already pending. No write sent.");
            return Ok(());
        }
    } else if before.current == desired {
        println!("  Already configured. No write or job needed.");
        return Ok(());
    } else if before.read_only {
        return Err(format!("iDRAC8 marks {} as read-only", desired.key()));
    }
    ui::kv("Requested", desired.label(), 18);
    if before.pending.is_none() {
        ui::kv("Change", &Operation::Set(desired).command(), 18);
    }
    if bios {
        println!("  The BIOS profile can change CPU and memory settings.");
        if queue {
            ui::kv("BIOS job", &Operation::QueueBios.command(), 18);
            println!("  The job applies ALL pending BIOS settings on the next manual reboot.");
        } else {
            println!("  Stage only. A BIOS job and a later reboot are required to apply it.");
        }
    } else {
        println!("  The thermal profile can change airflow and power use. Restart separately to activate it.");
    }
    if options.dry_run {
        println!("  Dry run. No write or job sent.");
        return Ok(());
    }
    let prompt = if queue {
        "Proceed and queue ALL pending BIOS changes without rebooting?"
    } else {
        "Submit this profile change without rebooting?"
    };
    if !options.yes {
        if !confirm(prompt) {
            return Err("cancelled without writing".into());
        }
        if read(desired, &mut execute)? != before {
            return Err("profile changed during confirmation. No write or job sent.".into());
        }
    }
    let verified = if before.pending.is_none() {
        let response = execute(Operation::Set(desired)).map_err(|e| {
            format!(
                "profile request failed ({e}). Check current and pending settings before retrying."
            )
        })?;
        report(&response)?;
        read(desired, &mut execute).map_err(|e| {
            format!(
            "profile submitted but verification failed ({e}). Inspect the settings before retrying."
        )
        })?
    } else {
        before
    };
    if let Some(pending) = verified.pending {
        if pending != desired {
            return Err(
                "pending profile differs from the requested value. No job submitted.".into(),
            );
        }
        ui::kv("Verified pending", desired.label(), 18);
        if queue {
            let id = execute(Operation::QueueBios)
                .and_then(|data| job_id(&data).map(str::to_owned))
                .map_err(|e| format!(
                    "profile is staged but the BIOS job could not be confirmed ({e}). Check the iDRAC job queue before retrying."
                ))?;
            ui::kv("BIOS job ID", &id, 18);
            println!("  Verify the job and profile after the next manual reboot.");
        } else if bios {
            println!("  Review all pending BIOS settings before using --queue with this profile.");
        }
    } else if verified.current == desired {
        ui::kv("Verified setting", desired.label(), 18);
        if queue {
            println!("  No pending profile. No BIOS job submitted.");
        }
    } else {
        return Err(
            "profile verification failed. Check current and pending settings. No job submitted."
                .into(),
        );
    }
    Ok(())
}
