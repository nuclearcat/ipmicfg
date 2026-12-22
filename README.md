# ipmicfg

An intuitive command-line IPMI/BMC tool for **initial configuration**, **monitoring**,
and **inventory**, built on the pure-Rust [`ipmi-rs`](https://github.com/datdenkikniet/ipmi-rs)
library. No `ipmitool`/OpenIPMI userspace required — it talks to the kernel device
directly or over the network.

## Features

| Pillar | Command | What it does |
| --- | --- | --- |
| Monitoring | `status` | One-screen overview: power, identity, capabilities |
| Monitoring | `sensors` | Live sensor readings with OK/WARN/CRIT coloring |
| Monitoring | `power monitor` | Power draw, available energy counters, history and limits |
| Monitoring | `dell thermal` / `dell power` / `dell bios` | Read local iDRAC8 settings or a saved RACADM report |
| Configuration | `dell thermal --profile` / `dell bios --profile` | Preview or change a Dell thermal or BIOS system profile |
| Monitoring | `fujitsu power` / `fujitsu thermal` / `fujitsu bios` | Read PRIMERGY power, cooling, firmware and CPU data |
| Configuration | `fujitsu power --profile` / `fujitsu bios --profile` | Preview or submit iRMC S4 power and BIOS energy policies through eLCM |
| Configuration | `dell bios` / `fujitsu bios` with `--get` or `--set` | Read or stage individual CPU and memory settings |
| Monitoring | `cooling` | Dell PCIe cooling policy, local NIC slots and optional Lifecycle Log evidence |
| Configuration | `cooling pcie-response` | Read, preview or change Dell's chassis-wide third-party PCIe cooling response |
| Monitoring | `sel` | Read, summarize and clear the System Event Log |
| Diagnostics | `raw` | Send a guarded raw IPMI request and inspect its response |
| Inventory | `inventory` (alias `fru`) | BMC identity, all logical FRUs, raw export, detected devices |
| Configuration | `lan show` / `lan set` | View / change the BMC network configuration |
| Configuration | `boot` | Inspect or set one-shot/persistent boot overrides |
| Configuration | `user` | List users and administer names, access and passwords |
| Configuration | `power` | Query and control chassis power |
| Maintenance | `identify` (alias `blink`) | Blink or control the chassis identify LED |
| Maintenance | `bmc` (alias `mc`) | Run the BMC self-test or issue a warm/cold BMC reset |

Output is colored when writing to a terminal; it auto-disables for pipes, when
`NO_COLOR` is set, or with `--no-color`.

## Install

Release packages are built for 64-bit Ubuntu 24.04 LTS, Ubuntu 26.04 LTS, and
Fedora 44. Download the distro-specific `.deb` or `.rpm` from the matching
[GitHub release](https://github.com/nuclearcat/ipmicfg/releases), then install it:

```sh
# Ubuntu
sudo apt install ./ipmicfg_*_amd64.deb

# Fedora
sudo dnf install ./ipmicfg-*.x86_64.rpm
```

To build from source instead:

```sh
cargo build --release
# binary at ./target/release/ipmicfg
```

Maintainers should follow [RELEASING.md](RELEASING.md) to publish a release.

## Connecting

By default ipmicfg uses the **local** BMC via the kernel device `/dev/ipmi0`
(load the `ipmi_devintf` kernel module if it is missing). Local access usually
needs root.

To manage a **remote** BMC over the network (RMCP/RMCP+ / "IPMI over LAN"), use
`-H`:

```sh
ipmicfg -H root:calvin@10.0.0.5        sensors   # default UDP port 623
ipmicfg -H admin:secret@10.0.0.5:623   status
```

The remote password is currently supplied on the command line, so it may be
recorded in shell history or exposed in the process list. Use a dedicated,
least-privileged BMC account and avoid putting production credentials in shared
scripts. IPMI-over-LAN security depends on the authentication and cipher suites
supported and enabled by the BMC; use it only on a trusted management network.

For standard remote commands that require Operator or Administrator, ipmicfg
asks the BMC to confirm the required session level before running the command.
Monitoring and arbitrary `raw` requests keep the initial session level.
The current `ipmi-rs` transport requests an Administrator maximum at login,
so some controllers may reject a lower-privilege account at that step.

The LAN transport can address only the primary BMC. Satellite sensor, FRU
and power requests that require IPMB bridging are unavailable over LAN.
Use a local IPMI device for these controllers. For sensor scans, `--verbose`
shows the destination of a failed request.

Global options:

```
-H, --host <USER:PASS@HOST[:PORT]>  Remote BMC over LAN
-d, --device <PATH>                 Local device (default /dev/ipmi0)
    --timeout-ms <MS>               Response timeout (2000, or 10000 for fujitsu bios and HTTPS)
    --no-color                      Disable colored output
```

## Command help and BIOS settings

Append `help` or `--help` to a command for usage and examples. The Dell
and Fujitsu guides cover BIOS, thermal and power commands. Both `bios list`
commands work offline without root or access to a controller.

```sh
ipmicfg fujitsu bios help
ipmicfg fujitsu bios list
ipmicfg dell bios help
ipmicfg dell bios list
```

Each list shows the profiles, individual setting names and allowed values
known to ipmicfg. Use `--get all` to read settings on either host.
`--get NAME` also shows the firmware key and accepted values.
Availability depends on the CPU, memory, firmware and selected profile.
An asterisk marks settings that require Custom mode.

| Model | BIOS profile supported by ipmicfg | Reference for individual settings |
| --- | --- | --- |
| Dell PowerEdge R730xd | System profile through local iDRAC8 | [Processor settings](https://dl.dell.com/topicspdf/poweredge-r730xd_owners-manual_en-us.pdf#page=52) and [system profile settings](https://dl.dell.com/topicspdf/poweredge-r730xd_owners-manual_en-us.pdf#page=61) |
| Fujitsu PRIMERGY RX2540 M1 | Energy Performance through iRMC S4 eLCM | [D3289 BIOS Setup Utility, pp. 22–31](https://device.report/m/ac5f7a5d4226bc0f54558cbbf15ee6b271d921ea664d828b100cc1143de2b424) |

`ipmicfg dell bios` shows the system profile. `ipmicfg fujitsu bios`
reads firmware and CPU data over IPMI. On Fujitsu, `--get all` reports
observations from POST and the running host. Add `--from SystemConfig.json`
or `--irmc HOST --user NAME` to inspect stored eLCM values instead.

### Changing one BIOS setting

Use `--set NAME=VALUE` once per command. Use the name in `bios list` or
the vendor key, such as `ProcTurboMode` or `TurboModeEnabled`. Switches
accept `on` and `off`, `enabled` and `disabled`, or `true` and `false`.
Names and values are case-insensitive. You cannot combine `--set` with
`--profile` or forward arbitrary RACADM commands or JSON.

```sh
# Dell, on the managed host
ipmicfg dell bios --get all
ipmicfg dell bios --get hyper-threading
ipmicfg dell bios --set hyper-threading=on --dry-run
ipmicfg dell bios --set turbo=off --queue --dry-run

# Fujitsu, on the managed host
ipmicfg fujitsu bios --get all
ipmicfg fujitsu bios --get turbo

# Fujitsu, offline with the synthetic snapshot in this repository
ipmicfg fujitsu bios --from tests/fixtures/fujitsu-system-config.json --get all
ipmicfg fujitsu bios --from tests/fixtures/fujitsu-system-config.json --set turbo=off --dry-run

# Fujitsu, using the stored iRMC snapshot
ipmicfg fujitsu bios --irmc irmc.example.org --user operator --get turbo
ipmicfg fujitsu bios --irmc irmc.example.org --user operator --set turbo=off --dry-run
```

**Start with a preview.** Review the target, current or stored value,
requested value and exact command or payload. A saved file can only be used
for inspection or preview. Remove `--dry-run` on a connected target to stage
the change after confirmation. `--yes` skips confirmation. No command here
reboots the host. Verify the result after the next manual reboot.
Hardware can impose additional limits, especially on core counts and speeds.
BIOS writes have been tested in simulation only.

## Examples

```sh
# Overview
ipmicfg status

# All sensors, or just temperatures and fans
ipmicfg sensors
ipmicfg sensors --type Temp --type Fan
ipmicfg sensors --all              # discrete sensors include asserted states
ipmicfg sensors --name CPU --state critical
ipmicfg sensors --thresholds
ipmicfg sensors --watch 5

# Power monitoring, read-only
ipmicfg power monitor              # all available sections
ipmicfg power consumption          # instantaneous draw and sampling statistics
ipmicfg power consumption --watch 5
ipmicfg power history
ipmicfg power budget
ipmicfg power monitor --dcmi       # standard commands only

# Dell PowerEdge 13G, read-only
ipmicfg dell thermal
ipmicfg dell power
ipmicfg dell bios
ipmicfg cooling
ipmicfg cooling --sensors
ipmicfg cooling --racadm /opt/dell/srvadmin/bin/idracadm7
racadm lclog view -b PCI | ipmicfg cooling --lclog -
ipmicfg cooling --lclog /path/to/racadm-pci.txt
ipmicfg cooling pcie-response status
ipmicfg cooling pcie-response disable --dry-run

# Fujitsu PRIMERGY, read-only
ipmicfg fujitsu power
ipmicfg fujitsu thermal --thresholds
ipmicfg fujitsu bios
ipmicfg fujitsu bios --get all

# System Event Log
ipmicfg sel                        # list
ipmicfg sel info                   # summary
ipmicfg sel --since 2026-07-01T00:00:00Z --severity critical --limit 20
ipmicfg sel --sensor PSU --follow
ipmicfg sel --no-oem-decode          # skip vendor queries and use local decoding only
ipmicfg sel delete 0x003A          # delete one entry when supported
ipmicfg sel clear                  # erase (asks for confirmation; --yes to skip)

# Ask Fujitsu iRMC firmware to translate its own OEM SEL records (F5 43)
ipmicfg sel decode 0x009E 0x00A5 0x00A6 0x00A7
ipmicfg sel decode 0x00A6 --debug  # also print each request/response frame

# Inventory (all logical FRUs + discovered devices)
ipmicfg inventory
ipmicfg inventory --fru-id 0 --raw primary-fru.bin

# Network configuration
ipmicfg lan show
ipmicfg lan show --channel 1
ipmicfg lan set --channel 1 --source static \
    --ip 10.0.0.5 --netmask 255.255.255.0 --gateway 10.0.0.1
ipmicfg lan set --channel 1 --vlan-id 100 --vlan-priority 3

# Boot override
ipmicfg boot
ipmicfg boot set pxe                 # one boot
ipmicfg boot set disk --persistent   # confirms first
ipmicfg boot clear

# BMC users (mutations confirm first)
ipmicfg user list --channel 1
ipmicfg user privilege 3 administrator --channel 1
ipmicfg user password 3              # hidden prompt; no password in argv

# Enable IPMI-over-LAN for a user on the dedicated management channel
ipmicfg user privilege 3 administrator --channel 3 --ipmi-messaging on
ipmicfg user enable 3

# Power control (destructive actions confirm first)
ipmicfg power                      # show power state
ipmicfg power on
ipmicfg power off                  # confirms first
ipmicfg power cycle
ipmicfg power soft                 # graceful ACPI shutdown

# Chassis identify LED
ipmicfg identify                   # blink for 15 seconds
ipmicfg identify on 60             # blink for 60 seconds
ipmicfg identify force             # keep on until explicitly disabled
ipmicfg identify off

# BMC maintenance (this does not reset the host)
ipmicfg bmc selftest
ipmicfg bmc reset                  # cold reset; confirms first
ipmicfg bmc reset --warm --yes

# Guarded low-level diagnostics (hexadecimal and decimal bytes are accepted)
ipmicfg raw 0x2e 0xf5 0x80 0x28 0x00 0x43 0xa6 0x00 0x00 0x38 --yes
```

Destructive or lockout-prone operations prompt for confirmation. `sel clear`,
`sel delete`, `lan set`, persistent boot overrides, user mutations, and `bmc
reset` accept `--yes` for deliberate automation. The disruptive power actions
(`off`, `cycle`, `reset`, and `diag`) always prompt; they do not currently have a
`--yes` option. The generic `raw` interface also always confirms unless `--yes`
is supplied because an arbitrary vendor command may change controller or host
state.

## Monitoring power

`ipmicfg power` still shows chassis state. The four monitoring commands work
locally and with `-H`. They never set a power cap, clear counters or change
chassis state. No vendor programs are required.

- `power consumption` (alias `reading`) reports watts and statistics over the
  controller's sampling period. `--watch N` waits N seconds between readings.
  Dell controllers can also report amps and remaining power headroom.
- `power history` shows minimum, average and maximum watts. Dell provides
  minute, hour, day and week fields with peak and minimum timestamps. Some
  firmware duplicates the hour values in the minute field. Use `--dcmi` to
  see only the rolling windows the controller advertises.
- `power budget` distinguishes a configured cap from an active limit. A
  disabled cap can still have a stored wattage.
- `power monitor` combines those reports with cumulative energy in kWh and
  peak power and current on supported Dell systems. It warns about
  unavailable sections and fails if no section could be read.

The standard path uses [DCMI power commands](https://www.intel.com/content/dam/www/public/us/en/documents/technical-specifications/dcmi-v1-1-rev1-0-spec.pdf#page=36).
It checks capability parameter 3 for the power controller's address and
channel. If the BMC reports that discovery is unsupported, ipmicfg queries
the BMC directly.
When Get Device ID reports Dell IANA 674, ipmicfg can also use the
[Dell power monitoring commands](https://github.com/ipmitool/ipmitool/blob/master/lib/ipmi_delloem.c).
Add `--dcmi` to any monitoring command to skip those extensions. Timestamps
come from the BMC. The two interfaces may use different sampling windows.

## Dell iDRAC8 settings and profiles

Run the following on the managed PowerEdge 13G host with access to
`/dev/ipmi0` or `/dev/ipmi/0`. These commands use the local iDRAC8 interface
directly. They require local RACADM access to be enabled in the controller
and work without installing Dell software. They reject `-H` and secondary
devices. The local protocol was checked against OpenManage 9.5 and read
on a PowerEdge R730xd with iDRAC8 firmware 2.40. Other firmware may differ.

| Command | RACADM equivalent | What to look for |
| --- | --- | --- |
| `ipmicfg dell thermal` | `racadm get System.ThermalSettings` | Thermal profile, PCIe airflow policy, fan offset and minimum fan speed |
| `ipmicfg dell bios` | `racadm get BIOS.SysProfileSettings` | System profile, CPU power management, turbo and memory settings |
| `ipmicfg dell power` | `racadm get System.Power` | PSU redundancy, hot spare, consumption, peaks and power cap |

These commands display selected fields. For minimum fan speed,
[`255` means automatic](https://dl.dell.com/topicspdf/idrac8-lifecycle-controller-v2757575_users-guide_en-us.pdf#page=54).
PWM limits describe the configured range. Use `ipmicfg sensors --type Fan`
for current readings.

To inspect saved output offline, supply up to 64 KiB of English RACADM
text with `--from FILE` or `--from -`. Importing never opens a BMC
connection. You can preview individual changes with `--set` and
`--dry-run`. Profile changes require a live controller.

```sh
ipmicfg dell bios --from bios-profile.txt
racadm get BIOS.ProcSettings | ipmicfg dell bios --from - --get all
racadm get System.ThermalSettings | ipmicfg dell thermal --from -
```

### Individual Dell settings

The [processor group](https://dl.dell.com/topicspdf/idrac8-lifecycle-controller-v2818181_cli-guide_en-us.pdf#page=406)
includes Hyper-Threading, virtualization, core count and prefetchers.
The [system profile group](https://dl.dell.com/topicspdf/idrac8-lifecycle-controller-v2818181_cli-guide_en-us.pdf#page=447)
includes Turbo Boost, C-states, CPU power management, uncore frequency
and memory controls. To change a starred setting, the system profile
must already be Custom. Preview that separate change with
`ipmicfg dell bios --profile custom --queue --dry-run`. Confirm the active
profile after reboot before changing individual fields.

ipmicfg checks for missing fields, read-only markers, conflicting pending
values and setting dependencies. It reads back the result before queuing a
job. To stage several changes, submit them one at a time without `--queue`,
review all pending settings in iDRAC, then repeat a matching pending change
with `--queue`. One job applies **all pending BIOS changes**. If an operation
fails, previously staged changes can remain pending.

### Changing a profile

The [BIOS system profile](https://dl.dell.com/topicspdf/idrac8-lifecycle-controller-v2818181_cli-guide_en-us.pdf#page=453)
controls CPU and memory policy. The [thermal profile](https://dl.dell.com/topicspdf/idrac8-lifecycle-controller-v2818181_cli-guide_en-us.pdf#page=271)
controls the cooling algorithm. They are independent. Preview each change
against the live settings first.

```sh
ipmicfg dell bios --profile performance --dry-run
ipmicfg dell bios --profile performance --queue --dry-run
ipmicfg dell thermal --profile performance --dry-run
```

| Group | Choices |
| --- | --- |
| `bios` | `performance` (PerfOptimized), `dapc` (Dell performance per watt), `os` (OS performance per watt), `dense`, `custom` |
| `thermal` | `default`, `performance` (maximum performance), `minimum-power` |

Remove `--dry-run` to request the change. ipmicfg asks for confirmation
unless you specify `--yes`, skips redundant writes, checks for a conflicting
pending profile and verifies the setting after a write. Available profiles
depend on the server. Profile writes and BIOS jobs have been tested in
simulation only.

**BIOS changes are staged.** Review pending settings first. Adding
`--queue` creates a [BIOS configuration job](https://dl.dell.com/topicspdf/idrac8-lifecycle-controller-v2818181_cli-guide_en-us.pdf#page=89)
for **all pending BIOS changes** on the next manual reboot. You can repeat
the same profile command with `--queue` after staging. It reuses a matching
pending value. The job ID confirms submission only. Check the job in
iDRAC and read the profile after the reboot.

**Neither command reboots the server.** Plan a restart separately to
activate the selected profile. If a request times out, inspect the current
and pending values and the iDRAC job queue before retrying.

## Fujitsu PRIMERGY and iRMC S4

`fujitsu` (alias `irmc`) checks the controller manufacturer ID before
reading the hardware. These reports work over local IPMI or `-H` and
require no Fujitsu utilities. The local reports were tested on a
PRIMERGY RX2540 M1 with iRMC S4 firmware 9.62F.

| Command | Report |
| --- | --- |
| `ipmicfg fujitsu power` | DCMI current draw, history and limit, plus individual watt readings and PSU redundancy |
| `ipmicfg fujitsu thermal --thresholds` | Temperatures, fans, fan power and available thresholds. Omit `--thresholds` for shorter output. |
| `ipmicfg fujitsu bios` | Running iRMC revision, both firmware banks and per-socket specifications from POST. The primary local device also shows the model and BIOS version from Linux DMI. |
| `ipmicfg fujitsu bios --get all` | POST and runtime readings with their sources. Use `--get NAME` for one setting. No eLCM login is required. |

The controller measures system, total, component, and PSU power at
different points and times. Do not add these rows together. CPU TDP is
a design rating. Check `fujitsu power` for measured CPU watts.

The [iRMC S4 interface guide, §2.3](https://www.manualzz.com/doc/62120247/fujitsu-out-of-band-management-and-irmc-user-guide)
describes the CPU (F1 15) and firmware bank (F5 12) requests.
`--sockets N` queries the first 1 to 8 sockets, defaulting to two.
Firmware bank reads can take several seconds. Use `--timeout-ms` to
override the 10-second per-request BIOS default.

### Reading Fujitsu BIOS settings on the host

`--get all` skips the firmware banks and labels each reading by source.
Identical POST readings share a row. Different values appear per socket.

- **iRMC POST** reports active cores, threads per core and QPI link speed.
  A count of 12 out of 12 or a speed of 9.6 GT/s does not tell you whether
  the BIOS selector was set to `All`, `Auto` or a specific value.
  Remote IPMI and secondary devices only use these POST readings.
- **CPU registers** show VT-x, prefetchers, Turbo, SpeedStep, C1E and the
  package C-state limit on [Intel Xeon E5 v3 and v4](https://cdrdv2-public.intel.com/874253/335592-090-sdm-vol-4.pdf).
  The primary local device uses existing `/dev/cpu/N/msr` devices read-only.
  The command never loads a driver. Different values across online CPUs
  appear as `mixed`. A missing reading leaves the setting unavailable.
- **Linux** reports the NUMA node count and the
  [intel_pstate Turbo policy](https://docs.kernel.org/admin-guide/pm/intel_pstate.html).
  **ACPI DMAR** means the firmware [advertises VT-d](https://docs.kernel.org/6.15/arch/x86/iommu.html).
  The operating system may still have remapping disabled.

The running system can differ from the saved settings. For a setting
listed as unavailable, read a fresh snapshot with
`ipmicfg fujitsu bios --get all --from SystemConfig.json` or
`ipmicfg fujitsu bios --get all --irmc HOST --user NAME`.
All changes still require an eLCM source.

### Inspecting a saved configuration

Use `--from FILE` or `--from -` for offline input up to 1 MiB.
An [IPMIVIEW.SCD export](https://support.ts.fujitsu.com/prim_supportcd/SVSSoftware/software/RemoteView/IPMI_Tools/W2K22/ipmiview/IPMIVIEW.txt)
from IPMIVIEW64 `-SCD` or `-SCDS` can show the iRMC power mode, eLCM
license and SD card state. Profile previews use an eLCM JSON snapshot.
Treat both kinds of export as sensitive.

```sh
ipmicfg fujitsu power --from IPMIVIEW.SCD
ipmicfg fujitsu bios --from SystemConfig.json

# Offline examples using the synthetic profile in this repository
ipmicfg fujitsu power --from tests/fixtures/fujitsu-system-config.json --profile performance --dry-run
ipmicfg fujitsu bios --from tests/fixtures/fujitsu-system-config.json --profile performance --dry-run
```

### Individual Fujitsu settings

The [Fujitsu Server Profile Specification, §§14.4 and 14.7](https://manualzz.com/doc/62120224/fujitsu-out-of-band-management-and-irmc-manual)
defines `CpuConfig` and `MemoryConfig`. The command sends only the requested
field and required metadata. Missing fields are rejected. For example,
`--set turbo=off` sends the JSON boolean `TurboModeEnabled` set to `false`.
It leaves the OS energy override alone. If a starred setting is locked,
preview `--set power-technology=Custom` separately. After a change, reboot
manually and refresh the stored snapshot before the next edit.

### Changing a power or BIOS profile

The [Fujitsu Server Profile Specification, §§14.4 and 15.18](https://manualzz.com/doc/62120224/fujitsu-out-of-band-management-and-irmc-manual)
defines two independent settings. Supported choices depend on hardware and firmware.

| Command | Setting | Choices |
| --- | --- | --- |
| `fujitsu power` | iRMC Power Control Mode | `performance` (BestPerformance), `minimum-power`, `automatic`, `low-noise`, `disabled` |
| `fujitsu bios` | BIOS Energy Performance | `performance` (OptimizedPerformance), `balanced-performance`, `balanced-energy`, `energy-efficient` |

**Profile submission was tested in simulation only.** It uses the
[iRMC HTTPS Profile Management API, §3.7](https://manualzz.com/doc/62120218/fujitsu-out-of-band-management-and-irmc-manual).
Use an iRMC S4 with eLCM access, a mounted SD card and a **fresh**
`Server/SystemConfig` JSON snapshot in its profile store. A stored
profile can be stale. Obtain or refresh it separately through eLCM.
ipmicfg reads `/rest/v1/Oem/eLCM/ProfileManagement/SystemConfig` and
does not start an inventory job or replace a stored profile.

Provide the management controller's address with `--irmc` and the
account with `--user`. Keep `-H` and `--device` for IPMI reports.
HTTPS checks the certificate and hostname. For a private CA add
`--ca-cert /path/to/ca.pem`. The password is prompted for separately.

```sh
ipmicfg fujitsu power --irmc irmc.example.org --user operator
ipmicfg fujitsu power --irmc irmc.example.org --user operator --profile performance --dry-run
ipmicfg fujitsu bios --irmc irmc.example.org --user operator --profile performance --dry-run
```

Review the proposed fields. HTTPS previews only issue GET requests.
Remove `--dry-run` to submit after confirmation. `--yes` skips the prompt.
With `--password-stdin`, a proposed change needs `--dry-run` or `--yes`.
Files cannot submit changes.

- **Power** can change immediately. The command refuses to replace a
  stored schedule or power limit. Low noise is an iRMC power mode.
  `fujitsu thermal` only reads sensors.
- **BIOS energy profile** requires Custom power technology and an enabled OS energy
  override. Use `--configure-policy` with the profile to explicitly
  include missing prerequisites. Check the
  [D3289 BIOS guide, pp. 24–26](https://device.report/m/ac5f7a5d4226bc0f54558cbbf15ee6b271d921ea664d828b100cc1143de2b424).

For every BIOS change, confirm that permanent BIOS configuration storage is
active on the server. ipmicfg requires the corresponding flag in the snapshot
and requests `inhibit_reboot` so activation waits for a manual reboot.

ipmicfg checks the iRMC S4 response and schema versions, rereads the
snapshot before submitting, then follows the returned job ID. A completed
job does not refresh the snapshot. Verify the result using a fresh export
after activation. If the response is lost or the job is still pending,
inspect the iRMC job status before retrying.

## Checking Dell PCIe cooling

`cooling` uses Get Device ID and the [Dell PowerEdge 13G IPMI commands](https://www.dell.com/support/kbdoc/en-us/000135682/how-to-disable-the-third-party-pcie-card-default-cooling-response-on-poweredge-13g-servers).
It requires a Dell BMC reporting IANA 674 and rejects unexpected responses.
The default check is read-only and needs no vendor utilities. Add `--sensors`
for a snapshot of the fan and temperature sensors.

- **ThirdPartyPCIFanResponse** shows whether the additional airflow policy is
  enabled. The setting alone cannot tell you whether it has increased RPM.
- **Local PCI network devices** lists the chip ID and the board's subsystem ID.
  A non-Dell subsystem vendor is a clue. The firmware may also detect other
  types of cards. Linux sysfs and SMBIOS Type 9 provide best-effort slot
  matching for the primary local IPMI device. A question mark means unknown.
  Remote and secondary BMC queries skip local inventory and local RACADM.
- **PCI3018** is [Dell's third-party PCI detection event](https://dl.dell.com/topicspdf/idrac7-8-lifecycle-controller-v2505050_users-guide_en-us.pdf#page=57)
  in the Lifecycle Log. The IPMI System Event Log is separate. Use
  `--racadm /absolute/path/to/racadm` to run a trusted local executable with
  `lclog view -b PCI -n 10`. This optional query can take several seconds.
  Alternatively supply the same controller's English RACADM text with
  `--lclog FILE` or `--lclog -` (stdin, up to 4 MiB). The log's origin cannot
  be verified from text. A match records historical detection and uses the
  controller's clock. A missing match in a limited log is inconclusive.
  Neither a card's slot nor its contribution to fan power is encoded by this event.

### Managing the extra PCIe airflow response

`ipmicfg cooling pcie-response` defaults to `status`. Use `disable --dry-run`
or `enable --dry-run` to check the current setting and preview a change.
This controls the extra airflow for **all third-party PCIe cards in the chassis**.
It leaves normal automatic thermal control in place and does not clear the
Lifecycle Log. Insufficient airflow can overheat cards even when CPU and
inlet temperatures look normal. Verify each card's cooling requirements and
temperatures under load before reducing airflow.

Use `ipmicfg cooling pcie-response disable` to remove this response.
Use `ipmicfg cooling pcie-response enable` to restore it. Both operations
read the existing policy first, skip redundant writes, ask for confirmation
unless `--yes` is supplied, and verify successful writes with a second GET.
If the connection fails during a change, check `status` before retrying.
The setting is independent of alert forwarding. The tool never sets a
fixed fan speed.

## Notes & limitations

- Chassis power control and FRU reads are issued as raw IPMI commands, since
  `ipmi-rs` does not yet model them as typed commands.
- `lan show` reports IPv4, VLAN, gateway MAC and supported IPv6 addresses.
  `lan set` configures IPv4, gateway MAC and VLAN parameters. It stops before
  writing when another update is in progress. If the BMC explicitly reports
  that it lacks the transaction marker, the tool proceeds and verifies each
  write. IPv6 remains display-only.
- User passwords are prompted without echo or read from `--password-file` and
  are limited to the broadly compatible 16-byte IPMI password form.
- `user privilege` preserves the access bits you do not mention. A user needs
  `--ipmi-messaging on` before it can open an IPMI-over-LAN session; privilege
  alone is not enough. `--link-auth` toggles link authentication the same way.
  Some BMCs (Intel's S2600 family) reject the three-byte Set User Access request
  with completion code `0xC7`; the four-byte form is sent automatically on retry.
- Logical FRUs are decoded through Get FRU Inventory commands. Physical I2C FRU
  locators are listed without direct EEPROM access. Inventory validates the
  common header and each standard area before displaying its fields. A bad
  area produces a warning while other valid areas remain visible.
  `inventory --fru-id ID --raw FILE` requires one matching device and reads
  the entire advertised image before opening the file. Complete images with
  checksum errors can still be exported for diagnosis.
- A shared sensor record contributes one reading per sensor number. If the
  controller cannot supply the required conversion factors, `sensors` shows
  a labeled raw value. Thresholds use the same conversion as measurements.
- Threshold-sensor health is derived from IPMI threshold status bits. Discrete
  sensors are classified from their SDR event-reading type and decoded asserted
  states. Asserted OEM/vendor-specific states with unknown semantics are shown
  as neutral rather than guessed to be failures; their raw state mask remains
  visible with `sensors --all`.
- SEL and DCMI timestamps distinguish BMC local time, relative seconds and
  unknown times. `sel --since` and `--until` exclude entries without calendar
  timestamps. Filters use the BMC's reported SEL UTC offset when available.
  If the offset is unavailable, ipmicfg warns and compares the UTC bounds
  directly with the BMC clock.
- SEL System Firmware Progress records use the standard IPMI extension table to
  report checkpoints such as memory initialization and starting the operating
  system boot process. Progress checkpoints and ordinary power-off/down state
  transitions are informational rather than warnings; deasserted power events
  are shown as cleared conditions.
- Sensor scans print progress on an interactive terminal. `--verbose` identifies
  each request, and `--timeout-ms` can shorten delays caused by unsupported or
  unresponsive sensors.
- On detected Fujitsu controllers, normal `sel` output uses iRMC OEM command F5
  43 by default for vendor-defined sensor and event types. `--no-oem-decode`
  disables the additional requests and restores the generic local rendering.
- `sel decode` exposes the same Fujitsu command for explicit record inspection,
  including
  bounded response parsing, long-text pagination, vendor severity, and the CSS
  (customer-replaceable component) flag. It does not require `ipmitool` or
  FreeIPMI.
- Dell OEM diagnostic companion records are identified separately from Link
  Tuning events, shown as informational service context, and retain their raw
  diagnostic bytes in the description.

## License

MIT OR Apache-2.0
