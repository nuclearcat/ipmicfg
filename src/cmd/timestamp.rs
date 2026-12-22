//! IPMI §37.1 timestamps apply to both SEL records and DCMI samples.
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BmcTime {
    Relative(u32),
    Local(u32),
    Unknown,
}

impl From<u32> for BmcTime {
    fn from(seconds: u32) -> Self {
        match seconds {
            0..=0x2000_0000 => Self::Relative(seconds),
            u32::MAX => Self::Unknown,
            _ => Self::Local(seconds),
        }
    }
}

impl BmcTime {
    pub fn calendar_seconds(self) -> Option<i64> {
        match self {
            Self::Local(s) => Some(i64::from(s)),
            _ => None,
        }
    }
}

impl fmt::Display for BmcTime {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Unknown => out.write_str("unknown"),
            Self::Relative(s) => write!(out, "{s}s relative"),
            Self::Local(s) => {
                // The epoch is local to the controller. Avoid asserting a UTC offset.
                let t = time::OffsetDateTime::from_unix_timestamp(i64::from(s))
                    .map_err(|_| fmt::Error)?;
                write!(
                    out,
                    "{}T{:02}:{:02}:{:02} (BMC local)",
                    t.date(),
                    t.hour(),
                    t.minute(),
                    t.second()
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BmcTime;

    #[test]
    fn special_values_are_never_calendar_dates() {
        for n in [0, 17, 0x2000_0000] {
            let time = BmcTime::from(n);
            assert_eq!(time.to_string(), format!("{n}s relative"));
            assert_eq!(time.calendar_seconds(), None);
        }
        assert_eq!(
            BmcTime::from(0x2000_0001).calendar_seconds(),
            Some(0x2000_0001)
        );
        assert_eq!(BmcTime::from(u32::MAX).calendar_seconds(), None);
        assert_eq!(BmcTime::from(u32::MAX).to_string(), "unknown");
    }
}
