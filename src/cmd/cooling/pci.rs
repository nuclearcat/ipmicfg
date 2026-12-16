//! Local Linux inventory. The PCI subsystem vendor identifies the board
//! vendor, which can differ from the controller chip vendor.
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::ui::{self, Align, Cell, Table};

// SMBIOS DSP0134, Type 9 (System Slots). The sysfs PCI slots directory can
// be empty on PowerEdge. Match the segment, bus and device of occupied slots,
// ignoring the function so both ports of a dual-port NIC share a designation.
fn slot_names(mut table: &[u8]) -> BTreeMap<String, String> {
    let mut slots = BTreeMap::new();
    while table.len() >= 4 && table[0] != 127 {
        let len = usize::from(table[1]);
        if len < 4 || len > table.len() {
            break;
        }
        let strings = &table[len..];
        let Some(end) = strings.windows(2).position(|w| w == [0, 0]) else {
            break;
        };
        if table[0] == 9 && len >= 17 && table[7] == 4 && table[4] != 0 {
            let segment = u16::from_le_bytes([table[13], table[14]]);
            let bus = table[15];
            let devfn = table[16];
            let name = strings[..end]
                .split(|&b| b == 0)
                .nth(usize::from(table[4]) - 1);
            if segment != 0xffff && bus != 0xff && devfn != 0xff {
                if let Some(name) =
                    name.filter(|s| !s.is_empty() && s.iter().all(|&b| (32..127).contains(&b)))
                {
                    let address = format!("{segment:04x}:{bus:02x}:{:02x}", devfn >> 3);
                    slots.insert(address, String::from_utf8_lossy(name).into_owned());
                }
            }
        }
        table = &strings[end + 2..];
    }
    slots
}

fn attribute(path: &Path, name: &str) -> Option<u32> {
    let value = fs::read_to_string(path.join(name)).ok()?;
    u32::from_str_radix(value.trim().trim_start_matches("0x"), 16).ok()
}

fn pair(vendor: Option<u32>, device: Option<u32>) -> String {
    match (vendor, device) {
        (Some(v), Some(d)) => format!("{v:04x}:{d:04x}"),
        _ => "?".into(),
    }
}

fn subsystem_vendor(id: Option<u32>) -> &'static str {
    match id {
        Some(0x1028) => "Dell",
        Some(0 | 0xffff) | None => "unknown",
        Some(_) => "non-Dell",
    }
}

#[derive(Ord, PartialOrd, Eq, PartialEq)]
struct Nic {
    address: String,
    chip: String,
    board: String,
    vendor: &'static str,
}

fn inventory(root: &Path) -> std::io::Result<BTreeMap<Nic, Vec<String>>> {
    let mut nics = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        // Class 02 includes network devices without bound Linux drivers.
        if attribute(&path, "class").map(|c| c >> 16) != Some(2) || path.join("physfn").is_symlink()
        {
            continue;
        }
        let name = entry.file_name();
        let Some((address, _)) = name.to_str().and_then(|s| s.rsplit_once('.')) else {
            continue;
        };
        let vendor = attribute(&path, "subsystem_vendor");
        let nic = Nic {
            address: address.to_owned(),
            chip: pair(attribute(&path, "vendor"), attribute(&path, "device")),
            board: pair(vendor, attribute(&path, "subsystem_device")),
            vendor: subsystem_vendor(vendor),
        };
        let ports: &mut Vec<String> = nics.entry(nic).or_default();
        if let Ok(net) = fs::read_dir(path.join("net")) {
            for interface in net.flatten() {
                ports.push(
                    interface
                        .file_name()
                        .to_string_lossy()
                        .escape_default()
                        .to_string(),
                );
            }
        }
    }
    Ok(nics)
}

pub(super) fn show() {
    let nics = match inventory(Path::new("/sys/bus/pci/devices")) {
        Ok(nics) if !nics.is_empty() => nics,
        Ok(_) => return println!("  No PCI network devices visible in local sysfs."),
        Err(e) => return println!("  Local PCI inventory unavailable ({e})."),
    };
    let slots = fs::read("/sys/firmware/dmi/tables/DMI")
        .map(|bytes| slot_names(&bytes))
        .unwrap_or_default();
    ui::header("Local PCI network devices");
    let mut table = Table::new(
        &[
            "SLOT",
            "PCI",
            "CHIP",
            "SUBSYSTEM",
            "SUBVENDOR",
            "INTERFACES",
        ],
        &[Align::Left; 6],
    );
    for (nic, mut ports) in nics {
        ports.sort();
        table.row(vec![
            Cell::new(slots.get(&nic.address).map_or("?", String::as_str)),
            Cell::new(nic.address),
            Cell::new(nic.chip),
            Cell::new(nic.board),
            Cell::new(nic.vendor),
            Cell::new(if ports.is_empty() {
                "-".into()
            } else {
                ports.join(", ")
            }),
        ]);
    }
    table.print();
    println!("  Non-Dell subsystem IDs are clues. PCI3018 does not identify the triggering slot.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_multifunction_device_to_occupied_slot_after_variable_strings() {
        let mut table = vec![0, 4, 0, 0, b'A', 0, 0];
        table.extend([9, 17, 1, 0, 2, 0, 0, 4, 0, 4, 0, 0, 0, 0, 0, 0x82, 1]);
        table.extend(b"other\0PCIe Slot 4\0\0");
        assert_eq!(slot_names(&table)["0000:82:00"], "PCIe Slot 4");
        for end in 0..table.len() {
            assert!(slot_names(&table[..end]).is_empty());
        }
        table[7 + 7] = 3;
        assert!(slot_names(&table).is_empty());
    }

    #[test]
    fn handles_invalid_or_old_smbios_records() {
        for record in [
            &[9u8, 0, 1, 2, 0, 0][..],
            &[9, 4, 0, 0, 0, 0],
            &[9, 250, 0, 0],
        ] {
            assert!(slot_names(record).is_empty());
        }
    }

    #[test]
    fn classifies_subsystem_ids_without_guessing_missing_values() {
        assert_eq!(subsystem_vendor(Some(0x1028)), "Dell");
        assert_eq!(subsystem_vendor(Some(0x8086)), "non-Dell");
        assert_eq!(subsystem_vendor(Some(0x15b3)), "non-Dell");
        for id in [None, Some(0), Some(0xffff)] {
            assert_eq!(subsystem_vendor(id), "unknown");
        }
    }
}
