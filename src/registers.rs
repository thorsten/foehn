//! The register model: which registers a firmware has and how their bytes are laid out.
//!
//! The tables themselves live in `data/thz-registers.json`. They are extracted from
//! FHEM's `00_THZ.pm` with `tools/extract_tables.pl`.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::frame;

const TABLES: &str = include_str!("../data/thz-registers.json");

/// Hand-maintained additions from the manufacturer's installation manual. They
/// live in their own file so the FHEM tables can be regenerated at any time.
const OVERRIDES: &str = include_str!("../data/manual-overrides.json");

#[derive(Debug, Deserialize)]
struct Limit {
    min: Option<String>,
    max: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Overrides {
    /// Fault codes FHEM does not know. Never replaces a code FHEM has.
    faultmap: BTreeMap<String, String>,
    /// Tighter write limits, by register name.
    limits: BTreeMap<String, Limit>,
    /// Layouts that replace FHEM's for one firmware: firmware -> layout name -> fields.
    #[serde(default)]
    layouts: BTreeMap<String, BTreeMap<String, Vec<Field>>>,
}

/// How a field is stored inside an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Hex,
    Hex2int,
    Year,
    Hexdate,
    Turnhexdate,
    Hex2time,
    Turnhex2time,
    Swver,
    Hex2ascii,
    Opmode,
    Opmode2,
    Opmodehc,
    #[serde(rename = "esp_mant")]
    EspMant,
    Somwinmode,
    Hex2error,
    Weekday,
    Faultmap,
    Quater,
    Bit0,
    Bit1,
    Bit2,
    Bit3,
    Nbit0,
    Nbit1,
    Raw,
    Na,
}

impl FieldKind {
    pub fn is_bit(self) -> bool {
        self.bit().is_some()
    }

    /// Bit number and whether the bit is inverted.
    pub fn bit(self) -> Option<(u8, bool)> {
        match self {
            Self::Bit0 => Some((0, false)),
            Self::Bit1 => Some((1, false)),
            Self::Bit2 => Some((2, false)),
            Self::Bit3 => Some((3, false)),
            Self::Nbit0 => Some((0, true)),
            Self::Nbit1 => Some((1, true)),
            _ => None,
        }
    }

    pub fn is_numeric(self) -> bool {
        matches!(self, Self::Hex | Self::Hex2int | Self::Year | Self::EspMant)
    }
}

/// One value inside an answer. `pos` and `len` count hex digits, starting at the checksum.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Field {
    pub name: String,
    pub pos: usize,
    pub len: usize,
    pub kind: FieldKind,
    pub div: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Maps {
    pub opmode: BTreeMap<String, String>,
    pub opmodehc: BTreeMap<String, String>,
    pub opmode2: BTreeMap<String, String>,
    pub somwinmode: BTreeMap<String, String>,
    pub weekday: BTreeMap<String, String>,
    pub faultmap: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct RawRegister {
    name: String,
    cmd2: Option<String>,
    cmd3: Option<String>,
    parent: Option<String>,
    #[serde(rename = "type")]
    layout: Option<String>,
    #[serde(rename = "argMin")]
    min: Option<String>,
    #[serde(rename = "argMax")]
    max: Option<String>,
    unit: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawTables {
    source: String,
    layouts: BTreeMap<String, Vec<Field>>,
    groups: BTreeMap<String, Vec<RawRegister>>,
    maps: Maps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Firmware {
    #[serde(rename = "2.06")]
    V206,
    #[serde(rename = "2.14")]
    V214,
    #[serde(rename = "2.14j")]
    V214j,
    #[serde(rename = "4.39")]
    V439,
    #[serde(rename = "4.39technician")]
    V439Technician,
    /// The 5.39 registers with the layouts observed on a real 5.09 device.
    #[serde(rename = "5.09")]
    V509,
    #[serde(rename = "5.39")]
    V539,
    #[serde(rename = "5.39technician")]
    V539Technician,
}

impl Firmware {
    pub const ALL: [Firmware; 8] = [
        Self::V206,
        Self::V214,
        Self::V214j,
        Self::V439,
        Self::V439Technician,
        Self::V509,
        Self::V539,
        Self::V539Technician,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::V206 => "2.06",
            Self::V214 => "2.14",
            Self::V214j => "2.14j",
            Self::V439 => "4.39",
            Self::V439Technician => "4.39technician",
            Self::V509 => "5.09",
            Self::V539 => "5.39",
            Self::V539Technician => "5.39technician",
        }
    }

    /// The old firmware generation with block registers.
    pub fn is_v2(self) -> bool {
        matches!(self, Self::V206 | Self::V214 | Self::V214j)
    }

    /// Register groups that make up this firmware. Later groups win.
    fn groups(self) -> (&'static [&'static str], &'static [&'static str]) {
        match self {
            Self::V206 => (&["getsonly2xx", "getsonly206"], &["sets206"]),
            Self::V214 => (&["getsonly2xx", "getsonly214"], &["sets206", "setsonly214"]),
            Self::V214j => (
                &["getsonly2xx", "getsonly214j"],
                &["sets206", "setsonly214"],
            ),
            Self::V439 => (&["getsonly439"], &["sets439539common", "sets439only"]),
            Self::V439Technician => (
                &["getsonly439"],
                &["sets439539common", "sets439only", "setsX39technician"],
            ),
            Self::V509 | Self::V539 => (&["getsonly539"], &["sets439539common", "sets539only"]),
            Self::V539Technician => (
                &["getsonly539"],
                &["sets439539common", "sets539only", "setsX39technician"],
            ),
        }
    }
}

impl fmt::Display for Firmware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Firmware {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|f| f.as_str() == s.trim())
            .ok_or_else(|| {
                let known: Vec<_> = Self::ALL.iter().map(|f| f.as_str()).collect();
                format!(
                    "unknown firmware '{s}', expected one of: {}",
                    known.join(", ")
                )
            })
    }
}

/// What a register is for. Decides how often it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// Live values: temperatures, pumps, fans.
    Status,
    /// Energy counters.
    Energy,
    /// Things that rarely change: operating hours, fault list, firmware.
    Slow,
    /// Settings (the p-parameters).
    Parameter,
    /// Weekly time programs.
    Program,
    /// Technician functions. Never read automatically.
    Technician,
}

impl Category {
    fn of(name: &str) -> Self {
        if name.starts_with('z') || name == "ResetErrors" {
            Self::Technician
        } else if name.starts_with("program") {
            Self::Program
        } else if name.starts_with('s') {
            if name.ends_with("Day") || name.ends_with("Total") {
                Self::Energy
            } else if matches!(
                name,
                "sHistory" | "sLast10errors" | "sFirmware" | "sFirmware-Id" | "sTimedate"
            ) {
                Self::Slow
            } else {
                Self::Status
            }
        } else {
            Self::Parameter
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Register {
    pub name: String,
    /// Register address, 1 or 3 bytes.
    #[serde(serialize_with = "ser_hex")]
    pub cmd: Vec<u8>,
    /// Second register holding the thousands of a counter.
    #[serde(
        serialize_with = "ser_opt_hex",
        skip_serializing_if = "Option::is_none"
    )]
    pub cmd_high: Option<Vec<u8>>,
    pub layout: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub writable: bool,
    pub category: Category,
}

fn ser_hex<S: serde::Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&frame::hex(bytes))
}

fn ser_opt_hex<S: serde::Serializer>(bytes: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&frame::hex(bytes.as_deref().unwrap_or_default()))
}

/// Everything known about one firmware.
#[derive(Debug)]
pub struct Model {
    pub firmware: Firmware,
    pub source: String,
    pub registers: BTreeMap<String, Register>,
    pub layouts: BTreeMap<String, Vec<Field>>,
    pub maps: Maps,
}

impl Model {
    pub fn new(firmware: Firmware) -> Self {
        let tables: RawTables =
            serde_json::from_str(TABLES).expect("embedded register tables are valid");
        let (gets, sets) = firmware.groups();

        let mut registers = BTreeMap::new();
        let mut add = |group: &str, in_sets: bool| {
            let entries = tables
                .groups
                .get(group)
                .unwrap_or_else(|| panic!("register group {group} missing in tables"));
            for raw in entries {
                // Entries with a parent are single values of a block register (old
                // firmware). Reading the block already yields them.
                let (Some(cmd), None) = (&raw.cmd2, &raw.parent) else {
                    continue;
                };
                let cmd = frame::parse_hex(cmd).expect("register address is hex");
                let layout = raw
                    .layout
                    .clone()
                    .filter(|l| tables.layouts.contains_key(l));
                let writable = in_sets && !firmware.is_v2() && layout.is_some();
                registers.insert(
                    raw.name.clone(),
                    Register {
                        name: raw.name.clone(),
                        cmd,
                        cmd_high: raw.cmd3.as_deref().and_then(frame::parse_hex),
                        layout,
                        min: raw.min.clone(),
                        max: raw.max.clone(),
                        unit: raw.unit.clone(),
                        writable,
                        category: Category::of(&raw.name),
                    },
                );
            }
        };
        for group in gets {
            add(group, false);
        }
        for group in sets {
            add(group, true);
        }

        let overrides: Overrides =
            serde_json::from_str(OVERRIDES).expect("embedded overrides are valid");
        let mut maps = tables.maps;
        for (code, name) in overrides.faultmap {
            maps.faultmap.entry(code).or_insert(name);
        }
        for (name, limit) in overrides.limits {
            if let Some(register) = registers.get_mut(&name) {
                register.min = limit.min.or(register.min.take());
                register.max = limit.max.or(register.max.take());
            }
        }

        let mut layouts = tables.layouts;
        if let Some(replacements) = overrides.layouts.get(firmware.as_str()) {
            for (name, fields) in replacements {
                layouts.insert(name.clone(), fields.clone());
            }
        }

        Self {
            firmware,
            source: tables.source,
            registers,
            layouts,
            maps,
        }
    }

    pub fn register(&self, name: &str) -> Option<&Register> {
        self.registers.get(name)
    }

    pub fn fields(&self, register: &Register) -> &[Field] {
        register
            .layout
            .as_ref()
            .and_then(|l| self.layouts.get(l))
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// A register with exactly one value, published under the register name itself.
    pub fn is_single(&self, register: &Register) -> bool {
        let fields = self.fields(register);
        fields.len() == 1 && fields[0].name == "value"
    }

    /// Unit of a field. Single registers carry it in the table, for block registers
    /// it is derived from the field name.
    pub fn unit(&self, register: &Register, field: &Field) -> Option<String> {
        if let Some(unit) = &register.unit {
            return Some(unit.clone());
        }
        if !field.kind.is_numeric() {
            return None;
        }
        let name = field.name.as_str();
        let lower = name.to_ascii_lowercase();
        let unit = if register.name == "sHistory" {
            "h"
        } else if lower.contains("temp") || name == "dewPoint" {
            "°C"
        } else if lower.contains("humidity") {
            "%"
        } else if matches!(name, "P_Nd" | "P_Hd" | "p_HCw") {
            "bar"
        } else if name.starts_with("actualPower") {
            "kW"
        } else if name == "flowRate" {
            "l/min"
        } else {
            return None;
        };
        Some(unit.to_string())
    }

    /// Reading key of a field: `register` for single registers, `register.field` otherwise.
    pub fn key(&self, register: &Register, field: &str) -> String {
        if self.is_single(register) {
            register.name.clone()
        } else {
            format!("{}.{}", register.name, field)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_firmware_builds_a_model() {
        for firmware in Firmware::ALL {
            let model = Model::new(firmware);
            assert!(model.register("sGlobal").is_some(), "{firmware}");
            assert_eq!(firmware.as_str().parse::<Firmware>(), Ok(firmware));
        }
    }

    #[test]
    fn firmware_539_has_the_expected_registers() {
        let model = Model::new(Firmware::V539);
        let room = model.register("p01RoomTempDayHC1").unwrap();
        assert_eq!(room.cmd, [0x0B, 0x00, 0x05]);
        assert!(room.writable);
        assert!(model.is_single(room));
        assert_eq!(room.category, Category::Parameter);

        let heat = model.register("sHeatHCTotal").unwrap();
        assert_eq!(heat.cmd_high.as_deref(), Some(&[0x0A, 0x09, 0x31][..]));
        assert!(!heat.writable);
        assert_eq!(heat.category, Category::Energy);

        assert!(model.register("sFlowRate").is_some());
        assert!(model.register("zPumpHC").is_none());
        assert!(Model::new(Firmware::V439).register("sFlowRate").is_none());
        assert!(
            Model::new(Firmware::V539Technician)
                .register("zPumpHC")
                .is_some()
        );
    }

    #[test]
    fn manual_overrides_add_faults_and_tighten_limits() {
        let model = Model::new(Firmware::V539);
        // Added from the manual.
        assert_eq!(model.maps.faultmap["8"], "F08_HotGasTemperatureTooHigh");
        assert_eq!(model.maps.faultmap["39"], "F39_FloatSwitchDefrostPan");
        // FHEM's own names stay.
        assert_eq!(model.maps.faultmap["3"], "F03_HighPreasureGuardFault");

        let room = model.register("p01RoomTempDayHC1").unwrap();
        assert_eq!(
            (room.min.as_deref(), room.max.as_deref()),
            (Some("12"), Some("30"))
        );
        let influence = model.register("p15RoomInfluenceHC1").unwrap();
        assert_eq!(
            (influence.min.as_deref(), influence.max.as_deref()),
            (Some("0"), Some("10"))
        );
        let hysteresis = model.register("p32HystDHW").unwrap();
        assert_eq!(
            (hysteresis.min.as_deref(), hysteresis.max.as_deref()),
            (Some("2"), Some("10"))
        );
        // Untouched registers keep FHEM's limits.
        let dhw = model.register("p04DHWsetDayTemp").unwrap();
        assert_eq!(
            (dhw.min.as_deref(), dhw.max.as_deref()),
            (Some("10"), Some("55"))
        );
    }

    #[test]
    fn firmware_509_reads_the_switch_states_of_scontrol_like_sglobal() {
        // Both answers were read from an LWZ 304 trend with firmware 5.09 within a
        // second, compressor and heating circuit pump running, no booster stage.
        let global = frame::parse_hex(
            "67FBFDA80060013400FC026201BFFDA8FDA8001E0126600811019A019A0258001A002A0012\
             00650000000001A8053F45C67B333FF8C49C05BC00AF0121000000F90136004F003B012600\
             0000000FFF",
        )
        .unwrap();
        let control = frame::parse_hex("E9F20202020002042100606008000100000000").unwrap();
        let read =
            |firmware, name: &str, message: &[u8]| -> BTreeMap<String, crate::codec::Value> {
                let model = Model::new(firmware);
                let register = model.register(name).unwrap();
                crate::codec::parse(&model, register, message)
                    .into_iter()
                    .collect()
            };
        let on = crate::codec::Value::Bool(true);
        let off = crate::codec::Value::Bool(false);

        let global = read(Firmware::V509, "sGlobal", &global);
        let fixed = read(Firmware::V509, "sControl", &control);
        for field in [
            "compressor",
            "heatingCircuitPump",
            "dhwPump",
            "solarPump",
            "boosterStage1",
            "boosterStage2",
            "boosterStage3",
            "mixerOpen",
            "mixerClosed",
            "heatPipeValve",
            "diverterValve",
        ] {
            assert_eq!(fixed[field], global[field], "{field}");
        }
        assert_eq!(fixed["compressor"], on);
        assert_eq!(fixed["heatingCircuitPump"], on);
        assert_eq!(fixed["boosterStage1"], off);
        // The values in front of the switch states are untouched.
        assert_eq!(fixed["heatRequest"], crate::codec::Value::Number(2.0));
        assert_eq!(fixed["hcStage"], crate::codec::Value::Number(2.0));

        // FHEM's layout, still used for 5.39, reads the same bytes differently.
        let fhem = read(Firmware::V539, "sControl", &control);
        assert_eq!(fhem["compressor"], off);
        assert_eq!(fhem["boosterStage1"], on);
    }

    #[test]
    fn firmware_509_has_the_registers_of_539() {
        let names =
            |firmware| -> Vec<String> { Model::new(firmware).registers.keys().cloned().collect() };
        assert_eq!(names(Firmware::V509), names(Firmware::V539));
        assert!(
            Model::new(Firmware::V509)
                .register("p01RoomTempDayHC1")
                .unwrap()
                .writable
        );
    }

    #[test]
    fn old_firmware_is_read_only() {
        let model = Model::new(Firmware::V206);
        assert!(model.registers.values().all(|r| !r.writable));
        assert!(model.register("p01-p12").is_some());
    }
}
