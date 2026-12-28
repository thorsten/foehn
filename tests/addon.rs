//! The Home Assistant add-on: its start script has to turn the add-on options into a
//! configuration Föhn accepts, and its metadata has to match the crate.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

use foehn::config::Config;
use foehn::registers::{Category, Firmware};

fn addon() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("addon")
}

/// The start script needs jq. CI has it; elsewhere the tests are skipped without it.
fn jq_missing() -> bool {
    let found = Command::new("jq").arg("--version").output().is_ok();
    if !found {
        assert!(std::env::var_os("CI").is_none(), "CI needs jq");
        eprintln!("jq not found, skipping");
    }
    !found
}

/// Runs `run.sh list` with the given options, the way the add-on starts Föhn.
/// Returns what the script did and the configuration file it wrote.
fn start(test: &str, options: Value) -> (Output, String) {
    start_with(test, options, None)
}

/// `supervisor`: what Home Assistant answers when asked for its MQTT broker.
fn start_with(test: &str, options: Value, supervisor: Option<Value>) -> (Output, String) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("addon-{test}"));
    std::fs::create_dir_all(&dir).unwrap();
    let options_file = dir.join("options.json");
    let config_file = dir.join("foehn.toml");
    std::fs::write(&options_file, options.to_string()).unwrap();
    let _ = std::fs::remove_file(&config_file);

    let bin = Path::new(env!("CARGO_BIN_EXE_foehn")).parent().unwrap();
    let mut command = Command::new("sh");
    command
        .arg(addon().join("run.sh"))
        .arg("list")
        .env("FOEHN_ADDON_OPTIONS", &options_file)
        .env("FOEHN_ADDON_CONFIG", &config_file)
        .env_remove("SUPERVISOR_TOKEN")
        .env_remove("FOEHN_MQTT_PASSWORD")
        .env_remove("FOEHN_API_TOKEN");
    let mut path = vec![bin.to_path_buf()];
    if let Some(reply) = supervisor {
        // A curl that answers like the Supervisor, in front of the real one.
        let stub = dir.join("bin");
        std::fs::create_dir_all(&stub).unwrap();
        std::fs::write(dir.join("reply.json"), reply.to_string()).unwrap();
        let script = format!("#!/bin/sh\ncat '{}'\n", dir.join("reply.json").display());
        std::fs::write(stub.join("curl"), script).unwrap();
        make_executable(&stub.join("curl"));
        path.insert(0, stub);
        command.env("SUPERVISOR_TOKEN", "token");
    }
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let output = command
        .env("PATH", std::env::join_paths(path).unwrap())
        .output()
        .unwrap();
    let config = std::fs::read_to_string(&config_file).unwrap_or_default();
    (output, config)
}

fn make_executable(file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The options a fresh installation has, plus the two the user has to choose.
fn defaults() -> Value {
    json!({
        "device": "/dev/serial/by-id/usb-FTDI_FT232R_USB_UART_A1B2C3-if00-port0",
        "firmware": "5.39",
        "read_only": true,
        "base_topic": "foehn",
        "device_name": "Heat pump",
        "baud": 115200,
        "timeout_ms": 1000,
        "request_gap_ms": 500,
        "poll_status": 60,
        "poll_energy": 900,
        "poll_slow": 3600,
        "poll_parameters": 21600,
        "poll_programs": 0,
        "poll_exclude": [],
        "poll_registers": [],
        "log_level": "info"
    })
}

fn with(mut options: Value, extra: Value) -> Value {
    for (key, value) in extra.as_object().unwrap() {
        options[key] = value.clone();
    }
    options
}

#[test]
fn default_options_give_a_read_only_config_without_mqtt() {
    if jq_missing() {
        return;
    }
    let (output, text) = start("defaults", defaults());
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(String::from_utf8_lossy(&output.stdout).contains("sGlobal"));
    assert!(stderr(&output).contains("no MQTT broker"));

    let config = Config::parse(&text).unwrap();
    assert_eq!(
        config.device.port,
        "/dev/serial/by-id/usb-FTDI_FT232R_USB_UART_A1B2C3-if00-port0"
    );
    assert_eq!(config.device.firmware, Firmware::V539);
    assert!(config.device.read_only);
    assert!(!config.mqtt.enabled);
    assert_eq!(config.api.listen.port(), 8580);
}

#[test]
fn all_options_reach_the_config() {
    if jq_missing() {
        return;
    }
    let options = with(
        defaults(),
        json!({
            "port": "sim://",
            "firmware": "2.14j",
            "baud": 57600,
            "timeout_ms": 2500,
            "request_gap_ms": 0,
            "poll_status": 30,
            "poll_exclude": ["sSol", "sHC2"],
            "poll_registers": [{"name": "sGlobal", "seconds": 20}, {"name": "sDHW", "seconds": 0}],
            "mqtt_host": "broker.example",
            "mqtt_port": 1884,
            "mqtt_username": "heat \"pump\"",
            "mqtt_password": "secret",
            "base_topic": "house/lwz",
            "device_name": "Wärmepumpe",
            "log_level": "trace"
        }),
    );
    let (output, text) = start("all", options);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!text.contains("secret"), "secrets stay out of the file");

    let config = Config::parse(&text).unwrap();
    assert_eq!(config.device.port, "sim://", "port wins over device");
    assert_eq!(config.device.firmware, Firmware::V214j);
    assert_eq!(config.device.baud, 57600);
    assert_eq!(config.device.timeout_ms, 2500);
    assert_eq!(config.device.request_gap_ms, 0);
    assert_eq!(config.poll.interval("sHC1", Category::Status), Some(30));
    assert_eq!(config.poll.interval("sGlobal", Category::Status), Some(20));
    assert_eq!(config.poll.interval("sDHW", Category::Status), Some(0));
    assert_eq!(config.poll.interval("sSol", Category::Status), None);
    assert!(config.mqtt.enabled);
    assert_eq!(config.mqtt.host, "broker.example");
    assert_eq!(config.mqtt.port, 1884);
    assert_eq!(config.mqtt.username.as_deref(), Some("heat \"pump\""));
    assert_eq!(config.mqtt.base_topic, "house/lwz");
    assert_eq!(config.mqtt.device_name, "Wärmepumpe");
}

#[test]
fn broker_of_home_assistant_is_used() {
    if jq_missing() {
        return;
    }
    let reply = json!({"result": "ok", "data": {
        "host": "core-mosquitto", "port": 1883, "ssl": false,
        "username": "addons", "password": "generated", "protocol": "3.1.1"
    }});
    let (output, text) = start_with("supervisor", defaults(), Some(reply.clone()));
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!text.contains("generated"), "secrets stay out of the file");
    let config = Config::parse(&text).unwrap();
    assert!(config.mqtt.enabled);
    assert_eq!(config.mqtt.host, "core-mosquitto");
    assert_eq!(config.mqtt.port, 1883);
    assert_eq!(config.mqtt.username.as_deref(), Some("addons"));

    // A broker in the options wins.
    let own = with(defaults(), json!({"mqtt_host": "broker.example"}));
    let (output, text) = start_with("supervisor-own", own, Some(reply));
    assert!(output.status.success(), "{}", stderr(&output));
    let config = Config::parse(&text).unwrap();
    assert_eq!(config.mqtt.host, "broker.example");
    assert_eq!(config.mqtt.username, None);
}

#[test]
fn writing_needs_a_token() {
    if jq_missing() {
        return;
    }
    let writing = with(defaults(), json!({"read_only": false}));
    let (output, _) = start("write-no-token", writing.clone());
    assert!(!output.status.success());
    assert!(stderr(&output).contains("api_token"));

    // Föhn itself refuses to start without the token, so this also shows that it arrives.
    let (output, text) = start("write-token", with(writing, json!({"api_token": "s3cret"})));
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!text.contains("s3cret"), "secrets stay out of the file");
    assert!(text.contains("read_only = false"));
}

#[test]
fn missing_port_or_firmware_is_explained() {
    if jq_missing() {
        return;
    }
    let mut options = defaults();
    options.as_object_mut().unwrap().remove("device");
    let (output, _) = start("no-port", options);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("no serial port"));

    let (output, _) = start("no-firmware", with(defaults(), json!({"firmware": null})));
    assert!(!output.status.success());
    assert!(stderr(&output).contains("no firmware"));
}

#[test]
fn metadata_matches_the_crate() {
    let manifest = std::fs::read_to_string(addon().join("config.yaml")).unwrap();
    // The image is built from the release with this version.
    let version = format!("version: \"{}\"", env!("CARGO_PKG_VERSION"));
    assert!(manifest.contains(&version), "expected {version}");

    let firmware: Vec<String> = Firmware::ALL.iter().map(|f| f.to_string()).collect();
    let choices = format!("firmware: list({})", firmware.join("|"));
    assert!(manifest.contains(&choices), "expected {choices}");
}
