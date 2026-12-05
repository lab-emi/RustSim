//! Exactly scaled time. One simulation tick is one femtosecond.
use crate::{Error, Result};

pub type Tick = u64;
pub const FS_PER_PS: Tick = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timescale {
    pub unit: Tick,
    pub precision: Tick,
}

impl Default for Timescale {
    fn default() -> Self {
        Self {
            unit: 1_000_000,
            precision: 1_000,
        }
    }
}

impl Timescale {
    pub fn parse(text: &str) -> Result<Self> {
        let (unit, precision) = text
            .split_once('/')
            .ok_or_else(|| Error::input("timescale requires unit/precision"))?;
        let (unit, precision) = (scale(unit)?, scale(precision)?);
        if unit < precision {
            return Err(Error::input("timescale precision exceeds unit"));
        }
        Ok(Self { unit, precision })
    }

    pub fn delay(self, text: &str) -> Result<Tick> {
        let (num, den) = scaled_decimal(text, self.unit)?;
        let quantum = den
            .checked_mul(i128::from(self.precision))
            .ok_or_else(overflow)?;
        if num < 0 {
            return Err(Error::input("negative Verilog delay"));
        }
        let rounded = (num / quantum)
            .checked_add(i128::from(num % quantum >= quantum / 2 + quantum % 2))
            .ok_or_else(overflow)?;
        Tick::try_from(
            rounded
                .checked_mul(i128::from(self.precision))
                .ok_or_else(overflow)?,
        )
        .map_err(|_| overflow())
    }
}

pub fn scale(text: &str) -> Result<Tick> {
    let text = text.trim();
    let split = text
        .find(|c: char| c.is_ascii_alphabetic())
        .ok_or_else(|| Error::input(format!("missing time unit in {text:?}")))?;
    let (number, unit) = text.split_at(split);
    let factor = match unit.trim() {
        "s" => 1_000_000_000_000_000,
        "ms" => 1_000_000_000_000,
        "us" => 1_000_000_000,
        "ns" => 1_000_000,
        "ps" => 1_000,
        "fs" => 1,
        _ => return Err(Error::input(format!("unknown time unit {unit:?}"))),
    };
    let ticks = exact(number.trim(), factor)?;
    Tick::try_from(ticks)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::input("invalid time unit"))
}

pub fn exact(text: &str, unit: Tick) -> Result<i128> {
    let (num, den) = scaled_decimal(text, unit)?;
    if num % den != 0 {
        return Err(Error::new(
            "TIME_PRECISION",
            format!("{text} cannot be represented in femtoseconds"),
        ));
    }
    Ok(num / den)
}

fn scaled_decimal(text: &str, unit: Tick) -> Result<(i128, i128)> {
    let text = text.trim();
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((m, e)) => (
            m,
            e.parse::<i32>()
                .map_err(|_| Error::input(format!("invalid time {text:?}")))?,
        ),
        None => (text, 0),
    };
    let digits = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
    let mut number = 0i128;
    let mut fraction = 0i32;
    let mut dot = false;
    let mut seen = false;
    for byte in digits.bytes() {
        match byte {
            b'0'..=b'9' => {
                number = number
                    .checked_mul(10)
                    .and_then(|n| n.checked_add(i128::from(byte - b'0')))
                    .ok_or_else(overflow)?;
                if dot {
                    fraction = fraction.checked_add(1).ok_or_else(overflow)?;
                }
                seen = true;
            }
            b'.' if !dot => dot = true,
            b'_' => {}
            _ => return Err(Error::input(format!("invalid time {text:?}"))),
        }
    }
    if !seen {
        return Err(Error::input(format!("missing time value in {text:?}")));
    }
    if mantissa.starts_with('-') {
        number = -number;
    }
    let shift = exponent.checked_sub(fraction).ok_or_else(overflow)?;
    let power = 10i128
        .checked_pow(shift.unsigned_abs())
        .ok_or_else(overflow)?;
    let scaled = number.checked_mul(i128::from(unit)).ok_or_else(overflow)?;
    if shift >= 0 {
        Ok((scaled.checked_mul(power).ok_or_else(overflow)?, 1))
    } else {
        Ok((scaled, power))
    }
}

pub fn overflow() -> Error {
    Error::new("TIME_OVERFLOW", "time exceeds the supported integer range")
}
