//! Closed BIOS setting catalog shared by the CLI, offline reference and
//! vendor transports. Only tokens from this file can become wire values.
use std::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    SystemProfile,
    Processor,
    CpuConfig,
    MemoryConfig,
}

impl Section {
    pub fn path(self) -> &'static str {
        match self {
            Self::SystemProfile => "BIOS.SysProfileSettings",
            Self::Processor => "BIOS.ProcSettings",
            Self::CpuConfig => "CpuConfig",
            Self::MemoryConfig => "MemoryConfig",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub key: &'static str,
    pub section: Section,
    pub custom: bool,
    values: &'static [&'static str],
}

const DELL_SWITCH: &[&str] = &["Enabled", "Disabled"];
const JSON_SWITCH: &[&str] = &["true", "false"];

impl Field {
    const fn new(section: Section, name: &'static str, key: &'static str) -> Self {
        Self {
            section,
            name,
            key,
            custom: matches!(section, Section::SystemProfile),
            values: match section {
                Section::SystemProfile | Section::Processor => DELL_SWITCH,
                Section::CpuConfig | Section::MemoryConfig => JSON_SWITCH,
            },
        }
    }

    const fn choices(mut self, values: &'static [&'static str]) -> Self {
        self.values = values;
        self
    }

    const fn custom(mut self) -> Self {
        self.custom = true;
        self
    }

    pub fn path(&self) -> String {
        format!("{}.{}", self.section.path(), self.key)
    }

    fn switch(&self) -> bool {
        self.values == DELL_SWITCH || self.values == JSON_SWITCH
    }

    pub fn allowed(&self) -> String {
        if self.switch() {
            "on, off".into()
        } else {
            self.values
                .join(", ")
                .replace("C6(Retention)", "c6-retention")
        }
    }

    // Readback must be a real firmware value, not a CLI alias.
    pub fn decode(&'static self, raw: &str) -> Result<Edit, String> {
        // The iDRAC8 guide lists both Single and 1 for one enabled core.
        let raw = if self.key == "ProcCores" && raw.eq_ignore_ascii_case("Single") {
            "1"
        } else {
            raw
        };
        let value = self
            .values
            .iter()
            .copied()
            .find(|v| v.eq_ignore_ascii_case(raw))
            .ok_or_else(|| format!("unrecognized firmware value for {}", self.path()))?;
        Ok(Edit { field: self, value })
    }

    fn parse(&'static self, input: &str) -> Result<Edit, String> {
        let lower = input.to_ascii_lowercase();
        let token = match lower.as_str() {
            "on" | "true" | "enabled" if self.switch() => self.values[0],
            "off" | "false" | "disabled" if self.switch() => self.values[1],
            "c6-retention" => "C6(Retention)",
            _ => input,
        };
        self.decode(token)
            .map_err(|_| format!("{} accepts {}", self.name, self.allowed()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edit {
    field: &'static Field,
    value: &'static str,
}

impl Edit {
    pub fn field(self) -> &'static Field {
        self.field
    }

    pub fn token(self) -> &'static str {
        self.value
    }

    pub fn label(self) -> &'static str {
        if self.field.switch() {
            if self.value == self.field.values[0] {
                "on"
            } else {
                "off"
            }
        } else if self.value == "C6(Retention)" {
            "c6-retention"
        } else {
            self.value
        }
    }

    pub fn impact(self) -> Option<&'static str> {
        match (self.field.name, self.label()) {
            ("hyper-threading" | "active-cores" | "numa", _) => {
                Some("The CPU layout can change. Review CPU affinity and VM assignments.")
            }
            ("virtualization" | "vt-d", "off") => {
                Some("Review workloads that depend on virtualization or device passthrough.")
            }
            ("power-technology", _) => Some("This policy can affect multiple CPU power settings."),
            ("power-saver", "on") => Some("Power Saver applies to Dell's SysDbpm mode."),
            ("energy-efficient-turbo" | "turbo-cores-1" | "turbo-cores-2", _) => {
                Some("This setting takes effect only when Turbo Boost is enabled.")
            }
            ("write-data-crc", "off") => Some("This disables DDR4 write data CRC checking."),
            ("patrol-scrub", "Disabled") => Some("This disables background memory scrubbing."),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    All,
    One(&'static Field),
}

impl Query {
    pub fn includes(self, field: &Field) -> bool {
        matches!(self, Self::All) || matches!(self, Self::One(want) if want == field)
    }
}

pub struct Catalog {
    pub fields: &'static [Field],
    pub vendor: &'static str,
}

impl Catalog {
    fn lookup(&self, name: &str) -> Result<&'static Field, String> {
        self.fields
            .iter()
            .find(|f| {
                f.name.eq_ignore_ascii_case(name)
                    || f.key.eq_ignore_ascii_case(name)
                    || f.path().eq_ignore_ascii_case(name)
            })
            .ok_or_else(|| {
                format!(
                    "unknown BIOS setting. Run ipmicfg {} bios list for names and values.",
                    self.vendor
                )
            })
    }

    pub fn query(&self, name: &str) -> Result<Query, String> {
        if name.eq_ignore_ascii_case("all") {
            Ok(Query::All)
        } else {
            self.lookup(name).map(Query::One)
        }
    }

    pub fn edit(&self, pair: &str) -> Result<Edit, String> {
        let (name, value) = pair
            .split_once('=')
            .ok_or("expected NAME=VALUE, for example --set turbo=on")?;
        self.lookup(name)?.parse(value)
    }

    pub fn reference(&self, heading: &str, notes: &str) -> String {
        let mut out =
            format!("{heading}\n\nIndividual settings    --get NAME or --set NAME=VALUE\n");
        let mut last = None;
        for field in self.fields {
            if last != Some(field.section) {
                writeln!(out, "\n  {}", field.section.path()).unwrap();
                last = Some(field.section);
            }
            let marker = if field.custom { '*' } else { ' ' };
            let allowed = field.allowed();
            let name = format!("{marker} {}", field.name);
            if allowed.len() + 27 > 79 {
                writeln!(out, "  {name}\n      {allowed}").unwrap();
            } else {
                writeln!(out, "  {name:<25}{allowed}").unwrap();
            }
        }
        write!(out, "\n{notes}").unwrap();
        out
    }
}

use Section::{CpuConfig, MemoryConfig, Processor, SystemProfile};

// iDRAC8 RACADM CLI Guide, BIOS.ProcSettings and BIOS.SysProfileSettings.
// Use the values for processor and memory controls on 13G servers.
pub const DELL: Catalog = Catalog {
    vendor: "dell",
    fields: &[
        Field::new(Processor, "hyper-threading", "LogicalProc"),
        Field::new(Processor, "virtualization", "ProcVirtualization"),
        Field::new(Processor, "hardware-prefetch", "ProcHwPrefetcher"),
        Field::new(Processor, "adjacent-prefetch", "ProcAdjCacheLine"),
        Field::new(Processor, "dcu-streamer", "DcuStreamerPrefetcher"),
        Field::new(Processor, "dcu-ip", "DcuIpPrefetcher"),
        Field::new(Processor, "active-cores", "ProcCores")
            .choices(&["All", "1", "2", "4", "6", "8", "10", "12", "14", "16"]),
        Field::new(SystemProfile, "turbo", "ProcTurboMode"),
        Field::new(
            SystemProfile,
            "energy-efficient-turbo",
            "EnergyEfficientTurbo",
        ),
        Field::new(SystemProfile, "c1e", "ProcC1E"),
        Field::new(SystemProfile, "c-states", "ProcCStates"),
        Field::new(SystemProfile, "monitor-mwait", "MonitorMwait"),
        Field::new(
            SystemProfile,
            "collaborative-cpu",
            "CollaborativeCpuPerfCtrl",
        ),
        Field::new(SystemProfile, "cpu-power", "ProcPwrPerf")
            .choices(&["MaxPerf", "MinPwr", "SysDbpm", "OsDbpm"]),
        Field::new(SystemProfile, "power-saver", "PowerSaver"),
        Field::new(SystemProfile, "energy-bias", "EnergyPerformanceBias").choices(&[
            "MaxPower",
            "BalancedPerformance",
            "BalancedEfficiency",
            "LowPower",
        ]),
        Field::new(SystemProfile, "uncore-frequency", "UncoreFrequency").choices(&[
            "DynamicUFS",
            "MaxUFS",
            "MinUFS",
        ]),
        Field::new(SystemProfile, "turbo-cores-1", "Proc1TurboCoreNum")
            .choices(&["All", "1", "2", "4", "6"]),
        Field::new(SystemProfile, "turbo-cores-2", "Proc2TurboCoreNum")
            .choices(&["All", "1", "2", "4", "6"]),
        Field::new(SystemProfile, "memory-frequency", "MemFrequency").choices(&[
            "MaxPerf",
            "MaxReliability",
            "1600MHz",
            "1333MHz",
            "1067MHz",
            "800MHz",
        ]),
        Field::new(SystemProfile, "patrol-scrub", "MemPatrolScrub")
            .choices(&["Standard", "Extended", "Disabled"]),
        Field::new(SystemProfile, "memory-refresh", "MemRefreshRate").choices(&["1x", "2x"]),
        Field::new(SystemProfile, "write-data-crc", "WriteDataCrc"),
    ],
};

// Fujitsu Server Profile Specification §§14.4, 14.7 and D3289 BIOS guide.
// Fields must also exist in the controller's stored SystemConfig snapshot.
pub const FUJITSU: Catalog = Catalog {
    vendor: "fujitsu",
    fields: &[
        Field::new(CpuConfig, "hyper-threading", "HyperThreadingEnabled"),
        Field::new(CpuConfig, "virtualization", "VtEnabled"),
        Field::new(CpuConfig, "vt-d", "VtdEnabled"),
        Field::new(CpuConfig, "hardware-prefetch", "HardwarePrefetcherEnabled"),
        Field::new(
            CpuConfig,
            "adjacent-prefetch",
            "AdjacentCacheLinePrefetchEnabled",
        ),
        Field::new(CpuConfig, "dcu-streamer", "DcuStreamerPrefetchEnabled"),
        Field::new(CpuConfig, "dcu-ip", "DcuIpPrefetchEnabled"),
        Field::new(CpuConfig, "active-cores", "ActiveProcessorCores").choices(&[
            "All", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
            "16",
        ]),
        Field::new(CpuConfig, "qpi-speed", "QpiLinkSpeed")
            .choices(&["Auto", "6.4GTs", "8.0GTs", "9.6GTs"]),
        Field::new(CpuConfig, "power-technology", "PowerTechnology").choices(&[
            "Custom",
            "EnergyEfficient",
            "Disabled",
        ]),
        Field::new(CpuConfig, "turbo", "TurboModeEnabled").custom(),
        Field::new(CpuConfig, "speedstep", "EnhancedSpeedStepEnabled").custom(),
        Field::new(
            CpuConfig,
            "os-energy-override",
            "OsEnergyPerformanceOverrideEnabled",
        )
        .custom(),
        Field::new(CpuConfig, "utilization", "UtilizationProfile")
            .choices(&["Even", "Unbalanced"])
            .custom(),
        Field::new(CpuConfig, "c1e", "C1ESupportEnabled").custom(),
        Field::new(CpuConfig, "c3-report", "C3ReportEnabled").custom(),
        Field::new(CpuConfig, "c6-report", "C6ReportEnabled").custom(),
        Field::new(CpuConfig, "c-state-limit", "CStateLimit")
            .choices(&["C0", "C2", "C6", "C6(Retention)"])
            .custom(),
        Field::new(MemoryConfig, "numa", "NumaEnabled"),
        Field::new(MemoryConfig, "ddr-performance", "DdrPerformance")
            .choices(&["EnergyOptimized", "PerformanceOptimized"]),
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_setting_and_value_round_trips_to_a_fixed_token() {
        for catalog in [DELL, FUJITSU] {
            for field in catalog.fields {
                for name in [field.name, field.key, &field.path()] {
                    assert_eq!(catalog.query(name).unwrap(), Query::One(field));
                }
                for token in field.values {
                    let edit = field.decode(token).unwrap();
                    let cli = format!("{}={}", field.name, edit.label());
                    assert_eq!(catalog.edit(&cli).unwrap(), edit, "{cli}");
                    let native = format!("{}={token}", field.path());
                    assert_eq!(catalog.edit(&native).unwrap(), edit, "{native}");
                }
            }
        }
    }

    #[test]
    fn rejects_unlisted_values_paths_and_extra_assignments() {
        for catalog in [DELL, FUJITSU] {
            for input in [
                "",
                "turbo",
                "=off",
                "turbo=",
                "turbo=auto",
                "turbo=off,c1e=off",
                "turbo=off\n",
                "turbo=off=yes",
                "turbo=on'",
                "all=on",
                "TurboModeEnabledX=off",
                "System.Power.turbo=off",
                "SysProfile=Custom",
                "active-cores=0",
                "active-cores=17",
            ] {
                assert!(catalog.edit(input).is_err(), "{input:?}");
            }
            assert!(catalog.query("turbo=off").is_err());
            assert!(catalog.edit("TuRbO=DiSaBlEd").is_ok());
        }
        assert!(DELL.edit("CpuConfig.TurboModeEnabled=false").is_err());
        assert!(FUJITSU
            .edit("BIOS.SysProfileSettings.ProcTurboMode=Enabled")
            .is_err());
        assert!(DELL.edit("active-cores=3").is_err());
        assert!(FUJITSU.edit("active-cores=3").is_ok());
    }
}
