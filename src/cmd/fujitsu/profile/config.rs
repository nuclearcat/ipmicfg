//! Fujitsu Server Profile Specification §§14.4, 14.7 and 15.18. Only deserialize
//! the relevant fields. Server profiles can contain accounts and passwords.
//! Never echo a stored document or use it as the body of a set request.
use serde::Deserialize;
use serde_json::{json, Value};

use super::Selection;
use crate::cli::bios::{Edit, Field, Query, Section, FUJITSU};
use crate::cli::{IrmcBiosProfile, IrmcPowerProfile};
use crate::ui::{self, Align, Cell, Table};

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
    #[serde(rename = "MemoryConfig")]
    memory: Option<Memory>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Cpu {
    power_technology: Option<String>,
    os_energy_performance_override_enabled: Option<bool>,
    energy_performance_mode: Option<String>,
    hyper_threading_enabled: Option<bool>,
    vt_enabled: Option<bool>,
    vtd_enabled: Option<bool>,
    hardware_prefetcher_enabled: Option<bool>,
    adjacent_cache_line_prefetch_enabled: Option<bool>,
    dcu_streamer_prefetch_enabled: Option<bool>,
    dcu_ip_prefetch_enabled: Option<bool>,
    active_processor_cores: Option<String>,
    qpi_link_speed: Option<String>,
    turbo_mode_enabled: Option<bool>,
    enhanced_speed_step_enabled: Option<bool>,
    utilization_profile: Option<String>,
    c1_e_support_enabled: Option<bool>,
    c3_report_enabled: Option<bool>,
    c6_report_enabled: Option<bool>,
    c_state_limit: Option<String>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase")]
struct Memory {
    numa_enabled: Option<bool>,
    ddr_performance: Option<String>,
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

impl Bios {
    // Only typed values are read. An unrelated property, a string standing
    // in for a boolean or an unknown mode must never become a proposed edit.
    fn raw(&self, field: &Field) -> Option<&str> {
        let enabled = |b: bool| if b { "true" } else { "false" };
        match field.section {
            Section::CpuConfig => {
                let cpu = self.cpu.as_ref()?;
                match field.key {
                    "HyperThreadingEnabled" => cpu.hyper_threading_enabled.map(enabled),
                    "VtEnabled" => cpu.vt_enabled.map(enabled),
                    "VtdEnabled" => cpu.vtd_enabled.map(enabled),
                    "HardwarePrefetcherEnabled" => cpu.hardware_prefetcher_enabled.map(enabled),
                    "AdjacentCacheLinePrefetchEnabled" => {
                        cpu.adjacent_cache_line_prefetch_enabled.map(enabled)
                    }
                    "DcuStreamerPrefetchEnabled" => cpu.dcu_streamer_prefetch_enabled.map(enabled),
                    "DcuIpPrefetchEnabled" => cpu.dcu_ip_prefetch_enabled.map(enabled),
                    "ActiveProcessorCores" => cpu.active_processor_cores.as_deref(),
                    "QpiLinkSpeed" => cpu.qpi_link_speed.as_deref(),
                    "PowerTechnology" => cpu.power_technology.as_deref(),
                    "OsEnergyPerformanceOverrideEnabled" => {
                        cpu.os_energy_performance_override_enabled.map(enabled)
                    }
                    "TurboModeEnabled" => cpu.turbo_mode_enabled.map(enabled),
                    "EnhancedSpeedStepEnabled" => cpu.enhanced_speed_step_enabled.map(enabled),
                    "UtilizationProfile" => cpu.utilization_profile.as_deref(),
                    "C1ESupportEnabled" => cpu.c1_e_support_enabled.map(enabled),
                    "C3ReportEnabled" => cpu.c3_report_enabled.map(enabled),
                    "C6ReportEnabled" => cpu.c6_report_enabled.map(enabled),
                    "CStateLimit" => cpu.c_state_limit.as_deref(),
                    _ => None,
                }
            }
            Section::MemoryConfig => {
                let mem = self.memory.as_ref()?;
                match field.key {
                    "NumaEnabled" => mem.numa_enabled.map(enabled),
                    "DdrPerformance" => mem.ddr_performance.as_deref(),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn custom(&self) -> bool {
        self.cpu
            .as_ref()
            .and_then(|cpu| cpu.power_technology.as_deref())
            == Some("Custom")
    }

    fn inspect(&self, query: Query) -> Result<(), String> {
        let mut table = Table::new(&["NAME", "SNAPSHOT", "NOTES"], &[Align::Left; 3]);
        for field in FUJITSU.fields.iter().filter(|f| query.includes(f)) {
            let Some(value) = self.raw(field) else {
                continue;
            };
            let label = field
                .decode(value)
                .map(Edit::label)
                .unwrap_or("unsupported");
            let note = if field.custom && !self.custom() {
                "needs Custom"
            } else {
                ""
            };
            table.row(vec![
                Cell::new(field.name),
                Cell::new(label),
                Cell::new(note),
            ]);
        }
        if table.is_empty() {
            return Err("the requested BIOS settings are absent from the eLCM snapshot".into());
        }
        table.print();
        if let Query::One(field) = query {
            ui::kv("eLCM field", &field.path(), 14);
            ui::kv("Values", &field.allowed(), 14);
        }
        Ok(())
    }

    fn setting(&self, edit: Edit) -> Result<Option<Value>, String> {
        let field = edit.field();
        let raw = self
            .raw(field)
            .ok_or_else(|| format!("{} is absent from the eLCM snapshot", field.path()))?;
        let current = field.decode(raw)?;
        ui::kv("eLCM field", &field.path(), 26);
        ui::kv("Snapshot value", current.label(), 26);
        ui::kv("Requested", edit.label(), 26);
        if current == edit {
            return Ok(None);
        }
        if field.custom && !self.custom() {
            return Err("this setting requires Custom power technology. Set power-technology=Custom separately and refresh the snapshot after a manual reboot.".into());
        }
        if let Some(note) = edit.impact() {
            println!("  {note}");
        }
        let value = match edit.token() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            token => Value::String(token.to_owned()),
        };
        Ok(Some(json!({
            "BiosConfig": {
                "@Version": self.version, "@Processing": "execute",
                (field.section.path()): { (field.key): value }
            }
        })))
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

    fn require_deferred_bios(&self) -> Result<(), String> {
        if self.storage() != Some(true) || version(&self.irmc()?.version, 5)? < "1.02" {
            return Err("cannot defer the reboot without confirmed permanent BIOS storage. Supply a SystemConfig profile with ServerManagement.PermanentBiosConfigStorageEnabled set to true.".into());
        }
        Ok(())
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
            Selection::Inspect(query) => {
                let bios = self.bios()?;
                version(&bios.version, 4)?;
                bios.inspect(query)?;
                return Ok(None);
            }
            Selection::SetBios(edit) => {
                let bios = self.bios()?;
                version(&bios.version, 4)?;
                let Some(change) = bios.setting(edit)? else {
                    return Ok(None);
                };
                self.require_deferred_bios()?;
                change
            }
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
                self.require_deferred_bios()?;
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
