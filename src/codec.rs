//! Turns answer bytes into values and values into bytes to write.

use serde::Serialize;
use thiserror::Error;

use crate::frame;
use crate::registers::{Field, FieldKind, Maps, Model, Register};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Number(f64),
    Text(String),
}

impl Value {
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// Plain text form, as published on MQTT.
    pub fn to_plain(&self) -> String {
        match self {
            Self::Bool(true) => "ON".into(),
            Self::Bool(false) => "OFF".into(),
            Self::Number(n) => format_number(*n),
            Self::Text(t) => t.clone(),
        }
    }
}

pub fn format_number(n: f64) -> String {
    let rounded = (n * 1000.0).round() / 1000.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        rounded.to_string()
    }
}

fn round(n: f64) -> f64 {
    (n * 10_000.0).round() / 10_000.0
}

fn quarters_to_time(raw: u32) -> String {
    if raw == 0x80 {
        "n.a.".into()
    } else {
        format!("{:02}:{:02}", raw / 4, raw % 4 * 15)
    }
}

fn lookup(map: &std::collections::BTreeMap<String, String>, key: &str) -> Value {
    Value::Text(
        map.get(key)
            .cloned()
            .unwrap_or_else(|| format!("unknown({key})")),
    )
}

/// Decodes one field out of `message` (hex digits of checksum + payload).
/// Returns `None` when the answer is too short for the field or the field is not available.
pub fn parse_field(field: &Field, message: &str, maps: &Maps) -> Option<Value> {
    let digits = message.get(field.pos..field.pos + field.len)?;
    let raw = u32::from_str_radix(digits, 16).ok();
    let swapped = || {
        (digits.len() == 4)
            .then(|| u32::from_str_radix(&format!("{}{}", &digits[2..], &digits[..2]), 16).ok())
            .flatten()
    };
    let number = |n: f64| {
        Value::Number(if field.div == 1.0 {
            n
        } else {
            round(n / field.div)
        })
    };

    Some(match field.kind {
        FieldKind::Na => return None,
        FieldKind::Raw => Value::Text(digits.to_string()),
        FieldKind::Hex => number(raw? as f64),
        FieldKind::Hex2int => number(raw? as u16 as i16 as f64),
        FieldKind::Year => number(raw? as f64 + 2000.0),
        FieldKind::EspMant => number(round(f32::from_bits(raw?) as f64)),
        FieldKind::Hexdate => {
            let v = raw?;
            Value::Text(format!("{:02}.{:02}", v / 100, v % 100))
        }
        FieldKind::Turnhexdate => {
            let v = swapped()?;
            Value::Text(format!("{:02}.{:02}", v / 100, v % 100))
        }
        FieldKind::Hex2time => {
            let v = raw?;
            Value::Text(format!("{:02}:{:02}", v / 100, v % 100))
        }
        FieldKind::Turnhex2time => {
            let v = swapped()?;
            Value::Text(format!("{:02}:{:02}", v / 100, v % 100))
        }
        FieldKind::Swver => {
            let v = raw?;
            Value::Text(format!("{}.{:02}", v >> 8, v & 0xFF))
        }
        FieldKind::Hex2ascii => {
            let bytes = frame::parse_hex(digits)?;
            let text: String = bytes
                .iter()
                .map(|b| *b as char)
                .filter(|c| c.is_ascii_graphic() || *c == ' ')
                .collect();
            Value::Text(text.trim().to_ascii_uppercase())
        }
        FieldKind::Opmode => lookup(&maps.opmode, &raw?.to_string()),
        FieldKind::Opmode2 => lookup(&maps.opmode2, &raw?.to_string()),
        FieldKind::Opmodehc => lookup(&maps.opmodehc, &raw?.to_string()),
        FieldKind::Faultmap => lookup(&maps.faultmap, &raw?.to_string()),
        FieldKind::Somwinmode => lookup(&maps.somwinmode, digits),
        FieldKind::Weekday => lookup(&maps.weekday, digits),
        FieldKind::Hex2error => {
            // Bit n (counted from the lowest bit of the first byte) stands for fault n+1.
            let bytes = frame::parse_hex(digits)?;
            let faults: Vec<&str> = bytes
                .iter()
                .enumerate()
                .flat_map(|(i, byte)| {
                    (0..8)
                        .filter(move |bit| byte >> bit & 1 == 1)
                        .map(move |bit| i * 8 + bit + 1)
                })
                .filter_map(|n| maps.faultmap.get(&n.to_string()).map(String::as_str))
                .collect();
            Value::Text(if faults.is_empty() {
                "none".into()
            } else {
                faults.join(",")
            })
        }
        FieldKind::Quater => Value::Text(quarters_to_time(raw?)),
        kind => {
            let (bit, inverted) = kind.bit()?;
            Value::Bool((raw? >> bit & 1 == 1) != inverted)
        }
    })
}

/// Decodes all fields of a register answer.
pub fn parse(model: &Model, register: &Register, message: &[u8]) -> Vec<(String, Value)> {
    let hex = frame::hex(message);
    let fields = model.fields(register);
    if fields.is_empty() {
        // No layout known: hand out the raw data behind the register address.
        let data = hex.get(2 + register.cmd.len() * 2..).unwrap_or_default();
        return vec![("raw".into(), Value::Text(data.to_string()))];
    }
    fields
        .iter()
        .filter_map(|f| parse_field(f, &hex, &model.maps).map(|v| (f.name.clone(), v)))
        .collect()
}

#[derive(Debug, Error, PartialEq)]
pub enum EncodeError {
    #[error("register {0} cannot be written")]
    NotWritable(String),
    #[error("'{0}' is not a number")]
    NotANumber(String),
    #[error("value {value} is outside the allowed range {min} .. {max}")]
    OutOfRange {
        value: String,
        min: String,
        max: String,
    },
    #[error("'{0}' is not a time, expected HH:MM")]
    NotATime(String),
    #[error("expected a time span like 06:00--22:00, got '{0}'")]
    NotASpan(String),
    #[error("unknown mode '{got}', expected one of: {known}")]
    UnknownMode { got: String, known: String },
}

fn time_to_quarters(text: &str, allow_24: bool) -> Result<i64, EncodeError> {
    let bad = || EncodeError::NotATime(text.to_string());
    if text == "n.a." {
        return Ok(0x80);
    }
    let (h, m) = text.split_once(':').ok_or_else(bad)?;
    let h: i64 = h.parse().map_err(|_| bad())?;
    let m: i64 = m.parse().map_err(|_| bad())?;
    let valid = (0..24).contains(&h) && (0..60).contains(&m) || (allow_24 && h == 24 && m == 0);
    if !valid {
        return Err(bad());
    }
    Ok(h * 4 + m / 15)
}

fn put(
    message: &mut String,
    field: &Field,
    value: i64,
    register: &Register,
) -> Result<(), EncodeError> {
    // Layout positions include the checksum, the message to send does not.
    let pos = field
        .pos
        .checked_sub(2)
        .filter(|pos| pos + field.len <= message.len())
        .ok_or_else(|| EncodeError::NotWritable(register.name.clone()))?;
    let mask = (1u64 << (field.len * 4)) - 1;
    let digits = format!("{:0width$X}", value as u64 & mask, width = field.len);
    message.replace_range(pos..pos + field.len, &digits);
    Ok(())
}

/// Builds the payload (register address + data) that writes `input` to `register`.
pub fn encode_set(model: &Model, register: &Register, input: &str) -> Result<Vec<u8>, EncodeError> {
    let not_writable = || EncodeError::NotWritable(register.name.clone());
    if !register.writable {
        return Err(not_writable());
    }
    let fields = model.fields(register);
    let first = fields.first().ok_or_else(not_writable)?;
    let input = input.trim();
    let mut message = format!("{}0000", frame::hex(&register.cmd));

    match first.kind {
        FieldKind::Opmode => {
            let number = model
                .maps
                .opmode
                .iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(input))
                .and_then(|(number, _)| number.parse::<i64>().ok())
                .ok_or_else(|| EncodeError::UnknownMode {
                    got: input.to_string(),
                    known: model
                        .maps
                        .opmode
                        .values()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", "),
                })?;
            put(&mut message, first, number, register)?;
        }
        FieldKind::Quater if fields.len() == 2 => {
            let (start, end) = input
                .split_once("--")
                .ok_or_else(|| EncodeError::NotASpan(input.to_string()))?;
            put(
                &mut message,
                first,
                time_to_quarters(start.trim(), false)?,
                register,
            )?;
            put(
                &mut message,
                &fields[1],
                time_to_quarters(end.trim(), true)?,
                register,
            )?;
        }
        FieldKind::Quater => {
            put(
                &mut message,
                first,
                time_to_quarters(input, false)?,
                register,
            )?;
        }
        FieldKind::Hex | FieldKind::Hex2int => {
            let value: f64 = input
                .replace(',', ".")
                .parse()
                .ok()
                .filter(|v: &f64| v.is_finite())
                .ok_or_else(|| EncodeError::NotANumber(input.to_string()))?;
            let limit = |text: &Option<String>| text.as_deref().and_then(|t| t.parse::<f64>().ok());
            if let (Some(min), Some(max)) = (limit(&register.min), limit(&register.max))
                && !(min..=max).contains(&value)
            {
                return Err(EncodeError::OutOfRange {
                    value: format_number(value),
                    min: format_number(min),
                    max: format_number(max),
                });
            }
            put(
                &mut message,
                first,
                (value * first.div).round() as i64,
                register,
            )?;
        }
        _ => return Err(not_writable()),
    }

    frame::parse_hex(&message).ok_or_else(not_writable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registers::Firmware;

    fn model() -> Model {
        Model::new(Firmware::V539)
    }

    fn bytes(hex: &str) -> Vec<u8> {
        frame::parse_hex(hex).unwrap()
    }

    fn get<'a>(values: &'a [(String, Value)], name: &str) -> &'a Value {
        &values.iter().find(|(n, _)| n == name).unwrap().1
    }

    #[test]
    fn parses_single_temperature() {
        let model = model();
        let register = model.register("p01RoomTempDayHC1").unwrap();
        let values = parse(&model, register, &bytes("F70B000500E6"));
        assert_eq!(values, [("value".to_string(), Value::Number(23.0))]);
    }

    #[test]
    fn parses_block_register_of_old_firmware() {
        // Sample answer of register 17 quoted in the FHEM module.
        let model = Model::new(Firmware::V206);
        let register = model.register("p01-p12").unwrap();
        let values = parse(
            &model,
            register,
            &bytes("B81700C800BE00A001C20190006402010000E601D602"),
        );
        assert_eq!(get(&values, "p01RoomTempDay"), &Value::Number(20.0));
        assert_eq!(get(&values, "p02RoomTempNight"), &Value::Number(19.0));
        assert_eq!(get(&values, "p04DHWsetTempDay"), &Value::Number(45.0));
        assert_eq!(get(&values, "p07FanStageDay"), &Value::Number(2.0));
        assert_eq!(get(&values, "p11DHWsetTempManual"), &Value::Number(47.0));
    }

    #[test]
    fn parses_negative_temperatures_bits_and_floats() {
        let model = model();
        let register = model.register("sGlobal").unwrap();
        // checksum, FB, collector, outside = -4.5, then zeros.
        let mut message = bytes("00FB0000FFD3");
        message.resize(60, 0);
        message[22] = 0x20; // digit 44: heating circuit pump
        message[23] = 0x08; // digits 46/47: compressor
        message[47..51].copy_from_slice(&3.5f32.to_bits().to_be_bytes());
        let values = parse(&model, register, &message);
        assert_eq!(get(&values, "outsideTemp"), &Value::Number(-4.5));
        assert_eq!(get(&values, "heatingCircuitPump"), &Value::Bool(true));
        assert_eq!(get(&values, "dhwPump"), &Value::Bool(false));
        assert_eq!(get(&values, "compressor"), &Value::Bool(true));
        // Inverted bits read as true when the bit is clear.
        assert_eq!(get(&values, "highPressureSensor"), &Value::Bool(true));
        assert_eq!(get(&values, "actualPower_Qc"), &Value::Number(3.5));
        // The answer is too short for the last field, so it is left out.
        assert!(values.iter().all(|(n, _)| n != "humidityAirOut"));
    }

    #[test]
    fn parses_modes_times_and_firmware() {
        let model = model();
        let op = model.register("pOpMode").unwrap();
        assert_eq!(
            parse(&model, op, &bytes("000A01120B00"))[0].1,
            Value::Text("automatic".into())
        );
        let prog = model.register("programHC1_Mo_0").unwrap();
        let values = parse(
            &model,
            prog,
            &bytes("00")
                .into_iter()
                .chain(prog.cmd.clone())
                .chain([0x18, 0x58])
                .collect::<Vec<_>>(),
        );
        assert_eq!(get(&values, "start"), &Value::Text("06:00".into()));
        assert_eq!(get(&values, "end"), &Value::Text("22:00".into()));
        let firmware = model.register("sFirmware").unwrap();
        assert_eq!(
            parse(&model, firmware, &bytes("00FD021B"))[0].1,
            Value::Text("05.39".into())
        );
    }

    #[test]
    fn encodes_values_like_fhem() {
        let model = model();
        let set = |name: &str, value: &str| {
            encode_set(&model, model.register(name).unwrap(), value).map(|b| frame::hex(&b))
        };
        assert_eq!(set("p01RoomTempDayHC1", "21.5").unwrap(), "0B000500D7");
        assert_eq!(set("p01RoomTempDayHC1", "21,5").unwrap(), "0B000500D7");
        assert_eq!(set("p86OutTempCorrection", "-2").unwrap(), "0A05A3FFEC");
        assert_eq!(set("pOpMode", "DHWmode").unwrap(), "0A01120500");
        assert_eq!(set("p07FanStageDay", "2").unwrap(), "0A056C0002");
        assert_eq!(set("p13GradientHC1", "0.45").unwrap(), "0B010E002D");
        assert_eq!(set("programHC1_Mo_0", "06:00--22:00").unwrap(), {
            let cmd = frame::hex(&model.register("programHC1_Mo_0").unwrap().cmd);
            format!("{cmd}1858")
        });
        assert_eq!(set("programHC1_Mo_0", "n.a.--n.a.").unwrap()[6..], *"8080");
    }

    #[test]
    fn rejects_bad_input() {
        let model = model();
        let set =
            |name: &str, value: &str| encode_set(&model, model.register(name).unwrap(), value);
        assert!(matches!(
            set("p01RoomTempDayHC1", "40"),
            Err(EncodeError::OutOfRange { .. })
        ));
        assert_eq!(
            set("p01RoomTempDayHC1", "warm"),
            Err(EncodeError::NotANumber("warm".into()))
        );
        assert!(matches!(
            set("pOpMode", "turbo"),
            Err(EncodeError::UnknownMode { .. })
        ));
        assert!(matches!(
            set("programHC1_Mo_0", "25:00--26:00"),
            Err(EncodeError::NotATime(_))
        ));
        assert!(matches!(
            set("sGlobal", "1"),
            Err(EncodeError::NotWritable(_))
        ));
    }
}
