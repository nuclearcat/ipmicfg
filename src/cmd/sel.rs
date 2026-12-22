//! `sel` — System Event Log: list, summarize, clear.

use std::collections::{HashMap, HashSet};
use std::fmt;

use ipmi_rs::connection::{CompletionErrorCode, NetFn};
use ipmi_rs::storage::sdr::record::SensorKey;
use ipmi_rs::storage::sdr::{EventData2Type, EventData3Type, SensorType};
use ipmi_rs::storage::sel::{
    ClearSel, Entry, ErasureProgress, EventDirection, GetSelInfo, RecordId, ReserveSel, SelCommand,
};
use ipmi_rs::IpmiError;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::cli::{SelAction, SelArgs, SelSeverity};
use crate::cmd::timestamp::BmcTime;
use crate::cmd::{bmc_manufacturer_id, cisco, confirm, fujitsu};
use crate::conn::Conn;
use crate::ui::{self, Align, Cell, Table};

/// A sensor number is scoped to an owner (IPMB address or software ID),
/// channel and LUN. Keep these fields even for the OEM sensor type fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SensorAddress {
    owner: u8,
    channel: u8,
    lun: u8,
    number: u8,
}

impl From<SensorKey> for SensorAddress {
    fn from(key: SensorKey) -> Self {
        Self {
            owner: key.owner_id.into(),
            channel: key.owner_channel.value(),
            lun: key.owner_lun.value(),
            number: key.sensor_number.get(),
        }
    }
}

#[derive(Default)]
struct SensorNames(HashMap<(SensorAddress, Option<u8>), Option<String>>);

impl SensorNames {
    fn insert(&mut self, address: SensorAddress, ty: u8, name: String) {
        if name.is_empty() {
            return;
        }
        for kind in [Some(ty), None] {
            self.0
                .entry((address, kind))
                .and_modify(|old| {
                    if old.as_deref() != Some(&name) {
                        *old = None; // ambiguous even if another matching record arrives
                    }
                })
                .or_insert_with(|| Some(name.clone()));
        }
    }

    fn get(&self, address: SensorAddress, ty: u8) -> Option<&str> {
        // Some BMCs report an OEM type different from the SDR. Only fall
        // back when the same address has a single unambiguous name.
        self.0
            .get(&(address, Some(ty)))
            .or_else(|| self.0.get(&(address, None)))?
            .as_deref()
    }
}

type OemDecodedEntries = HashMap<u16, fujitsu::DecodedSelEntry>;

/// Keep the original records. The typed parser hides the timestamp value,
/// drops some OEM bytes and may require normalizing a reserved channel.
#[derive(Default)]
struct WireRecords(HashMap<u16, [u8; 16]>);

impl WireRecords {
    fn timestamp(&self, id: u16) -> Option<BmcTime> {
        let raw = self.0.get(&id)?;
        match raw[2] {
            2 | 0xc0..=0xdf => Some(BmcTime::from(u32::from_le_bytes([
                raw[3], raw[4], raw[5], raw[6],
            ]))),
            _ => None,
        }
    }

    fn timestamp_text(&self, id: u16) -> String {
        self.timestamp(id)
            .map_or_else(|| "—".into(), |t| t.to_string())
    }

    fn calendar_seconds(&self, id: u16) -> Option<i64> {
        self.timestamp(id).and_then(BmcTime::calendar_seconds)
    }

    fn local_bounds(
        &self,
        conn: &mut Conn,
        since: Option<i64>,
        until: Option<i64>,
        follow: bool,
    ) -> (Option<i64>, Option<i64>) {
        if (since.is_none() && until.is_none())
            || (!follow && !self.0.keys().any(|&id| self.calendar_seconds(id).is_some()))
        {
            return (since, until);
        }
        let offset = sel_offset_seconds(conn).unwrap_or_else(|| {
            eprintln!("Warning: SEL UTC offset unavailable. Comparing time filters against the BMC clock.");
            0
        });
        (
            since.map(|v| v.saturating_add(offset)),
            until.map(|v| v.saturating_add(offset)),
        )
    }

    fn event_data(&self, id: u16) -> Option<[u8; 3]> {
        let raw = self.0.get(&id)?;
        (raw[2] == 2).then_some([raw[13], raw[14], raw[15]])
    }

    fn address(&self, id: u16) -> Option<SensorAddress> {
        let raw = self.0.get(&id)?;
        (raw[2] == 2).then_some(SensorAddress {
            owner: raw[7],
            channel: raw[8] >> 4,
            lun: if raw[7] & 1 == 0 { raw[8] & 3 } else { 0 },
            number: raw[11],
        })
    }
}

// IANA 9 and 5771 are both registered to Cisco; UCS servers report 5771.
const CISCO_MANUFACTURER_IDS: [u32; 2] = [0x000009, cisco::UCS_MANUFACTURER_ID];

struct RenderContext<'a> {
    decoded: &'a OemDecodedEntries,
    wire: &'a WireRecords,
    manufacturer_id: Option<u32>,
    args: &'a SelArgs,
    names: &'a SensorNames,
    since: Option<i64>,
    until: Option<i64>,
}

pub fn run(conn: &mut Conn, args: &SelArgs) -> Result<(), String> {
    match args.action.as_ref().unwrap_or(&SelAction::List) {
        SelAction::List => list(conn, args),
        SelAction::Info => info(conn),
        SelAction::Clear { yes } => clear(conn, *yes),
        SelAction::Delete { record_id, yes } => delete(conn, *record_id, *yes),
        SelAction::Decode { record_ids, debug } => {
            fujitsu::decode_sel_entries(conn, record_ids, *debug)
        }
    }
}

fn info(conn: &mut Conn) -> Result<(), String> {
    let info = conn
        .send_recv(GetSelInfo)
        .map_err(|e| format!("Get SEL Info failed: {e:?}"))?;
    ui::header("SEL Information");
    ui::kv(
        "Version",
        &format!("{}.{}", info.version_maj, info.version_min),
        14,
    );
    ui::kv("Entries", &info.entries.to_string(), 14);
    ui::kv("Free space", &format!("{} bytes", info.bytes_free), 14);
    if info.overflow {
        ui::kv("Overflow", &ui::red("yes — events were lost"), 14);
    }
    println!();
    cisco_esr_info(conn);
    Ok(())
}

/// Report the Cisco extended SEL repository, which holds the standard records
/// plus events from sensors that do not fit IPMI's 8-bit sensor number.
///
/// Purely informational, and silent on anything that is not a UCS server or
/// does not answer: probing is best-effort and must never fail `sel info`.
fn cisco_esr_info(conn: &mut Conn) {
    if bmc_manufacturer_id(conn) != Some(cisco::UCS_MANUFACTURER_ID) {
        return;
    }
    let Ok(Some(capabilities)) = cisco::esr_capabilities(conn) else {
        return;
    };
    ui::header("Cisco Extended SEL");
    if !capabilities.enabled {
        ui::kv("Status", &ui::dim("supported but not enabled"), 14);
        println!();
        return;
    }
    ui::kv(
        "Status",
        &format!(
            "enabled (API v{}, document {}.{})",
            capabilities.api_version,
            capabilities.doc_version_major,
            capabilities.doc_version_minor
        ),
        14,
    );
    match cisco::esr_sel_info(conn) {
        Ok(esr) => {
            ui::kv("Entries", &esr.entries.to_string(), 14);
            ui::kv("Free space", &format!("{} bytes", esr.free_bytes), 14);
            if esr.overflow {
                ui::kv("Overflow", &ui::red("yes — events were lost"), 14);
            }
        }
        Err(error) => ui::kv("Entries", &ui::dim(&error), 14),
    }
    println!();
}

fn list(conn: &mut Conn, args: &SelArgs) -> Result<(), String> {
    let since = args.since.as_deref().map(parse_time).transpose()?;
    let until = args.until.as_deref().map(parse_time).transpose()?;
    if matches!((since, until), (Some(start), Some(end)) if start > end) {
        return Err("--since must not be later than --until".to_string());
    }

    // Listing the SEL walks the whole SDR repository first so events can be
    // labelled with sensor names, then reads every record one at a time. On a
    // busy BMC that is seconds of silence before the first row appears.
    let progress = ui::Progress::start("Enumerating, please wait...");
    let names = sensor_names(conn).unwrap_or_else(|error| {
        eprintln!("Warning: using numeric SEL sensor identities ({error})");
        SensorNames::default()
    });
    let info = conn
        .send_recv(GetSelInfo)
        .map_err(|e| format!("Get SEL Info failed: {e:?}"))?;
    let (entries, wire) = if info.entries == 0 {
        (Vec::new(), WireRecords::default())
    } else {
        read_entries(conn)?
    };
    let (since, until) = wire.local_bounds(conn, since, until, args.follow);
    let manufacturer_id = bmc_manufacturer_id(conn);
    let decode_fujitsu_oem =
        !args.no_oem_decode && manufacturer_id.is_some_and(fujitsu::is_fujitsu_manufacturer);
    let decoded = decode_oem_entries(conn, &entries, decode_fujitsu_oem);
    drop(progress);
    let mut known: HashSet<u16> = entries
        .iter()
        .map(|entry| entry_id(entry).value())
        .collect();
    let render = RenderContext {
        decoded: &decoded,
        wire: &wire,
        manufacturer_id,
        args,
        names: &names,
        since,
        until,
    };
    print_entries(entries, &render, Some((info.entries, info.overflow)));

    if !args.follow {
        return Ok(());
    }
    println!("  {}", ui::dim("following SEL; press Ctrl-C to stop"));
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let current_info = conn
            .send_recv(GetSelInfo)
            .map_err(|e| format!("Get SEL Info failed while following: {e:?}"))?;
        let (current, wire) = if current_info.entries == 0 {
            (Vec::new(), WireRecords::default())
        } else {
            read_entries(conn)?
        };
        if current.len() < known.len() {
            known.clear();
        }
        let fresh = current
            .into_iter()
            .filter(|entry| known.insert(entry_id(entry).value()))
            .collect::<Vec<_>>();
        if !fresh.is_empty() {
            let decoded = decode_oem_entries(conn, &fresh, decode_fujitsu_oem);
            let render = RenderContext {
                decoded: &decoded,
                wire: &wire,
                manufacturer_id,
                args,
                names: &names,
                since,
                until,
            };
            print_entries(fresh, &render, None);
        }
    }
}

fn read_entries(conn: &mut Conn) -> Result<(Vec<Entry>, WireRecords), String> {
    let mut entries = Vec::new();
    let mut wire = WireRecords::default();
    let mut record_id = RecordId::FIRST;
    let mut seen = HashSet::new();
    loop {
        let mut request = vec![0, 0]; // reservation ID 0: no reservation
        request.extend_from_slice(&record_id.value().to_le_bytes());
        request.extend_from_slice(&[0, 0xFF]); // offset 0, read the complete record
        let response = conn
            .send_raw(NetFn::Storage, 0x43, request)
            .map_err(|e| format!("Get SEL Entry 0x{:04X} failed: {e}", record_id.value()))?;
        if response.cc() != 0 {
            return Err(format!(
                "Get SEL Entry 0x{:04X}: completion code 0x{:02X}",
                record_id.value(),
                response.cc()
            ));
        }
        if response.data().len() < 18 {
            return Err(format!(
                "Get SEL Entry 0x{:04X}: short response ({} bytes)",
                record_id.value(),
                response.data().len()
            ));
        }

        let next_raw = u16::from_le_bytes([response.data()[0], response.data()[1]]);
        let next = record_id_from_raw(next_raw);
        let mut raw = [0u8; 16];
        raw.copy_from_slice(&response.data()[2..18]);
        let actual_id = u16::from_le_bytes([raw[0], raw[1]]);
        let entry = parse_sel_record(raw, &mut wire);
        entries.push(entry);
        if !step_pagination(&mut seen, record_id, actual_id, next)? {
            break;
        }
        record_id = next;
    }
    Ok((entries, wire))
}

fn parse_sel_record(mut raw: [u8; 16], wire: &mut WireRecords) -> Entry {
    let id = u16::from_le_bytes([raw[0], raw[1]]);
    wire.0.insert(id, raw);
    if raw[2] == 0x02 {
        // IPMI 2.0 p. 29.7 assigns bits 7:6 to Event Data 2 and
        // bits 5:4 to Event Data 3. ipmi-rs currently interprets those two
        // selectors in the opposite order, so normalize the selector bits
        // before asking it to parse the record. The event offset is intact.
        raw[13] = swap_event_data_selectors(raw[13]);
    }
    if let Ok(entry) = Entry::parse(&raw) {
        return entry;
    }
    if raw[2] == 0x02 {
        // Retry with reserved generator channel numbers (0x0C/0x0D) cleared to
        // channel 0 so a non-conforming generator field does not discard the
        // event payload.
        let mut sanitized = raw;
        sanitized[8] &= 0x0F;
        if let Ok(entry) = Entry::parse(&sanitized) {
            return entry;
        }
    }
    let mut data = [0u8; 13];
    data.copy_from_slice(&raw[3..16]);
    Entry::OemNotTimestamped {
        record_id: record_id_from_raw(id),
        ty: raw[2],
        data,
    }
}

fn step_pagination(
    seen: &mut HashSet<u16>,
    requested_id: RecordId,
    actual_id: u16,
    next: RecordId,
) -> Result<bool, String> {
    seen.insert(requested_id.value());
    seen.insert(actual_id);
    if next.is_last() {
        return Ok(false);
    }
    if !seen.insert(next.value()) {
        return Err(format!(
            "SEL pagination loop detected at record 0x{:04X}",
            next.value()
        ));
    }
    Ok(true)
}

fn record_id_from_raw(value: u16) -> RecordId {
    match value {
        0x0000 => RecordId::FIRST,
        0xFFFF => RecordId::LAST,
        value => RecordId::new(value).expect("non-selector record ID"),
    }
}

fn swap_event_data_selectors(value: u8) -> u8 {
    (value & 0x0F) | ((value & 0xC0) >> 2) | ((value & 0x30) << 2)
}

#[derive(Debug, PartialEq)]
enum DisplayItem {
    Single(Entry),
    OemText(OemText),
}

fn collect_display_items(entries: Vec<Entry>, render: &RenderContext<'_>) -> Vec<DisplayItem> {
    let mut items = Vec::new();
    if render.args.raw {
        items.extend(entries.into_iter().map(DisplayItem::Single));
    } else {
        let mut i = 0;
        while i < entries.len() {
            if let Some(group) = oem_text_group(&entries[i..]) {
                i += group.count;
                items.push(DisplayItem::OemText(group));
            } else {
                items.push(DisplayItem::Single(entries[i].clone()));
                i += 1;
            }
        }
    }

    items.retain(|item| match item {
        DisplayItem::Single(entry) => matches_entry(entry, render),
        DisplayItem::OemText(group) => {
            matches_oem_text(group, render.args, render.since, render.until)
        }
    });

    if let Some(limit) = render.args.limit {
        if items.len() > limit {
            items.drain(..items.len() - limit);
        }
    }
    items
}

fn matches_oem_text(
    group: &OemText,
    args: &SelArgs,
    since: Option<i64>,
    until: Option<i64>,
) -> bool {
    if since.is_some() || until.is_some() {
        return false;
    }
    if let Some(pattern) = &args.sensor {
        let haystack = format!("{} {}", oem_text_label(group), group.text);
        if !haystack
            .to_ascii_lowercase()
            .contains(&pattern.to_ascii_lowercase())
        {
            return false;
        }
    }
    let severity = severity_from_description(&group.text).unwrap_or(SelSeverity::Unknown);
    args.severity.is_none_or(|wanted| severity == wanted)
}

fn oem_text_label(group: &OemText) -> String {
    if group.count > 1 {
        format!("OEM 0x{:02X} ×{}", group.ty, group.count)
    } else {
        format!("OEM 0x{:02X}", group.ty)
    }
}

fn print_entries(entries: Vec<Entry>, render: &RenderContext<'_>, heading: Option<(u16, bool)>) {
    let items = collect_display_items(entries, render);

    if let Some((total, overflow)) = heading {
        ui::header(&format!("System Event Log ({total} entries)"));
        if overflow {
            println!(
                "  {}",
                ui::red("! SEL overflow flag set — some events were lost")
            );
        }
        if items.is_empty() {
            println!("  {}", ui::dim("no entries matched"));
            println!();
            return;
        }
    } else {
        if items.is_empty() {
            return;
        }
        ui::header("New SEL entries");
    }

    let mut table = Table::new(
        &["ID", "TIMESTAMP", "SEVERITY", "SENSOR", "EVENT"],
        &[
            Align::Right,
            Align::Left,
            Align::Left,
            Align::Left,
            Align::Left,
        ],
    );

    for item in &items {
        match item {
            DisplayItem::OemText(group) => {
                let label = oem_text_label(group);
                let text = format!("\"{}\"", group.text);
                let inferred =
                    severity_from_description(&group.text).unwrap_or(SelSeverity::Unknown);
                let (severity, rendered_severity) = severity_label(inferred);
                table.row(vec![
                    Cell::new(format!("0x{:04X}", group.first_id.value())),
                    Cell::colored("—", ui::dim("—")),
                    Cell::colored(severity, rendered_severity),
                    Cell::new(label),
                    Cell::colored(text.clone(), ui::cyan(&text)),
                ]);
            }
            DisplayItem::Single(entry) => push_entry(&mut table, entry, render),
        }
    }

    table.print();
    println!();
}

fn sensor_names(conn: &mut Conn) -> Result<SensorNames, String> {
    let mut names = SensorNames::default();
    for record in conn.collect_sdrs()? {
        if let Some(ty) = record.contents.sensor_type() {
            for (key, name) in record.instances() {
                names.insert(key.into(), ty.into(), name);
            }
        }
    }
    Ok(names)
}

/// Decode only records whose sensor or event type is in an OEM-defined range.
/// Standard IPMI records already have local descriptions and decoding every SEL
/// row would add unnecessary controller traffic.
fn should_decode_oem(entry: &Entry) -> bool {
    matches!(
        entry,
        Entry::System {
            sensor_type,
            event_type,
            ..
        } if *sensor_type >= 0xC0 || *event_type >= 0x70
    )
}

fn decode_oem_entries(conn: &mut Conn, entries: &[Entry], enabled: bool) -> OemDecodedEntries {
    if !enabled {
        return HashMap::new();
    }

    let mut decoded = HashMap::new();
    let mut had_success = false;
    for entry in entries.iter().filter(|entry| should_decode_oem(entry)) {
        let record_id = entry_id(entry).value();
        match fujitsu::fetch_long_text(conn, record_id, false) {
            Ok(value) => {
                decoded.insert(record_id, value);
                had_success = true;
            }
            // A Fujitsu-branded controller without F5 43 support should incur
            // only one failed probe. Once decoding has worked, an isolated bad
            // record falls back to the generic rendering without hiding later
            // records.
            Err(_) if !had_success => break,
            Err(_) => {}
        }
    }
    decoded
}

fn displayed_severity(
    entry: &Entry,
    decoded: &OemDecodedEntries,
    manufacturer_id: Option<u32>,
) -> SelSeverity {
    if let Some(severity) = decoded
        .get(&entry_id(entry).value())
        .map(|entry| entry.severity)
    {
        return match severity {
            fujitsu::Severity::Informational => SelSeverity::Normal,
            fujitsu::Severity::Minor => SelSeverity::Warning,
            fujitsu::Severity::Major | fujitsu::Severity::Critical => SelSeverity::Critical,
            fujitsu::Severity::Unknown => SelSeverity::Unknown,
        };
    }
    if dell_oem_diagnostic_description(entry, manufacturer_id).is_some() {
        return SelSeverity::Normal;
    }
    // An LED only reflects a condition the detecting sensor logs in its own
    // right, and CIMC asserts a colour on LEDs that are switched off (a fault
    // LED sits at "red" while dark), so a colour on its own is not a fault.
    // Report these as informational rather than double-counting or inventing a
    // warning on every BMC start.
    if cisco_led_indication(entry, manufacturer_id).is_some() {
        return SelSeverity::Normal;
    }
    entry_severity(entry)
}

fn matches_entry(entry: &Entry, render: &RenderContext<'_>) -> bool {
    let RenderContext {
        decoded,
        manufacturer_id,
        args,
        names,
        wire,
        since,
        until,
    } = *render;
    if since.is_some() || until.is_some() {
        let Some(timestamp) = wire.calendar_seconds(entry_id(entry).value()) else {
            return false;
        };
        if since.is_some_and(|value| timestamp < value)
            || until.is_some_and(|value| timestamp > value)
        {
            return false;
        }
    }
    if let Some(pattern) = &args.sensor {
        let mut haystack = entry_sensor(entry, names, wire);
        if let Some(oem) = decoded.get(&entry_id(entry).value()) {
            haystack.push(' ');
            haystack.push_str(&oem.text);
        }
        if let Some(vendor) = vendor_description(entry, manufacturer_id) {
            haystack.push(' ');
            haystack.push_str(&vendor);
        }
        if !haystack
            .to_ascii_lowercase()
            .contains(&pattern.to_ascii_lowercase())
        {
            return false;
        }
    }
    args.severity
        .is_none_or(|severity| displayed_severity(entry, decoded, manufacturer_id) == severity)
}

fn parse_time(value: &str) -> Result<i64, String> {
    if let Ok(unix) = value.parse::<i64>() {
        return Ok(unix);
    }
    OffsetDateTime::parse(value, &Rfc3339)
        .map(|time| time.unix_timestamp())
        .map_err(|_| format!("invalid time '{value}'; use RFC 3339 or a Unix timestamp"))
}

/// Convert UTC filter bounds to the BMC's local seconds (IPMI §§31.11a–b).
/// The optional command returns a signed minute count. 07FFh is unspecified.
fn sel_offset_seconds(conn: &mut Conn) -> Option<i64> {
    let reply = conn.send_raw(NetFn::Storage, 0x5c, vec![]).ok()?;
    let &[lo, hi, ..] = reply.data() else {
        return None;
    };
    let minutes = i16::from_le_bytes([lo, hi]);
    (reply.cc() == 0 && (-1440..=1440).contains(&minutes)).then_some(i64::from(minutes) * 60)
}

fn entry_id(entry: &Entry) -> RecordId {
    match entry {
        Entry::System { record_id, .. }
        | Entry::OemTimestamped { record_id, .. }
        | Entry::OemNotTimestamped { record_id, .. } => *record_id,
    }
}

fn entry_sensor(entry: &Entry, names: &SensorNames, records: &WireRecords) -> String {
    match entry {
        Entry::System {
            sensor_type,
            sensor_number,
            ..
        } => {
            let ty = SensorType::from(*sensor_type);
            match records
                .address(entry_id(entry).value())
                .and_then(|address| names.get(address, *sensor_type))
            {
                Some(name) => format!("{name} ({ty} #{sensor_number})"),
                None => format!("{ty} #{sensor_number}"),
            }
        }
        Entry::OemTimestamped { ty, .. } | Entry::OemNotTimestamped { ty, .. } => {
            format!("OEM 0x{ty:02X}")
        }
    }
}

/// Infer severity because SEL records do not contain a standard severity field.
///
/// Severity comes from the `(sensor type, event type, offset, direction)` tuple
/// wherever the IPMI spec fixes the meaning of an offset. The rendered English
/// is only a last resort, for OEM records and vendor text we cannot decode:
/// matching keywords in a description is unreliable, because the spec's own
/// wording puts "failure" in the name of a *cleared* fault ("Predictive Failure
/// deasserted") and "present" in the name of a live one ("Power Supply input
/// out-of-range, but present").
pub fn entry_severity(entry: &Entry) -> SelSeverity {
    let Entry::System {
        sensor_type,
        event_direction,
        event_type,
        event_data,
        ..
    } = entry
    else {
        return SelSeverity::Unknown;
    };

    // Threshold sensors (event type 01h): the offset names a threshold
    // crossing, and a deassertion means the reading came back inside it.
    if *event_type == 0x01 {
        if *event_direction == EventDirection::Deassert {
            return SelSeverity::Normal;
        }
        return match event_data.offset {
            0 | 1 | 6 | 7 => SelSeverity::Warning,
            2..=5 | 8..=11 => SelSeverity::Critical,
            _ => SelSeverity::Unknown,
        };
    }

    // Discrete events: the offset names a *state*, and the direction says
    // whether the sensor entered that state or left it.
    if let Some(asserted) = discrete_state_severity(*sensor_type, *event_type, event_data.offset) {
        return match event_direction {
            EventDirection::Assert => asserted,
            // A fault state that goes away is a recovery. Leaving a state that
            // was informational to begin with stays informational.
            EventDirection::Deassert => match asserted {
                SelSeverity::Warning | SelSeverity::Critical => SelSeverity::Normal,
                other => other,
            },
        };
    }

    // Nothing decoded the offset. Fall back to keywords in whatever text the
    // library or our OEM decoders produced, and refuse to guess beyond that:
    // an undecoded record is unknown, not a warning.
    severity_from_description(&entry_description(entry).to_ascii_lowercase())
        .unwrap_or(SelSeverity::Unknown)
}

/// Severity of the state a discrete event offset names, as seen when the sensor
/// *asserts* it. `None` means the offset carries no fixed meaning and the caller
/// should fall back to the rendered description.
pub(crate) fn discrete_state_severity(
    sensor_type: u8,
    event_type: u8,
    offset: u8,
) -> Option<SelSeverity> {
    // Entity Presence sensors (25h) report inventory, not health, in either the
    // sensor-specific or the generic device-presence form. A BMC restart
    // re-reports every entity it can see, and pins such as BIOS "POST complete"
    // drop on every reset; neither direction is a fault on its own.
    if sensor_type == 0x25 {
        return match (event_type, offset) {
            (0x6F, 0x02) => Some(SelSeverity::Warning), // Entity Disabled
            (0x6F | 0x08, 0x00 | 0x01) => Some(SelSeverity::Normal),
            _ => None,
        };
    }
    match event_type {
        0x02..=0x0C => generic_discrete_severity(event_type, offset),
        0x6F => sensor_specific_severity(sensor_type, offset),
        // 70h–7Fh are OEM event types with no defined offsets, and anything
        // else is not a discrete event at all.
        _ => None,
    }
}

/// Generic event/reading types 02h–0Ch — IPMI 2.0 Table 42-2.
fn generic_discrete_severity(event_type: u8, offset: u8) -> Option<SelSeverity> {
    use SelSeverity::{Critical, Normal, Warning};
    let severity = match (event_type, offset) {
        // 02h Usage State — idle/active/busy are operational states.
        (0x02, 0x00..=0x02) => Normal,
        // 03h State — "asserted" means whatever the sensor says it means:
        // a PWRGD pin asserted is healthy, a fault pin asserted is not.
        // Deliberately left undecoded.
        (0x03, _) => return None,
        // 04h Predictive Failure. Offset 00h is the *cleared* state; the
        // assertion is a prediction, not a failure that has happened.
        (0x04, 0x00) => Normal,
        (0x04, 0x01) => Warning,
        // 05h Limit
        (0x05, 0x00) => Normal,
        (0x05, 0x01) => Critical,
        // 06h Performance
        (0x06, 0x00) => Normal,
        (0x06, 0x01) => Warning,
        // 07h Severity — 07h "Monitor" and 08h "Informational" are not faults.
        (0x07, 0x00 | 0x07 | 0x08) => Normal,
        (0x07, 0x01 | 0x04) => Warning,
        (0x07, 0x02 | 0x03 | 0x05 | 0x06) => Critical,
        // 08h Device Presence
        (0x08, 0x00) => Warning,
        (0x08, 0x01) => Normal,
        // 09h Device Enabled
        (0x09, 0x00) => Warning,
        (0x09, 0x01) => Normal,
        // 0Ah Availability State
        (0x0A, 0x00..=0x03 | 0x05 | 0x07) => Normal,
        (0x0A, 0x04 | 0x06) => Warning,
        (0x0A, 0x08) => Critical,
        // 0Bh Redundancy State
        (0x0B, 0x00) => Normal,
        (0x0B, 0x02..=0x04 | 0x06 | 0x07) => Warning,
        (0x0B, 0x01 | 0x05) => Critical,
        // 0Ch ACPI Device Power State
        (0x0C, 0x00..=0x03) => Normal,
        _ => return None,
    };
    Some(severity)
}

/// Sensor-specific offsets (event type 6Fh) — IPMI 2.0 Table 42-3.
fn sensor_specific_severity(sensor_type: u8, offset: u8) -> Option<SelSeverity> {
    use SelSeverity::{Critical, Normal, Warning};
    let severity = match (sensor_type, offset) {
        // 05h Physical Security (Chassis Intrusion)
        (0x05, 0x00..=0x06) => Warning,
        // 06h Platform Security Violation Attempt
        (0x06, 0x00..=0x05) => Warning,
        // 07h Processor
        (0x07, 0x07 | 0x09) => Normal,
        (0x07, 0x05 | 0x08 | 0x0A | 0x0C) => Warning,
        (0x07, 0x00..=0x04 | 0x06 | 0x0B) => Critical,
        // 08h Power Supply. 05h is "input out-of-range, but present": the
        // supply is still installed, but its feed is out of spec.
        (0x08, 0x00) => Normal,
        (0x08, 0x02 | 0x05 | 0x06 | 0x07) => Warning,
        (0x08, 0x01 | 0x03 | 0x04) => Critical,
        // 09h Power Unit. Power-off/down and power-cycle commonly occur as an
        // assert/deassert pair during a normal restart and are not faults.
        (0x09, 0x00 | 0x01 | 0x03) => Normal,
        (0x09, 0x02 | 0x07) => Warning,
        (0x09, 0x04..=0x06) => Critical,
        // 0Ch Memory
        (0x0C, 0x06 | 0x08) => Normal,
        (0x0C, 0x00 | 0x04 | 0x05 | 0x07 | 0x09) => Warning,
        (0x0C, 0x01..=0x03 | 0x0A) => Critical,
        // 0Dh Drive Slot (Bay)
        (0x0D, 0x00 | 0x03 | 0x04) => Normal,
        (0x0D, 0x02 | 0x07 | 0x08) => Warning,
        (0x0D, 0x01 | 0x05 | 0x06) => Critical,
        // 0Fh System Firmware Progress
        (0x0F, 0x02) => Normal,
        (0x0F, 0x00 | 0x01) => Critical,
        // 10h Event Logging Disabled
        (0x10, 0x02) => Normal,
        (0x10, 0x00 | 0x01 | 0x03..=0x06) => Warning,
        // 11h Watchdog 1
        (0x11, 0x06 | 0x07) => Warning,
        (0x11, 0x00..=0x05) => Critical,
        // 12h System Event — boot events, clock sync and log annotations are
        // informational; only 02h reports actual hardware trouble.
        (0x12, 0x00 | 0x01 | 0x03 | 0x05) => Normal,
        (0x12, 0x04) => Warning,
        (0x12, 0x02) => Critical,
        // 13h Critical Interrupt
        (0x13, 0x03 | 0x07 | 0x0B) => Warning,
        (0x13, 0x00..=0x02 | 0x04..=0x06 | 0x08..=0x0A) => Critical,
        // 14h Button / Switch
        (0x14, 0x00..=0x02 | 0x04) => Normal,
        (0x14, 0x03) => Warning,
        // 19h Chip Set
        (0x19, 0x00 | 0x01) => Critical,
        // 1Dh System Boot / Restart Initiated
        (0x1D, 0x00..=0x07) => Normal,
        // 1Eh Boot Error
        (0x1E, 0x01 | 0x04) => Warning,
        (0x1E, 0x00 | 0x02 | 0x03) => Critical,
        // 1Fh Base OS Boot / Installation Status
        (0x1F, 0x00..=0x08) => Normal,
        (0x1F, 0x09) => Warning,
        (0x1F, 0x0A) => Critical,
        // 20h OS Stop / Shutdown
        (0x20, 0x02 | 0x03) => Normal,
        (0x20, 0x04 | 0x05) => Warning,
        (0x20, 0x00 | 0x01) => Critical,
        // 22h System ACPI Power State
        (0x22, 0x00..=0x0C | 0x0E) => Normal,
        // 23h Watchdog 2
        (0x23, 0x00 | 0x08) => Warning,
        (0x23, 0x01..=0x03) => Critical,
        // 24h Platform Alert
        (0x24, 0x00..=0x03) => Warning,
        // 25h Entity Presence is handled by `discrete_state_severity`.
        // 27h LAN
        (0x27, 0x00) => Warning,
        (0x27, 0x01) => Normal,
        // 28h Management Subsystem Health
        (0x28, 0x00..=0x04) => Warning,
        (0x28, 0x05) => Critical,
        // 29h Battery
        (0x29, 0x02) => Normal,
        (0x29, 0x00) => Warning,
        (0x29, 0x01) => Critical,
        // 2Ah Session Audit
        (0x2A, 0x00 | 0x01) => Normal,
        (0x2A, 0x02 | 0x03) => Warning,
        // 2Bh Version Change
        (0x2B, 0x00 | 0x01 | 0x06 | 0x07) => Normal,
        (0x2B, 0x02..=0x05) => Warning,
        // 2Ch FRU State
        (0x2C, 0x00..=0x06) => Normal,
        (0x2C, 0x07) => Critical,
        _ => return None,
    };
    Some(severity)
}

/// Last-resort keyword match over rendered event text, for OEM records and
/// vendor strings that no offset table covers.
fn severity_from_description(description: &str) -> Option<SelSeverity> {
    let description = description.to_ascii_lowercase();
    if [
        "failure",
        "failed",
        "fault",
        "critical",
        "non-recoverable",
        "lost",
        "thermal trip",
        "uncorrectable",
        "limit exceeded",
        "softlockup",
        "hung task",
        "kernel panic",
        "fatal",
    ]
    .iter()
    .any(|word| description.contains(word))
    {
        Some(SelSeverity::Critical)
    } else if [
        // Match presence phrases in full: bare "present" is a substring of
        // "out-of-range, but present", and does not appear in "presence".
        "presence detected",
        "device present",
        "device inserted",
        "entity present",
        "fully redundant",
        "enabled",
        "power on",
        "running",
        "recovered",
        "restored",
    ]
    .iter()
    .any(|word| description.contains(word))
    {
        Some(SelSeverity::Normal)
    } else if ["warning", "degraded", "predictive", "out-of-range"]
        .iter()
        .any(|word| description.contains(word))
    {
        Some(SelSeverity::Warning)
    } else {
        None
    }
}

fn severity_label(severity: SelSeverity) -> (&'static str, String) {
    match severity {
        SelSeverity::Normal => ("normal", ui::green("normal")),
        SelSeverity::Warning => ("warning", ui::yellow("warning")),
        SelSeverity::Critical => ("critical", ui::red("critical")),
        SelSeverity::Unknown => ("unknown", ui::dim("unknown")),
    }
}

/// A run of consecutive non-timestamped OEM records reassembled into text.
#[derive(Debug, PartialEq)]
struct OemText {
    first_id: RecordId,
    ty: u8,
    count: usize,
    text: String,
}

/// Detect a multi-part OEM text message at the start of `entries`.
///
/// The shape (inferred, not spec'd): each non-timestamped OEM record carries a
/// constant tag in byte 0, a chunk sequence number in byte 1 (starting at 0 and
/// incrementing), and up to 11 ASCII text bytes in bytes 2..13, NUL-padded in
/// the final chunk. We only collapse a run when it parses cleanly into printable
/// text; anything else falls back to the per-record hex dump.
fn oem_text_group(entries: &[Entry]) -> Option<OemText> {
    let (first_id, tag, ty) = match entries.first()? {
        Entry::OemNotTimestamped {
            record_id,
            ty,
            data,
        } if data[1] == 0 => (*record_id, data[0], *ty),
        _ => return None,
    };

    let mut bytes = Vec::new();
    let mut count = 0usize;
    for entry in entries {
        match entry {
            Entry::OemNotTimestamped { ty: t, data, .. }
                if *t == ty && data[0] == tag && data[1] as usize == count =>
            {
                bytes.extend_from_slice(&data[2..]);
                count += 1;
            }
            _ => break,
        }
    }

    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.is_empty() || !bytes.iter().all(|&b| (0x20..0x7F).contains(&b)) {
        return None;
    }

    Some(OemText {
        first_id,
        ty,
        count,
        text: String::from_utf8(bytes).ok()?,
    })
}

fn push_entry(table: &mut Table, entry: &Entry, render: &RenderContext<'_>) {
    let decoded = render.decoded;
    let manufacturer_id = render.manufacturer_id;
    match entry {
        Entry::System { record_id, .. } => {
            let sensor = entry_sensor(entry, render.names, render.wire);
            let oem = decoded.get(&record_id.value());
            let desc = match oem {
                Some(oem) if oem.css => format!("{} (CSS component)", oem.text),
                Some(oem) => oem.text.clone(),
                None => entry_row_description(
                    entry,
                    manufacturer_id,
                    render.wire.event_data(record_id.value()),
                ),
            };
            let (severity, rendered_severity) =
                severity_label(displayed_severity(entry, decoded, manufacturer_id));
            table.row(vec![
                Cell::new(format!("0x{:04X}", record_id.value())),
                Cell::new(render.wire.timestamp_text(record_id.value())),
                Cell::colored(severity, rendered_severity),
                Cell::new(sensor),
                Cell::colored(strip(&desc), desc),
            ]);
        }
        Entry::OemTimestamped {
            record_id,
            ty,
            manufacturer_id,
            data,
            ..
        } => {
            let (severity, rendered_severity) = severity_label(entry_severity(entry));
            table.row(vec![
                Cell::new(format!("0x{:04X}", record_id.value())),
                Cell::new(render.wire.timestamp_text(record_id.value())),
                Cell::colored(severity, rendered_severity),
                Cell::new(format!("OEM 0x{ty:02X}")),
                Cell::new(format!("mfg 0x{manufacturer_id:06X}  {}", oem_dump(data))),
            ]);
        }
        Entry::OemNotTimestamped {
            record_id,
            ty,
            data,
        } => {
            let (severity, rendered_severity) = severity_label(entry_severity(entry));
            table.row(vec![
                Cell::new(format!("0x{:04X}", record_id.value())),
                Cell::colored("—", ui::dim("—")),
                Cell::colored(severity, rendered_severity),
                Cell::new(format!("OEM 0x{ty:02X}")),
                Cell::new(oem_dump(data)),
            ]);
        }
    }
}

pub fn entry_description(entry: &Entry) -> String {
    if let Some(description) = power_unit_transition_description(entry) {
        return description;
    }
    if let Some(description) = system_firmware_progress_description(entry) {
        return description;
    }
    Desc(entry).to_string()
}

/// The text shown in the EVENT column: the spec's decoding where it applies,
/// then vendor decoding, and finally the raw event data for records nothing
/// could decode.
fn entry_row_description(
    entry: &Entry,
    manufacturer_id: Option<u32>,
    event_data_bytes: Option<[u8; 3]>,
) -> String {
    vendor_description(entry, manufacturer_id)
        .unwrap_or_else(|| display_entry_description(entry, event_data_bytes))
}

/// Vendor-specific text for records the IPMI spec leaves undefined.
fn vendor_description(entry: &Entry, manufacturer_id: Option<u32>) -> Option<String> {
    dell_oem_diagnostic_description(entry, manufacturer_id)
        .or_else(|| cisco_led_indication(entry, manufacturer_id).map(str::to_string))
}

/// Describe one LED state change from a SEL record.
///
/// A record reports a single offset, so it shows either the lit state or the
/// colour changing, never the pair — which is why these stay informational
/// here while the sensor readout, which sees the whole mask, can judge health.
/// See [`cisco::led_state`] for the offset table and its source.
fn cisco_led_indication(entry: &Entry, manufacturer_id: Option<u32>) -> Option<&'static str> {
    if !manufacturer_id.is_some_and(|id| CISCO_MANUFACTURER_IDS.contains(&id)) {
        return None;
    }
    let Entry::System {
        sensor_type,
        event_direction,
        event_type,
        event_data,
        ..
    } = entry
    else {
        return None;
    };
    if *sensor_type != cisco::LED_SENSOR_TYPE || *event_type != cisco::LED_EVENT_TYPE {
        return None;
    }

    let state = cisco::led_state(event_data.offset)?;
    if matches!(event_direction, EventDirection::Assert) {
        return Some(state.label());
    }
    Some(match state {
        cisco::LedState::Off => "LED is no longer off",
        cisco::LedState::On => "LED is no longer on",
        cisco::LedState::Blinking => "LED is no longer blinking",
        cisco::LedState::Green => "LED color is no longer green",
        cisco::LedState::Amber => "LED color is no longer amber",
        cisco::LedState::Red => "LED color is no longer red",
    })
}

fn dell_oem_diagnostic_description(entry: &Entry, manufacturer_id: Option<u32>) -> Option<String> {
    if manufacturer_id != Some(crate::cmd::DELL_IANA) {
        return None;
    }
    let Entry::System {
        sensor_type,
        event_type,
        event_data,
        ..
    } = entry
    else {
        return None;
    };
    // Dell calls this combination "Err Reg Pointer / OEM Diagnostic data".
    // It is an informational companion record used by service tooling, not
    // the Link Tuning event that shares sensor type C1 with event type 6F.
    if *sensor_type != 0xC1 || *event_type != 0x72 || event_data.offset != 0x02 {
        return None;
    }

    let data2 = match event_data.data2_type {
        EventData2Type::OemCode(value) => Some(value.get()),
        _ => None,
    };
    let data3 = match event_data.data3_type {
        EventData3Type::OemCode(value) => Some(value.get()),
        _ => None,
    };
    let suffix = match (data2, data3) {
        (Some(data2), Some(data3)) => format!("; data {data2:02X} {data3:02X}"),
        (Some(data2), None) => format!("; data {data2:02X}"),
        _ => String::new(),
    };
    Some(format!(
        "Dell OEM diagnostic data (additional context for hardware failure{suffix})"
    ))
}

fn power_unit_transition_description(entry: &Entry) -> Option<String> {
    let Entry::System {
        sensor_type,
        event_direction,
        event_type,
        event_data,
        ..
    } = entry
    else {
        return None;
    };
    if *sensor_type != 0x09 || *event_type != 0x6F || event_data.offset != 0x00 {
        return None;
    }
    Some(match event_direction {
        EventDirection::Assert => "Power off / power down initiated".to_string(),
        EventDirection::Deassert => "Power off / power down condition cleared".to_string(),
    })
}

fn system_firmware_progress_description(entry: &Entry) -> Option<String> {
    let Entry::System {
        sensor_type,
        event_type,
        event_data,
        ..
    } = entry
    else {
        return None;
    };
    if *sensor_type != 0x0F || *event_type != 0x6F || event_data.offset != 0x02 {
        return None;
    }

    let code = match event_data.data2_type {
        EventData2Type::SensorSpecific(value) => value.get(),
        _ => {
            return Some(
                "Firmware progress checkpoint (detail not supplied by firmware)".to_string(),
            )
        }
    };
    let detail = match code {
        0x00 => "Firmware progress checkpoint (detail not supplied by firmware)",
        0x01 => "Memory initialization",
        0x02 => "Hard-disk initialization",
        0x03 => "Secondary processor initialization",
        0x04 => "User authentication",
        0x05 => "User-initiated system setup",
        0x06 => "USB resource configuration",
        0x07 => "PCI resource configuration",
        0x08 => "Option ROM initialization",
        0x09 => "Video initialization",
        0x0A => "Cache initialization",
        0x0B => "SMBus initialization",
        0x0C => "Keyboard controller initialization",
        0x0D => "Embedded controller initialization",
        0x0E => "Docking station attachment",
        0x0F => "Enabling docking station",
        0x10 => "Docking station ejection",
        0x11 => "Disabling docking station",
        0x12 => "Calling operating system wake-up vector",
        0x13 => "Starting operating system boot process",
        0x14 => "Baseboard or motherboard initialization",
        0x16 => "Floppy initialization",
        0x17 => "Keyboard test",
        0x18 => "Pointing device test",
        0x19 => "Primary processor initialization",
        _ => return Some(format!("System firmware progress code 0x{code:02X}")),
    };
    Some(detail.to_string())
}

fn display_entry_description(entry: &Entry, raw: Option<[u8; 3]>) -> String {
    let decoded = entry_description(entry);
    if !decoded.is_empty() {
        return decoded;
    }
    let Entry::System {
        event_direction,
        event_type,
        event_data,
        ..
    } = entry
    else {
        return "undecoded OEM record".to_string();
    };
    let direction = match event_direction {
        EventDirection::Assert => "asserted",
        EventDirection::Deassert => "deasserted",
    };
    let kind = match event_type {
        0x01 => "threshold",
        0x02..=0x0C => "generic discrete",
        0x6F => "sensor-specific",
        0x70..=0x7F => "OEM",
        _ => "unknown",
    };
    // The wire bytes are a strict superset of the parsed event data, so prefer
    // them whenever we have them: this branch runs only for records nothing
    // decoded, where the raw payload is the one thing a reader can act on.
    let extra = match raw {
        Some([data1, data2, data3]) => format!("data {data1:02X} {data2:02X} {data3:02X}"),
        None => event_data.to_string(),
    };
    if extra.is_empty() {
        format!(
            "{direction} {kind} event (type 0x{event_type:02X}, offset 0x{:02X})",
            event_data.offset
        )
    } else {
        format!(
            "{direction} {kind} event (type 0x{event_type:02X}, offset 0x{:02X}; {extra})",
            event_data.offset
        )
    }
}

/// How long to wait for the BMC to finish erasing the SEL.
const CLEAR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

fn is_node_busy<C, P>(error: &IpmiError<C, P>) -> bool {
    matches!(
        error,
        IpmiError::Failed {
            completion_code: CompletionErrorCode::NodeBusy,
            ..
        }
    )
}

fn clear(conn: &mut Conn, yes: bool) -> Result<(), String> {
    let info = conn
        .send_recv(GetSelInfo)
        .map_err(|e| format!("Get SEL Info failed: {e:?}"))?;

    // Clear SEL (47h) is mandatory for SEL devices. The Delete SEL Entry
    // support bit applies only to the optional per-entry command (46h).
    if !yes && !confirm(&format!("Erase all {} SEL entries?", info.entries)) {
        println!("Aborted.");
        return Ok(());
    }

    // Clear SEL takes a reservation ID; when the device has no reservation
    // mechanism, 0x0000 (None) is valid per IPMI 2.0 p. 31.9.
    let reservation = if info.supported_cmds.contains(&SelCommand::Reserve) {
        Some(
            conn.send_recv(ReserveSel)
                .map_err(|e| format!("Reserve SEL failed: {e:?}"))?,
        )
    } else {
        None
    };

    let mut progress = conn
        .send_recv(ClearSel::initiate(reservation))
        .map_err(|e| format!("Clear SEL failed: {e:?}"))?;

    // Some BMCs (seen on a Lenovo server) answer Node Busy (0xC0) to SEL
    // commands while the erase runs, so treat that as "still erasing".
    let deadline = std::time::Instant::now() + CLEAR_TIMEOUT;
    while matches!(progress, ErasureProgress::InProgress) {
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "SEL erase still in progress after {}s",
                CLEAR_TIMEOUT.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        // Initiating the erase changes the repository and therefore cancels
        // the reservation used for that command. Some BMCs tolerate reusing
        // it for status polling, but conforming implementations such as Cisco
        // CIMC reject it with 0xC5. Acquire a fresh reservation for every
        // status request because a Clear SEL command may cancel it again.
        let status_reservation = if info.supported_cmds.contains(&SelCommand::Reserve) {
            match conn.send_recv(ReserveSel) {
                Ok(reservation) => Some(reservation),
                Err(e) if is_node_busy(&e) => continue,
                Err(e) => return Err(format!("Reserve SEL for status failed: {e:?}")),
            }
        } else {
            None
        };
        progress = match conn.send_recv(ClearSel::get_status(status_reservation)) {
            Ok(progress) => progress,
            Err(e) if is_node_busy(&e) => continue,
            Err(e) => return Err(format!("Clear SEL status failed: {e:?}")),
        };
    }

    println!("{}", ui::green("SEL cleared."));
    Ok(())
}

fn delete(conn: &mut Conn, record_id: u16, yes: bool) -> Result<(), String> {
    let record = RecordId::new(record_id).ok_or_else(|| {
        "record ID must be between 0x0001 and 0xFFFE (FIRST/LAST are selectors)".to_string()
    })?;
    let info = conn
        .send_recv(GetSelInfo)
        .map_err(|e| format!("Get SEL Info failed: {e:?}"))?;
    if !info.supported_cmds.contains(&SelCommand::Delete) {
        return Err("this BMC does not advertise per-entry SEL deletion".to_string());
    }
    if !yes && !confirm(&format!("Delete SEL entry 0x{:04X}?", record.value())) {
        println!("Aborted.");
        return Ok(());
    }

    let reservation = if info.supported_cmds.contains(&SelCommand::Reserve) {
        conn.send_recv(ReserveSel)
            .map_err(|e| format!("Reserve SEL failed: {e:?}"))?
            .get()
    } else {
        0
    };
    let mut data = Vec::with_capacity(4);
    data.extend_from_slice(&reservation.to_le_bytes());
    data.extend_from_slice(&record.value().to_le_bytes());
    let response = conn
        .send_raw(NetFn::Storage, 0x46, data)
        .map_err(|e| format!("Delete SEL Entry failed: {e}"))?;
    if response.cc() != 0 {
        return Err(format!(
            "Delete SEL Entry rejected: completion code 0x{:02X}",
            response.cc()
        ));
    }
    let &[lo, hi, ..] = response.data() else {
        return Err("Delete SEL Entry returned no record ID".into());
    };
    let deleted = u16::from_le_bytes([lo, hi]);
    if deleted != record_id {
        return Err(format!(
            "Delete SEL Entry confirmed 0x{deleted:04X}, requested 0x{record_id:04X}"
        ));
    }
    println!(
        "{} entry 0x{:04X} deleted",
        ui::green("OK:"),
        record.value()
    );
    Ok(())
}

pub struct HealthSummary {
    pub entries: u16,
    pub overflow: bool,
    pub critical: usize,
    pub recent_critical: Vec<String>,
}

/// Read a compact SEL health summary for the top-level `status` command.
pub fn health_summary(conn: &mut Conn, recent_limit: usize) -> Result<HealthSummary, String> {
    let info = conn
        .send_recv(GetSelInfo)
        .map_err(|e| format!("Get SEL Info failed: {e:?}"))?;
    let (entries, wire) = if info.entries == 0 {
        (Vec::new(), WireRecords::default())
    } else {
        read_entries(conn)?
    };
    let manufacturer_id = bmc_manufacturer_id(conn);
    let decode_fujitsu_oem = manufacturer_id.is_some_and(fujitsu::is_fujitsu_manufacturer);
    let decoded = decode_oem_entries(conn, &entries, decode_fujitsu_oem);
    let (critical, recent_critical) =
        summarize_entries(&entries, &decoded, manufacturer_id, &wire, recent_limit);
    Ok(HealthSummary {
        entries: info.entries,
        overflow: info.overflow,
        critical,
        recent_critical,
    })
}

fn summarize_entries(
    entries: &[Entry],
    decoded: &OemDecodedEntries,
    manufacturer_id: Option<u32>,
    wire: &WireRecords,
    recent_limit: usize,
) -> (usize, Vec<String>) {
    let is_critical = |entry: &Entry| {
        displayed_severity(entry, decoded, manufacturer_id) == SelSeverity::Critical
    };
    let critical = entries.iter().filter(|entry| is_critical(entry)).count();
    let mut recent_critical = entries
        .iter()
        .rev()
        .filter(|entry| is_critical(entry))
        .take(recent_limit)
        .map(|entry| {
            let id = entry_id(entry).value();
            let desc = match decoded.get(&id) {
                Some(oem) if oem.css => format!("{} (CSS component)", oem.text),
                Some(oem) => oem.text.clone(),
                None => entry_row_description(entry, manufacturer_id, wire.event_data(id)),
            };
            format!(
                "0x{:04X}  {}  {}",
                id,
                // Keep the column aligned when one record of several is
                // untimestamped, rather than shifting the description left.
                wire.timestamp_text(id),
                desc
            )
        })
        .collect::<Vec<_>>();
    recent_critical.reverse();
    (critical, recent_critical)
}

/// Render raw OEM SEL bytes as `hex  |ascii|`.
///
/// The IPMI spec defines no structure for OEM record payloads (record types
/// 0xC0–0xFF), so the bytes are vendor-specific and can't be decoded
/// generically. Dumping hex alongside a printable-ASCII gutter is the most
/// useful vendor-agnostic view: many BMCs pack short text (e.g. panic context
/// appended to an OS critical-stop event) into these records.
fn oem_dump(data: &[u8]) -> String {
    let hex = data
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    let ascii: String = data
        .iter()
        .map(|&b| {
            if (0x20..0x7F).contains(&b) {
                b as char
            } else {
                '.'
            }
        })
        .collect();
    format!("{hex}  |{ascii}|")
}

/// Display wrapper that delegates to `Entry::event_description`.
struct Desc<'a>(&'a Entry);

impl fmt::Display for Desc<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.event_description(f)
    }
}

/// Best-effort removal of the trailing reset escape so the plain-width estimate
/// for colored cells stays close to reality. `ui::dim` is the only colorizer we
/// feed through `Cell::colored` here, and width over-estimates are harmless.
fn strip(s: &str) -> String {
    s.replace("\x1b[2m", "").replace("\x1b[0m", "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipmi_rs::connection::Channel;
    use ipmi_rs::storage::sdr::EventData;
    use ipmi_rs::storage::sel::{EventGenerator, EventMessageRevision};

    fn oem(id: u16, data: [u8; 13]) -> Entry {
        Entry::OemNotTimestamped {
            record_id: RecordId::new(id).expect("valid record id"),
            ty: 0xF0,
            data,
        }
    }

    #[test]
    fn reassembles_license_message() {
        // Exact bytes captured from the BMC SEL.
        let entries = vec![
            oem(0x00FE, *b"\x20\x00License exp"),
            oem(0x00FF, *b"\x20\x01ired, shutt"),
            oem(0x0100, *b"\x20\x02ing down\x00\x00\x00"),
        ];
        let g = oem_text_group(&entries).expect("should group");
        assert_eq!(g.count, 3);
        assert_eq!(g.ty, 0xF0);
        assert_eq!(g.first_id.value(), 0x00FE);
        assert_eq!(g.text, "License expired, shutting down");
    }

    #[test]
    fn requires_sequence_to_start_at_zero() {
        let entries = vec![oem(0x0001, *b"\x20\x01ired, shutt")];
        assert!(oem_text_group(&entries).is_none());
    }

    #[test]
    fn rejects_binary_payload() {
        let entries = vec![oem(
            0x0001,
            [0x20, 0x00, 0xDE, 0xAD, 0xBE, 0xEF, 1, 2, 3, 4, 5, 6, 7],
        )];
        assert!(oem_text_group(&entries).is_none());
    }

    #[test]
    fn stops_at_sequence_gap() {
        // seq 0 then seq 2 — only the first chunk should be consumed.
        let entries = vec![
            oem(0x0001, *b"\x20\x00abcdefghijk"),
            oem(0x0002, *b"\x20\x02xxxxxxxxxxx"),
        ];
        let g = oem_text_group(&entries).expect("first chunk groups alone");
        assert_eq!(g.count, 1);
        assert_eq!(g.text, "abcdefghijk");
    }

    fn sensor_event(
        sensor_type: u8,
        direction: EventDirection,
        event_type: u8,
        offset: u8,
    ) -> Entry {
        let mut entry = system_event(direction, event_type, offset);
        if let Entry::System {
            sensor_type: ty, ..
        } = &mut entry
        {
            *ty = sensor_type;
        }
        entry
    }

    fn system_event(direction: EventDirection, event_type: u8, offset: u8) -> Entry {
        Entry::System {
            record_id: RecordId::new(1).expect("valid record id"),
            timestamp: 1_700_000_000.into(),
            generator_id: EventGenerator::SoftwareId {
                software_id: 1,
                channel_number: Channel::Primary,
            },
            event_message_format: EventMessageRevision::V2_0,
            sensor_type: 0x01,
            sensor_number: 1,
            event_direction: direction,
            event_type,
            event_data: EventData::parse(&[offset, 0xFF, 0xFF]),
        }
    }

    #[test]
    fn infers_threshold_severity() {
        assert_eq!(
            entry_severity(&system_event(EventDirection::Assert, 0x01, 0)),
            SelSeverity::Warning
        );
        assert_eq!(
            entry_severity(&system_event(EventDirection::Assert, 0x01, 2)),
            SelSeverity::Critical
        );
        assert_eq!(
            entry_severity(&system_event(EventDirection::Deassert, 0x01, 2)),
            SelSeverity::Normal
        );
    }

    #[test]
    fn decodes_standard_system_firmware_progress_extension() {
        let mut starting_os = system_event(EventDirection::Assert, 0x6F, 0x02);
        // Selector bits have already been normalized by read_entries: Data 2
        // is a sensor-specific extension and carries progress code 0x13.
        if let Entry::System {
            sensor_type,
            event_data,
            ..
        } = &mut starting_os
        {
            *sensor_type = 0x0F;
            *event_data = EventData::parse(&[0x32, 0x13, 0xFF]);
        }
        assert_eq!(
            entry_description(&starting_os),
            "Starting operating system boot process"
        );
        assert_eq!(entry_severity(&starting_os), SelSeverity::Normal);

        if let Entry::System { event_data, .. } = &mut starting_os {
            *event_data = EventData::parse(&[0x32, 0x00, 0xFF]);
        }
        assert_eq!(
            entry_description(&starting_os),
            "Firmware progress checkpoint (detail not supplied by firmware)"
        );
    }

    #[test]
    fn distinguishes_power_down_assertion_and_clear() {
        let mut asserted = system_event(EventDirection::Assert, 0x6F, 0x00);
        if let Entry::System { sensor_type, .. } = &mut asserted {
            *sensor_type = 0x09;
        }
        let mut cleared = asserted.clone();
        if let Entry::System {
            event_direction, ..
        } = &mut cleared
        {
            *event_direction = EventDirection::Deassert;
        }

        assert_eq!(
            entry_description(&asserted),
            "Power off / power down initiated"
        );
        assert_eq!(
            entry_description(&cleared),
            "Power off / power down condition cleared"
        );
        assert_eq!(entry_severity(&asserted), SelSeverity::Normal);
        assert_eq!(entry_severity(&cleared), SelSeverity::Normal);
    }

    #[test]
    fn normalizes_ipmi_event_data_selector_bit_order() {
        assert_eq!(swap_event_data_selectors(0xC2), 0x32);
        assert_eq!(swap_event_data_selectors(0x32), 0xC2);
        assert_eq!(swap_event_data_selectors(0xA0), 0xA0);
    }

    #[test]
    fn selects_only_oem_defined_system_events_for_firmware_decoding() {
        let standard = system_event(EventDirection::Assert, 0x6F, 0);
        assert!(!should_decode_oem(&standard));

        let mut oem_sensor = system_event(EventDirection::Assert, 0x6F, 0);
        let Entry::System { sensor_type, .. } = &mut oem_sensor else {
            unreachable!();
        };
        *sensor_type = 0xE1;
        assert!(should_decode_oem(&oem_sensor));

        let oem_event = system_event(EventDirection::Assert, 0x7F, 6);
        assert!(should_decode_oem(&oem_event));
    }

    #[test]
    fn uses_fujitsu_firmware_severity_when_available() {
        let entry = system_event(EventDirection::Assert, 0x7F, 6);
        let mut decoded = OemDecodedEntries::new();
        decoded.insert(
            1,
            fujitsu::DecodedSelEntry {
                record_id: 1,
                record_type: 2,
                timestamp: 1_700_000_000,
                severity: fujitsu::Severity::Informational,
                css: false,
                text: "BBU relearn required".to_string(),
            },
        );
        assert_eq!(
            displayed_severity(&entry, &decoded, None),
            SelSeverity::Normal
        );
    }

    #[test]
    fn decodes_dell_oem_diagnostic_companion_without_link_tuning_guess() {
        let mut entry = system_event(EventDirection::Assert, 0x72, 0x02);
        if let Entry::System {
            sensor_type,
            event_data,
            ..
        } = &mut entry
        {
            *sensor_type = 0xC1;
            *event_data = EventData::parse(&[0xA2, 0x02, 0x00]);
        }

        let description = dell_oem_diagnostic_description(&entry, Some(0x0002A2)).unwrap();
        assert_eq!(
            description,
            "Dell OEM diagnostic data (additional context for hardware failure; data 02 00)"
        );
        assert_eq!(
            displayed_severity(&entry, &OemDecodedEntries::new(), Some(0x0002A2)),
            SelSeverity::Normal
        );
        assert!(dell_oem_diagnostic_description(&entry, None).is_none());
        assert!(dell_oem_diagnostic_description(&entry, Some(40)).is_none());
        assert!(dell_oem_diagnostic_description(&entry, Some(0x000157)).is_none());
    }

    #[test]
    fn preserves_undecoded_event_context_without_guessing_severity() {
        let entry = system_event(EventDirection::Assert, 0x6F, 0x0E);
        assert_eq!(entry_severity(&entry), SelSeverity::Unknown);
        let description = display_entry_description(&entry, None);
        assert!(description.contains("asserted sensor-specific event"));
        assert!(description.contains("offset 0x0E"));
    }

    /// Decode a 16-byte SEL record the way `read_entries` does.
    fn cisco_record(raw: &str) -> (Entry, [u8; 3]) {
        let mut bytes = [0u8; 16];
        for (i, byte) in raw.split(' ').enumerate() {
            bytes[i] = u8::from_str_radix(byte, 16).expect("hex byte");
        }
        assert_eq!(bytes[2], 0x02, "documented records are all SEL type 02h");
        let event_data = [bytes[13], bytes[14], bytes[15]];
        bytes[13] = swap_event_data_selectors(bytes[13]);
        (Entry::parse(&bytes).expect("valid record"), event_data)
    }

    /// Every SEL record Cisco prints in "SEL Record Examples" in the *UCS
    /// Faults and Error Messages Reference Guide*, checked against the
    /// translation Cisco prints beside it. This is the only vendor-published
    /// ground truth for how a real CIMC renders its own log, so it pins the
    /// whole path: offset decoding, assert/deassert direction, and severity.
    #[test]
    fn matches_cisco_documented_sel_record_examples() {
        use SelSeverity::{Critical, Normal};
        let cisco = Some(0x00168B);
        // (record, Cisco's translation, severity we infer for it)
        let documented = [
            // Device presence changes, shown as a boot-up sequence.
            (
                "54 01 02 3c 0c 00 00 01 00 04 12 83 6f 01 ff 00",
                "OEM System Boot Event",
                Normal,
            ),
            (
                "55 01 02 3d 0c 00 00 20 00 04 25 53 08 01 ff ff",
                "Device Inserted / Device Present",
                Normal,
            ),
            (
                "56 01 02 54 0c 00 00 20 00 04 25 52 08 00 ff ff",
                "Device Removed / Device Absent",
                Normal,
            ),
            // LED colour changes.
            (
                "34 05 02 2f 00 00 00 20 00 04 24 56 7f 00 04 10",
                "LED is off",
                Normal,
            ),
            (
                "35 05 02 30 00 00 00 20 00 04 24 56 7f 07 04 10",
                "LED color is red",
                Normal,
            ),
            (
                "36 05 02 30 00 00 00 20 00 04 24 58 7f 00 04 10",
                "LED is off",
                Normal,
            ),
            (
                "37 05 02 31 00 00 00 20 00 04 24 58 7f 04 04 10",
                "LED color is green",
                Normal,
            ),
            (
                "39 05 02 32 00 00 00 20 00 04 24 5a 7f 05 04 10",
                "LED color is amber",
                Normal,
            ),
            // Voltage threshold crossing and its recovery.
            (
                "7b 09 02 3d 19 00 00 20 00 04 02 00 01 52 b5 b7",
                "Lower Critical - going low",
                Critical,
            ),
            (
                "8d 09 02 5b 19 00 00 20 00 04 02 00 81 52 bc b7",
                "Lower Critical - going low",
                Normal,
            ),
            // Thermal trip limits, on a chip set and on a processor sensor.
            (
                "00 02 02 2b 00 00 00 20 00 04 19 18 05 00 ff ff",
                "Limit Not Exceeded",
                Normal,
            ),
            (
                "12 02 02 31 00 00 00 20 00 04 07 19 05 00 ff ff",
                "Limit Not Exceeded",
                Normal,
            ),
        ];

        for (raw, expected, expected_severity) in documented {
            let (entry, event_data) = cisco_record(raw);
            assert_eq!(
                entry_row_description(&entry, cisco, Some(event_data)),
                expected,
                "record {raw}"
            );
            assert_eq!(
                displayed_severity(&entry, &OemDecodedEntries::new(), cisco),
                expected_severity,
                "record {raw}"
            );
        }
    }

    #[test]
    fn decodes_cisco_led_indications() {
        let cisco = Some(0x00168B);
        let decoded = OemDecodedEntries::new();

        // The exact records Cisco documents beside CIMC's own translation.
        for (offset, expected) in [
            (0x00, "LED is off"),
            (0x04, "LED color is green"),
            (0x05, "LED color is amber"),
            (0x07, "LED color is red"),
        ] {
            let entry = sensor_event(0x24, EventDirection::Assert, 0x7F, offset);
            assert_eq!(vendor_description(&entry, cisco).as_deref(), Some(expected));
        }

        // A PSU fault flips a status LED from green to amber in one second:
        // assert 05h, deassert 04h. Neither half is a fault in its own right —
        // the sensor that detected it logs that separately.
        let to_amber = sensor_event(0x24, EventDirection::Assert, 0x7F, 0x05);
        let left_green = sensor_event(0x24, EventDirection::Deassert, 0x7F, 0x04);
        assert_eq!(
            vendor_description(&left_green, cisco).as_deref(),
            Some("LED color is no longer green")
        );
        for entry in [&to_amber, &left_green] {
            assert_eq!(
                displayed_severity(entry, &decoded, cisco),
                SelSeverity::Normal
            );
        }

        // Undocumented offsets stay undecoded, as does the same record on a
        // BMC that is not Cisco's.
        let unknown_offset = sensor_event(0x24, EventDirection::Assert, 0x7F, 0x03);
        assert!(vendor_description(&unknown_offset, cisco).is_none());
        assert!(vendor_description(&to_amber, Some(0x002A7C)).is_none());
        assert!(vendor_description(&to_amber, None).is_none());
        assert_eq!(
            displayed_severity(&to_amber, &decoded, None),
            SelSeverity::Unknown
        );
    }

    #[test]
    fn shows_wire_event_data_for_oem_records() {
        // An OEM event type with the data-2/data-3 selectors left at 00b: the
        // parsed form drops both payload bytes, so only the wire bytes can show
        // what the BMC actually reported.
        let entry = sensor_event(0xDC, EventDirection::Assert, 0x74, 0x07);
        let parsed_only = display_entry_description(&entry, None);
        assert_eq!(parsed_only, "asserted OEM event (type 0x74, offset 0x07)");

        let description = display_entry_description(&entry, Some([0x07, 0x12, 0xA0]));
        assert_eq!(
            description,
            "asserted OEM event (type 0x74, offset 0x07; data 07 12 A0)"
        );
    }

    #[test]
    fn classifies_running_and_oem_crash_text() {
        assert_eq!(
            severity_from_description("transition to Running"),
            Some(SelSeverity::Normal)
        );
        assert_eq!(
            severity_from_description("softlockup: hung tasks"),
            Some(SelSeverity::Critical)
        );
        assert_eq!(severity_from_description("vendor state 42"), None);
    }

    #[test]
    fn reads_predictive_failure_from_the_offset_not_the_word_failure() {
        // Generic event type 04h names the *cleared* state at offset 00h, so
        // the rendered text is "Predictive Failure deasserted" on a record that
        // reports a recovery. Keyword matching used to call that critical.
        let cleared = sensor_event(0x08, EventDirection::Assert, 0x04, 0x00);
        assert_eq!(entry_description(&cleared), "Predictive Failure deasserted");
        assert_eq!(entry_severity(&cleared), SelSeverity::Normal);

        let raised = sensor_event(0x08, EventDirection::Assert, 0x04, 0x01);
        assert_eq!(entry_description(&raised), "Predictive Failure asserted");
        assert_eq!(entry_severity(&raised), SelSeverity::Warning);
    }

    #[test]
    fn classifies_power_supply_presence_and_input_faults() {
        // "Presence detected" is healthy but does not contain the word
        // "present"; "input out-of-range, but present" does, and is a fault.
        let present = sensor_event(0x08, EventDirection::Assert, 0x6F, 0x00);
        assert_eq!(entry_description(&present), "Presence detected");
        assert_eq!(entry_severity(&present), SelSeverity::Normal);

        let out_of_range = sensor_event(0x08, EventDirection::Assert, 0x6F, 0x05);
        assert_eq!(
            entry_description(&out_of_range),
            "Power Supply input out-of-range, but present"
        );
        assert_eq!(entry_severity(&out_of_range), SelSeverity::Warning);

        let input_lost = sensor_event(0x08, EventDirection::Assert, 0x6F, 0x03);
        assert_eq!(entry_severity(&input_lost), SelSeverity::Critical);

        // The supply recovering from a fault state is a recovery, not a fault.
        let recovered = sensor_event(0x08, EventDirection::Deassert, 0x6F, 0x05);
        assert_eq!(entry_severity(&recovered), SelSeverity::Normal);
    }

    #[test]
    fn treats_entity_presence_transitions_as_inventory() {
        // BMC restarts re-report every entity and BIOS POST-complete pins drop
        // on every reset, in either the generic 08h or sensor-specific form.
        for event_type in [0x08, 0x6F] {
            for offset in [0x00, 0x01] {
                let entry = sensor_event(0x25, EventDirection::Assert, event_type, offset);
                assert_eq!(
                    entry_severity(&entry),
                    SelSeverity::Normal,
                    "entity presence {event_type:#04X}/{offset:#04X}"
                );
            }
        }
        let disabled = sensor_event(0x25, EventDirection::Assert, 0x6F, 0x02);
        assert_eq!(entry_severity(&disabled), SelSeverity::Warning);
    }

    #[test]
    fn treats_boot_and_clock_system_events_as_informational() {
        for offset in [0x00, 0x01, 0x03, 0x05] {
            let entry = sensor_event(0x12, EventDirection::Assert, 0x6F, offset);
            assert_eq!(
                entry_severity(&entry),
                SelSeverity::Normal,
                "system event offset {offset:#04X}"
            );
        }
        let hardware_failure = sensor_event(0x12, EventDirection::Assert, 0x6F, 0x02);
        assert_eq!(entry_severity(&hardware_failure), SelSeverity::Critical);
    }

    #[test]
    fn refuses_to_guess_severity_for_ambiguous_or_oem_discrete_events() {
        // Generic 03h "State Asserted"/"State Deasserted" means whatever the
        // sensor decides: a PWRGD pin asserted is healthy, a fault pin is not.
        for offset in [0x00, 0x01] {
            let entry = sensor_event(0x08, EventDirection::Assert, 0x03, offset);
            assert_eq!(entry_severity(&entry), SelSeverity::Unknown);
        }

        // OEM event types carry no defined offsets, so both directions are
        // equally undecodable — the direction alone must not imply recovery.
        let asserted = sensor_event(0xDC, EventDirection::Assert, 0x74, 0x07);
        let deasserted = sensor_event(0xDC, EventDirection::Deassert, 0x74, 0x03);
        assert_eq!(entry_severity(&asserted), SelSeverity::Unknown);
        assert_eq!(entry_severity(&deasserted), SelSeverity::Unknown);
    }

    #[test]
    fn keyword_fallback_no_longer_confuses_presence_with_present() {
        assert_eq!(
            severity_from_description("presence detected"),
            Some(SelSeverity::Normal)
        );
        assert_eq!(
            severity_from_description("power supply input out-of-range, but present"),
            Some(SelSeverity::Warning)
        );
    }

    #[test]
    fn sensor_names_are_scoped_to_the_generator_and_shared_number() {
        let mut names = SensorNames::default();
        let mut wire = WireRecords::default();
        let entry = parse_sel_record(
            [1, 0, 2, 0, 0, 0, 0, 0x20, 0x32, 4, 1, 7, 1, 0, 0xff, 0xff],
            &mut wire,
        );
        let key = SensorKey::parse(&[0x20, 0x32, 7]).unwrap();
        let address = SensorAddress::from(key);
        names.insert(address, 1, "First".into());
        names.insert(
            SensorAddress {
                owner: 0x22,
                ..address
            },
            1,
            "Second".into(),
        );
        names.insert(
            SensorAddress {
                channel: 0,
                ..address
            },
            1,
            "Other channel".into(),
        );
        names.insert(SensorAddress { lun: 0, ..address }, 1, "Other LUN".into());
        assert!(entry_sensor(&entry, &names, &wire).starts_with("First"));
        // Type fallback is safe only for a unique name at this address.
        assert_eq!(names.get(address, 0xdc), Some("First"));
        names.insert(address, 4, "Fan 7".into());
        assert_eq!(names.get(address, 0xdc), None);
        assert_eq!(names.get(address, 4), Some("Fan 7"));
        names.insert(address, 1, "Conflicting".into());
        assert_eq!(names.get(address, 1), None);
        assert!(!entry_sensor(&entry, &names, &wire).contains("First"));
    }

    #[test]
    fn preserves_special_and_oem_timestamps() {
        let mut wire = WireRecords::default();
        for kind in [2, 0xc0, 0xdf] {
            for seconds in [0u32, 17, 0x2000_0000, 0x2000_0001, 1_700_000_000, u32::MAX] {
                let mut raw = [1, 0, kind, 0, 0, 0, 0, 0x20, 0, 4, 8, 1, 0x6f, 1, 255, 255];
                raw[3..7].copy_from_slice(&seconds.to_le_bytes());
                parse_sel_record(raw, &mut wire);
                assert_eq!(wire.timestamp(1), Some(BmcTime::from(seconds)));
            }
        }
        parse_sel_record(
            [1, 0, 0xe0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &mut wire,
        );
        assert_eq!(wire.timestamp(1), None);
    }

    #[test]
    fn calendar_filter_converts_the_bounds_and_excludes_undated_events() {
        let mut wire = WireRecords::default();
        let utc = parse_time("2023-11-14T22:13:20Z").unwrap();
        let local = (utc + 7200) as u32;
        let entries = [local - 1, local, local + 1, 0, 17, 0x2000_0000, u32::MAX]
            .into_iter()
            .enumerate()
            .map(|(index, seconds)| {
                let mut raw = [
                    index as u8 + 1,
                    0,
                    2,
                    0,
                    0,
                    0,
                    0,
                    0x20,
                    0,
                    4,
                    8,
                    10,
                    0x6f,
                    1,
                    255,
                    255,
                ];
                raw[3..7].copy_from_slice(&seconds.to_le_bytes());
                parse_sel_record(raw, &mut wire)
            })
            .collect::<Vec<_>>();
        crate::conn::mock::run(&[(&[10, 0x5c], &[0, 120, 0])], |conn| {
            assert_eq!(wire.local_bounds(conn, None, None, false), (None, None));
            let (since, until) = wire.local_bounds(conn, Some(utc), Some(utc), false);
            let render = RenderContext {
                wire: &wire,
                decoded: &OemDecodedEntries::new(),
                manufacturer_id: None,
                args: &SelArgs::default(),
                names: &SensorNames::default(),
                since,
                until,
            };
            let hits = entries
                .iter()
                .filter(|e| matches_entry(e, &render))
                .map(|e| entry_id(e).value())
                .collect::<Vec<_>>();
            assert_eq!(hits, [2]);
            assert!(!matches_entry(
                entries.last().unwrap(),
                &RenderContext {
                    until: None,
                    ..render
                }
            ));
        });
    }

    #[test]
    fn converts_signed_sel_offsets_and_recognizes_unspecified() {
        for (minutes, seconds) in [
            (120i16, Some(7200)),
            (-480, Some(-28800)),
            (0x07ff, None),
            (-1441, None),
        ] {
            let [lo, hi] = minutes.to_le_bytes();
            crate::conn::mock::run(&[(&[10, 0x5c], &[0, lo, hi])], |conn| {
                assert_eq!(sel_offset_seconds(conn), seconds)
            });
        }
    }

    #[test]
    fn delete_requires_the_correct_acknowledgement() {
        for (reply, valid) in [
            (&[0, 0x23, 1][..], true),
            (&[0, 0x24, 1], false),
            (&[0], false),
        ] {
            crate::conn::mock::run(
                &[
                    (
                        &[10, 0x40],
                        &[0, 0x51, 1, 0, 0, 0x10, 0, 0, 0, 0, 255, 255, 255, 255, 0x0a],
                    ),
                    (&[10, 0x42], &[0, 0x34, 0x12]),
                    (&[10, 0x46, 0x34, 0x12, 0x23, 1], reply),
                ],
                |conn| assert_eq!(delete(conn, 0x123, true).is_ok(), valid),
            );
        }
    }

    #[test]
    fn parses_rfc3339_and_unix_times() {
        assert_eq!(parse_time("1700000000"), Ok(1_700_000_000));
        assert_eq!(parse_time("2023-11-14T22:13:20Z"), Ok(1_700_000_000));
        assert!(parse_time("last Tuesday").is_err());
    }

    #[test]
    fn groups_multipart_oem_text_before_filtering_and_limiting() {
        let entries = vec![
            system_event(EventDirection::Assert, 0x01, 2),
            oem(0x00FE, *b"\x20\x00Kernel pani"),
            oem(0x00FF, *b"\x20\x01c: fatal so"),
            oem(0x0100, *b"\x20\x02ftlockup\x00\x00\x00"),
        ];
        let wire = WireRecords::default();
        let decoded = OemDecodedEntries::new();
        let names = SensorNames::default();
        // `--severity critical` must retain the grouped kernel panic message,
        // and `--limit 1` must keep the full 3-chunk group as one logical row.
        let args = SelArgs {
            severity: Some(SelSeverity::Critical),
            limit: Some(1),
            ..SelArgs::default()
        };
        let render = RenderContext {
            wire: &wire,
            decoded: &decoded,
            manufacturer_id: None,
            args: &args,
            names: &names,
            since: None,
            until: None,
        };
        let items = collect_display_items(entries.clone(), &render);
        assert_eq!(items.len(), 1);
        assert!(matches!(
            &items[0],
            DisplayItem::OemText(OemText {
                count: 3,
                text,
                ..
            }) if text == "Kernel panic: fatal softlockup"
        ));

        // `--severity unknown` must not match a group whose text is critical.
        let unknown_args = SelArgs {
            severity: Some(SelSeverity::Unknown),
            ..SelArgs::default()
        };
        let unknown_render = RenderContext {
            args: &unknown_args,
            ..render
        };
        assert!(collect_display_items(entries.clone(), &unknown_render).is_empty());

        // `--sensor` matches against the reassembled text as well as the OEM label.
        let sensor_args = SelArgs {
            sensor: Some("softlockup".into()),
            ..SelArgs::default()
        };
        let sensor_render = RenderContext {
            args: &sensor_args,
            ..render
        };
        assert_eq!(collect_display_items(entries, &sensor_render).len(), 1);
    }

    #[test]
    fn status_summary_uses_vendor_decoded_severity_and_description() {
        let entry = system_event(EventDirection::Assert, 0x7F, 6);
        assert_eq!(entry_severity(&entry), SelSeverity::Unknown);

        let mut decoded = OemDecodedEntries::new();
        decoded.insert(
            1,
            fujitsu::DecodedSelEntry {
                record_id: 1,
                record_type: 2,
                timestamp: 1_700_000_000,
                severity: fujitsu::Severity::Critical,
                css: true,
                text: "DIMM 1A uncorrectable ECC error".to_string(),
            },
        );
        let mut wire = WireRecords::default();
        let mut raw = [1, 0, 2, 0, 0, 0, 0, 0x20, 0, 4, 1, 1, 0x7f, 6, 255, 255];
        raw[3..7].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        parse_sel_record(raw, &mut wire);
        let (critical, recent) = summarize_entries(&[entry], &decoded, Some(0x002880), &wire, 5);
        assert_eq!(critical, 1);
        assert_eq!(
            recent,
            vec!["0x0001  2023-11-14T22:13:20 (BMC local)  DIMM 1A uncorrectable ECC error (CSS component)"]
        );
    }

    #[test]
    fn detects_pagination_cycles_to_first_record_and_tolerates_malformed_records() {
        let mut seen = HashSet::new();
        assert_eq!(
            step_pagination(
                &mut seen,
                RecordId::FIRST,
                0x0001,
                RecordId::new(2).unwrap()
            ),
            Ok(true)
        );
        // A next pointer that wraps back to record 1 must be caught before
        // reading record 1 a second time.
        assert!(step_pagination(
            &mut seen,
            RecordId::new(2).unwrap(),
            0x0002,
            RecordId::new(1).unwrap()
        )
        .is_err());

        // A System Event record whose generator channel is the reserved 0x0C
        // still parses as a System Event after sanitizing the channel nibble.
        let mut wire = WireRecords::default();
        let reserved_channel = [
            0x01, 0x00, 0x02, 0x00, 0x67, 0x3D, 0x65, 0x20, 0xC0, 0x04, 0x08, 0x01, 0x6F, 0x03,
            0xFF, 0xFF,
        ];
        let parsed = parse_sel_record(reserved_channel, &mut wire);
        assert!(matches!(parsed, Entry::System { .. }));
        assert_eq!(entry_severity(&parsed), SelSeverity::Critical);

        // A record with a reserved record type (0x05) falls back to an OEM
        // dump instead of aborting the entire SEL read.
        let reserved_type = [0x02, 0x00, 0x05, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
        let fallback = parse_sel_record(reserved_type, &mut wire);
        assert!(matches!(
            fallback,
            Entry::OemNotTimestamped { ty: 0x05, .. }
        ));
    }
}
