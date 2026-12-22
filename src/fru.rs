//! Reading and parsing IPMI Platform Management FRU Information.
//!
//! FRU data is fetched with the Storage netfn "Get FRU Inventory Area Info"
//! (0x10) and "Read FRU Data" (0x11) commands, then decoded according to the
//! "Platform Management FRU Information Storage Definition".

use ipmi_rs::connection::{Address, Channel, LogicalUnit, NetFn, Response};

use crate::conn::Conn;

const NETFN_STORAGE: u8 = 0x0A;
const CMD_GET_FRU_AREA_INFO: u8 = 0x10;
const CMD_READ_FRU_DATA: u8 = 0x11;

/// Decoded contents of a single FRU device.
#[derive(Default)]
pub struct Fru {
    pub warnings: Vec<String>,
    pub chassis: ChassisInfo,
    pub board: BoardInfo,
    pub product: ProductInfo,
}

#[derive(Default)]
pub struct ChassisInfo {
    pub chassis_type: Option<String>,
    pub part_number: Option<String>,
    pub serial: Option<String>,
}

#[derive(Default)]
pub struct BoardInfo {
    pub mfg_date: Option<String>,
    pub manufacturer: Option<String>,
    pub product_name: Option<String>,
    pub serial: Option<String>,
    pub part_number: Option<String>,
}

#[derive(Default)]
pub struct ProductInfo {
    pub manufacturer: Option<String>,
    pub product_name: Option<String>,
    pub part_number: Option<String>,
    pub version: Option<String>,
    pub serial: Option<String>,
    pub asset_tag: Option<String>,
}

#[derive(Clone, Copy)]
pub struct FruTarget {
    pub address: Address,
    pub channel: Channel,
    pub lun: LogicalUnit,
}

impl Fru {
    /// True if no usable string fields were decoded.
    pub fn is_empty(&self) -> bool {
        let c = &self.chassis;
        let b = &self.board;
        let p = &self.product;
        c.chassis_type.is_none()
            && c.part_number.is_none()
            && c.serial.is_none()
            && b.mfg_date.is_none()
            && b.manufacturer.is_none()
            && b.product_name.is_none()
            && b.serial.is_none()
            && b.part_number.is_none()
            && p.manufacturer.is_none()
            && p.product_name.is_none()
            && p.version.is_none()
            && p.serial.is_none()
            && p.part_number.is_none()
            && p.asset_tag.is_none()
    }
}

pub fn read_raw_at(
    conn: &mut Conn,
    fru_id: u8,
    target: Option<FruTarget>,
) -> Result<Vec<u8>, String> {
    let (size, access_unit) = area_size(conn, fru_id, target)?;
    if size == 0 {
        return Err("FRU area reports zero size".to_string());
    }
    read_range(conn, fru_id, 0, size, access_unit, target)
}

/// Read only the standard FRU areas referenced by the common header.
///
/// Vendor FRUs can expose very large raw address spaces while keeping their
/// standard product/board/chassis data in a few short areas. Inventory display
/// should not download the unused space; raw export deliberately still does.
pub fn read_decoded_at(
    conn: &mut Conn,
    fru_id: u8,
    target: Option<FruTarget>,
) -> Result<Fru, String> {
    let (size, access_unit) = area_size(conn, fru_id, target)?;
    read_standard_areas(size, |offset, length| {
        read_range(conn, fru_id, offset, length, access_unit, target)
    })
}

/// Get the size of a FRU inventory area, in bytes.
fn area_size(
    conn: &mut Conn,
    fru_id: u8,
    target: Option<FruTarget>,
) -> Result<(usize, usize), String> {
    if fru_id == 0xff {
        return Err("FRU device ID 255 is reserved".into());
    }
    let resp = send(conn, target, CMD_GET_FRU_AREA_INFO, vec![fru_id])
        .map_err(|e| format!("Get FRU Area Info failed: {e}"))?;
    if resp.cc() != 0 {
        return Err(format!(
            "Get FRU Area Info: completion code 0x{:02X}",
            resp.cc()
        ));
    }
    let data = resp.data();
    if data.len() < 3 {
        return Err("Get FRU Area Info: short response".to_string());
    }
    let units = if data[2] & 0x01 != 0 { 2 } else { 1 };
    Ok((u16::from_le_bytes([data[0], data[1]]) as usize, units))
}

/// Read a byte range from a FRU area in bounded chunks.
fn read_range(
    conn: &mut Conn,
    fru_id: u8,
    start: usize,
    length: usize,
    access_unit: usize,
    target: Option<FruTarget>,
) -> Result<Vec<u8>, String> {
    // Keep reads within conservative IPMB response-size limits. Sparse reads,
    // rather than a larger chunk, provide the significant latency reduction.
    const CHUNK: usize = 16;
    let access_unit = access_unit.max(1);
    if !start.is_multiple_of(access_unit) {
        return Err(format!(
            "FRU read offset {start} is not aligned to {access_unit}-byte access unit"
        ));
    }
    let mut out = Vec::with_capacity(length);
    let mut offset = start;
    let end = start.saturating_add(length);

    while offset < end {
        let req = fru_read_request(fru_id, offset, end - offset, access_unit, CHUNK);
        let requested = req[3];
        let resp = send(conn, target, CMD_READ_FRU_DATA, req)
            .map_err(|e| format!("Read FRU Data failed at offset {offset}: {e}"))?;
        if resp.cc() != 0 {
            return Err(format!(
                "Read FRU Data at offset {offset}: completion code 0x{:02X}",
                resp.cc()
            ));
        }
        let bytes = fru_returned_bytes(resp.data(), access_unit, requested)
            .map_err(|e| format!("Read FRU Data at offset {offset}: {e}"))?;
        let take = bytes.len().min(end - offset);
        out.extend_from_slice(&bytes[..take]);
        offset += take;
    }

    Ok(out)
}

/// Build a Read FRU Data request payload.
///
/// Scale the byte offset and request size to the device's access unit.
fn fru_read_request(
    fru_id: u8,
    offset: usize,
    remaining_bytes: usize,
    access_unit: usize,
    max_chunk_bytes: usize,
) -> Vec<u8> {
    let access_unit = access_unit.max(1);
    let max_units = (max_chunk_bytes / access_unit).max(1);
    let want_units = remaining_bytes.div_ceil(access_unit).min(max_units) as u8;
    let off = (offset / access_unit) as u16;
    vec![fru_id, (off & 0xFF) as u8, (off >> 8) as u8, want_units]
}

/// The returned count must describe complete access units. A controller can
/// return fewer units than requested, but must make progress on every read.
fn fru_returned_bytes(data: &[u8], unit: usize, requested: u8) -> Result<&[u8], String> {
    let Some((&count, payload)) = data.split_first() else {
        return Err("missing count".into());
    };
    if count == 0 || count > requested {
        return Err(format!(
            "invalid count {count} for {requested} requested units"
        ));
    }
    let length = usize::from(count) * unit;
    payload
        .get(..length)
        .ok_or_else(|| format!("short response ({} of {length} bytes)", payload.len()))
}

fn send(
    conn: &mut Conn,
    target: Option<FruTarget>,
    command: u8,
    data: Vec<u8>,
) -> std::io::Result<Response> {
    match target {
        Some(target) => conn.send_raw_to(
            NetFn::from(NETFN_STORAGE),
            command,
            data,
            target.address,
            target.channel,
            target.lun,
        ),
        None => conn.send_raw(NetFn::from(NETFN_STORAGE), command, data),
    }
}

/// The same validation applies to a raw export and a sparse device read.
pub fn parse_image(data: &[u8]) -> Result<Fru, String> {
    read_standard_areas(data.len(), |start, len| {
        data.get(start..start + len)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "short FRU image".into())
    })
}

fn validate(data: &[u8]) -> Result<(), String> {
    if data.first() != Some(&1) {
        return Err("unsupported format version".into());
    }
    if data.iter().copied().fold(0u8, u8::wrapping_add) != 0 {
        return Err("checksum mismatch".into());
    }
    Ok(())
}

fn read_standard_areas(
    size: usize,
    mut read: impl FnMut(usize, usize) -> Result<Vec<u8>, String>,
) -> Result<Fru, String> {
    if size < 8 {
        return Err(format!("FRU area is too small ({size} bytes)"));
    }
    let header: [u8; 8] = read(0, 8)?
        .try_into()
        .map_err(|_| "short FRU common header")?;
    validate(&header).map_err(|e| format!("FRU common header: {e}"))?;
    let mut fru = Fru::default();
    for (index, name) in [(2, "chassis"), (3, "board"), (4, "product")] {
        let block = header[index];
        if block == 0 {
            continue;
        }
        let result =
            read_area(block, &header[1..=5], size, &mut read).and_then(|data| match index {
                2 => parse_chassis(&data).map(|info| fru.chassis = info),
                3 => parse_board(&data).map(|info| fru.board = info),
                4 => parse_product(&data).map(|info| fru.product = info),
                _ => unreachable!(),
            });
        // A damaged area should not prevent display of independent, valid areas.
        if let Err(e) = result {
            fru.warnings.push(format!("FRU {name} area: {e}"));
        }
    }
    Ok(fru)
}

/// Bound the read by the next area (including internal-use and multirecord)
/// or device end. Only expose the bytes preceding the verified checksum.
fn read_area(
    block: u8,
    offsets: &[u8],
    size: usize,
    read: &mut impl FnMut(usize, usize) -> Result<Vec<u8>, String>,
) -> Result<Vec<u8>, String> {
    let start = usize::from(block) * 8;
    let limit = offsets
        .iter()
        .filter(|&&v| v > block)
        .fold(size, |limit, &v| limit.min(usize::from(v) * 8));
    if start + 2 > limit || offsets.iter().filter(|&&v| v == block).count() > 1 {
        return Err("invalid or duplicate area offset".into());
    }
    let prefix: [u8; 2] = read(start, 2)?
        .try_into()
        .map_err(|_| "short area header")?;
    let length = usize::from(prefix[1]) * 8;
    if length == 0 || start + length > limit {
        return Err("area length exceeds boundary or is zero".into());
    }
    let mut area = read(start, length)?;
    if area.len() != length || !area.starts_with(&prefix) {
        return Err("incomplete or changed area".into());
    }
    validate(&area)?;
    area.pop();
    Ok(area)
}

fn parse_chassis(area: &[u8]) -> Result<ChassisInfo, String> {
    let [part_number, serial] = fields(&area[3..], 0, &[])?;
    let code = area[2];
    let mut ty = chassis_type_name(code)
        .map(String::from)
        .unwrap_or_else(|| format!("Unknown (0x{code:02X})"));
    if matches!(code, 0x01 | 0x02) {
        ty.push_str(&crate::ui::dim(" — not set by vendor"));
    }
    Ok(ChassisInfo {
        chassis_type: Some(ty),
        part_number,
        serial,
    })
}

fn parse_board(area: &[u8]) -> Result<BoardInfo, String> {
    let minutes = u32::from_le_bytes([area[3], area[4], area[5], 0]);
    // Board serial number and FRU file ID are always encoded as English.
    let [manufacturer, product_name, serial, part_number, _] =
        fields(&area[6..], area[2], &[2, 4])?;
    Ok(BoardInfo {
        mfg_date: format_mfg_date(minutes),
        manufacturer,
        product_name,
        serial,
        part_number,
    })
}

fn parse_product(area: &[u8]) -> Result<ProductInfo, String> {
    let [manufacturer, product_name, part_number, version, serial, asset_tag, _] =
        fields(&area[3..], area[2], &[4])?;
    Ok(ProductInfo {
        manufacturer,
        product_name,
        part_number,
        version,
        serial,
        asset_tag,
    })
}

/// Read the predefined fields, then validate the boundaries of any custom
/// fields up to the required C1h terminator (FRU §§5, 10–13).
fn fields<const N: usize>(
    mut data: &[u8],
    language: u8,
    english_fields: &[usize],
) -> Result<[Option<String>; N], String> {
    let mut out = std::array::from_fn(|_| None);
    let mut index = 0;
    while let Some((&tl, rest)) = data.split_first() {
        if tl == 0xc1 {
            if index < N {
                return Err("missing predefined fields".into());
            }
            return Ok(out);
        }
        let (bytes, tail) = rest
            .split_at_checked(usize::from(tl & 0x3f))
            .ok_or("field extends past area")?;
        if let Some(field) = out.get_mut(index) {
            let unicode = !matches!(language, 0 | 25) && !english_fields.contains(&index);
            let decoded = match tl >> 6 {
                3 if unicode => {
                    let (pairs, remainder) = bytes.as_chunks::<2>();
                    if !remainder.is_empty() {
                        return Err("odd-length Unicode field".into());
                    }
                    let units = pairs.iter().copied().map(u16::from_le_bytes);
                    char::decode_utf16(units)
                        .collect::<Result<String, _>>()
                        .map_err(|_| "invalid Unicode field")?
                }
                3 => bytes.iter().copied().map(char::from).collect(),
                2 => decode_6bit_ascii(bytes),
                1 => decode_bcd_plus(bytes),
                _ => bytes
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            };
            let text = decoded.trim();
            *field = (!text.is_empty()).then(|| text.to_owned());
        }
        data = tail;
        index += 1;
    }
    Err("missing end-of-fields marker".into())
}

/// Decode 6-bit packed ASCII (4 characters per 3 bytes).
pub(crate) fn decode_6bit_ascii(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let packed = b0 | (b1 << 8) | (b2 << 16);
        let chars = match chunk.len() {
            1 => 1,
            2 => 2,
            _ => 4,
        };
        for i in 0..chars {
            let six = (packed >> (6 * i)) & 0x3F;
            out.push((0x20 + six as u8) as char);
        }
    }
    out
}

/// Decode BCD-plus encoding.
fn decode_bcd_plus(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        for nibble in [b >> 4, b & 0x0F] {
            let c = match nibble {
                0x0..=0x9 => (b'0' + nibble) as char,
                0xA => ' ',
                0xB => '-',
                0xC => '.',
                _ => continue,
            };
            out.push(c);
        }
    }
    out
}

/// FRU table 11-1 counts minutes from the start of 1996. Zero is unspecified.
fn format_mfg_date(minutes: u32) -> Option<String> {
    if minutes == 0 {
        return None;
    }
    let epoch = time::Date::from_calendar_date(1996, time::Month::January, 1).unwrap();
    let date = epoch.midnight() + time::Duration::minutes(i64::from(minutes));
    Some(format!(
        "{} {:02}:{:02}",
        date.date(),
        date.hour(),
        date.minute()
    ))
}

/// SMBIOS / FRU chassis type codes (subset of the common values).
///
/// Returns `None` for codes without a friendly name (including the SMBIOS
/// "Unknown" code 0x02); the caller renders those as `Unknown (0xNN)` so the
/// raw byte stays visible.
fn chassis_type_name(code: u8) -> Option<&'static str> {
    Some(match code {
        0x01 => "Other",
        0x03 => "Desktop",
        0x04 => "Low Profile Desktop",
        0x05 => "Pizza Box",
        0x06 => "Mini Tower",
        0x07 => "Tower",
        0x08 => "Portable",
        0x09 => "Laptop",
        0x0A => "Notebook",
        0x0D => "All in One",
        0x11 => "Main Server Chassis",
        0x12 => "Expansion Chassis",
        0x17 => "Rack Mount Chassis",
        0x1C => "Blade",
        0x1D => "Blade Enclosure",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checksum(data: &mut [u8]) {
        let (sum, body) = data.split_last_mut().unwrap();
        *sum = body.iter().copied().fold(0u8, u8::wrapping_sub);
    }

    fn sample() -> Vec<u8> {
        let mut image = vec![1, 0, 1, 0, 2, 0, 0, 0];
        checksum(&mut image);
        image.extend([1, 1, 0x17, 0, 0, 0xc1, 0, 0]);
        checksum(&mut image[8..]);
        image.extend([
            1, 3, 53, 0xc4, 0xe5, 0x65, 0x2c, 0x67, 0, 0, 0, 0xc4, b'S', b'N', b'4', b'2', 0, 0,
            0xc1,
        ]);
        image.resize(40, 0);
        checksum(&mut image[16..]);
        image
    }

    #[test]
    fn reads_only_referenced_standard_areas() {
        let mut image = sample();
        image.resize(0x4000, 0);
        let mut reads = vec![];
        let fru = read_standard_areas(image.len(), |start, len| {
            reads.push((start, len));
            Ok(image[start..start + len].to_vec())
        })
        .unwrap();
        assert_eq!(reads, [(0, 8), (8, 2), (8, 8), (16, 2), (16, 24)]);
        assert!(fru.warnings.is_empty());
        assert_eq!(fru.product.manufacturer.as_deref(), Some("日本"));
        assert_eq!(fru.product.serial.as_deref(), Some("SN42"));
        assert_eq!(
            fru.chassis.chassis_type.as_deref(),
            Some("Rack Mount Chassis")
        );
    }

    #[test]
    fn distinguishes_area_language_from_english_only_fields() {
        let board = parse_board(&[
            1, 3, 53, 1, 0, 0, 0xc2, 0xe5, 0x65, 0, 0xc2, b'S', b'N', 0, 0xc3, b'O', b'E', b'M',
            0xc1,
        ])
        .unwrap();
        assert_eq!(board.manufacturer.as_deref(), Some("日"));
        assert_eq!(board.serial.as_deref(), Some("SN"));
        for lang in [0, 25] {
            let [text] = fields(&[0xc4, b'C', b'a', b'f', 0xe9, 0xc1], lang, &[]).unwrap();
            assert_eq!(text.as_deref(), Some("Café"));
        }
        assert!(fields::<1>(&[0xc3, 0x41, 0, 0x42, 0xc1], 53, &[]).is_err());
        let [six, bcd] =
            fields(&[0x83, 0x29, 0xdc, 0xa6, 0x42, 0x11, 0x22, 0xc1], 53, &[]).unwrap();
        assert_eq!(six.as_deref(), Some("IPMI"));
        assert_eq!(bcd.as_deref(), Some("1122"));
    }

    #[test]
    fn board_dates_start_in_1996_and_include_leap_day() {
        assert_eq!(format_mfg_date(0), None);
        for (minutes, expected) in [
            (1, "1996-01-01 00:01"),
            (59 * 1440, "1996-02-29 00:00"),
            (366 * 1440, "1997-01-01 00:00"),
            (0xffffff, "2027-11-24 20:15"),
        ] {
            assert_eq!(format_mfg_date(minutes).as_deref(), Some(expected));
        }
    }

    #[test]
    fn invalid_header_stops_reads_and_damaged_area_is_isolated() {
        let mut image = sample();
        image[7] ^= 1;
        assert!(read_standard_areas(image.len(), |start, len| {
            assert_eq!((start, len), (0, 8));
            Ok(image[..8].to_vec())
        })
        .err()
        .unwrap()
        .contains("checksum"));
        image[7] ^= 1;
        image[15] ^= 1;
        let fru = parse_image(&image).unwrap();
        assert_eq!(fru.chassis.chassis_type, None);
        assert!(fru.warnings[0].contains("checksum"));
        assert_eq!(fru.product.serial.as_deref(), Some("SN42"));
        assert!(parse_image(&image[..32]).unwrap().product.serial.is_none());
    }

    #[test]
    fn scales_fru_read_requests_and_responses_by_access_unit() {
        // Byte-addressed device: offset 8, 2 bytes remaining -> offset 8, count 2.
        assert_eq!(fru_read_request(0, 8, 2, 1, 16), [0, 8, 0, 2]);
        // Word-addressed device: offset 8 bytes = word 4, 2 bytes = 1 word, max 16 bytes = 8 words.
        assert_eq!(fru_read_request(0, 8, 2, 2, 16), [0, 4, 0, 1]);
        assert_eq!(fru_read_request(0, 16, 32, 2, 16), [0, 8, 0, 8]);

        // Response count is in words when access_unit == 2.
        assert_eq!(
            fru_returned_bytes(&[1, 0x01, 0x04], 2, 1).unwrap(),
            [0x01, 0x04]
        );
        assert_eq!(
            fru_returned_bytes(&[2, 0xaa, 0xbb, 0xcc, 0xdd], 2, 8).unwrap(),
            [0xaa, 0xbb, 0xcc, 0xdd]
        );
        assert!(fru_returned_bytes(&[2, 0xaa, 0xbb, 0xcc], 2, 2).is_err());
        assert!(fru_returned_bytes(&[2, 0xaa, 0xbb], 1, 1).is_err());
        assert!(fru_returned_bytes(&[0], 1, 16).is_err());
    }

    #[test]
    fn word_addressed_reads_resume_after_a_partial_transfer() {
        crate::conn::mock::run(
            &[
                (&[10, 0x10, 3], &[0, 10, 0, 1]),
                (&[10, 0x11, 3, 0, 0, 5], &[0, 2, 1, 2, 3, 4]),
                (&[10, 0x11, 3, 2, 0, 3], &[0, 3, 5, 6, 7, 8, 9, 10]),
            ],
            |conn| {
                assert_eq!(
                    read_raw_at(conn, 3, None).unwrap(),
                    [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]
                );
            },
        );
    }

    #[test]
    fn rejects_short_info_reserved_id_and_a_stalled_read() {
        crate::conn::mock::run(
            &[
                (&[10, 0x10, 0], &[0, 32, 0]),
                (&[10, 0x10, 0], &[0, 32, 0, 0]),
                (&[10, 0x11, 0, 0, 0, 16], &[0, 2, 1, 2]),
                (&[10, 0x11, 0, 2, 0, 16], &[0, 0]),
            ],
            |conn| {
                assert!(read_raw_at(conn, 0xff, None)
                    .unwrap_err()
                    .contains("reserved"));
                assert!(read_raw_at(conn, 0, None).unwrap_err().contains("short"));
                assert!(read_raw_at(conn, 0, None).unwrap_err().contains("offset 2"));
            },
        );
    }

    #[test]
    fn fields_cannot_consume_a_checksum_or_neighbouring_area() {
        for invalid in [
            [1, 1, 0x17, 0xc2, b'P', b'N', 0xc8, 0], // missing terminator and overlong field
            [1, 1, 0x17, 0, 0, 0, 0, 0],             // missing terminator
            [1, 2, 0x17, 0, 0, 0xc1, 0, 0],          // declared length overlaps product
            [1, 1, 0x17, 0, 0xc1, 0, 0, 0],          // missing serial field
            [2, 1, 0x17, 0, 0, 0xc1, 0, 0],          // unsupported version
        ] {
            let mut image = sample();
            image[8..16].copy_from_slice(&invalid);
            checksum(&mut image[8..16]);
            let fru = parse_image(&image).unwrap();
            assert_eq!(fru.warnings.len(), 1);
            assert_eq!(fru.chassis.part_number, None);
            assert_eq!(fru.product.serial.as_deref(), Some("SN42"));
        }
    }

    #[test]
    fn fru_is_empty_checks_all_displayed_fields() {
        assert!(Fru::default().is_empty());

        let mut chassis_only = Fru::default();
        chassis_only.chassis.chassis_type = Some("Rack Mount Chassis".to_string());
        assert!(!chassis_only.is_empty());

        let mut mfg_date_only = Fru::default();
        mfg_date_only.board.mfg_date = Some("2026-01-01 00:00".to_string());
        assert!(!mfg_date_only.is_empty());

        let mut version_only = Fru::default();
        version_only.product.version = Some("1.0".to_string());
        assert!(!version_only.is_empty());
    }
}
