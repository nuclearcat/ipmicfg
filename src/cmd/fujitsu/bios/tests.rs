use super::*;
use crate::cmd::firmware_version;
use ipmi_rs::connection::Message;

pub(super) const CPU: [u8; 35] = [
    0x80, 0x28, 0, 0xf2, 6, 0, 0, 0x28, 0x0a, 0x80, 0x25, 0, 0, 100, 0xff, 0xff, 0x20, 1, 3, 0,
    0x38, 4, 0, 3, 0, 12, 0, 120, 12, 12, 2, 2, 0, 0, 1,
];
const BANK: [u8; 19] = [
    0x80, 0x28, 0, 1, 10, 0, 9, 62, 0, b'F', 3, 0x76, 0x20, 0x16, 4, 1, 0x16, 8, 8,
];

pub(super) fn reply(cmd: u8, cc: u8, data: &[u8]) -> Response {
    let message = Message::new_response(NETFN_OEM_GROUP.into(), cmd, [&[cc], data].concat());
    Response::new(message, 0).unwrap()
}

#[test]
fn fixed_read_commands_and_iana_only() {
    let cpu = Read::Cpu(1);
    let fw = Read::Firmware(0);
    assert_eq!(cpu.request(), (0xf1, [0x80, 0x28, 0, 0x15, 1]));
    assert_eq!(fw.request(), (0xf5, [0x80, 0x28, 0, 0x12, 0]));
    assert_eq!(Read::Firmware(1).request().1[4], 1);
    assert!(cpu.decode(&reply(0xf5, 0, &CPU)).is_err());
    assert!(fw.decode(&reply(0xf5, 1, &BANK)).is_err());
    assert!(cpu.decode(&reply(0xf1, 0xc1, &CPU)).is_err());
    assert!(fw.decode(&reply(0xf5, 0, &[0; 19])).is_err());
    let msg = Message::new_response(6.into(), 0xf1, [&[0][..], &CPU].concat());
    assert!(cpu.decode(&Response::new(msg, 0).unwrap()).is_err());
    assert_eq!(cpu.decode(&reply(0xf1, 1, &[])).unwrap(), "unpopulated");
}

#[test]
fn cpu_reports_active_counts_eighth_watts_and_optional_fields() {
    let read = |data: &[u8]| Read::Cpu(0).decode(&reply(0xf1, 0, data));
    assert_eq!(
        read(&CPU).unwrap(),
        "2600 MHz max, 135 W TDP, 100 °C Tj max, 12 cores, 24 threads"
    );
    for end in 0..18 {
        assert!(read(&CPU[..end]).is_err());
    }
    assert_eq!(read(&CPU[..18]).unwrap(), "2600 MHz max, 100 °C Tj max");
    let mut partial = CPU;
    partial[20] += 1;
    partial[29] = 8;
    partial[31] = 1;
    assert_eq!(
        read(&partial).unwrap(),
        "2600 MHz max, 135.125 W TDP, 100 °C Tj max, 8 cores, 8 threads"
    );
    partial[20..22].fill(0xff);
    partial[29] = 0xff;
    assert_eq!(read(&partial).unwrap(), "2600 MHz max, 100 °C Tj max");
    partial[3..].fill(0xff);
    assert!(read(&partial).is_err());
}

#[test]
fn bank_status_and_auxiliary_revision_are_validated() {
    let read = |bytes: &[u8]| Read::Firmware(1).decode(&reply(0xf5, 0, bytes));
    assert_eq!(read(&BANK).unwrap(), "9.62F");
    for end in 0..BANK.len() {
        assert!(read(&BANK[..end]).is_err());
    }
    let mut bank = BANK;
    bank[7] = 3;
    assert_eq!(read(&bank).unwrap(), "9.03F");
    for (offset, value) in [(3, 0), (3, 3), (6, 0), (7, 100), (9, b'\n')] {
        let mut invalid = BANK;
        invalid[offset] = value;
        assert!(read(&invalid).is_err());
    }
}

#[test]
fn generic_commands_use_auxiliary_revision_only_on_irmc() {
    let mut device =
        DeviceId::from_data(&[4, 2, 1, 0, 2, 0xbf, 0x80, 0x28, 0, 0x16, 4, 9, 62, 0, b'F'])
            .unwrap();
    assert_eq!(firmware_version(&device), "9.62F");
    device.manufacturer_id = 674;
    assert_eq!(firmware_version(&device), "1.00");
    device.manufacturer_id = super::super::IRMC_IANA;
    device.aux_revision = Some([0xff; 4]);
    assert_eq!(firmware_version(&device), "1.00");
    device.aux_revision = None;
    assert_eq!(firmware_version(&device), "1.00");
}
