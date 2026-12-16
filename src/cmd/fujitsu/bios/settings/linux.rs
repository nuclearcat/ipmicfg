//! Supplemental runtime observations for the primary local IPMI device only.
//! Never load a kernel module or write an MSR. Missing sources are optional.
use super::{requested, switch, Query, Reading};
use std::fs;
use std::os::unix::fs::{FileExt, FileTypeExt, OpenOptionsExt};
use std::path::Path;

#[cfg(test)]
mod tests;

// Intel SDM vol. 4, tables 2-2, 2-20, 2-29, 2-32 and 2-38. Limit the
// model-specific decoding to Haswell-EP and Broadwell-EP (06_3F, 06_4F).
const REGISTERS: [(u64, &[&str]); 5] = [
    (0x3a, &["virtualization"]),
    (0xe2, &["c-state-limit"]),
    (0x1a0, &["speedstep", "turbo"]),
    (
        0x1a4,
        &[
            "hardware-prefetch",
            "adjacent-prefetch",
            "dcu-streamer",
            "dcu-ip",
        ],
    ),
    (0x1fc, &["c1e"]),
];

fn decode(name: &str, bits: u64, turbo_capable: bool) -> Option<&'static str> {
    let bit = |n: u32| bits & (1_u64 << n) != 0;
    Some(match name {
        "virtualization" if bit(0) => switch(bit(2)), // Locked VMX outside SMX
        // Hardware package limit, not the BIOS setup selector. Same mapping
        // as Linux turbostat's hsw_pkg_cstate_limits for these CPU models.
        "c-state-limit" => match bits & 0xf {
            0 => "C0/C1",
            1 => "C2",
            2 => "C3",
            3 => "C6",
            4 => "C7",
            5 => "C7s",
            6 => "C8",
            7 => "C9",
            8 => "unlimited",
            _ => return None,
        },
        "speedstep" => switch(bit(16)),
        // Disabling Turbo clears the IDA flag. A clear disable bit alone
        // does not establish Turbo support.
        "turbo" if turbo_capable || bit(38) => switch(!bit(38)),
        "hardware-prefetch" => switch(!bit(0)),
        "adjacent-prefetch" => switch(!bit(1)),
        "dcu-streamer" => switch(!bit(2)),
        "dcu-ip" => switch(!bit(3)),
        "c1e" => switch(bit(1)),
        _ => return None,
    })
}

fn processor(block: &str) -> Option<(u32, bool)> {
    let field = |name| {
        block
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find_map(|(key, value)| (key.trim() == name).then(|| value.trim()))
    };
    let flags = field("flags")?;
    let has = |flag| flags.split_ascii_whitespace().any(|f| f == flag);
    if field("vendor_id")? != "GenuineIntel"
        || field("cpu family")? != "6"
        || !matches!(field("model")?, "63" | "79")
        || !has("msr")
        || has("hypervisor")
    {
        return None;
    }
    Some((field("processor")?.parse().ok()?, has("ida")))
}

fn reader(cpu: u32) -> Option<impl Fn(u64) -> Option<u64>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(format!("/dev/cpu/{cpu}/msr"))
        .ok()?;
    if !file.metadata().ok()?.file_type().is_char_device() {
        return None;
    }
    Some(move |register| {
        let mut buf = [0; 8];
        (file.read_at(&mut buf, register).ok()? == 8).then(|| u64::from_le_bytes(buf))
    })
}

fn cpu_readings<R: Fn(u64) -> Option<u64>>(
    query: Query,
    info: &str,
    mut open: impl FnMut(u32) -> Option<R>,
) -> Vec<Reading> {
    // Read each requested register once per online logical CPU. Do not
    // present a single readable core as a machine-wide configuration.
    let mut samples = Vec::new();
    for block in info.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let Some((cpu, turbo)) = processor(block) else {
            return Vec::new();
        };
        let Some(read) = open(cpu) else {
            return Vec::new();
        };
        let values = REGISTERS.map(|(number, names)| {
            if names.iter().any(|name| requested(query, name)) {
                read(number)
            } else {
                None
            }
        });
        samples.push((turbo, values));
    }
    let mut rows = Vec::new();
    for (index, (_, names)) in REGISTERS.iter().enumerate() {
        for &name in *names {
            if !requested(query, name) {
                continue;
            }
            let mut readings = samples
                .iter()
                .map(|(turbo, values)| values[index].and_then(|bits| decode(name, bits, *turbo)));
            let Some(Some(first)) = readings.next() else {
                continue;
            };
            let value = readings.try_fold(first, |acc, next| {
                Some(if next? == acc { acc } else { "mixed" })
            });
            if let Some(value) = value {
                let source = match name {
                    "c-state-limit" => "CPU package limit",
                    "virtualization" => "CPU VMX outside SMX",
                    _ => "CPU registers",
                };
                rows.push(Reading::new(name, value, source));
            }
        }
    }
    rows
}

fn turbo_policy(rows: &mut Vec<Reading>, limit: &str) {
    let policy = match limit.trim() {
        "0" => "allowed",
        "1" => "blocked",
        _ => return,
    };
    if let Some(turbo) = rows.iter_mut().find(|r| r.name == "turbo") {
        turbo.source.push_str(&format!(", {policy} by Linux"));
    } else {
        rows.push(Reading::new("turbo", policy, "Linux intel_pstate"));
    }
}

pub(super) fn read(query: Query) -> Vec<Reading> {
    let mut rows = Vec::new();
    if REGISTERS
        .iter()
        .any(|(_, names)| names.iter().any(|n| requested(query, n)))
    {
        if let Ok(info) = fs::read_to_string("/proc/cpuinfo") {
            rows = cpu_readings(query, &info, reader);
        }
    }
    if requested(query, "turbo") {
        if let Ok(limit) = fs::read_to_string("/sys/devices/system/cpu/intel_pstate/no_turbo") {
            turbo_policy(&mut rows, &limit);
        }
    }
    // A DMAR table advertises remapping hardware. It doesn't show whether
    // Linux is using it. Likewise a single node doesn't prove NUMA is off.
    if requested(query, "vt-d") && Path::new("/sys/firmware/acpi/tables/DMAR").is_file() {
        rows.push(Reading::new("vt-d", "advertised", "ACPI DMAR"));
    }
    if requested(query, "numa") {
        if let Ok(nodes) = fs::read_dir("/sys/devices/system/node") {
            let count = nodes
                .flatten()
                .filter(|node| {
                    node.file_name()
                        .to_str()
                        .and_then(|s| s.strip_prefix("node"))
                        .is_some_and(|s| s.parse::<u32>().is_ok())
                })
                .count();
            if count > 0 {
                let value = if count == 1 {
                    "1 node".into()
                } else {
                    format!("{count} nodes")
                };
                rows.push(Reading::new("numa", value, "Linux topology"));
            }
        }
    }
    rows
}
