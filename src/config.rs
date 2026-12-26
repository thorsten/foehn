//! Configuration file (TOML).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;

use anyhow::{Context, bail};
use serde::Deserialize;

use crate::registers::{Category, Firmware};

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub device: DeviceConfig,
    #[serde(default)]
    pub poll: PollConfig,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub mqtt: MqttConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    /// `/dev/ttyUSB0`, `tcp://host:port` (ser2net) or `sim://` (built-in simulator).
    pub port: String,
    #[serde(default = "default_baud")]
    pub baud: u32,
    #[serde(default = "default_firmware")]
    pub firmware: Firmware,
    /// Refuse all writes. On by default, the heat pump is not a toy.
    #[serde(default = "yes")]
    pub read_only: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Pause between two requests.
    #[serde(default = "default_gap_ms")]
    pub request_gap_ms: u64,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            port: "sim://".into(),
            baud: default_baud(),
            firmware: default_firmware(),
            read_only: true,
            timeout_ms: default_timeout_ms(),
            request_gap_ms: default_gap_ms(),
        }
    }
}

/// Poll intervals in seconds. `0` means: read once after connecting, then never again.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PollConfig {
    pub status: u64,
    pub energy: u64,
    pub slow: u64,
    pub parameters: u64,
    pub programs: u64,
    /// Interval per register, overrides the category.
    pub registers: BTreeMap<String, u64>,
    /// Registers that are never read automatically.
    pub exclude: Vec<String>,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            status: 60,
            energy: 900,
            slow: 3600,
            parameters: 21_600,
            programs: 0,
            registers: BTreeMap::new(),
            exclude: Vec::new(),
        }
    }
}

/// Shortest allowed poll interval. The service interface is slow, do not hammer it.
pub const MIN_INTERVAL_SECS: u64 = 10;

impl PollConfig {
    /// `None`: never read. `Some(0)`: read once. `Some(n)`: read every n seconds.
    pub fn interval(&self, register: &str, category: Category) -> Option<u64> {
        if self.exclude.iter().any(|r| r == register) {
            return None;
        }
        let secs = match self.registers.get(register) {
            Some(secs) => *secs,
            None => match category {
                Category::Status => self.status,
                Category::Energy => self.energy,
                Category::Slow => self.slow,
                Category::Parameter => self.parameters,
                Category::Program => self.programs,
                Category::Technician => return None,
            },
        };
        Some(if secs == 0 {
            0
        } else {
            secs.max(MIN_INTERVAL_SECS)
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApiConfig {
    pub enabled: bool,
    pub listen: SocketAddr,
    /// When set, every request that talks to the heat pump (write, refresh, raw)
    /// needs `Authorization: Bearer <token>`.
    /// Can also be given in the environment variable `FOEHN_API_TOKEN`.
    pub token: Option<String>,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: "0.0.0.0:8580".parse().unwrap(),
            token: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MqttConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    /// Can also be given in the environment variable `FOEHN_MQTT_PASSWORD`.
    pub password: Option<String>,
    pub client_id: String,
    pub base_topic: String,
    /// Announce all entities to Home Assistant.
    pub discovery: bool,
    pub discovery_prefix: String,
    /// Name of the device in Home Assistant.
    pub device_name: String,
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: "localhost".into(),
            port: 1883,
            username: None,
            password: None,
            client_id: "foehn".into(),
            base_topic: "foehn".into(),
            discovery: true,
            discovery_prefix: "homeassistant".into(),
            device_name: "Heat pump".into(),
        }
    }
}

fn default_baud() -> u32 {
    115_200
}
fn default_firmware() -> Firmware {
    Firmware::V439
}
fn default_timeout_ms() -> u64 {
    1000
}
fn default_gap_ms() -> u64 {
    500
}
fn yes() -> bool {
    true
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config file {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid config file {}", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut config: Config = toml::from_str(text)?;
        if let Ok(password) = std::env::var("FOEHN_MQTT_PASSWORD") {
            config.mqtt.password = Some(password);
        }
        if let Ok(token) = std::env::var("FOEHN_API_TOKEN") {
            config.api.token = Some(token);
        }
        if config.api.token.as_deref() == Some("") {
            bail!("api.token must not be empty, remove it to run without a token");
        }
        if config.api.enabled
            && !config.device.read_only
            && !config.api.listen.ip().is_loopback()
            && config.api.token.is_none()
        {
            bail!(
                "writing is enabled and the API listens on {}: set api.token \
                 (or FOEHN_API_TOKEN), or listen on 127.0.0.1",
                config.api.listen
            );
        }
        if config.mqtt.base_topic.is_empty() || config.mqtt.base_topic.contains(['#', '+']) {
            bail!("mqtt.base_topic must not be empty or contain wildcards");
        }
        if config.device.timeout_ms == 0 {
            bail!("device.timeout_ms must be greater than 0");
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_config_gets_safe_defaults() {
        let config =
            Config::parse("[device]\nport = \"/dev/ttyUSB0\"\nfirmware = \"5.39\"").unwrap();
        assert_eq!(config.device.firmware, Firmware::V539);
        assert!(config.device.read_only);
        assert!(!config.mqtt.enabled);
        assert_eq!(config.poll.interval("sGlobal", Category::Status), Some(60));
        assert_eq!(config.poll.interval("zPumpHC", Category::Technician), None);
    }

    #[test]
    fn poll_overrides_and_excludes() {
        let config = Config::parse(
            "[device]\nport = \"sim://\"\n[poll]\nexclude = [\"sSol\"]\n[poll.registers]\nsGlobal = 3\nsHC1 = 0",
        )
        .unwrap();
        assert_eq!(config.poll.interval("sGlobal", Category::Status), Some(10));
        assert_eq!(config.poll.interval("sHC1", Category::Status), Some(0));
        assert_eq!(config.poll.interval("sSol", Category::Status), None);
    }

    #[test]
    fn rejects_typos_and_unknown_firmware() {
        assert!(Config::parse("[device]\nport = \"x\"\nfirmwar = \"5.39\"").is_err());
        assert!(Config::parse("[device]\nport = \"x\"\nfirmware = \"9.99\"").is_err());
    }

    #[test]
    fn open_api_with_writing_needs_a_token() {
        let config = |extra: &str| {
            Config::parse(&format!(
                "[device]\nport = \"sim://\"\nread_only = false\n[api]\n{extra}"
            ))
        };
        assert!(config("").is_err());
        assert!(config("token = \"\"").is_err());
        assert!(config("token = \"secret\"").is_ok());
        assert!(config("listen = \"127.0.0.1:8580\"").is_ok());
        assert!(config("enabled = false").is_ok());
    }

    #[test]
    fn example_config_is_valid() {
        let config = Config::parse(include_str!("../config.example.toml")).unwrap();
        assert_eq!(config.device.firmware, Firmware::V539);
    }
}
