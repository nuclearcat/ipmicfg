//! Dell 13G settings and explicitly requested profile changes.
mod profile;
mod wire;

use std::fs::{File, TryLockError};
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use ipmi_rs::app::GetDeviceId;

use crate::cli::DellArgs;
use crate::cmd::confirm;
use crate::conn::Conn;
use crate::ui;
use profile::Profile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Thermal,
    Power,
    Bios,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Get(Group),
    Set(Profile),
    QueueBios,
}

impl DellArgs {
    fn group(&self) -> Group {
        match self {
            Self::Thermal { .. } => Group::Thermal,
            Self::Power(_) => Group::Power,
            Self::Bios { .. } => Group::Bios,
        }
    }

    pub fn saved_report(&self) -> Option<&Path> {
        match self {
            Self::Thermal { options, .. } | Self::Bios { options, .. } => {
                options.input.from.as_deref()
            }
            Self::Power(input) => input.from.as_deref(),
        }
    }
}

// The exit-status request has no session ID. Serialize local ipmicfg
// transactions through readback without creating a lock file on the host.
fn lock_device(path: &Path) -> Result<File, String> {
    let file =
        File::open(path).map_err(|e| format!("cannot reopen IPMI device for locking: {e}"))?;
    file.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => "another local Dell command is in progress".into(),
        TryLockError::Error(e) => format!("cannot lock the IPMI device: {e}"),
    })?;
    Ok(file)
}

pub fn run(conn: &mut Conn, path: &str, args: &DellArgs) -> Result<(), String> {
    let _lock = lock_device(Path::new(path))?;
    let device = conn
        .send_recv(GetDeviceId)
        .map_err(|e| format!("Get Device ID failed: {e:?}"))?;
    let mut execute = |operation| {
        if Path::new("/var/run/local_racadm.pid").exists() {
            return Err(
                "local RACADM appears busy. Retry when the other command has finished.".into(),
            );
        }
        let _progress = ui::Progress::start("Waiting for iDRAC8...");
        wire::execute(
            device.manufacturer_id,
            operation,
            &mut |netfn, cmd, data| {
                let response = conn
                    .send_raw(netfn.into(), cmd, data.to_vec())
                    .map_err(|e| format!("iDRAC8 settings request failed: {e}"))?;
                if response.netfn_raw() != netfn + 1 || response.cmd() != cmd {
                    return Err("unrelated IPMI response to iDRAC8 settings request".into());
                }
                if response.cc() != 0 {
                    return Err(format!(
                        "iDRAC8 request {netfn:02X} {cmd:02X} returned completion code 0x{:02X}",
                        response.cc()
                    ));
                }
                Ok(response.data().to_vec())
            },
            || std::thread::sleep(Duration::from_millis(250)),
        )
    };
    match args {
        DellArgs::Bios {
            action: None,
            profile: Some(p),
            options,
            queue,
        } => profile::change(Profile::Bios(*p), *queue, options, execute, confirm),
        DellArgs::Thermal {
            profile: Some(p),
            options,
        } => profile::change(Profile::Thermal(*p), false, options, execute, confirm),
        _ => render(
            args.group(),
            &execute(Operation::Get(args.group()))?,
            "local iDRAC8",
        ),
    }
}

pub fn import(args: &DellArgs, path: &Path) -> Result<(), String> {
    let input: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin().lock())
    } else {
        Box::new(File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?)
    };
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    input
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read saved RACADM settings: {e}"))?;
    if bytes.len() as u64 > LIMIT {
        return Err("saved RACADM settings exceed 64 KiB".into());
    }
    render(args.group(), &bytes, "supplied RACADM output")
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Self::Thermal => "System.ThermalSettings",
            Self::Power => "System.Power",
            Self::Bios => "BIOS.SysProfileSettings",
        }
    }

    // Restrict output to the documented group fields. In particular, omit
    // write-only actions and unrelated data from imported text.
    fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Thermal => &[
                "ThermalProfile",
                "ThirdPartyPCIFanResponse",
                "FanSpeedOffset",
                "MinimumFanSpeed",
                "MFSMinimumLimit",
                "MFSMaximumLimit",
                "FanSpeedLowOffsetVal",
                "FanSpeedMediumOffsetVal",
                "FanSpeedHighOffsetVal",
                "FanSpeedMaxOffsetVal",
                "AirExhaustTemp",
            ],
            Self::Power => &[
                "RedundancyPolicy",
                "RedundancyCapabilities",
                "HotSpare.Enable",
                "HotSpare.PrimaryPSU",
                "PFCEnable",
                "Cap.Enable",
                "Cap.Watts",
                "Cap.BtuHr",
                "Cap.Percent",
                "Cap.MinThreshold",
                "Cap.MaxThreshold",
                "Cap.ActivePolicy.Name",
                "Cap.ActivePolicy.Watts",
                "Cap.ActivePolicy.BtuHr",
                "Realtime.Power",
                "Realtime.Amps",
                "Realtime.Headroom",
                "Max.Headroom",
                "EnergyConsumption",
                "EnergyConsumption.StarttimeStamp",
                "Max.Power",
                "Max.Power.Timestamp",
                "Max.Amps",
                "Max.Amps.Timestamp",
                "Avg.LastHour",
                "Avg.LastDay",
                "Avg.LastWeek",
                "Max.LastHour",
                "Max.LastHour.Timestamp",
                "Max.LastDay",
                "Max.LastDay.Timestamp",
                "Max.LastWeek",
                "Max.LastWeek.Timestamp",
                "Min.LastHour",
                "Min.LastHour.Timestamp",
                "Min.LastDay",
                "Min.LastDay.Timestamp",
                "Min.LastWeek",
                "Min.LastWeek.Timestamp",
            ],
            Self::Bios => &[
                "SysProfile",
                "WorkloadProfile",
                "ProcPwrPerf",
                "PowerSaver",
                "ProcC1E",
                "ProcCStates",
                "ProcTurboMode",
                "EnergyEfficientTurbo",
                "EnergyPerformanceBias",
                "CollaborativeCpuPerfCtrl",
                "MonitorMwait",
                "Proc1TurboCoreNum",
                "Proc2TurboCoreNum",
                "UncoreFrequency",
                "MemFrequency",
                "MemPatrolScrub",
                "MemRefreshRate",
                "WriteDataCrc",
            ],
        }
    }
}

fn report(bytes: &[u8]) -> Result<&str, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "invalid UTF-8 in RACADM settings")?
        .trim_end_matches('\0');
    if text.contains('\0')
        || text.lines().any(|l| {
            l.trim_start()
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("ERROR"))
        })
    {
        return Err("invalid or unsuccessful RACADM response".into());
    }
    Ok(text)
}

#[derive(Clone, Copy, Debug)]
struct Setting<'a> {
    key: &'static str,
    value: &'a str,
    read_only: bool,
}

fn parse(group: Group, bytes: &[u8]) -> Result<Vec<Setting<'_>>, String> {
    let text = report(bytes)?;
    let keys = group.keys();
    let mut values = vec![None; keys.len()];
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.strip_prefix('#').unwrap_or(line).split_once('=') else {
            continue;
        };
        let Some(i) = keys.iter().position(|k| k.eq_ignore_ascii_case(key.trim())) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty()
            || value.len() > 256
            || !value.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            return Err(format!("invalid RACADM value for {}", keys[i]));
        }
        let field = Setting {
            key: keys[i],
            value,
            read_only: line.starts_with('#'),
        };
        if values[i].replace(field).is_some() {
            return Err(format!("duplicate RACADM field {}", keys[i]));
        }
    }
    let rows: Vec<_> = values.into_iter().flatten().collect();
    if rows.is_empty() {
        return Err(format!("no {} fields found in RACADM output", group.name()));
    }
    Ok(rows)
}

impl Setting<'_> {
    fn display(self) -> String {
        let value = self.value;
        match self.key {
            "MinimumFanSpeed" if value == "255" => "Automatic (255)".into(),
            "MinimumFanSpeed"
            | "MFSMinimumLimit"
            | "MFSMaximumLimit"
            | "FanSpeedLowOffsetVal"
            | "FanSpeedMediumOffsetVal"
            | "FanSpeedHighOffsetVal"
            | "FanSpeedMaxOffsetVal"
                if value.parse::<u8>().is_ok_and(|p| p <= 100) =>
            {
                format!("{value}% PWM")
            }
            _ => value.into(),
        }
    }
}

fn render(group: Group, bytes: &[u8], source: &str) -> Result<(), String> {
    let fields = parse(group, bytes)?;
    let width = fields
        .iter()
        .map(|field| field.key.len())
        .max()
        .unwrap_or_default();
    ui::header(&format!("{} ({source})", group.name()));
    for field in fields {
        ui::kv(field.key, &field.display(), width);
    }
    println!();
    Ok(())
}

#[cfg(test)]
mod tests;
