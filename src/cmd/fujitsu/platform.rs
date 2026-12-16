//! The iRMC exposes component watts as ordinary units-based SDRs. System,
//! total, PSU input and PSU output refer to different measurement points.
use ipmi_rs::app::GetDeviceId;
use ipmi_rs::storage::sdr::record::{SensorRecordCommon, SensorUnits};
use ipmi_rs::storage::sdr::{SensorType, Unit};

use super::{bios, IRMC_IANA};
use crate::cli::{FujitsuArgs, PowerAction, PowerArgs, PowerSource, SensorsArgs};
use crate::cmd::{power, sensors};
use crate::conn::{Conn, Target};
use crate::ui;

pub(crate) fn run(conn: &mut Conn, target: &Target, args: &FujitsuArgs) -> Result<(), String> {
    let device = conn
        .send_recv(GetDeviceId)
        .map_err(|e| format!("Get Device ID failed: {e:?}"))?;
    if device.manufacturer_id != IRMC_IANA {
        return Err(format!(
            "Fujitsu reports require an iRMC (IANA {IRMC_IANA}), found {}",
            device.manufacturer_id
        ));
    }

    match args {
        FujitsuArgs::Power { .. } => {
            let dcmi = power::run(
                conn,
                &PowerArgs {
                    action: Some(PowerAction::Monitor(PowerSource { dcmi: true })),
                },
            );
            let components = readings(conn, false, |s| {
                watts(s.sensor_units)
                    || matches!(s.ty, SensorType::PowerUnit | SensorType::PowerSupply)
            });
            match (dcmi, components) {
                (Err(a), Err(b)) => Err(format!("{a}. {b}")),
                (Err(error), _) | (_, Err(error)) => {
                    eprintln!("{} {error}", ui::yellow("Warning:"));
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        FujitsuArgs::Thermal { thresholds } => readings(conn, *thresholds, |s| {
            matches!(
                s.ty,
                SensorType::Temperature | SensorType::Fan | SensorType::CoolingDevice
            ) || (watts(s.sensor_units)
                && s.sensor_id.to_string().to_ascii_lowercase().contains("fan"))
        }),
        FujitsuArgs::Bios {
            get: Some(query),
            sockets,
            ..
        } => bios::inspect(conn, target, *sockets, *query),
        FujitsuArgs::Bios { sockets, .. } => bios::show(conn, target, &device, *sockets),
    }
}

fn watts(units: SensorUnits) -> bool {
    units.base_unit == Unit::Watt
        && !units.is_percentage
        && units.rate.is_none()
        && units.modifier.is_none()
}

fn readings(
    conn: &mut Conn,
    thresholds: bool,
    include: impl Fn(&SensorRecordCommon) -> bool,
) -> Result<(), String> {
    let args = SensorsArgs {
        thresholds,
        all: true,
        ..Default::default()
    };
    let counts = sensors::render_filtered(conn, &args, include)?;
    if counts.total() == 0 || counts.total() == counts.unknown {
        return Err("no matching iRMC sensors have available readings".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instantaneous_watts_exclude_rates_percentages_and_other_units() {
        assert!(watts(SensorUnits::from(0, 6, 0)));
        assert!(!watts(SensorUnits::from(1, 6, 0)));
        assert!(!watts(SensorUnits::from(3 << 3, 6, 0)));
        assert!(!watts(SensorUnits::from(1 << 1, 6, 4)));
        assert!(!watts(SensorUnits::from(0, 5, 0)));
    }
}
