//! `sensors` — read and display analog and discrete sensor health.

mod reading;

use std::io::IsTerminal;

use ipmi_rs::connection::{Address, Channel, NetFn};
use ipmi_rs::storage::sdr::event_reading_type_code::EventReadingTypeCodes;
use ipmi_rs::storage::sdr::record::{RecordContents, SensorKey, SensorRecordCommon};
use ipmi_rs::storage::sdr::{EventData, SensorType};
use ipmi_rs::storage::sel::{
    Entry, EventDirection, EventGenerator, EventMessageRevision, RecordId,
};

use crate::cli::{SelSeverity, SensorState, SensorsArgs};
use crate::cmd::{bmc_manufacturer_id, cisco, sel};
use crate::conn::Conn;
use crate::sdr::Sdr;
use crate::ui::{self, Align, Cell, Status, Table};

const CMD_GET_SENSOR_READING: u8 = 0x2D;
const CMD_GET_SENSOR_THRESHOLDS: u8 = 0x27;

pub fn run(conn: &mut Conn, args: &SensorsArgs) -> Result<(), String> {
    loop {
        render_filtered(conn, args, |_, _| true)?;
        let Some(seconds) = args.watch else {
            return Ok(());
        };
        println!(
            "  {}",
            ui::dim(&format!(
                "refreshing every {seconds}s; press Ctrl-C to stop"
            ))
        );
        std::thread::sleep(std::time::Duration::from_secs(seconds));
    }
}

pub(super) fn render_filtered(
    conn: &mut Conn,
    args: &SensorsArgs,
    include: impl Fn(&SensorRecordCommon, &str) -> bool,
) -> Result<Counts, String> {
    let interactive = std::io::stderr().is_terminal();
    if interactive {
        eprintln!("Reading SDR repository...");
    }
    let mut records = conn.collect_sdrs()?;
    records.retain(|record| {
        matches_sensor_record(&record.contents, |common| include(common, &record.name))
    });
    let sensor_count: usize = records
        .iter()
        .map(|r| usize::from(r.instance_count()))
        .sum();
    if interactive {
        eprintln!(
            "Reading {sensor_count} sensors (individual BMC timeouts may delay completion)..."
        );
    }
    let mut analog = Table::new(
        if args.thresholds {
            &["TYPE", "SENSOR", "READING", "STATE", "THRESHOLDS"]
        } else {
            &["TYPE", "SENSOR", "READING", "STATE"]
        },
        if args.thresholds {
            &[
                Align::Left,
                Align::Left,
                Align::Right,
                Align::Left,
                Align::Left,
            ]
        } else {
            &[Align::Left, Align::Left, Align::Right, Align::Left]
        },
    );
    let mut discrete = Table::new(
        &["TYPE", "SENSOR", "STATE", "ASSERTED"],
        &[Align::Left, Align::Left, Align::Left, Align::Left],
    );
    let mut hidden_discrete = 0usize;
    let mut counts = Counts::default();
    let manufacturer_id = bmc_manufacturer_id(conn);

    for record in &records {
        let Some(common) = record.contents.common_data() else {
            continue;
        };
        for (key, name) in record.instances() {
            let ty = common.ty.to_string();
            if !matches_text(args, &ty, &name) {
                continue;
            }
            if !is_threshold(&common.event_reading_type_code)
                || record.contents.full_sensor().is_none()
            {
                add_discrete(
                    conn,
                    args,
                    &mut discrete,
                    &mut hidden_discrete,
                    &mut counts,
                    manufacturer_id,
                    DiscreteSensor {
                        common,
                        type_name: ty,
                        name,
                        key: &key,
                    },
                );
                continue;
            }
            verbose_read(args, &ty, &name, "threshold");
            let (text, status) = match threshold_sample(conn, &key) {
                Ok(ThresholdSample::Reading(raw, status)) => {
                    (reading::display(conn, record, raw), status)
                }
                Ok(ThresholdSample::Unavailable(Unavailable::ScanningDisabled)) => {
                    ("scanning disabled".to_string(), Status::Unknown)
                }
                Ok(ThresholdSample::Unavailable(Unavailable::NoReading)) => {
                    ("unavailable".to_string(), Status::Unknown)
                }
                Err(error) => {
                    if args.verbose {
                        eprintln!("{} {name}: {error}", ui::yellow("warning:"));
                    }
                    ("n/a".to_string(), Status::Unknown)
                }
            };
            counts.tally(status);
            if !matches_state(args, status) {
                continue;
            }
            let mut row = vec![
                Cell::new(ty),
                Cell::new(name),
                Cell::colored(text.clone(), colorize(&text, status)),
                Cell::colored(state_label(status), status.badge()),
            ];
            if args.thresholds {
                let thresholds = read_thresholds(conn, record, &key).unwrap_or_else(|error| {
                    if args.verbose {
                        eprintln!(
                            "{} {} thresholds: {error}",
                            ui::yellow("warning:"),
                            record.name
                        );
                    }
                    "n/a".to_string()
                });
                row.push(Cell::new(thresholds));
            }
            analog.row(row);
        }
    }

    ui::header("Sensors");
    if analog.is_empty() {
        println!("  {}", ui::dim("no analog sensors matched"));
    } else {
        analog.print();
    }

    if args.all {
        ui::header("Discrete sensors");
        if discrete.is_empty() {
            println!("  {}", ui::dim("no discrete sensors matched"));
        } else {
            discrete.print();
        }
    } else if hidden_discrete > 0 {
        println!(
            "  {}",
            ui::dim(&format!(
                "({hidden_discrete} discrete sensors hidden; use --all to show)"
            ))
        );
    }

    println!();
    print_counts(counts);
    println!();
    Ok(counts)
}

struct DiscreteSensor<'a> {
    common: &'a SensorRecordCommon,
    type_name: String,
    name: String,
    key: &'a SensorKey,
}

fn add_discrete(
    conn: &mut Conn,
    args: &SensorsArgs,
    table: &mut Table,
    hidden: &mut usize,
    counts: &mut Counts,
    manufacturer_id: Option<u32>,
    sensor: DiscreteSensor<'_>,
) {
    verbose_read(args, &sensor.type_name, &sensor.name, "discrete");
    let reading = read_discrete(conn, sensor.key, sensor.common, manufacturer_id);
    if let Err(error) = &reading {
        if args.verbose {
            eprintln!("{} {}: {error}", ui::yellow("warning:"), sensor.name);
        }
    }
    let (status, asserted) = reading.unwrap_or((Status::Unknown, "n/a".to_string()));
    counts.tally(status);
    if !matches_state(args, status) {
        return;
    }
    *hidden += 1;
    if args.all {
        table.row(vec![
            Cell::new(sensor.type_name),
            Cell::new(sensor.name),
            Cell::colored(state_label(status), status.badge()),
            Cell::new(asserted),
        ]);
    }
}

/// Why a sensor's reading carries nothing usable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unavailable {
    /// Nobody is polling the sensor, so any value it returns is stale.
    ScanningDisabled,
    /// The sensor is scanned but has no current reading, typically because its
    /// first update has not completed.
    NoReading,
}

/// Read the availability flags of a Get Sensor Reading response.
///
/// IPMI 2.0 p. 35.14 byte 3 mixes polarities: bits 7 and 6 are enables, so a
/// zero is the bad case ("All Event Messages disabled", "sensor scanning
/// disabled"), while bit 5 is set when the reading/state is unavailable.
/// Testing them all the same way turns a sensor nobody scans into an
/// apparently live reading, so the two are read separately here. Bit 7 only
/// says whether the sensor emits event messages, which has no bearing on
/// whether its reading is good.
fn unavailable_reason(flags: u8) -> Option<Unavailable> {
    if flags & 0x40 == 0 {
        Some(Unavailable::ScanningDisabled)
    } else if flags & 0x20 != 0 {
        Some(Unavailable::NoReading)
    } else {
        None
    }
}

enum ThresholdSample {
    Reading(u8, Status),
    Unavailable(Unavailable),
}

fn threshold_sample(conn: &mut Conn, key: &SensorKey) -> Result<ThresholdSample, String> {
    let response = send_sensor_raw(conn, key, CMD_GET_SENSOR_READING, &[])?;
    if response.cc() != 0 {
        return Err(format!("completion code 0x{:02X}", response.cc()));
    }
    let data = response.data();
    if data.len() < 2 {
        return Err("short response".to_string());
    }
    if let Some(reason) = unavailable_reason(data[1]) {
        return Ok(ThresholdSample::Unavailable(reason));
    }
    let status = data
        .get(2)
        .copied()
        .map_or(Status::Unknown, classify_threshold_bits);
    Ok(ThresholdSample::Reading(data[0], status))
}

fn read_discrete(
    conn: &mut Conn,
    key: &SensorKey,
    common: &SensorRecordCommon,
    manufacturer_id: Option<u32>,
) -> Result<(Status, String), String> {
    let event = common.event_reading_type_code;
    let response = send_sensor_raw(conn, key, CMD_GET_SENSOR_READING, &[])?;
    if response.cc() != 0 {
        return Err(format!("completion code 0x{:02X}", response.cc()));
    }
    let data = response.data();
    if data.len() < 2 {
        return Err("short response".to_string());
    }
    if let Some(reason) = unavailable_reason(data[1]) {
        let text = match reason {
            Unavailable::ScanningDisabled => "scanning disabled",
            Unavailable::NoReading => "state unavailable",
        };
        return Ok((Status::Unknown, text.to_string()));
    }

    let Some(&low) = data.get(2) else {
        return Ok((Status::Unknown, "state unavailable".into()));
    };
    let raw = u16::from_le_bytes([low, data.get(3).copied().unwrap_or(0) & 0x7F]);
    if raw == 0 {
        return Ok((Status::Ok, "none (raw 0x0000)".to_string()));
    }

    if let Some((status, text)) = cisco_led_reading(manufacturer_id, common.ty, event, raw) {
        return Ok((status, text));
    }

    if has_unknown_semantics(event) {
        return Ok((
            Status::Unknown,
            format!("vendor/unspecified state (raw 0x{raw:04X})"),
        ));
    }

    let mut descriptions = Vec::new();
    let mut status = Status::Ok;
    for offset in 0..15u8 {
        if raw & (1 << offset) == 0 {
            continue;
        }
        let description = discrete_description(common.ty, event, offset);
        status = worst(
            status,
            discrete_state_status(common.ty, event, offset, &description),
        );
        descriptions.push(description);
    }
    Ok((
        status,
        format!("{} (raw 0x{raw:04X})", descriptions.join(", ")),
    ))
}

/// Decode a Cisco LED sensor's asserted state bits.
///
/// A reading carries both of the LED's fields at once — lit or dark, and the
/// colour it is set to — which a SEL record cannot show, because it reports one
/// offset per event. Seeing the pair is what makes a health judgement possible:
/// CIMC assigns a colour to LEDs that are switched off, so a fault LED sits at
/// amber while dark, and the colour only means something once the LED is lit.
///
/// An LED whose colour we cannot name stays unknown while lit, but counts as
/// healthy while dark: the colour does not matter if nothing is showing.
fn cisco_led_reading(
    manufacturer_id: Option<u32>,
    sensor_type: SensorType,
    event_code: EventReadingTypeCodes,
    raw: u16,
) -> Option<(Status, String)> {
    if manufacturer_id != Some(cisco::UCS_MANUFACTURER_ID)
        || u8::from(sensor_type) != cisco::LED_SENSOR_TYPE
        || event_code_value(event_code) != cisco::LED_EVENT_TYPE
    {
        return None;
    }

    let mut states = Vec::new();
    let mut color = None;
    let mut lit = None;
    let mut undecoded = false;
    for offset in 0..15u8 {
        if raw & (1 << offset) == 0 {
            continue;
        }
        match cisco::led_state(offset) {
            Some(state) => {
                states.push(state.label().to_string());
                match state.lit() {
                    Some(is_lit) => lit = Some(is_lit),
                    None => color = Some(state),
                }
            }
            None => {
                states.push(format!("undecoded state 0x{offset:02X}"));
                undecoded = true;
            }
        }
    }

    let status = match (lit, color) {
        (Some(false), _) => Status::Ok,
        (Some(true), Some(cisco::LedState::Green)) => Status::Ok,
        (Some(true), Some(cisco::LedState::Amber)) => Status::Warn,
        (Some(true), Some(cisco::LedState::Red)) => Status::Crit,
        // Lit in a colour we cannot name, or a mask with no lit state at all.
        _ => Status::Unknown,
    };
    // A state we could not decode may be the one that matters, so never call
    // such a reading healthy.
    let status = if undecoded && status == Status::Ok {
        Status::Unknown
    } else {
        status
    };
    Some((status, format!("{} (raw 0x{raw:04X})", states.join(", "))))
}

fn discrete_description(
    sensor_type: SensorType,
    event_code: EventReadingTypeCodes,
    offset: u8,
) -> String {
    let event_type = event_code_value(event_code);
    let entry = Entry::System {
        record_id: RecordId::new(1).expect("one is a valid SEL record ID"),
        timestamp: 0.into(),
        generator_id: EventGenerator::SoftwareId {
            software_id: 0,
            channel_number: Channel::Primary,
        },
        event_message_format: EventMessageRevision::V2_0,
        sensor_type: sensor_type.into(),
        sensor_number: 0,
        event_direction: EventDirection::Assert,
        event_type,
        event_data: EventData::parse(&[offset, 0xFF, 0xFF]),
    };
    let text = crate::cmd::sel::entry_description(&entry);
    if text.is_empty() {
        format!("offset {offset}")
    } else {
        text
    }
}

fn event_code_value(code: EventReadingTypeCodes) -> u8 {
    match code {
        EventReadingTypeCodes::Unspecified => 0x00,
        EventReadingTypeCodes::Threshold => 0x01,
        EventReadingTypeCodes::DiscreteGeneric(value) => value,
        EventReadingTypeCodes::SensorSpecific => 0x6F,
        EventReadingTypeCodes::Oem(value) | EventReadingTypeCodes::Reserved(value) => value,
    }
}

fn is_threshold(code: &EventReadingTypeCodes) -> bool {
    matches!(code, EventReadingTypeCodes::Threshold)
}

fn has_unknown_semantics(code: EventReadingTypeCodes) -> bool {
    matches!(
        code,
        EventReadingTypeCodes::Unspecified
            | EventReadingTypeCodes::Oem(_)
            | EventReadingTypeCodes::Reserved(_)
    )
}

/// Classify one asserted state of a discrete sensor.
///
/// The `(sensor type, event type, offset)` tuple is authoritative wherever the
/// IPMI spec fixes an offset's meaning, and is shared with the SEL decoder so
/// the two agree. Matching keywords in the rendered English is only a fallback
/// for states the spec leaves to the vendor: it reads "Limit Not Exceeded" as a
/// limit problem and "Predictive Failure deasserted" as a failure.
fn discrete_state_status(
    sensor_type: SensorType,
    event_code: EventReadingTypeCodes,
    offset: u8,
    description: &str,
) -> Status {
    if let Some(severity) =
        sel::discrete_state_severity(sensor_type.into(), event_code_value(event_code), offset)
    {
        return match severity {
            SelSeverity::Normal => Status::Ok,
            SelSeverity::Warning => Status::Warn,
            SelSeverity::Critical => Status::Crit,
            SelSeverity::Unknown => Status::Unknown,
        };
    }
    status_from_description(description)
}

/// Last-resort classification of a state we could not decode from its offset.
///
/// An unrecognized state is unknown, not a warning: defaulting to a warning
/// turns every vendor-defined state into a false alarm.
fn status_from_description(description: &str) -> Status {
    let value = description.to_ascii_lowercase();
    if [
        "predictive failure",
        "warning",
        "degraded",
        "not present",
        "absent",
    ]
    .iter()
    .any(|word| value.contains(word))
    {
        Status::Warn
    } else if [
        "failure",
        "failed",
        "fault",
        "critical",
        "non-recoverable",
        "nonrecoverable",
        "lost",
        "unavailable",
        "thermal trip",
        "limit exceeded",
        "uncorrectable",
    ]
    .iter()
    .any(|word| value.contains(word))
    {
        Status::Crit
    } else if [
        "present",
        "enabled",
        "fully redundant",
        "power on",
        "running",
    ]
    .iter()
    .any(|word| value.contains(word))
    {
        Status::Ok
    } else {
        Status::Unknown
    }
}

fn read_thresholds(conn: &mut Conn, record: &Sdr, key: &SensorKey) -> Result<String, String> {
    let response = send_sensor_raw(conn, key, CMD_GET_SENSOR_THRESHOLDS, &[])?;
    if response.cc() != 0 {
        return Err(format!("completion code 0x{:02X}", response.cc()));
    }
    let data = response.data();
    if data.len() < 7 {
        return Err("short response".to_string());
    }
    let mask = data[0];
    let definitions = [
        (0, "LNC", data[1]),
        (1, "LC", data[2]),
        (2, "LNR", data[3]),
        (3, "UNC", data[4]),
        (4, "UC", data[5]),
        (5, "UNR", data[6]),
    ];
    let values = definitions
        .into_iter()
        .filter(|(bit, _, _)| mask & (1 << bit) != 0)
        .map(|(_, label, raw)| format!("{label}={}", reading::display(conn, record, raw)))
        .collect::<Vec<_>>();
    Ok(if values.is_empty() {
        "none configured".to_string()
    } else {
        values.join("  ")
    })
}

fn send_sensor_raw(
    conn: &mut Conn,
    key: &SensorKey,
    command: u8,
    extra: &[u8],
) -> Result<ipmi_rs::connection::Response, String> {
    let mut data = vec![key.sensor_number.get()];
    data.extend_from_slice(extra);
    conn.send_raw_to(
        NetFn::SensorEvent,
        command,
        data,
        Address(key.owner_id.into()),
        key.owner_channel,
        key.owner_lun,
    )
    .map_err(|e| format!("sensor command failed: {e}"))
}

fn matches_text(args: &SensorsArgs, type_name: &str, name: &str) -> bool {
    let type_matches = args.r#type.is_empty()
        || args
            .r#type
            .iter()
            .any(|value| contains_case_insensitive(type_name, value));
    let name_matches = args.name.is_empty()
        || args
            .name
            .iter()
            .any(|value| contains_case_insensitive(name, value));
    type_matches && name_matches
}

fn matches_state(args: &SensorsArgs, status: Status) -> bool {
    args.state.is_empty()
        || args.state.iter().any(|wanted| {
            matches!(
                (wanted, status),
                (SensorState::Ok, Status::Ok)
                    | (SensorState::Warn, Status::Warn)
                    | (SensorState::Critical, Status::Crit)
                    | (SensorState::Unknown, Status::Unknown)
            )
        })
}

fn contains_case_insensitive(value: &str, pattern: &str) -> bool {
    value
        .to_ascii_lowercase()
        .contains(&pattern.to_ascii_lowercase())
}

fn verbose_read(args: &SensorsArgs, sensor_type: &str, name: &str, kind: &str) {
    if args.verbose {
        eprintln!(
            "{} reading {kind} sensor {sensor_type} / {name}",
            ui::dim("debug:")
        );
    }
}

#[derive(Clone, Copy, Default)]
pub struct Counts {
    pub ok: usize,
    pub warn: usize,
    pub crit: usize,
    pub unknown: usize,
}

impl Counts {
    fn tally(&mut self, status: Status) {
        match status {
            Status::Ok => self.ok += 1,
            Status::Warn => self.warn += 1,
            Status::Crit => self.crit += 1,
            Status::Unknown => self.unknown += 1,
        }
    }

    pub fn total(self) -> usize {
        self.ok + self.warn + self.crit + self.unknown
    }
}

/// Collect health counts without producing terminal output.
pub fn health_summary(conn: &mut Conn) -> Result<Counts, String> {
    let records = conn.collect_sdrs()?;
    let mut counts = Counts::default();
    // Read vendor tables here too, so the counts in `status` match what
    // `sensors` shows rather than drifting from it.
    let manufacturer_id = bmc_manufacturer_id(conn);
    for record in &records {
        let Some(common) = record.contents.common_data() else {
            continue;
        };
        for (key, _) in record.instances() {
            let status = if record.contents.full_sensor().is_some()
                && is_threshold(&common.event_reading_type_code)
            {
                threshold_sample(conn, &key).map(|sample| match sample {
                    ThresholdSample::Reading(_, status) => status,
                    ThresholdSample::Unavailable(_) => Status::Unknown,
                })
            } else {
                read_discrete(conn, &key, common, manufacturer_id).map(|(status, _)| status)
            };
            counts.tally(status.unwrap_or(Status::Unknown));
        }
    }
    Ok(counts)
}

fn matches_sensor_record(
    contents: &RecordContents,
    include: impl FnOnce(&SensorRecordCommon) -> bool,
) -> bool {
    // Only full and compact records supply data that can be polled.
    contents.common_data().is_some_and(include)
}

fn print_counts(counts: Counts) {
    println!(
        "  {}  {}   {}  {}   {}  {}   {}  {}",
        Status::Ok.badge(),
        counts.ok,
        Status::Warn.badge(),
        ui::yellow(&counts.warn.to_string()),
        Status::Crit.badge(),
        ui::red(&counts.crit.to_string()),
        Status::Unknown.badge(),
        counts.unknown,
    );
}

fn classify_threshold_bits(bits: u8) -> Status {
    // Bits 0..5 are LNC, LC, LNR, UNC, UC, UNR respectively.
    if bits & 0b0011_0110 != 0 {
        Status::Crit
    } else if bits & 0b0000_1001 != 0 {
        Status::Warn
    } else {
        Status::Ok
    }
}

fn worst(left: Status, right: Status) -> Status {
    fn rank(status: Status) -> u8 {
        match status {
            Status::Ok => 0,
            Status::Unknown => 1,
            Status::Warn => 2,
            Status::Crit => 3,
        }
    }
    if rank(right) > rank(left) {
        right
    } else {
        left
    }
}

fn colorize(text: &str, status: Status) -> String {
    match status {
        Status::Ok => ui::green(text),
        Status::Warn => ui::yellow(text),
        Status::Crit => ui::red(text),
        Status::Unknown => ui::dim(text),
    }
}

fn state_label(status: Status) -> &'static str {
    match status {
        Status::Ok => "OK  ",
        Status::Warn => "WARN",
        Status::Crit => "CRIT",
        Status::Unknown => " -- ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_polls_all_shared_sensors_and_counts_the_middle_fault() {
        // Compact PSU record, sensors 10 through 12. A missing state byte
        // must not turn into a healthy state mask.
        let record = [
            0, 255, 255, 1, 0, 0x51, 2, 30, 0x20, 0, 10, 10, 1, 0x67, 0, 8, 0x6f, 3, 0, 3, 0, 3, 0,
            0xc0, 0, 0, 3, 1, 0, 0, 0, 0, 0, 0, 0xc3, b'P', b'S', b'U',
        ];
        for (last, expected) in [
            (&[0, 0, 0xc0, 1, 0x80][..], (2, 1, 0)),
            (&[0, 0, 0xc0], (1, 1, 1)),
        ] {
            crate::conn::mock::run(
                &[
                    (&[10, 0x23, 0, 0, 0, 0, 0, 255], &record),
                    (
                        &[6, 1],
                        &[0, 1, 1, 1, 0x23, 2, 0x8f, 0x57, 1, 0, 0x34, 0x12],
                    ),
                    (&[4, 0x2d, 10], &[0, 0, 0xc0, 1, 0x80]),
                    (&[4, 0x2d, 11], &[0, 0, 0xc0, 2, 0x80]),
                    (&[4, 0x2d, 12], last),
                ],
                |conn| {
                    let counts = health_summary(conn).unwrap();
                    assert_eq!((counts.ok, counts.crit, counts.unknown), expected);
                },
            );
        }
    }

    #[test]
    fn threshold_values_use_the_same_signed_multiplier_as_readings() {
        let mut bytes = vec![1, 0, 0x51, 1, 43, 0x22, 0x32, 10, 7, 1, 0x67, 0x68, 1, 1];
        bytes.resize(48, 0);
        bytes[21] = 1;
        bytes[24..26].copy_from_slice(&[0xff, 0xc0]);
        let record = Sdr::parse(bytes).unwrap();
        let key = record.contents.common_data().unwrap().key;
        let targets =
            crate::conn::mock::run(&[(&[4, 0x27, 10], &[0, 0x11, 3, 0, 0, 0, 4, 0])], |conn| {
                assert_eq!(
                    read_thresholds(conn, &record, &key).unwrap(),
                    "LNC=-3.00 °C  UC=-4.00 °C"
                );
            });
        assert_eq!(
            targets[0],
            ipmi_rs::connection::RequestTargetAddress::BmcOrIpmb(
                Address(0x22),
                Channel::new(3).unwrap(),
                ipmi_rs::connection::LogicalUnit::Two
            )
        );
    }

    #[test]
    fn classifies_discrete_states_by_offset_before_wording() {
        let status = |sensor_type: u8, event_type: u8, offset: u8| {
            discrete_state_status(
                sensor_type.into(),
                EventReadingTypeCodes::from(event_type),
                offset,
                &discrete_description(sensor_type.into(), event_type.into(), offset),
            )
        };

        // Event type 05h "Limit": offset 0 is the healthy state, and its name
        // contains the word that the keyword fallback reads as a fault.
        assert_eq!(status(0x07, 0x05, 0x00), Status::Ok);
        assert_eq!(status(0x07, 0x05, 0x01), Status::Crit);
        // Event type 04h "Predictive Failure": offset 0 is the cleared state.
        assert_eq!(status(0x08, 0x04, 0x00), Status::Ok);
        assert_eq!(status(0x08, 0x04, 0x01), Status::Warn);
        // Sensor-specific power supply states.
        assert_eq!(status(0x08, 0x6F, 0x00), Status::Ok);
        assert_eq!(status(0x08, 0x6F, 0x01), Status::Crit);
    }

    #[test]
    fn classifies_undecodable_states_by_wording() {
        assert_eq!(
            status_from_description("Power supply failure"),
            Status::Crit
        );
        assert_eq!(status_from_description("Predictive failure"), Status::Warn);
        assert_eq!(status_from_description("Redundancy degraded"), Status::Warn);
        assert_eq!(status_from_description("Device Present"), Status::Ok);
        // An unrecognized vendor state must not read as a warning.
        assert_eq!(status_from_description("vendor state"), Status::Unknown);
    }

    #[test]
    fn judges_cisco_led_readings_by_lit_state_and_color() {
        let led_type = SensorType::from(cisco::LED_SENSOR_TYPE);
        let led_code = EventReadingTypeCodes::Oem(cisco::LED_EVENT_TYPE);
        let read =
            |raw| cisco_led_reading(Some(cisco::UCS_MANUFACTURER_ID), led_type, led_code, raw);

        // The masks a healthy C240 M4 actually reports: a status LED lit green,
        // and a fault LED dark but coloured amber.
        assert_eq!(
            read(0x0012),
            Some((
                Status::Ok,
                "LED is on, LED color is green (raw 0x0012)".into()
            ))
        );
        assert_eq!(
            read(0x0021),
            Some((
                Status::Ok,
                "LED is off, LED color is amber (raw 0x0021)".into()
            ))
        );

        // Lit is what makes the colour mean something.
        assert_eq!(read(0x0022).unwrap().0, Status::Warn);
        assert_eq!(read(0x0082).unwrap().0, Status::Crit);
        // Dark stays healthy whatever colour it is set to.
        assert_eq!(read(0x0081).unwrap().0, Status::Ok);

        // An undecoded state is never called healthy while lit, and a dark LED
        // set to a colour we cannot name is not claimed to be fine either.
        assert_eq!(read(0x0041).unwrap().0, Status::Unknown);
        assert_eq!(read(0x0002).unwrap().0, Status::Unknown);

        // The identify LED, off and then driven by Chassis Identify. Blinking
        // is lit, so its unnameable colour keeps the reading unknown either
        // way rather than flipping to a health claim mid-experiment.
        assert_eq!(
            read(0x0041),
            Some((
                Status::Unknown,
                "LED is off, undecoded state 0x06 (raw 0x0041)".into()
            ))
        );
        assert_eq!(
            read(0x0044),
            Some((
                Status::Unknown,
                "LED is blinking, undecoded state 0x06 (raw 0x0044)".into()
            ))
        );
        // A fault LED blinking amber is still a fault.
        assert_eq!(read(0x0024).unwrap().0, Status::Warn);
        assert_eq!(read(0x0014).unwrap().0, Status::Ok);

        // Only Cisco's LED sensors take this path.
        assert!(cisco_led_reading(Some(0x002A7C), led_type, led_code, 0x0012).is_none());
        assert!(cisco_led_reading(None, led_type, led_code, 0x0012).is_none());
        // A Cisco sensor that is not an LED sensor.
        assert!(cisco_led_reading(
            Some(cisco::UCS_MANUFACTURER_ID),
            SensorType::from(0x07),
            led_code,
            0x0012
        )
        .is_none());
    }

    #[test]
    fn reads_availability_flags_with_their_own_polarities() {
        // Scanning enabled, events enabled, reading present: a usable value.
        assert_eq!(unavailable_reason(0xC0), None);
        // Bit 6 clear means scanning is disabled, so the value is stale even
        // though the active-high "unavailable" bit is clear.
        assert_eq!(
            unavailable_reason(0x80),
            Some(Unavailable::ScanningDisabled)
        );
        // Scanned, but with no reading yet.
        assert_eq!(unavailable_reason(0xE0), Some(Unavailable::NoReading));
        // Both disabled: not scanning is the more fundamental statement.
        assert_eq!(
            unavailable_reason(0x00),
            Some(Unavailable::ScanningDisabled)
        );
        // Event messages disabled says nothing about the reading itself.
        assert_eq!(unavailable_reason(0x40), None);
    }

    #[test]
    fn worst_status_uses_health_order() {
        assert_eq!(worst(Status::Ok, Status::Warn), Status::Warn);
        assert_eq!(worst(Status::Unknown, Status::Crit), Status::Crit);
        assert_eq!(worst(Status::Warn, Status::Unknown), Status::Warn);
    }

    #[test]
    fn threshold_bits_include_lower_critical() {
        assert_eq!(classify_threshold_bits(0b0000_0010), Status::Crit);
        assert_eq!(classify_threshold_bits(0b0000_1000), Status::Warn);
        assert_eq!(classify_threshold_bits(0), Status::Ok);
    }

    #[test]
    fn classifies_records_by_event_reading_type() {
        assert!(is_threshold(&EventReadingTypeCodes::Threshold));
        assert!(!is_threshold(&EventReadingTypeCodes::SensorSpecific));
        assert!(!is_threshold(&EventReadingTypeCodes::Oem(0x70)));
        assert!(has_unknown_semantics(EventReadingTypeCodes::Oem(0x70)));
    }

    #[test]
    fn excludes_event_only_records_from_readable_sensors() {
        use ipmi_rs::storage::sdr::record::Record;

        let raw = [
            0x01, 0x00, // record ID
            0x51, // SDR version 1.5
            0x03, // Event-Only Record (type 03h)
            16,   // body length
            0x20, // owner ID
            0x00, // LUN 0, channel 0
            0x42, // sensor number
            0x07, // entity ID
            0x01, // entity instance
            0x07, // sensor type: Processor
            0x6F, // event/reading type code: Sensor-specific
            0x00, // sharing1
            0x00, // sharing2
            0x00, // reserved
            0x00, // OEM
            0xC4, // ASCII, 4 bytes
            b'C', b'P', b'U', b'0',
        ];
        let record = Record::parse(&raw).expect("valid Event-Only SDR");
        assert!(matches!(
            record.contents,
            RecordContents::EventOnlySensor(_)
        ));
        assert!(!matches_sensor_record(&record.contents, |_| true));
    }
}
