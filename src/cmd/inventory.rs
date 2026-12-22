//! `inventory` — BMC identity and all discoverable FRU inventory areas.

use std::collections::HashSet;

use ipmi_rs::app::GetDeviceId;
use ipmi_rs::connection::{Address, Channel, LogicalUnit};
use ipmi_rs::storage::sdr::record::RecordContents;

use crate::cli::InventoryArgs;
use crate::cmd;
use crate::conn::Conn;
use crate::fru::{self, Fru, FruTarget};
use crate::ui::{self, Align, Cell, Table};

struct LocatedFru {
    id: u8,
    name: String,
    target: Option<FruTarget>,
    location: String,
}

pub fn run(conn: &mut Conn, args: &InventoryArgs) -> Result<(), String> {
    let device = conn
        .send_recv(GetDeviceId)
        .map_err(|e| format!("Get Device ID failed: {e:?}"))?;

    ui::header("Management Controller");
    let vendor = cmd::manufacturer_name(device.manufacturer_id)
        .map(|name| format!("{name} (0x{:06X})", device.manufacturer_id))
        .unwrap_or_else(|| format!("0x{:06X}", device.manufacturer_id));
    ui::kv("Manufacturer", &vendor, 18);
    ui::kv("Product ID", &format!("0x{:04X}", device.product_id), 18);
    ui::kv("Device ID", &format!("0x{:02X}", device.device_id), 18);
    ui::kv("Device revision", &device.device_revision.to_string(), 18);
    ui::kv("Firmware", &cmd::firmware_version(&device), 18);

    let records = conn.collect_sdrs()?;
    let mut frus = vec![LocatedFru {
        id: 0,
        name: "Primary FRU".to_string(),
        target: None,
        location: "BMC".to_string(),
    }];
    let mut physical = Vec::new();
    let mut seen = HashSet::new();
    for record in &records {
        let (address, channel, lun, id) = match &record.contents {
            RecordContents::FruDeviceLocator(locator) => {
                let key = &locator.record_key;
                let channel = key.channel_number >> 4;
                // Table 43-7, bytes 7 and 8. The device ID is a full byte,
                // independent of the logical/physical flag in the next byte.
                let body = record.body();
                if body[2] & 0x80 == 0 {
                    physical.push((record.name.clone(), body[1] >> 1, channel));
                    continue;
                }
                if body[1] == 0xff {
                    eprintln!("Warning: ignoring reserved FRU ID 255 in {}", record.name);
                    continue;
                }
                (key.device_access_address << 1, channel, key.lun, body[1])
            }
            // Table 43-8 advertises the controller's own FRU at LUN 0, ID 0.
            RecordContents::McDeviceLocator(mc) if mc.device_capabilities.fru_inventory_device => (
                mc.key.i2c_address << 1,
                mc.key.channel,
                LogicalUnit::Zero,
                0,
            ),
            _ => continue,
        };
        if (address, channel, lun, id) == (0x20, 0, LogicalUnit::Zero, 0) {
            if !record.name.is_empty() {
                frus[0].name = record.name.clone();
            }
            continue;
        }
        if !seen.insert((address, channel, lun.value(), id)) {
            continue;
        }
        let channel = Channel::new(channel)
            .ok_or_else(|| "FRU locator contains an invalid channel".to_string())?;
        frus.push(LocatedFru {
            id,
            name: record.name.clone(),
            target: Some(FruTarget {
                address: Address(address),
                channel,
                lun,
            }),
            location: format!(
                "IPMB 0x{address:02X}, channel {}, LUN {}",
                channel.value(),
                lun.value()
            ),
        });
    }

    if let Some(id) = args.fru_id {
        if !frus.iter().any(|fru| fru.id == id) {
            frus.push(LocatedFru {
                id,
                name: "Explicitly selected FRU".to_string(),
                target: None,
                location: "BMC (not listed in SDR)".to_string(),
            });
        }
    }
    let selected = select_frus(&frus, args.fru_id);
    if args.raw.is_some() && selected.len() != 1 {
        return Err("raw export requires a single selected FRU".to_string());
    }

    let mut failures = Vec::new();
    for located in selected {
        let title = format!(
            "FRU {} — {} ({})",
            located.id, located.name, located.location
        );
        ui::header(&title);
        if let Some(path) = &args.raw {
            // Finish the entire transfer before opening an existing backup.
            let raw = fru::read_raw_at(conn, located.id, located.target)?;
            std::fs::write(path, &raw)
                .map_err(|e| format!("cannot write '{}': {e}", path.display()))?;
            println!(
                "{} exported {} bytes to {}",
                ui::green("OK:"),
                raw.len(),
                path.display()
            );
            // Raw images are useful for diagnosis even if decoding fails.
            match fru::parse_image(&raw) {
                Ok(parsed) => print_fru(&parsed),
                Err(error) => eprintln!("Warning: {error}"),
            }
        } else {
            match fru::read_decoded_at(conn, located.id, located.target) {
                Ok(parsed) => {
                    print_fru(&parsed);
                    if !parsed.warnings.is_empty() {
                        failures.push(title);
                    }
                }
                Err(error) => {
                    println!("  {}", ui::dim(&format!("unavailable: {error}")));
                    failures.push(title);
                }
            }
        }
    }

    let mut table = Table::new(
        &["KIND", "ID/ADDRESS", "NAME", "LOCATION"],
        &[Align::Left, Align::Left, Align::Left, Align::Left],
    );
    for fru in &frus {
        table.row(vec![
            Cell::new("Logical FRU"),
            Cell::new(fru.id.to_string()),
            Cell::new(fru.name.clone()),
            Cell::new(fru.location.clone()),
        ]);
    }
    for (name, address, channel) in physical {
        table.row(vec![
            Cell::new("Physical FRU"),
            Cell::new(format!("I2C 0x{address:02X}")),
            Cell::new(name),
            Cell::new(format!("channel {channel}; direct read unsupported")),
        ]);
    }
    for record in &records {
        let kind = match &record.contents {
            RecordContents::McDeviceLocator(_) => "Mgmt controller",
            RecordContents::GenericDeviceLocator(_) => "Device",
            _ => continue,
        };
        table.row(vec![
            Cell::new(kind),
            Cell::new("—"),
            Cell::new(record.name.clone()),
            Cell::new("SDR"),
        ]);
    }
    ui::header("Detected devices");
    table.print();
    println!();
    if args.fru_id.is_some() && !failures.is_empty() {
        return Err(format!("could not fully read {}", failures.join(", ")));
    }
    Ok(())
}

fn select_frus(frus: &[LocatedFru], fru_id: Option<u8>) -> Vec<&LocatedFru> {
    match fru_id {
        Some(id) => frus.iter().filter(|fru| fru.id == id).collect(),
        None => frus.iter().collect(),
    }
}

fn print_fru(fru: &Fru) {
    for warning in &fru.warnings {
        eprintln!("Warning: {warning}");
    }
    field("Product manufacturer", &fru.product.manufacturer);
    field("Product name", &fru.product.product_name);
    field("Part/model", &fru.product.part_number);
    field("Version", &fru.product.version);
    field("Product serial", &fru.product.serial);
    field("Asset tag", &fru.product.asset_tag);
    field("Board manufacturer", &fru.board.manufacturer);
    field("Board product", &fru.board.product_name);
    field("Board part number", &fru.board.part_number);
    field("Board serial", &fru.board.serial);
    field("Board mfg date", &fru.board.mfg_date);
    field("Chassis type", &fru.chassis.chassis_type);
    field("Chassis part number", &fru.chassis.part_number);
    field("Chassis serial", &fru.chassis.serial);
    if fru.is_empty() {
        println!("  {}", ui::dim("present but no decodable fields"));
    }
}

fn field(label: &str, value: &Option<String>) {
    if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
        ui::kv(label, value, 22);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_transfer_preserves_an_existing_raw_export() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("ipmicfg-fru-{}.bin", std::process::id()));
        std::fs::File::create_new(&path)
            .unwrap()
            .write_all(b"previous image")
            .unwrap();
        let args = InventoryArgs {
            fru_id: Some(0),
            raw: Some(path.clone()),
        };
        crate::conn::mock::run(
            &[
                (
                    &[6, 1],
                    &[0, 1, 1, 1, 0x23, 2, 0x8f, 0x57, 1, 0, 0x34, 0x12],
                ),
                (
                    &[10, 0x23, 0, 0, 0, 0, 0, 255],
                    &[0, 255, 255, 1, 0, 0x51, 0xc0, 3, 0x57, 1, 0],
                ),
                (&[10, 0x10, 0], &[0, 32, 0, 0]),
                (&[10, 0x11, 0, 0, 0, 16], &[0, 2, 1, 2]),
                (&[10, 0x11, 0, 2, 0, 16], &[0, 0]),
            ],
            |conn| {
                let result = run(conn, &args);
                let saved = std::fs::read(&path).unwrap();
                std::fs::remove_file(&path).unwrap();
                assert!(result.unwrap_err().contains("offset 2"));
                assert_eq!(saved, b"previous image");
            },
        );
    }

    #[test]
    fn uses_the_logical_flag_and_discovers_satellite_primary_frus() {
        use ipmi_rs::connection::RequestTargetAddress;
        let targets = crate::conn::mock::run(
            &[
                (
                    &[6, 1],
                    &[0, 1, 1, 1, 0x23, 2, 0x8f, 0x57, 1, 0, 0x34, 0x12],
                ),
                // Physical address byte 50h must not trigger a logical read of ID 80.
                (
                    &[10, 0x23, 0, 0, 0, 0, 0, 255],
                    &[
                        0, 2, 0, 1, 0, 0x51, 0x11, 11, 0x20, 0x50, 0, 0, 0, 0x0a, 0, 10, 1, 0, 0,
                    ],
                ),
                // Logical ID 81h, address 22h, channel 3, LUN 2.
                (
                    &[10, 0x23, 0, 0, 2, 0, 0, 255],
                    &[
                        0, 3, 0, 2, 0, 0x51, 0x11, 11, 0x22, 0x81, 0x90, 0x30, 0, 0x10, 0, 10, 1,
                        0, 0,
                    ],
                ),
                (
                    &[10, 0x23, 0, 0, 3, 0, 0, 255],
                    &[
                        0, 255, 255, 3, 0, 0x51, 0x12, 11, 0x24, 1, 0x20, 8, 0, 0, 0, 10, 1, 0, 0,
                    ],
                ),
                (&[10, 0x10, 0], &[0xcb]),
                (&[10, 0x10, 0x81], &[0xcb]),
                (&[10, 0x10, 0], &[0xcb]),
            ],
            |conn| {
                run(
                    conn,
                    &InventoryArgs {
                        fru_id: None,
                        raw: None,
                    },
                )
                .unwrap()
            },
        );
        for (target, expected) in targets[5..].iter().zip([(0x22, 3, 2), (0x24, 1, 0)]) {
            let RequestTargetAddress::BmcOrIpmb(addr, channel, lun) = target else {
                panic!("missing FRU target")
            };
            assert_eq!((addr.0, channel.value(), lun.value()), expected);
        }
    }

    #[test]
    fn selects_all_frus_matching_requested_id() {
        let frus = vec![
            LocatedFru {
                id: 0,
                name: "BMC FRU".to_string(),
                target: None,
                location: "BMC".to_string(),
            },
            LocatedFru {
                id: 0,
                name: "Satellite FRU".to_string(),
                target: Some(FruTarget {
                    address: Address(0xB0),
                    channel: Channel::Primary,
                    lun: LogicalUnit::Zero,
                }),
                location: "IPMB 0xB0, channel 0".to_string(),
            },
            LocatedFru {
                id: 1,
                name: "PSU 1".to_string(),
                target: None,
                location: "BMC".to_string(),
            },
        ];
        assert_eq!(select_frus(&frus, Some(0)).len(), 2);
        assert_eq!(select_frus(&frus, Some(1)).len(), 1);
        assert_eq!(select_frus(&frus, None).len(), 3);
    }
}
