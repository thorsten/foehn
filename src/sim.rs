//! A pretend heat pump speaking the real wire protocol.
//!
//! Used by the tests and by `port = "sim://"`, so the REST API and the Home
//! Assistant integration can be tried without touching the real device.

use std::collections::BTreeMap;

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tracing::debug;

use crate::frame::{self, DLE, STATUS_GET, STATUS_SET, STX};
use crate::registers::{Field, FieldKind, Model};

/// Register address -> data bytes.
type Memory = BTreeMap<Vec<u8>, Vec<u8>>;

const DEMO: &[(&str, &str, f64)] = &[
    ("sGlobal", "outsideTemp", 3.2),
    ("sGlobal", "flowTemp", 34.5),
    ("sGlobal", "returnTemp", 29.8),
    ("sGlobal", "hotGasTemp", 61.2),
    ("sGlobal", "dhwTemp", 47.8),
    ("sGlobal", "evaporatorTemp", -1.5),
    ("sGlobal", "condenserTemp", 33.0),
    ("sGlobal", "insideTemp", 21.4),
    ("sGlobal", "relHumidity", 43.5),
    ("sGlobal", "dewPoint", 8.6),
    ("sGlobal", "compressor", 1.0),
    ("sGlobal", "heatingCircuitPump", 1.0),
    ("sGlobal", "actualPower_Qc", 4.2),
    ("sGlobal", "actualPower_Pel", 1.1),
    ("sGlobal", "flowRate", 14.5),
    ("sGlobal", "p_HCw", 1.6),
    ("sGlobal", "P_Nd", 6.1),
    ("sGlobal", "P_Hd", 18.4),
    ("sGlobal", "inputVentilatorSpeed", 28.0),
    ("sGlobal", "outputVentilatorSpeed", 28.0),
    ("sGlobal", "mainVentilatorSpeed", 41.0),
    ("sDHW", "dhwTemp", 47.8),
    ("sDHW", "outsideTemp", 3.2),
    ("sDHW", "dhwSetTemp", 48.0),
    ("sDHW", "dhwOpMode", 1.0),
    ("sHC1", "outsideTemp", 3.2),
    ("sHC1", "returnTemp", 29.8),
    ("sHC1", "flowTemp", 34.5),
    ("sHC1", "heatSetTemp", 31.0),
    ("sHC1", "heatTemp", 30.2),
    ("sHC1", "roomSetTemp", 21.5),
    ("sHC1", "insideTempRC", 21.4),
    ("sHC1", "seasonMode", 1.0),
    ("sHC1", "hcOpMode", 1.0),
    ("sHistory", "compressorHeating", 4711.0),
    ("sHistory", "compressorDHW", 815.0),
    ("sFirmware", "version", 539.0),
    ("sTimedate", "hour", 19.0),
    ("sTimedate", "min", 55.0),
    ("sTimedate", "year", 2026.0),
    ("sTimedate", "month", 12.0),
    ("sTimedate", "day", 26.0),
    ("pOpMode", "value", 11.0),
    ("p01RoomTempDayHC1", "value", 21.5),
    ("p02RoomTempNightHC1", "value", 20.0),
    ("p03RoomTempStandbyHC1", "value", 16.0),
    ("p04DHWsetDayTemp", "value", 48.0),
    ("p05DHWsetNightTemp", "value", 45.0),
    ("p07FanStageDay", "value", 2.0),
    ("p08FanStageNight", "value", 1.0),
    ("p13GradientHC1", "value", 0.4),
    ("sHeatHCTotal", "value", 345.0),
    ("sHeatDHWTotal", "value", 210.0),
    ("sElectrHCTotal", "value", 456.0),
    ("sElectrDHWTotal", "value", 320.0),
    ("p01-p12", "p01RoomTempDay", 21.5),
    ("p01-p12", "p04DHWsetTempDay", 48.0),
];

/// Thousands of the demo counters (the second register of a counter pair).
const DEMO_HIGH: &[(&str, u16)] = &[
    ("sHeatHCTotal", 12),
    ("sHeatDHWTotal", 4),
    ("sElectrHCTotal", 3),
    ("sElectrDHWTotal", 1),
];

#[derive(Debug, Default, Clone)]
pub struct SimOptions {
    /// Registers this pretend heat pump does not have.
    pub missing: Vec<String>,
}

fn data_len(cmd_len: usize, fields: &[Field]) -> usize {
    let digits = fields.iter().map(|f| f.pos + f.len).max().unwrap_or(0);
    let header = 2 + cmd_len * 2;
    (digits.saturating_sub(header).div_ceil(2)).max(2)
}

fn poke(data: &mut [u8], cmd_len: usize, field: &Field, value: f64) {
    let mut hex = frame::hex(data);
    let Some(pos) = field.pos.checked_sub(2 + cmd_len * 2) else {
        return;
    };
    if pos + field.len > hex.len() {
        return;
    }
    let raw: u64 = match field.kind {
        FieldKind::EspMant => (value as f32).to_bits() as u64,
        FieldKind::Year => (value - 2000.0) as u64,
        kind if kind.is_bit() => {
            let (bit, inverted) = kind.bit().unwrap();
            let nibble = u64::from_str_radix(&hex[pos..pos + 1], 16).unwrap_or(0);
            if (value != 0.0) != inverted {
                nibble | 1 << bit
            } else {
                nibble & !(1 << bit)
            }
        }
        _ => (value * field.div).round() as i64 as u64,
    };
    let mask = (1u64 << (field.len * 4)) - 1;
    hex.replace_range(
        pos..pos + field.len,
        &format!("{:0width$X}", raw & mask, width = field.len),
    );
    if let Some(bytes) = frame::parse_hex(&hex) {
        data.copy_from_slice(&bytes);
    }
}

fn memory(model: &Model, options: &SimOptions) -> Memory {
    let mut memory = Memory::new();
    for register in model.registers.values() {
        if options.missing.contains(&register.name) {
            continue;
        }
        let len = data_len(register.cmd.len(), model.fields(register));
        let data = memory.entry(register.cmd.clone()).or_default();
        if data.len() < len {
            data.resize(len, 0);
        }
        if let Some(high) = &register.cmd_high {
            memory.entry(high.clone()).or_insert_with(|| vec![0, 0]);
        }
    }
    for (name, field, value) in DEMO {
        let Some(register) = model.register(name) else {
            continue;
        };
        let Some(field) = model.fields(register).iter().find(|f| f.name == *field) else {
            continue;
        };
        if let Some(data) = memory.get_mut(&register.cmd) {
            poke(data, register.cmd.len(), field, *value);
        }
    }
    for (name, thousands) in DEMO_HIGH {
        let high = model.register(name).and_then(|r| r.cmd_high.as_ref());
        if let Some(data) = high.and_then(|cmd| memory.get_mut(cmd)) {
            data.copy_from_slice(&thousands.to_be_bytes());
        }
    }
    memory
}

/// Starts a simulated heat pump and returns our end of the "serial line".
pub fn spawn(model: &Model, options: SimOptions) -> DuplexStream {
    let (ours, theirs) = tokio::io::duplex(1024);
    let memory = memory(model, &options);
    tokio::spawn(async move {
        if let Err(e) = serve(theirs, memory).await {
            debug!("simulator stopped: {e}");
        }
    });
    ours
}

async fn serve(mut io: DuplexStream, mut memory: Memory) -> std::io::Result<()> {
    loop {
        if io.read_u8().await? != STX {
            continue;
        }
        io.write_all(&[DLE]).await?;

        let mut raw = Vec::new();
        while frame::find_end(&raw).is_none() {
            raw.push(io.read_u8().await?);
        }
        let Ok(request) = frame::decode_raw(&raw) else {
            continue;
        };
        io.write_all(&[DLE, STX]).await?;
        if io.read_u8().await? != DLE {
            continue;
        }

        let payload = request.payload();
        let answer = match request.status {
            STATUS_GET => match memory.get(payload) {
                Some(data) => frame::encode(STATUS_GET, &[payload, data].concat()),
                None if payload.len() > 1 => frame::encode(0x04, payload),
                None => frame::encode(0x03, payload),
            },
            STATUS_SET => {
                // Addresses are 3 bytes in the 0A/0B/0C pages and 1 byte otherwise.
                let cmd_len = [3, 1]
                    .into_iter()
                    .find(|len| payload.len() >= *len && memory.contains_key(&payload[..*len]));
                match cmd_len {
                    Some(len) => {
                        let (cmd, new) = payload.split_at(len);
                        let data = memory.get_mut(cmd).unwrap();
                        let n = data.len().min(new.len());
                        data[..n].copy_from_slice(&new[..n]);
                        frame::encode(STATUS_SET, cmd)
                    }
                    None => frame::encode(0x04, payload),
                }
            }
            _ => frame::encode(0x03, payload),
        };
        io.write_all(&answer).await?;
        // The final acknowledgement.
        io.read_u8().await?;
    }
}
