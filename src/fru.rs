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
    if size < 8 {
        return Err(format!("FRU area is too small ({size} bytes)"));
    }
    let header = read_range(conn, fru_id, 0, 8, access_unit, target)?;
    if header.len() < 8 || header[0] != 0x01 {
        return Ok(Fru::default());
    }

    let mut image = vec![0u8; size];
    image[..8].copy_from_slice(&header[..8]);
    for offset in standard_area_offsets(&header, size) {
        let prefix = read_range(conn, fru_id, offset, 2, access_unit, target)?;
        if prefix.len() < 2 {
            continue;
        }
        let length = prefix[1] as usize * 8;
        if length < 8 || offset + length > size {
            continue;
        }
        let area = read_range(conn, fru_id, offset, length, access_unit, target)?;
        let end = offset + area.len().min(length);
        image[offset..end].copy_from_slice(&area[..end - offset]);
    }
    Ok(parse_image(&image))
}

fn standard_area_offsets(header: &[u8], size: usize) -> Vec<usize> {
    if header.len() < 8 || header[0] != 0x01 {
        return Vec::new();
    }
    [2usize, 3, 4]
        .into_iter()
        .map(|index| header[index] as usize * 8)
        .filter(|offset| *offset != 0 && offset.saturating_add(2) <= size)
        .collect()
}

/// Get the size of a FRU inventory area, in bytes.
fn area_size(
    conn: &mut Conn,
    fru_id: u8,
    target: Option<FruTarget>,
) -> Result<(usize, usize), String> {
    let resp = send(conn, target, CMD_GET_FRU_AREA_INFO, vec![fru_id])
        .map_err(|e| format!("Get FRU Area Info failed: {e}"))?;
    if resp.cc() != 0 {
        return Err(format!(
            "Get FRU Area Info: completion code 0x{:02X}",
            resp.cc()
        ));
    }
    let data = resp.data();
    if data.len() < 2 {
        return Err("Get FRU Area Info: short response".to_string());
    }
    let units = if data.get(2).is_some_and(|value| value & 0x01 != 0) {
        2
    } else {
        1
    };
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
        let resp = send(conn, target, CMD_READ_FRU_DATA, req)
            .map_err(|e| format!("Read FRU Data failed at offset {offset}: {e}"))?;
        if resp.cc() != 0 {
            return Err(format!(
                "Read FRU Data at offset {offset}: completion code 0x{:02X}",
                resp.cc()
            ));
        }
        let bytes = fru_returned_bytes(resp.data(), access_unit);
        if bytes.is_empty() {
            break;
        }
        let take = bytes.len().min(end - offset);
        out.extend_from_slice(&bytes[..take]);
        offset += take;
    }

    Ok(out)
}

/// Build a Read FRU Data request payload.
///
/// Per IPMI 2.0 §34.2, both the offset and the count to read are in bytes or
/// 16-bit words depending on the device's access unit from Get FRU Inventory
/// Area Info.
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

/// Extract the payload bytes from a Read FRU Data response.
///
/// The leading count byte is in `access_unit`s (bytes or words); in word mode
/// only complete words are accepted so the caller's byte offset stays aligned.
fn fru_returned_bytes(data: &[u8], access_unit: usize) -> &[u8] {
    let Some((&returned_units, bytes)) = data.split_first() else {
        return &[];
    };
    let access_unit = access_unit.max(1);
    let returned_bytes = (returned_units as usize)
        .saturating_mul(access_unit)
        .min(bytes.len());
    let aligned_bytes = (returned_bytes / access_unit) * access_unit;
    &bytes[..aligned_bytes]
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

/// Parse a complete FRU image into structured fields.
pub fn parse_image(data: &[u8]) -> Fru {
    let mut fru = Fru::default();
    if data.len() < 8 || data[0] != 0x01 {
        return fru;
    }

    let area_slice = |idx: usize| -> Option<&[u8]> {
        let off = *data.get(idx)? as usize * 8;
        if off == 0 || off.saturating_add(2) > data.len() {
            return None;
        }
        let len = data[off + 1] as usize * 8;
        if len < 8 {
            return None;
        }
        let end = off.saturating_add(len).min(data.len());
        Some(&data[off..end])
    };

    if let Some(area) = area_slice(2) {
        fru.chassis = parse_chassis(area);
    }
    if let Some(area) = area_slice(3) {
        fru.board = parse_board(area);
    }
    if let Some(area) = area_slice(4) {
        fru.product = parse_product(area);
    }

    fru
}

fn parse_chassis(area: &[u8]) -> ChassisInfo {
    let mut info = ChassisInfo::default();
    if area.len() < 3 {
        return info;
    }
    let code = area[2];
    let mut ty = chassis_type_name(code)
        .map(String::from)
        .unwrap_or_else(|| format!("Unknown (0x{code:02X})"));
    // 0x01 "Other" and 0x02 "Unknown" are the SMBIOS placeholders a vendor
    // leaves when it never programs a real enclosure type.
    if matches!(code, 0x01 | 0x02) {
        ty.push_str(&crate::ui::dim(" — not set by vendor"));
    }
    info.chassis_type = Some(ty);
    let mut idx = 3;
    info.part_number = next_field(area, &mut idx);
    info.serial = next_field(area, &mut idx);
    info
}

fn parse_board(area: &[u8]) -> BoardInfo {
    let mut info = BoardInfo::default();
    if area.len() < 6 {
        return info;
    }
    let minutes = u32::from_le_bytes([area[3], area[4], area[5], 0]);
    info.mfg_date = format_mfg_date(minutes);
    let mut idx = 6;
    info.manufacturer = next_field(area, &mut idx);
    info.product_name = next_field(area, &mut idx);
    info.serial = next_field(area, &mut idx);
    info.part_number = next_field(area, &mut idx);
    info
}

fn parse_product(area: &[u8]) -> ProductInfo {
    let mut info = ProductInfo::default();
    if area.len() < 3 {
        return info;
    }
    let mut idx = 3;
    info.manufacturer = next_field(area, &mut idx);
    info.product_name = next_field(area, &mut idx);
    info.part_number = next_field(area, &mut idx);
    info.version = next_field(area, &mut idx);
    info.serial = next_field(area, &mut idx);
    info.asset_tag = next_field(area, &mut idx);
    info
}

/// Decode one type/length field starting at `*idx`, advancing `*idx` past it.
/// Returns `None` at the end-of-fields marker (0xC1) or when out of data.
fn next_field(area: &[u8], idx: &mut usize) -> Option<String> {
    let type_length = *area.get(*idx)?;
    if type_length == 0xC1 {
        return None;
    }
    let ty = (type_length >> 6) & 0x03;
    let len = (type_length & 0x3F) as usize;
    let start = *idx + 1;
    let end = start + len;
    let bytes = area.get(start..end)?;
    *idx = end;

    if len == 0 {
        return Some(String::new());
    }

    let decoded = match ty {
        0b11 => bytes.iter().map(|&b| b as char).collect::<String>(), // 8-bit ASCII / Latin-1
        0b10 => decode_6bit_ascii(bytes),
        0b01 => decode_bcd_plus(bytes),
        _ => bytes
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" "),
    };

    let trimmed = decoded.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Decode 6-bit packed ASCII (4 characters per 3 bytes).
fn decode_6bit_ascii(bytes: &[u8]) -> String {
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

/// FRU board manufacturing dates are minutes since 1996-01-01 00:00 UTC.
fn format_mfg_date(minutes: u32) -> Option<String> {
    if minutes == 0 {
        return None;
    }
    // Days since 1996-01-01, plus leftover minutes.
    let total_minutes = minutes as i64;
    let days = total_minutes / (24 * 60);
    let min_of_day = total_minutes % (24 * 60);
    let hour = min_of_day / 60;
    let minute = min_of_day % 60;

    // 1996-01-01 is 9497 days after the 1970-01-01 unix epoch.
    let epoch_days = days + 9497;
    let (y, m, d) = civil_from_days(epoch_days);
    Some(format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}"))
}

/// Convert days-since-unix-epoch into a (year, month, day) civil date.
/// Algorithm from Howard Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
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

    #[test]
    fn selects_only_referenced_standard_areas() {
        let header = [0x01, 0, 1, 3, 5, 0, 0, 0];
        assert_eq!(standard_area_offsets(&header, 128), [8, 24, 40]);
        assert!(standard_area_offsets(&[0; 8], 128).is_empty());
        assert_eq!(standard_area_offsets(&header, 25), [8]);
    }

    #[test]
    fn scales_fru_read_requests_and_responses_by_access_unit() {
        // Byte-addressed device: offset 8, 2 bytes remaining -> offset 8, count 2.
        assert_eq!(fru_read_request(0, 8, 2, 1, 16), [0, 8, 0, 2]);
        // Word-addressed device: offset 8 bytes = word 4, 2 bytes = 1 word, max 16 bytes = 8 words.
        assert_eq!(fru_read_request(0, 8, 2, 2, 16), [0, 4, 0, 1]);
        assert_eq!(fru_read_request(0, 16, 32, 2, 16), [0, 8, 0, 8]);

        // Response count is in words when access_unit == 2.
        assert_eq!(fru_returned_bytes(&[1, 0x01, 0x04], 2), [0x01, 0x04]);
        assert_eq!(
            fru_returned_bytes(&[2, 0xAA, 0xBB, 0xCC, 0xDD], 2),
            [0xAA, 0xBB, 0xCC, 0xDD]
        );
        // A truncated trailing odd byte in word mode is not consumed so the
        // next request offset stays word-aligned.
        assert_eq!(fru_returned_bytes(&[2, 0xAA, 0xBB, 0xCC], 2), [0xAA, 0xBB]);
    }

    #[test]
    fn bounds_areas_to_declared_length() {
        let mut image = vec![0u8; 32];
        // Common header: version 1, chassis at offset 8 (1 * 8), product at offset 16 (2 * 8).
        image[0] = 0x01;
        image[2] = 1;
        image[4] = 2;

        // Chassis area at 8..16 (length = 1 * 8 = 8 bytes), missing 0xC1 terminator:
        // part_number is "PN" (0xC2, 'P', 'N'), then a bogus type/length byte 0xC8
        // that claims 8 bytes extending into the product area at 16..24.
        image[8..16].copy_from_slice(&[0x01, 0x01, 0x17, 0xC2, b'P', b'N', 0xC8, b'X']);
        image[16..24].copy_from_slice(b"LEAKED!!");

        let fru = parse_image(&image);
        assert_eq!(fru.chassis.part_number.as_deref(), Some("PN"));
        assert_eq!(fru.chassis.serial, None);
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
