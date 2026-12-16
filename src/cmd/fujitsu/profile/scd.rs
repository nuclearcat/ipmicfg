//! IPMIVIEW.txt §3, IPMIVIEW.SCD. Only the [IPMI] section is applicable.
//! Ignore identity, account and network fields, including non-UTF8 data.
use crate::cmd::fujitsu::IRMC_IANA;
use crate::ui;

pub(super) fn is_report(bytes: &[u8]) -> bool {
    bytes
        .split(|&b| b == b'\n')
        .any(|l| l.trim_ascii() == b"[IPMI]")
}

pub(super) fn show(bytes: &[u8]) -> Result<(), String> {
    let data = String::from_utf8_lossy(bytes);
    let mut ipmi = false;
    let (mut vendor, mut mode, mut license, mut card) = (None, None, None, None);
    for line in data.lines().map(str::trim) {
        if line.starts_with('[') {
            ipmi = line == "[IPMI]";
            continue;
        }
        if !ipmi {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let field = match key.trim() {
            "ManufacturerID" => &mut vendor,
            "PowerControlMode" => &mut mode,
            "LicenseStatuseLCM" => &mut license,
            "SDCardStatus" => &mut card,
            _ => continue,
        };
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if field.replace(value).is_some() {
            return Err("duplicate field in IPMIVIEW.SCD".into());
        }
    }
    let id = vendor.and_then(
        |s| match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => s.parse().ok(),
        },
    );
    if id != Some(IRMC_IANA) {
        return Err("IPMIVIEW.SCD does not identify a Fujitsu iRMC".into());
    }
    let mode = match mode {
        Some("LowNoiseMode") => "LowNoise",
        // Both spellings occur in the vendor documentation.
        Some("Limitiation") => "Limitation",
        Some(
            s @ ("Disabled" | "BestPerformance" | "MinimumPower" | "Automatic" | "Scheduled"
            | "Limitation" | "LowNoise" | "OSControlled" | "PowerLimit"),
        ) => s,
        _ => return Err("missing or unknown IPMIVIEW power mode".into()),
    };
    ui::header("Fujitsu IPMIVIEW snapshot");
    ui::kv("Power control mode", mode, 22);
    if let Some(s) = license {
        ui::kv(
            "eLCM license",
            match s {
                "PermanentLicense" => "Permanent",
                "NoLicense" => "None",
                s if s.starts_with("TemporaryLicense") => "Temporary",
                _ => "Unknown",
            },
            22,
        );
    }
    if let Some(s) = card {
        ui::kv(
            "SD card",
            match s {
                "NotPresent" => "Absent",
                "Present_NotMounted" => "Not mounted",
                "Present_Mounted" => "Mounted",
                "Present_CheckingFS" => "Checking filesystem",
                "Present_CreatingFS" => "Creating filesystem",
                _ => "Unknown",
            },
            22,
        );
    }
    Ok(())
}
