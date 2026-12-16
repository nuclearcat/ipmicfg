//! Task-oriented help and offline BIOS references. Examples never submit changes.
use super::{bios, BiosAction, Command, DellArgs, FujitsuArgs};

// Keep the common invocation, profile choices and activation rules together
// on a short terminal. Tests check the guides against clap's actual arguments.
pub(super) const GUIDE: &str =
    "{about}\n{usage-heading} {usage}{after-help}\nGeneral    --timeout-ms MS    --no-color    -h, --help";

macro_rules! fujitsu_guide {
    ($examples:literal) => {
        concat!(
            $examples,
            "

Profile source (optional for reads, required for changes)
  --from FILE                     Offline export (- for stdin). Preview only.
  --irmc HOST[:PORT] --user NAME  Read the stored eLCM snapshot over HTTPS.
  Use the password prompt or --password-stdin. Add a CA with --ca-cert FILE.

IPMI only  -d, --device PATH (default /dev/ipmi0) or -H, --host USER:PASS@HOST"
        )
    };
}

pub(super) const FUJITSU_BIOS: &str = fujitsu_guide!(
    "Examples
  ipmicfg fujitsu bios            # IPMI, --sockets N (1-8, default 2)
  ipmicfg fujitsu bios --get all  # POST and runtime, or --get turbo
  ipmicfg fujitsu bios list       # offline names and values
  ipmicfg fujitsu bios --from SystemConfig.json --set turbo=off --dry-run

BIOS settings (add --from or --irmc to read stored values with --get NAME)
  --set NAME=VALUE    Stage one setting from bios list.
  --profile MODE      performance, balanced-performance,
                      balanced-energy, energy-efficient
  --configure-policy  With --profile, set Custom and enable the OS override.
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
  ipmicfg dell bios                             # local system profile
  ipmicfg dell bios list                        # offline names and values
  ipmicfg dell bios --get all                   # or --get turbo
  ipmicfg dell bios --set hyper-threading=on --dry-run
  ipmicfg dell bios --profile performance --queue --dry-run

BIOS changes (choose --set or --profile)
  --set NAME=VALUE    Stage one setting from bios list.
  --profile MODE      performance, dapc, os, dense, custom
  --dry-run           Preview only. Required for --set with --from.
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
  A profile can change several settings at once. Use --dry-run to preview.";

const DELL_NOTES: &str = "* Requires an active Custom system profile. No automatic profile change.
  Use --get all for current and pending values. CPU limits vary by model.
  QPI speed and workload presets cannot be changed with --set.
  Preview with ipmicfg dell bios --set hyper-threading=on --dry-run
  --queue includes ALL pending BIOS changes. Reboot manually to apply.";

// Fujitsu D3289 BIOS Setup Utility, pp. 22–31 and Server Profile Spec §14.4.
const FUJITSU_SETTINGS: &str = "Fujitsu PRIMERGY RX2540 M1 / iRMC S4 BIOS reference
  Offline list. Availability depends on hardware and firmware.

Energy profiles ipmicfg can stage with --profile MODE via iRMC eLCM
  performance            OptimizedPerformance
  balanced-performance   BalancedPerformance
  balanced-energy        BalancedEnergy
  energy-efficient       EnergyEfficient
  --configure-policy also sets Power Technology to Custom and enables
  Override OS Energy Performance when needed.";

const FUJITSU_NOTES: &str =
    "* Requires Custom power technology. A snapshot can differ from live BIOS.
  Use --get all for POST and runtime readings. Add --from or --irmc for eLCM.
  Only fields present in a fresh eLCM snapshot can be changed.
  Preview with ipmicfg fujitsu bios --from bios.json --set turbo=off --dry-run
  Use --irmc HOST --user NAME to stage. Reboot manually to apply.
  BIOS setup also has patrol scrub, uncore frequency, early snoop and
  Cluster-on-Die.
  ipmicfg has no individual writes for those settings.";

impl Command {
    pub fn bios_reference(&self) -> Option<String> {
        match self {
            Self::Dell(DellArgs::Bios {
                action: Some(BiosAction::List),
                ..
            }) => Some(bios::DELL.reference(DELL_SETTINGS, DELL_NOTES)),
            Self::Fujitsu(FujitsuArgs::Bios {
                action: Some(BiosAction::List),
                ..
            }) => Some(bios::FUJITSU.reference(FUJITSU_SETTINGS, FUJITSU_NOTES)),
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
