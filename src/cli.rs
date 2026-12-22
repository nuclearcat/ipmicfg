//! Command-line interface definition.
pub mod bios;
mod help;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use ipmi_rs::app::auth::PrivilegeLevel;

use crate::conn::Target;

/// ipmicfg — an intuitive IPMI/BMC tool for configuration, monitoring and inventory.
#[derive(Parser)]
#[command(name = "ipmicfg", version, about, long_about = None, max_term_width = 80)]
pub struct Cli {
    #[command(flatten)]
    pub conn: ConnOpts,

    /// Disable colored output.
    #[arg(long, global = true)]
    pub no_color: bool,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// Clap handles "help <command>" and "<group> help" itself. At the
    /// end of a leaf command, accept an otherwise rejected word "help".
    /// Parse normally first so filenames, filters and names keep their values.
    pub fn parse_args() -> Self {
        Self::parse_with_help(std::env::args_os().collect()).unwrap_or_else(|err| err.exit())
    }

    fn parse_with_help(mut args: Vec<OsString>) -> clap::error::Result<Self> {
        // Clap prints help and parse errors before ui::init_color runs.
        let mut cmd = Self::command();
        let mut flags = args.iter().skip(1).take_while(|arg| *arg != "--");
        if flags.any(|arg| arg == "--no-color") {
            cmd = cmd.color(ColorChoice::Never);
        }
        let mut matches = cmd.try_get_matches_from_mut(&args).map_err(|err| {
            if !err.use_stderr() || args.iter().any(|arg| arg == "--") {
                return err;
            }
            let last = args.iter_mut().rev().find(|arg| *arg != "--no-color");
            if let Some(word) = last.filter(|arg| *arg == "help") {
                *word = "--help".into();
                // A second parse may only display help, never run a command.
                if let Err(help) = cmd.try_get_matches_from_mut(args) {
                    if help.kind() == ErrorKind::DisplayHelp {
                        return help;
                    }
                }
            }
            err
        })?;
        Self::from_arg_matches_mut(&mut matches)
    }

    pub fn timeout(&self) -> Duration {
        // Reading a firmware bank on iRMC S4 can take over two seconds.
        let default = match self.command {
            Command::Fujitsu(FujitsuArgs::Bios { .. }) => 10_000,
            Command::Fujitsu(FujitsuArgs::Power { ref options, .. }) if options.irmc.is_some() => {
                10_000
            }
            _ => 2_000,
        };
        Duration::from_millis(self.conn.timeout_ms.unwrap_or(default))
    }
}

#[derive(Args)]
pub struct ConnOpts {
    /// Connect over IPMI LAN (optional :port).
    #[arg(
        short = 'H',
        long,
        global = true,
        value_name = "USER:PASS@HOST",
        help_heading = "IPMI connection"
    )]
    pub host: Option<String>,

    /// Local device (default /dev/ipmi0).
    #[arg(
        short,
        long,
        global = true,
        value_name = "PATH",
        help_heading = "IPMI connection"
    )]
    pub device: Option<String>,

    /// Timeout in ms (2000, or 10000 for Fujitsu BIOS and HTTPS).
    #[arg(long, global = true, value_name = "MS")]
    pub timeout_ms: Option<u64>,
}

impl ConnOpts {
    pub fn device_path(&self) -> &str {
        self.device.as_deref().unwrap_or("/dev/ipmi0")
    }

    /// Resolve the connection target from the provided options.
    pub fn target(&self) -> Result<Target, String> {
        match &self.host {
            None => Ok(Target::Device(self.device_path().to_owned())),
            Some(spec) => {
                let (creds, address) = spec.rsplit_once('@').ok_or_else(|| {
                    "invalid --host: expected `user:password@host[:port]`".to_string()
                })?;
                let (username, password) = creds.split_once(':').ok_or_else(|| {
                    "invalid --host: missing password (expected `user:password@host`)".to_string()
                })?;
                if address.is_empty() {
                    return Err("invalid --host: empty address".to_string());
                }
                if address.starts_with('[') && !address.contains(']') {
                    return Err("invalid --host: unclosed '[' in IPv6 address".to_string());
                }
                Ok(Target::Lan {
                    address: with_default_port(address),
                    username: username.to_string(),
                    password: password.to_string(),
                })
            }
        }
    }
}

/// The IPMI RMCP default UDP port.
const DEFAULT_RMCP_PORT: u16 = 623;

/// Append `:623` to an address that does not already carry a port.
///
/// Handles bare IPv4/hostnames (`10.0.0.5`), already-ported addresses
/// (`10.0.0.5:623`), and bracketed or bare IPv6 (`[::1]`, `[::1]:623`, `::1`).
fn with_default_port(address: &str) -> String {
    if address.starts_with('[') {
        // Bracketed IPv6: a port is present only if `]:` appears.
        if address.contains("]:") {
            address.to_string()
        } else {
            format!("{address}:{DEFAULT_RMCP_PORT}")
        }
    } else if address.matches(':').count() == 1 {
        // Exactly one colon => host:port already.
        address.to_string()
    } else if address.contains(':') {
        // Unbracketed IPv6 literal (`::1`, `2001:db8::1`).
        format!("[{address}]:{DEFAULT_RMCP_PORT}")
    } else {
        // Bare IPv4 or hostname.
        format!("{address}:{DEFAULT_RMCP_PORT}")
    }
}

#[derive(Subcommand)]
pub enum Command {
    /// Show a one-screen overview: identity, power state and capabilities.
    Status,

    /// Read and display sensor values (temperatures, fans, voltages, ...).
    Sensors(SensorsArgs),

    /// Check Dell PCIe cooling and optionally manage its third-party card response.
    Cooling(CoolingArgs),

    /// Inspect Dell iDRAC8 settings or manage local thermal and BIOS profiles.
    #[command(
        subcommand,
        defer = help::dell,
        after_help = "Examples       ipmicfg dell bios help\nBIOS settings  ipmicfg dell bios list"
    )]
    Dell(DellArgs),

    /// Inspect Fujitsu PRIMERGY hardware or manage iRMC power and BIOS profiles.
    #[command(
        subcommand,
        visible_alias = "irmc",
        after_help = "Examples       ipmicfg fujitsu bios help\nBIOS settings  ipmicfg fujitsu bios list"
    )]
    Fujitsu(FujitsuArgs),

    /// Inspect or clear the System Event Log (SEL).
    Sel(SelArgs),

    /// Show hardware inventory: BMC identity, FRU data and detected devices.
    #[command(alias = "fru")]
    Inventory(InventoryArgs),

    /// View or change the BMC LAN (network) configuration.
    Lan(LanArgs),

    /// Inspect or override the host boot device.
    Boot(BootArgs),

    /// List and administer BMC users.
    #[command(alias = "users")]
    User(UserArgs),

    /// Monitor power consumption and limits, or control chassis power.
    Power(PowerArgs),

    /// Blink the chassis identify (locate) LED.
    #[command(alias = "blink")]
    Identify(IdentifyArgs),

    /// Maintain the BMC itself: reset it or run its self test.
    #[command(alias = "mc")]
    Bmc(BmcArgs),

    /// Send an arbitrary IPMI request for protocol diagnostics.
    Raw(RawArgs),
}

impl Command {
    /// IPMI table G-1 and table 28-14. Only select a higher session level
    /// for standard commands with an explicit requirement. In particular,
    /// do not infer a privilege level for arbitrary raw or OEM requests.
    pub fn session_privilege(&self) -> PrivilegeLevel {
        use PrivilegeLevel::{Administrator, Operator, User};
        match self {
            Self::Lan(args) => match &args.action {
                Some(LanAction::Set(_)) => Administrator,
                _ => Operator,
            },
            Self::User(args) => match &args.action {
                UserAction::List { .. } => Operator,
                _ => Administrator,
            },
            Self::Boot(args) => match args.action {
                Some(BootAction::Set {
                    persistent: true, ..
                }) => Administrator,
                _ => Operator,
            },
            Self::Identify(_) => Operator,
            Self::Bmc(args) if matches!(args.action, BmcAction::Reset { .. }) => Administrator,
            Self::Sel(args)
                if matches!(
                    args.action,
                    Some(SelAction::Clear { .. } | SelAction::Delete { .. })
                ) =>
            {
                Operator
            }
            Self::Power(args)
                if matches!(
                    args.action,
                    Some(
                        PowerAction::On
                            | PowerAction::Off
                            | PowerAction::Cycle
                            | PowerAction::Reset
                            | PowerAction::Diag
                            | PowerAction::Soft
                    )
                ) =>
            {
                Operator
            }
            _ => User,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
pub enum BiosAction {
    /// List profile choices and documented BIOS controls offline.
    List,
}

#[derive(Subcommand)]
pub enum FujitsuArgs {
    /// Show power readings or manage the iRMC power mode.
    #[command(help_template = help::GUIDE, after_help = help::FUJITSU_POWER)]
    Power {
        #[command(flatten)]
        options: FujitsuProfileOptions,
        /// Set the iRMC power mode.
        #[arg(
            long,
            group = "change",
            value_enum,
            value_name = "MODE",
            ignore_case = true,
            requires = "profile_source"
        )]
        profile: Option<IrmcPowerProfile>,
    },
    /// Temperatures, fan speeds and fan power.
    #[command(help_template = help::GUIDE, after_help = help::FUJITSU_THERMAL)]
    Thermal {
        /// Include the thresholds reported by the controller.
        #[arg(long)]
        thresholds: bool,
    },
    /// Show firmware, read BIOS settings or stage changes through iRMC.
    #[command(help_template = help::GUIDE, after_help = help::FUJITSU_BIOS)]
    Bios {
        #[arg(value_enum, value_name = "list", conflicts_with_all = [
            "sockets", "profile", "configure_policy", "from", "irmc", "user",
            "password_stdin", "ca_cert", "dry_run", "yes", "get", "set"
        ])]
        action: Option<BiosAction>,
        /// Inspect one setting or all observed values. A profile source selects stored values.
        #[arg(long, value_name = "NAME", value_parser = |s: &str| bios::FUJITSU.query(s),
            conflicts_with_all = ["profile", "set", "configure_policy", "dry_run", "yes"])]
        get: Option<bios::Query>,
        /// Stage one documented setting from a fresh eLCM snapshot.
        #[arg(long, value_name = "NAME=VALUE", value_parser = |s: &str| bios::FUJITSU.edit(s),
            group = "change", requires = "profile_source", conflicts_with = "configure_policy")]
        set: Option<bios::Edit>,
        /// CPU sockets to read over IPMI (1 to 8).
        #[arg(long, value_name = "N", default_value_t = 2, conflicts_with = "profile_source", value_parser = clap::value_parser!(u8).range(1..=8))]
        sockets: u8,
        #[command(flatten)]
        options: FujitsuProfileOptions,
        /// Stage a BIOS energy profile.
        #[arg(
            long,
            group = "change",
            value_enum,
            value_name = "MODE",
            ignore_case = true,
            requires = "profile_source"
        )]
        profile: Option<IrmcBiosProfile>,
        /// Set Power Technology to Custom and enable the OS energy override.
        #[arg(long, requires = "profile")]
        configure_policy: bool,
    },
}

#[derive(Args)]
pub struct FujitsuProfileOptions {
    /// Read eLCM JSON or, for power, IPMIVIEW.SCD. Use - for stdin.
    #[arg(
        long,
        group = "profile_source",
        value_name = "FILE",
        conflicts_with = "yes"
    )]
    pub from: Option<PathBuf>,
    /// Use the iRMC HTTPS profile store instead of IPMI. Prompts for the password.
    #[arg(
        long,
        group = "profile_source",
        value_name = "HOST[:PORT]",
        requires = "user"
    )]
    pub irmc: Option<String>,
    /// iRMC HTTPS account name.
    #[arg(long, requires = "irmc", value_name = "NAME")]
    pub user: Option<String>,
    /// Read one password line from standard input instead of prompting.
    #[arg(long, requires = "irmc")]
    pub password_stdin: bool,
    /// Trust this PEM CA certificate for the HTTPS connection.
    #[arg(long, requires = "irmc", value_name = "FILE")]
    pub ca_cert: Option<PathBuf>,
    /// Preview the exact change without submitting a job.
    #[arg(long, requires = "change", conflicts_with = "yes")]
    pub dry_run: bool,
    /// Skip confirmation for this profile change.
    #[arg(long, requires = "change")]
    pub yes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum IrmcPowerProfile {
    #[value(alias = "best-performance", alias = "BestPerformance")]
    Performance,
    #[value(alias = "MinimumPower")]
    MinimumPower,
    Automatic,
    #[value(alias = "LowNoise")]
    LowNoise,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum IrmcBiosProfile {
    #[value(alias = "OptimizedPerformance")]
    Performance,
    #[value(alias = "BalancedPerformance")]
    BalancedPerformance,
    #[value(alias = "BalancedEnergy")]
    BalancedEnergy,
    #[value(alias = "EnergyEfficient")]
    EnergyEfficient,
}

#[derive(Subcommand)]
pub enum DellArgs {
    /// Show fan settings and manage the local iDRAC8 thermal profile.
    #[command(
        aliases = ["System.ThermalSettings", "system.thermalsettings"],
        help_template = help::GUIDE,
        after_help = help::DELL_THERMAL
    )]
    Thermal {
        /// Set the thermal profile.
        #[arg(
            long,
            group = "change",
            value_enum,
            value_name = "MODE",
            ignore_case = true,
            conflicts_with = "from"
        )]
        profile: Option<ThermalProfile>,
        #[command(flatten)]
        options: ProfileOptions,
    },
    /// Show power use, limits, PSU redundancy and hot spare.
    #[command(
        aliases = ["System.Power", "system.power"],
        help_template = help::GUIDE,
        after_help = help::DELL_POWER
    )]
    Power(DellInput),
    /// Inspect or stage Dell BIOS profiles and individual settings.
    #[command(
        aliases = ["BIOS.SysProfileSettings", "bios.sysprofilesettings"],
        help_template = help::GUIDE,
        after_help = help::DELL_BIOS
    )]
    Bios {
        #[arg(value_enum, value_name = "list", conflicts_with_all = [
            "from", "profile", "queue", "dry_run", "yes", "get", "set"
        ])]
        action: Option<BiosAction>,
        /// Inspect one BIOS setting or all recognized fields.
        #[arg(long, value_name = "NAME", value_parser = |s: &str| bios::DELL.query(s),
            conflicts_with_all = ["profile", "set", "queue", "dry_run", "yes"])]
        get: Option<bios::Query>,
        /// Stage one documented setting. Use --dry-run for a preview.
        #[arg(long, value_name = "NAME=VALUE", value_parser = |s: &str| bios::DELL.edit(s),
            group = "change")]
        set: Option<bios::Edit>,
        /// Stage a system profile.
        #[arg(
            long,
            group = "change",
            value_enum,
            value_name = "MODE",
            ignore_case = true,
            conflicts_with = "from"
        )]
        profile: Option<BiosProfile>,
        /// Queue ALL pending BIOS settings for the next manual reboot.
        #[arg(long, requires = "change")]
        queue: bool,
        #[command(flatten)]
        options: ProfileOptions,
    },
}

#[derive(Args)]
pub struct DellInput {
    /// Read saved RACADM get output instead of contacting the BMC (use - for stdin).
    #[arg(long, value_name = "FILE")]
    pub from: Option<PathBuf>,
}

#[derive(Args)]
pub struct ProfileOptions {
    #[command(flatten)]
    pub input: DellInput,
    /// Show the planned change without writing or scheduling anything.
    #[arg(long, requires = "change", conflicts_with = "yes")]
    pub dry_run: bool,
    /// Skip confirmation for this profile change.
    #[arg(long, requires = "change")]
    pub yes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ThermalProfile {
    Default,
    #[value(alias = "maximum-performance")]
    Performance,
    #[value(alias = "min-power")]
    MinimumPower,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BiosProfile {
    /// Maximum performance (PerfOptimized).
    #[value(alias = "PerfOptimized")]
    Performance,
    /// Performance per watt, controlled by Dell (PerfPerWattOptimizedDapc).
    #[value(alias = "PerfPerWattOptimizedDapc")]
    Dapc,
    /// Performance per watt, controlled by the OS (PerfPerWattOptimizedOs).
    #[value(alias = "PerfPerWattOptimizedOs")]
    Os,
    /// Dense configuration, where supported (DenseCfgOptimized).
    #[value(alias = "DenseCfgOptimized")]
    Dense,
    /// Custom profile, without changing individual options here.
    Custom,
}

#[derive(Args)]
pub struct RawArgs {
    /// Network function, in decimal or hexadecimal (for example `0x2e`).
    #[arg(value_parser = parse_netfn, value_name = "NETFN")]
    pub netfn: u8,

    /// Command, in decimal or hexadecimal (for example `0xf5`).
    #[arg(value_parser = parse_byte, value_name = "COMMAND")]
    pub command: u8,

    /// Request data bytes, in decimal or hexadecimal.
    #[arg(value_parser = parse_byte, value_name = "DATA")]
    pub data: Vec<u8>,

    /// Send without the raw-command confirmation prompt.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Args)]
pub struct InventoryArgs {
    /// Read only this logical FRU device ID (0–254).
    #[arg(long, value_name = "ID", value_parser = clap::value_parser!(u8).range(0..=254))]
    pub fru_id: Option<u8>,

    /// Export the selected FRU's raw image to this file (requires --fru-id).
    #[arg(long, value_name = "PATH", requires = "fru_id")]
    pub raw: Option<PathBuf>,
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct CoolingArgs {
    #[command(subcommand)]
    pub action: Option<CoolingAction>,

    /// Read this controller's "racadm lclog view -b PCI" output (use - for stdin).
    #[arg(long, value_name = "FILE", conflicts_with = "racadm")]
    pub lclog: Option<PathBuf>,

    /// Also query the local Lifecycle Log using this trusted RACADM executable.
    #[arg(long, value_name = "ABSOLUTE_PATH", conflicts_with = "host")]
    pub racadm: Option<PathBuf>,

    /// Also read temperature and fan sensors (slower).
    #[arg(long)]
    pub sensors: bool,
}

#[derive(Subcommand)]
pub enum CoolingAction {
    /// Get or change extra cooling for all third-party cards in this PowerEdge 13G chassis.
    PcieResponse {
        #[arg(value_enum, default_value = "status")]
        mode: PcieMode,

        /// Show the planned change without sending a write.
        #[arg(long, conflicts_with = "yes")]
        dry_run: bool,

        /// Skip the confirmation prompt for an explicit change.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum PcieMode {
    Status,
    /// Restore Dell's extra airflow response.
    Enable,
    /// Remove extra airflow. Verify every PCIe card's cooling requirements first.
    Disable,
}

#[derive(Args, Default)]
pub struct SensorsArgs {
    /// Only show sensors whose type name contains this string (e.g. "Temp", "Fan").
    #[arg(short, long, value_name = "TYPE")]
    pub r#type: Vec<String>,

    /// Only show sensors whose name contains this string.
    #[arg(short, long, value_name = "PATTERN")]
    pub name: Vec<String>,

    /// Only show sensors with this health state.
    #[arg(long, value_enum, value_name = "STATE")]
    pub state: Vec<SensorState>,

    /// Also list discrete (non-analog) sensors.
    #[arg(long)]
    pub all: bool,

    /// Display configured threshold values for analog sensors.
    #[arg(long)]
    pub thresholds: bool,

    /// Refresh readings every N seconds until interrupted.
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    pub watch: Option<u64>,

    /// Show individual sensor read errors.
    #[arg(short, long)]
    pub verbose: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SensorState {
    Ok,
    Warn,
    Critical,
    Unknown,
}

#[derive(Args, Default)]
pub struct SelArgs {
    #[command(subcommand)]
    pub action: Option<SelAction>,

    /// Show every OEM record as a raw hex dump instead of reassembling
    /// multi-part OEM text messages into a single row.
    #[arg(long)]
    pub raw: bool,

    /// Do not ask supported BMCs for vendor-supplied OEM event text.
    #[arg(long)]
    pub no_oem_decode: bool,

    /// Only show entries at or after this RFC 3339 or Unix timestamp.
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,

    /// Only show entries at or before this RFC 3339 or Unix timestamp.
    #[arg(long, value_name = "TIME")]
    pub until: Option<String>,

    /// Only show entries whose sensor name/type contains this string.
    #[arg(long, value_name = "PATTERN")]
    pub sensor: Option<String>,

    /// Only show entries with the inferred severity.
    #[arg(long, value_enum, value_name = "SEVERITY")]
    pub severity: Option<SelSeverity>,

    /// Show at most the newest N matching entries.
    #[arg(long, value_name = "N", value_parser = parse_positive_usize)]
    pub limit: Option<usize>,

    /// Keep polling and print newly added matching entries.
    #[arg(long)]
    pub follow: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SelSeverity {
    Normal,
    Warning,
    Critical,
    Unknown,
}

#[derive(Subcommand)]
pub enum SelAction {
    /// List SEL entries (default).
    List,
    /// Show SEL summary information.
    Info,
    /// Erase all SEL entries.
    Clear {
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Delete one SEL entry (when supported by the BMC).
    Delete {
        /// Record ID, in decimal or hexadecimal (for example `0x003A`).
        #[arg(value_parser = parse_u16)]
        record_id: u16,

        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Ask a Fujitsu iRMC to translate SEL records using OEM command F5 43.
    Decode {
        /// One or more record IDs, in decimal or hexadecimal.
        #[arg(required = true, value_parser = parse_u16, value_name = "RECORD_ID")]
        record_ids: Vec<u16>,

        /// Print each OEM request and response frame.
        #[arg(long)]
        debug: bool,
    },
}

fn parse_u16(value: &str) -> Result<u16, String> {
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid record ID '{value}'"))
    } else {
        value
            .parse::<u16>()
            .map_err(|_| format!("invalid record ID '{value}'"))
    }
}

fn parse_byte(value: &str) -> Result<u8, String> {
    let parsed = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u8::from_str_radix(hex, 16)
    } else {
        value.parse::<u8>()
    };
    parsed.map_err(|_| format!("invalid byte '{value}' (expected 0..255)"))
}

fn parse_netfn(value: &str) -> Result<u8, String> {
    let netfn = parse_byte(value)?;
    if netfn <= 0x3F && netfn % 2 == 0 {
        Ok(netfn)
    } else {
        Err(format!(
            "invalid request network function '{value}' (expected an even value from 0..0x3e)"
        ))
    }
}

fn parse_positive_usize(value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("invalid positive integer '{value}'"))?;
    if parsed == 0 {
        Err("value must be greater than zero".to_string())
    } else {
        Ok(parsed)
    }
}

#[derive(Args)]
pub struct LanArgs {
    #[command(subcommand)]
    pub action: Option<LanAction>,
}

#[derive(Subcommand)]
pub enum LanAction {
    /// Show current LAN configuration for all LAN channels (default).
    Show(LanShowArgs),
    /// Set LAN parameters on a channel.
    Set(LanSetArgs),
}

#[derive(Args, Default)]
pub struct LanShowArgs {
    /// Show only this LAN channel.
    #[arg(short, long)]
    pub channel: Option<u8>,
}

#[derive(Args)]
pub struct LanSetArgs {
    /// LAN channel number to configure.
    #[arg(short, long, default_value_t = 1)]
    pub channel: u8,

    /// Address source: `static` or `dhcp`.
    #[arg(long, value_name = "SOURCE")]
    pub source: Option<String>,

    /// Static IPv4 address.
    #[arg(long, value_name = "A.B.C.D")]
    pub ip: Option<String>,

    /// Subnet mask.
    #[arg(long, value_name = "A.B.C.D")]
    pub netmask: Option<String>,

    /// Default gateway address.
    #[arg(long, value_name = "A.B.C.D")]
    pub gateway: Option<String>,

    /// Default gateway MAC address.
    #[arg(long, value_name = "XX:XX:XX:XX:XX:XX")]
    pub gateway_mac: Option<String>,

    /// 802.1Q VLAN ID (1-4094); 0 disables VLAN tagging.
    #[arg(long, value_name = "ID", value_parser = clap::value_parser!(u16).range(..=4094))]
    pub vlan_id: Option<u16>,

    /// 802.1Q VLAN priority (0-7).
    #[arg(long, value_name = "PRIORITY", value_parser = clap::value_parser!(u8).range(..=7))]
    pub vlan_priority: Option<u8>,

    /// Apply changes without the confirmation prompt.
    #[arg(long)]
    pub yes: bool,
}

#[derive(Args)]
pub struct BootArgs {
    #[command(subcommand)]
    pub action: Option<BootAction>,
}

#[derive(Subcommand, Clone, Copy)]
pub enum BootAction {
    /// Show the current boot override flags (default).
    Show,
    /// Set a boot-device override.
    Set {
        /// Device to select for the next boot.
        #[arg(value_enum)]
        boot_device: BootDevice,

        /// Request that BIOS retain this selection for future boots.
        #[arg(long)]
        persistent: bool,

        /// Request an EFI/UEFI boot rather than legacy BIOS boot.
        #[arg(long)]
        uefi: bool,

        /// Skip the confirmation prompt for a persistent override.
        #[arg(long)]
        yes: bool,
    },
    /// Clear the active boot override.
    Clear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum BootDevice {
    Pxe,
    Disk,
    Optical,
    Bios,
}

#[derive(Args)]
pub struct UserArgs {
    #[command(subcommand)]
    pub action: UserAction,
}

#[derive(Subcommand)]
pub enum UserAction {
    /// List users and their access on a channel.
    List {
        #[arg(short, long, default_value_t = 1)]
        channel: u8,
    },
    /// Enable a user ID.
    Enable {
        /// User ID (1-63).
        #[arg(value_parser = parse_user_id)]
        user_id: u8,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Disable a user ID.
    Disable {
        /// User ID (1-63).
        #[arg(value_parser = parse_user_id)]
        user_id: u8,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Set a user's maximum privilege on a channel.
    Privilege {
        /// User ID (1-63).
        #[arg(value_parser = parse_user_id)]
        user_id: u8,
        #[arg(value_enum)]
        level: UserPrivilege,
        #[arg(short, long, default_value_t = 1)]
        channel: u8,
        /// Allow the user to open IPMI messaging sessions on this channel.
        /// Required for IPMI-over-LAN; left unchanged when not given.
        #[arg(long, value_name = "ON|OFF")]
        ipmi_messaging: Option<Toggle>,
        /// Require link authentication for the user on this channel.
        /// Left unchanged when not given.
        #[arg(long, value_name = "ON|OFF")]
        link_auth: Option<Toggle>,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Set a user's login name.
    Name {
        /// User ID (1-63).
        #[arg(value_parser = parse_user_id)]
        user_id: u8,
        #[arg(value_name = "NAME")]
        name: String,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Rotate a user's password without placing it on the command line.
    Password {
        /// User ID (1-63).
        #[arg(value_parser = parse_user_id)]
        user_id: u8,
        /// Read the password from a file instead of prompting.
        #[arg(long, value_name = "PATH")]
        password_file: Option<PathBuf>,
        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
}

/// An optional on/off switch for a user-access bit that is otherwise preserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Toggle {
    On,
    Off,
}

impl Toggle {
    pub fn is_on(self) -> bool {
        matches!(self, Toggle::On)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum UserPrivilege {
    Callback,
    User,
    Operator,
    Administrator,
    Oem,
    NoAccess,
}

fn parse_user_id(value: &str) -> Result<u8, String> {
    let id = value
        .parse::<u8>()
        .map_err(|_| format!("invalid user ID '{value}'"))?;
    if (1..=63).contains(&id) {
        Ok(id)
    } else {
        Err("user ID must be between 1 and 63".to_string())
    }
}

#[derive(Args)]
pub struct BmcArgs {
    #[command(subcommand)]
    pub action: BmcAction,
}

#[derive(Subcommand, Clone, Copy)]
pub enum BmcAction {
    /// Restart the BMC. The host keeps running, but the BMC (and this
    /// connection) goes offline for a minute or two.
    Reset {
        /// Warm reset: restart firmware without fully reinitializing
        /// interfaces (cold is the default and works on more BMCs).
        #[arg(long)]
        warm: bool,

        /// Skip the confirmation prompt.
        #[arg(long)]
        yes: bool,
    },
    /// Report the BMC self test result.
    Selftest,
}

#[derive(Args)]
pub struct PowerArgs {
    #[command(subcommand)]
    pub action: Option<PowerAction>,
}

#[derive(Args)]
pub struct IdentifyArgs {
    #[command(subcommand)]
    pub action: Option<IdentifyAction>,
}

#[derive(Subcommand, Clone, Copy)]
pub enum IdentifyAction {
    /// Blink the LED for a number of seconds (default).
    On {
        /// Duration in seconds (0 turns the LED off).
        #[arg(default_value_t = 15, value_name = "SECONDS")]
        seconds: u8,
    },
    /// Keep the LED on until explicitly turned off.
    Force,
    /// Turn the LED off.
    Off,
}

#[derive(Args, Clone, Copy)]
pub struct PowerSource {
    /// Use only standard DCMI commands, skipping Dell extensions.
    #[arg(long)]
    pub dcmi: bool,
}

#[derive(Subcommand, Clone, Copy)]
pub enum PowerAction {
    /// Show current power state (default).
    Status,
    /// Show consumption, energy counters, history and power limits where supported.
    Monitor(PowerSource),
    /// Read current system power and available sampling statistics.
    #[command(visible_alias = "reading")]
    Consumption {
        #[command(flatten)]
        source: PowerSource,
        /// Refresh every N seconds until interrupted.
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
        watch: Option<u64>,
    },
    /// Read the controller's power history over supported time windows.
    History(PowerSource),
    /// Inspect the power cap and whether it is active.
    Budget(PowerSource),
    /// Power on.
    On,
    /// Hard power off.
    Off,
    /// Power cycle (off, then on).
    Cycle,
    /// Hard reset.
    Reset,
    /// Graceful (ACPI) shutdown request.
    Soft,
    /// Pulse a diagnostic interrupt (NMI).
    Diag,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_commands_select_only_the_required_session_level() {
        use PrivilegeLevel::{Administrator, Operator, User};
        for (level, commands) in [
            (
                User,
                &[
                    "status",
                    "power status",
                    "power budget",
                    "bmc selftest",
                    "sel",
                    "sensors",
                    "raw 6 1",
                ][..],
            ),
            (
                Operator,
                &[
                    "lan",
                    "boot show",
                    "boot set pxe",
                    "boot clear",
                    "user list",
                    "identify",
                    "power cycle",
                    "sel delete 5",
                    "sel clear",
                ],
            ),
            (
                Administrator,
                &[
                    "bmc reset",
                    "boot set pxe --persistent",
                    "lan set --vlan-id 5",
                    "user enable 3",
                ],
            ),
        ] {
            for line in commands {
                let cli =
                    Cli::try_parse_from(std::iter::once("ipmicfg").chain(line.split_whitespace()))
                        .unwrap();
                assert_eq!(cli.command.session_privilege(), level, "{line}");
            }
        }
    }

    #[test]
    fn help_preserves_literal_arguments_and_errors() {
        let parse =
            |args: &str| Cli::parse_with_help(args.split_whitespace().map(Into::into).collect());
        for line in [
            "ipmicfg fujitsu bios --from help",
            "ipmicfg dell bios --from help",
            "ipmicfg sensors --name help",
            "ipmicfg user name 3 help",
            "ipmicfg user name 3 -- help",
        ] {
            assert!(parse(line).is_ok(), "{line}");
        }
        for line in [
            "ipmicfg fujitsu bios --sockets help",
            "ipmicfg dell bios --profile help",
            "ipmicfg fujitsu bios -- help",
            "ipmicfg raw 0xff help",
            "ipmicfg status --typo help",
        ] {
            assert!(parse(line).is_err_and(|e| e.use_stderr()), "{line}");
        }
    }

    #[test]
    fn bios_list_rejects_profile_sources_and_changes_in_either_order() {
        for (vendor, extra) in
            [
                ("dell", "--queue"),
                ("dell", "--profile performance --dry-run"),
                ("fujitsu", "--sockets 2"),
                ("fujitsu", "--configure-policy"),
                ("fujitsu", "--irmc example.invalid --user operator"),
                ("fujitsu", "--from - --profile performance --dry-run"),
            ]
            .into_iter()
            .chain(["dell", "fujitsu"].into_iter().flat_map(|vendor| {
                ["--from -", "--yes", "--dry-run"].map(|option| (vendor, option))
            }))
        {
            for args in [format!("list {extra}"), format!("{extra} list")] {
                let line = format!("ipmicfg {vendor} bios {args}");
                assert!(
                    Cli::try_parse_from(line.split_whitespace())
                        .is_err_and(|e| e.kind() == ErrorKind::ArgumentConflict),
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn fujitsu_hardware_queries_use_bounded_sockets_and_allow_timeout_overrides() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["ipmicfg", "irmc"].into_iter().chain(args.iter().copied()))
        };
        assert_eq!(parse(&["bios"]).unwrap().timeout(), Duration::from_secs(10));
        assert_eq!(
            parse(&["thermal", "--thresholds"]).unwrap().timeout(),
            Duration::from_secs(2)
        );
        assert_eq!(parse(&["power"]).unwrap().timeout(), Duration::from_secs(2));
        assert_eq!(
            parse(&["power", "--irmc", "fixture.invalid", "--user", "tester"])
                .unwrap()
                .timeout(),
            Duration::from_secs(10)
        );
        for args in [
            &["--timeout-ms", "752", "bios"][..],
            &["bios", "--timeout-ms", "752"],
        ] {
            assert_eq!(parse(args).unwrap().timeout(), Duration::from_millis(752));
        }
        for count in ["0", "9", "256"] {
            assert!(parse(&["bios", "--sockets", count]).is_err());
        }
        for count in ["1", "2", "8"] {
            assert!(parse(&["bios", "--sockets", count]).is_ok());
        }
    }

    #[test]
    fn fujitsu_rejects_ambiguous_or_unsupported_profile_arguments() {
        for args in [
            &["thermal", "--profile", "performance"][..],
            &["bios", "--profile", "performance"],
            &["bios", "--irmc", "test"],
            &["bios", "--password-stdin"],
            &["bios", "--sockets", "2", "--from", "-"],
            &["bios", "--configure-policy"],
            &["bios", "--from", "-", "--yes", "--profile", "performance"],
            &["bios", "--from", "-", "--irmc", "test", "--user", "user"],
            &["bios", "--from", "-", "--profile", "automatic", "--dry-run"],
            &[
                "power",
                "--irmc",
                "test",
                "--user",
                "user",
                "--dry-run",
                "--profile",
                "performance",
                "--yes",
            ],
            &[
                "power",
                "--from",
                "-",
                "--profile",
                "balanced-energy",
                "--dry-run",
            ],
            &["power", "--yes"],
            &["power", "--dry-run"],
            &["power", "--ca-cert", "file"],
        ] {
            assert!(
                Cli::try_parse_from(
                    ["ipmicfg", "fujitsu"]
                        .into_iter()
                        .chain(args.iter().copied())
                )
                .is_err(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn power_monitoring_is_separate_from_chassis_controls() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["ipmicfg", "power"].into_iter().chain(args.iter().copied()))
        };
        assert!(matches!(
            parse(&[]).unwrap().command,
            Command::Power(PowerArgs { action: None })
        ));
        for action in ["monitor", "consumption", "history", "budget"] {
            assert!(parse(&[action, "--dcmi"]).is_ok());
            assert!(parse(&[action, "--yes"]).is_err());
        }
        let cli = parse(&["reading", "--watch", "5", "--dcmi"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Power(PowerArgs {
                action: Some(PowerAction::Consumption {
                    watch: Some(5),
                    source: PowerSource { dcmi: true }
                })
            })
        ));
        assert!(parse(&["consumption", "--watch", "0"]).is_err());
        assert!(parse(&["off", "--dcmi"]).is_err());
        assert!(parse(&["history", "--watch", "1"]).is_err());
    }

    #[test]
    fn dell_profile_options_require_an_explicit_compatible_profile() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["ipmicfg", "dell"].into_iter().chain(args.iter().copied()))
        };
        for invalid in [
            &["bios", "--queue"][..],
            &["bios", "--yes"],
            &["thermal", "--dry-run"],
            &["thermal", "--profile", "performance", "--queue"],
            &["thermal", "--profile", "dapc"],
            &["bios", "--profile", "minimum-power"],
            &["bios", "--profile", "custom", "--dry-run", "--yes"],
            &["bios", "--profile", "os", "--from", "-"],
            &["thermal", "--from", "-", "--profile", "default"],
            &["power", "--profile", "performance"],
            &["bios", "--profile", "Custom extra"],
        ] {
            assert!(parse(invalid).is_err(), "{invalid:?}");
        }
        let cli = parse(&[
            "BIOS.SysProfileSettings",
            "--profile",
            "PerfOptimized",
            "--queue",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Dell(DellArgs::Bios {
                action: None,
                get: None,
                set: None,
                profile: Some(BiosProfile::Performance),
                queue: true,
                options: ProfileOptions {
                    dry_run: true,
                    yes: false,
                    ..
                }
            })
        ));
    }

    #[test]
    fn parses_sensor_monitoring_options() {
        let cli = Cli::try_parse_from([
            "ipmicfg",
            "sensors",
            "--name",
            "CPU",
            "--state",
            "critical",
            "--thresholds",
            "--watch",
            "5",
        ])
        .expect("valid sensor arguments");
        let Command::Sensors(args) = cli.command else {
            panic!("expected sensors command");
        };
        assert_eq!(args.name, ["CPU"]);
        assert_eq!(args.state, [SensorState::Critical]);
        assert!(args.thresholds);
        assert_eq!(args.watch, Some(5));
    }

    #[test]
    fn parses_hex_sel_record_id() {
        let cli = Cli::try_parse_from(["ipmicfg", "sel", "delete", "0x003A", "--yes"])
            .expect("valid SEL delete arguments");
        let Command::Sel(args) = cli.command else {
            panic!("expected sel command");
        };
        assert!(matches!(
            args.action,
            Some(SelAction::Delete {
                record_id: 0x003A,
                yes: true
            })
        ));
    }

    #[test]
    fn parses_fujitsu_sel_decode_and_raw_diagnostics() {
        let decode =
            Cli::try_parse_from(["ipmicfg", "sel", "decode", "0x009E", "0x00A6", "--debug"])
                .expect("valid Fujitsu SEL decode arguments");
        assert!(matches!(
            decode.command,
            Command::Sel(SelArgs {
                action: Some(SelAction::Decode {
                    ref record_ids,
                    debug: true,
                }),
                ..
            }) if record_ids == &[0x009E, 0x00A6]
        ));

        let list = Cli::try_parse_from(["ipmicfg", "sel", "--no-oem-decode"])
            .expect("valid OEM decode opt-out");
        assert!(matches!(
            list.command,
            Command::Sel(SelArgs {
                no_oem_decode: true,
                ..
            })
        ));

        let raw =
            Cli::try_parse_from(["ipmicfg", "raw", "0x2e", "0xf5", "0x80", "40", "0", "--yes"])
                .expect("valid raw diagnostic arguments");
        assert!(matches!(
            raw.command,
            Command::Raw(RawArgs {
                netfn: 0x2E,
                command: 0xF5,
                ref data,
                yes: true,
            }) if data == &[0x80, 40, 0]
        ));
    }

    #[test]
    fn rejects_out_of_range_raw_values() {
        assert!(Cli::try_parse_from(["ipmicfg", "raw", "0x40", "0", "--yes"]).is_err());
        assert!(Cli::try_parse_from(["ipmicfg", "raw", "0x2f", "0", "--yes"]).is_err());
        assert!(Cli::try_parse_from(["ipmicfg", "raw", "0", "256", "--yes"]).is_err());
    }

    #[test]
    fn parses_inventory_boot_lan_and_user_options() {
        let inventory =
            Cli::try_parse_from(["ipmicfg", "inventory", "--fru-id", "2", "--raw", "fru.bin"])
                .expect("valid inventory arguments");
        assert!(matches!(
            inventory.command,
            Command::Inventory(InventoryArgs {
                fru_id: Some(2),
                ..
            })
        ));

        let boot = Cli::try_parse_from(["ipmicfg", "boot", "set", "pxe", "--persistent", "--yes"])
            .expect("valid boot arguments");
        assert!(matches!(
            boot.command,
            Command::Boot(BootArgs {
                action: Some(BootAction::Set {
                    boot_device: BootDevice::Pxe,
                    persistent: true,
                    yes: true,
                    ..
                })
            })
        ));

        let lan = Cli::try_parse_from([
            "ipmicfg",
            "lan",
            "set",
            "--vlan-id",
            "100",
            "--gateway-mac",
            "00:11:22:33:44:55",
        ])
        .expect("valid LAN arguments");
        assert!(matches!(lan.command, Command::Lan(_)));

        let user = Cli::try_parse_from([
            "ipmicfg",
            "user",
            "privilege",
            "3",
            "administrator",
            "--yes",
        ])
        .expect("valid user arguments");
        assert!(matches!(user.command, Command::User(_)));
    }

    #[test]
    fn parses_host_targets_with_at_in_password_and_ipv6_literals() {
        let parse_host = |spec: &str| {
            ConnOpts {
                host: Some(spec.to_string()),
                device: None,
                timeout_ms: None,
            }
            .target()
        };

        assert!(matches!(
            parse_host("admin:p@ss@word:1@10.0.0.5").expect("valid host with @ in password"),
            Target::Lan {
                ref address,
                ref username,
                ref password,
            } if address == "10.0.0.5:623" && username == "admin" && password == "p@ss@word:1"
        ));

        assert!(matches!(
            parse_host("admin:secret@::1").expect("valid bare IPv6 host"),
            Target::Lan { ref address, .. } if address == "[::1]:623"
        ));

        assert!(matches!(
            parse_host("admin:secret@[2001:db8::1]").expect("valid bracketed IPv6 host"),
            Target::Lan { ref address, .. } if address == "[2001:db8::1]:623"
        ));

        assert!(matches!(
            parse_host("admin:secret@[2001:db8::1]:6230").expect("valid bracketed IPv6 host with port"),
            Target::Lan { ref address, .. } if address == "[2001:db8::1]:6230"
        ));

        assert!(parse_host("admin:secret@[2001:db8::1").is_err());
    }
}
