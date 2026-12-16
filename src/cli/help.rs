//! Task-oriented help and offline BIOS references. Examples never submit changes.
use super::{BiosAction, Command, DellArgs, FujitsuArgs};

// Keep the common invocation, profile choices and activation rules together
// on a short terminal. Tests check the guides against clap's actual arguments.
pub(super) const GUIDE: &str =
    "{about}\n{usage-heading} {usage}{after-help}\nGeneral    --timeout-ms MS    --no-color    -h, --help";

macro_rules! fujitsu_guide {
    ($examples:literal) => {
        concat!(
            $examples,
            "

Profile source (choose one)
  --from FILE                     Offline export (- for stdin). Preview only.
  --irmc HOST[:PORT] --user NAME  Read the stored eLCM snapshot over HTTPS.
  Use the password prompt or --password-stdin. Add a CA with --ca-cert FILE.

IPMI only  -d, --device PATH (default /dev/ipmi0) or -H, --host USER:PASS@HOST"
        )
    };
}

pub(super) const FUJITSU_BIOS: &str = fujitsu_guide!(
    r"Examples
  ipmicfg fujitsu bios         # IPMI, --sockets N (1-8, default 2)
  ipmicfg fujitsu bios list    # offline BIOS reference
  ipmicfg fujitsu bios --from SystemConfig.json
  ipmicfg fujitsu bios --irmc bmc.example.org --user ops \
      --profile performance --dry-run

BIOS energy profile
  --profile MODE      performance, balanced-performance,
                      balanced-energy, energy-efficient
  --configure-policy  Set Power Technology to Custom and enable OS override.
  --dry-run           Preview only. Omit to stage via iRMC for a manual reboot.
  --yes               Skip confirmation."
);

pub(super) const FUJITSU_POWER: &str = fujitsu_guide!(
    r"Examples
  ipmicfg fujitsu power                        # IPMI power and PSU readings
  ipmicfg fujitsu power --from IPMIVIEW.SCD    # inspect power mode
  ipmicfg fujitsu power --from SystemConfig.json
  ipmicfg fujitsu power --irmc bmc.example.org --user ops
  ipmicfg fujitsu power --irmc bmc.example.org --user ops \
      --profile minimum-power --dry-run

iRMC power mode
  --profile MODE    performance, minimum-power, automatic, low-noise, disabled
  --dry-run         Preview only. Omit to apply via iRMC after confirmation.
  --yes             Skip confirmation. Power use can change immediately."
);

pub(super) const FUJITSU_THERMAL: &str = "Examples
  ipmicfg fujitsu thermal                # temperatures, fans and fan power
  ipmicfg fujitsu thermal --thresholds   # include sensor limits

This report is read-only. For low-noise mode, see ipmicfg fujitsu power help.

IPMI       -d, --device PATH (default /dev/ipmi0) or -H, --host USER:PASS@HOST";

// Dell requires the primary local device. Keep --host parseable so a
// conflicting target still gets the usual error before any connection.
pub(super) fn dell(cmd: clap::Command) -> clap::Command {
    cmd.mut_arg("host", |a| a.hide(true))
        .mut_arg("timeout_ms", |a| a.help("Timeout in ms (default 2000)"))
        .mut_arg("device", |a| {
            a.help("Primary local device (/dev/ipmi0 or /dev/ipmi/0)")
        })
}

macro_rules! dell_guide {
    ($examples:literal) => {
        concat!(
            $examples,
            "

Input
  -d, --device PATH   Primary local device (/dev/ipmi0 or /dev/ipmi/0).
      --from FILE     Read a saved RACADM report only. Use - for stdin."
        )
    };
}

pub(super) const DELL_BIOS: &str = dell_guide!(
    "Examples
  ipmicfg dell bios                             # local iDRAC8 settings
  ipmicfg dell bios list                        # offline BIOS reference
  ipmicfg dell bios --from bios.txt
  ipmicfg dell bios --profile performance --dry-run
  ipmicfg dell bios --profile performance --queue --dry-run

BIOS system profile
  --profile MODE      performance, dapc, os, dense, custom
  --dry-run           Preview the change without staging it.
  --queue             Queue ALL pending BIOS changes for the next reboot.
  --yes               Skip confirmation.
  Omit --dry-run to stage. Activation needs a BIOS job and a manual reboot."
);

pub(super) const DELL_THERMAL: &str = dell_guide!(
    "Examples
  ipmicfg dell thermal                          # local iDRAC8 settings
  ipmicfg dell thermal --from thermal.txt
  ipmicfg dell thermal --profile performance --dry-run

Thermal profile
  --profile MODE      default, performance, minimum-power
  --dry-run           Preview the change without submitting it.
  --yes               Skip confirmation.
  Omit --dry-run to submit. Restart the host separately to activate."
);

pub(super) const DELL_POWER: &str = dell_guide!(
    "Examples
  ipmicfg dell power                            # local iDRAC8 settings
  racadm get System.Power | ipmicfg dell power --from -

For live watts and power history, run ipmicfg power monitor."
);

// Dell R730xd Owner's Manual, Processor Settings and System Profile Settings.
const DELL_SETTINGS: &str = "Dell PowerEdge R730xd / iDRAC8 BIOS reference
  Offline list. Availability depends on hardware and firmware.

System profiles ipmicfg can stage with --profile MODE
  performance       Maximum performance
  dapc              Performance per watt under Dell control
  os                Performance per watt under OS control
  dense             Dense configuration, where supported
  custom            Custom settings in BIOS setup
  A profile can change several settings at once. Use --dry-run to preview.

Other performance settings in BIOS setup
  CPU power         C1E, C-states, CPU power management, energy policy,
                    collaborative CPU control and Monitor/Mwait
  Turbo Boost       Turbo mode, energy efficient turbo, turbo core count
  Processor         Logical processors (Hyper-Threading), active cores,
                    virtualization, QPI speed and uncore frequency
  Prefetching       Hardware, adjacent cache lines, DCU streamer and DCU IP
  Memory            Frequency, patrol scrub and refresh rate
  ipmicfg cannot change these individually. Dell requires the Custom
  profile to edit individual system profile settings in BIOS setup.

Run ipmicfg dell bios for values reported by the local iDRAC.";

// Fujitsu D3289 BIOS Setup Utility, pp. 22–31 and Server Profile Spec §14.4.
const FUJITSU_SETTINGS: &str = "Fujitsu PRIMERGY RX2540 M1 / iRMC S4 BIOS reference
  Offline list. Availability depends on hardware and firmware.

Energy profiles ipmicfg can stage with --profile MODE via iRMC eLCM
  performance            OptimizedPerformance
  balanced-performance   BalancedPerformance
  balanced-energy        BalancedEnergy
  energy-efficient       EnergyEfficient
  --configure-policy also sets Power Technology to Custom and enables
  Override OS Energy Performance when needed.

Other performance settings in BIOS setup
  CPU power         Turbo Mode, SpeedStep, utilization profile, C1E,
                    C3/C6 reporting and package C-state limit
  Processor         Hyper-Threading, active cores, VT-x and VT-d
  Prefetching       Hardware, adjacent cache lines, DCU streamer and DCU IP
  Interconnect      QPI speed, uncore frequency, Cluster-on-Die, early snoop
  Memory            NUMA, DDR performance and patrol scrub
  ipmicfg cannot change these individually.

Run ipmicfg fujitsu bios help for examples of reading an eLCM snapshot.";

impl Command {
    pub fn bios_reference(&self) -> Option<&'static str> {
        match self {
            Self::Dell(DellArgs::Bios {
                action: Some(BiosAction::List),
                ..
            }) => Some(DELL_SETTINGS),
            Self::Fujitsu(FujitsuArgs::Bios {
                action: Some(BiosAction::List),
                ..
            }) => Some(FUJITSU_SETTINGS),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Cli;
    use clap::{CommandFactory, Parser};

    #[test]
    fn vendor_guides_cover_all_visible_flags_and_profile_choices() {
        let mut cli = Cli::command().term_width(80);
        cli.build();
        for vendor in ["dell", "fujitsu"] {
            let group = cli.find_subcommand_mut(vendor).unwrap();
            let list = Cli::try_parse_from(["ipmicfg", vendor, "bios", "list"]).unwrap();
            let reference = list.command.bios_reference().unwrap();
            for leaf in ["bios", "power", "thermal"] {
                let cmd = group.find_subcommand_mut(leaf).unwrap();
                let guide = cmd.render_long_help().to_string();
                assert!(guide.lines().count() <= 24, "{guide}");
                assert!(guide.lines().all(|l| l.chars().count() <= 80), "{guide}");
                for arg in cmd.get_arguments().filter(|a| !a.is_hide_set()) {
                    if let Some(flag) = arg.get_long() {
                        assert!(guide.contains(&format!("--{flag}")), "--{flag} in {guide}");
                    }
                    for value in arg.get_possible_values() {
                        let name = value.get_name();
                        assert!(guide.contains(name), "{name} in {guide}");
                        if leaf == "bios" && arg.get_id() == "profile" {
                            assert!(reference.contains(name), "{name} in {vendor} list");
                        }
                    }
                }
            }
        }
    }
}
