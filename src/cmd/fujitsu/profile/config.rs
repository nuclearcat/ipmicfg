//! Fujitsu Server Profile Specification §§14.4 and 15.18. Only deserialize
//! the relevant fields. Server profiles can contain accounts and passwords.
//! Never echo a stored document or use it as the body of a set request.
use serde::Deserialize;
use serde_json::{json, Value};

use super::Selection;
use crate::cli::{IrmcBiosProfile, IrmcPowerProfile};
use crate::ui;

#[derive(Deserialize, PartialEq)]
pub(super) struct Profile {
    #[serde(rename = "Server")]
    server: Server,
}

#[derive(Deserialize, PartialEq)]
struct Server {
    #[serde(rename = "@Version")]
    version: String,
    #[serde(rename = "SystemConfig")]
    settings: Settings,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Settings {
    bios_config: Option<Bios>,
    irmc_config: Option<Irmc>,
}

#[derive(Deserialize, PartialEq)]
struct Bios {
    #[serde(rename = "@Version")]
    version: String,
    #[serde(rename = "CpuConfig")]
    cpu: Option<Cpu>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Cpu {
    power_technology: Option<String>,
    os_energy_performance_override_enabled: Option<bool>,
    energy_performance_mode: Option<String>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Irmc {
    #[serde(rename = "@Version")]
    version: String,
    power_setting: Option<Power>,
    server_management: Option<Management>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Power {
    control_mode: Option<String>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Management {
    permanent_bios_config_storage_enabled: Option<bool>,
}

impl IrmcPowerProfile {
    fn mode(self) -> &'static str {
        match self {
            Self::Performance => "BestPerformance",
            Self::MinimumPower => "MinimumPower",
            Self::Automatic => "Automatic",
            Self::LowNoise => "LowNoise",
            Self::Disabled => "Disabled",
        }
    }
}

impl IrmcBiosProfile {
    fn mode(self) -> &'static str {
        match self {
            Self::Performance => "OptimizedPerformance",
            Self::BalancedPerformance => "BalancedPerformance",
            Self::BalancedEnergy => "BalancedEnergy",
            Self::EnergyEfficient => "EnergyEfficient",
        }
    }
}

fn display_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "Enabled",
        Some(false) => "Disabled",
        None => "Unavailable",
    }
}

fn version(s: &str, max_minor: u8) -> Result<&str, String> {
    match s.as_bytes() {
        [b'1', b'.', b'0', d] if (b'0'..=b'0' + max_minor).contains(d) => Ok(s),
        _ => Err("unrecognized eLCM profile version".into()),
    }
}

impl Profile {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, String> {
        // Avoid including any untrusted contents in diagnostics.
        serde_json::from_slice(bytes).map_err(|e| {
            format!(
                "invalid eLCM Server/SystemConfig JSON at line {}, column {}",
                e.line(),
                e.column()
            )
        })
    }

    fn irmc(&self) -> Result<&Irmc, String> {
        self.server
            .settings
            .irmc_config
            .as_ref()
            .ok_or_else(|| "missing IrmcConfig".into())
    }

    fn bios(&self) -> Result<&Bios, String> {
        self.server
            .settings
            .bios_config
            .as_ref()
            .ok_or_else(|| "missing BiosConfig".into())
    }

    fn storage(&self) -> Option<bool> {
        self.server
            .settings
            .irmc_config
            .as_ref()?
            .server_management
            .as_ref()?
            .permanent_bios_config_storage_enabled
    }

    pub(super) fn check_versions(
        &self,
        advertised: &Self,
        selection: Selection,
    ) -> Result<(), String> {
        if self.server.version != advertised.server.version
            || self.irmc()?.version != advertised.irmc()?.version
            || (selection.is_bios() && self.bios()?.version != advertised.bios()?.version)
        {
            return Err("stored profile versions differ from the controller. Refresh the profile before applying.".into());
        }
        Ok(())
    }

    /// Return only the settings that ipmicfg is allowed to submit.
    pub(super) fn plan(&self, selection: Selection) -> Result<Option<Value>, String> {
        let server = version(&self.server.version, 1)?;
        let settings = match selection {
            Selection::Power(requested) => {
                let config = self.irmc()?;
                let ver = version(&config.version, 5)?;
                let mode = config
                    .power_setting
                    .as_ref()
                    .and_then(|s| s.control_mode.as_deref())
                    .ok_or("PowerSetting.ControlMode is unavailable")?;
                match mode {
                    "BestPerformance" | "MinimumPower" | "Automatic" | "LowNoise" | "Disabled" => {}
                    "Scheduled" | "Limitation" | "PowerLimit" if requested.is_some() => {
                        return Err(
                            "refusing to replace a power schedule or power limit with a fixed mode"
                                .into(),
                        )
                    }
                    "Scheduled" | "Limitation" | "PowerLimit" => {}
                    _ => return Err("unknown iRMC S4 power control mode".into()),
                }
                ui::kv("Power control mode", mode, 26);
                let Some(profile) = requested else {
                    return Ok(None);
                };
                if profile.mode() == mode {
                    return Ok(None);
                }
                json!({"IrmcConfig":{
                    "@Version": ver, "@Processing":"execute",
                    "PowerSetting":{"ControlMode":profile.mode()}
                }})
            }
            Selection::Bios(requested, configure) => {
                let bios = self.bios()?;
                let ver = version(&bios.version, 4)?;
                let cpu = bios.cpu.as_ref().ok_or("missing BiosConfig.CpuConfig")?;
                let technology = cpu.power_technology.as_deref();
                let mode = cpu.energy_performance_mode.as_deref();
                let override_os = cpu.os_energy_performance_override_enabled;
                if !matches!(
                    technology,
                    None | Some("Custom" | "EnergyEfficient" | "Disabled")
                ) || !matches!(
                    mode,
                    None | Some(
                        "OptimizedPerformance"
                            | "BalancedPerformance"
                            | "BalancedEnergy"
                            | "EnergyEfficient"
                    )
                ) {
                    return Err("unknown BIOS power policy in CpuConfig".into());
                }
                ui::kv("Power technology", technology.unwrap_or("Unavailable"), 26);
                ui::kv("Override OS energy policy", display_bool(override_os), 26);
                ui::kv("Energy performance mode", mode.unwrap_or("Unavailable"), 26);
                ui::kv("Permanent BIOS storage", display_bool(self.storage()), 26);
                let Some(profile) = requested else {
                    return Ok(None);
                };
                if technology.is_none() || override_os.is_none() || mode.is_none() {
                    return Err(
                        "missing or unsupported CPU energy settings in the stored profile".into(),
                    );
                }
                let prerequisites = technology == Some("Custom") && override_os == Some(true);
                if !prerequisites && !configure {
                    return Err("BIOS policy requires Custom power technology and an enabled OS override. Use --configure-policy to include both changes.".into());
                }
                if prerequisites && mode == Some(profile.mode()) {
                    return Ok(None);
                }
                if self.storage() != Some(true) || version(&self.irmc()?.version, 5)? < "1.02" {
                    return Err("cannot defer the reboot without confirmed permanent BIOS storage. Supply a SystemConfig profile with ServerManagement.PermanentBiosConfigStorageEnabled set to true.".into());
                }
                let mut changes = json!({"EnergyPerformanceMode":profile.mode()});
                if configure && technology != Some("Custom") {
                    changes["PowerTechnology"] = json!("Custom");
                }
                if configure && override_os != Some(true) {
                    changes["OsEnergyPerformanceOverrideEnabled"] = json!(true);
                }
                json!({"BiosConfig":{
                    "@Version": ver, "@Processing":"execute",
                    "CpuConfig": changes
                }})
            }
        };
        Ok(Some(
            json!({"Server":{"@Version":server, "SystemConfig":settings}}),
        ))
    }
}
