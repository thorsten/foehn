//! MQTT: publishes every reading, accepts writes and announces all entities to
//! Home Assistant (MQTT discovery).
//!
//! Topics, with `foehn` as base topic:
//!
//! * `foehn/status`: `online` / `offline` (offline also when the heat pump is unreachable)
//! * `foehn/<register>` for registers with a single value
//! * `foehn/<register>/<field>` for block registers
//! * `foehn/<register>/set`: write a value
//!
//! On top of one entity per value there is a `climate` entity for heating circuit 1 and
//! a `water_heater` entity. They use the same topics, mapped with templates.

use std::sync::Arc;
use std::time::Duration;

use rumqttc::{AsyncClient, Event as MqttEvent, LastWill, MqttOptions, Packet, QoS};
use serde_json::{Value as Json, json};
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info, warn};

use crate::config::MqttConfig;
use crate::device::DeviceHandle;
use crate::registers::{Category, Field, FieldKind, Model};
use crate::store::{Event, Reading, Store};

/// One Home Assistant entity.
#[derive(Debug, Clone)]
pub struct Entity {
    /// Registers the entity reads from. It is withdrawn when the heat pump lacks one.
    pub registers: Vec<String>,
    /// Discovery topic.
    pub topic: String,
    pub config: Json,
}

fn slug(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

pub fn state_topic(base: &str, reading_key: &str) -> String {
    format!("{base}/{}", reading_key.replace('.', "/"))
}

/// Home Assistant unit, device class and state class for one of our units.
fn classify(unit: &str, name: &str) -> (String, Option<&'static str>, &'static str) {
    let lower = name.to_ascii_lowercase();
    match unit {
        "°C" => (unit.into(), Some("temperature"), "measurement"),
        "kWh" | "Wh" => (unit.into(), Some("energy"), "total_increasing"),
        "%" if lower.contains("humidity") => (unit.into(), Some("humidity"), "measurement"),
        "bar" => (unit.into(), Some("pressure"), "measurement"),
        "kW" => (unit.into(), Some("power"), "measurement"),
        "Hz" => (unit.into(), Some("frequency"), "measurement"),
        "h" => (unit.into(), Some("duration"), "total_increasing"),
        "min" | "s" => (unit.into(), Some("duration"), "measurement"),
        "m3/h" => ("m³/h".into(), Some("volume_flow_rate"), "measurement"),
        "l/min" => ("L/min".into(), Some("volume_flow_rate"), "measurement"),
        other => (other.into(), None, "measurement"),
    }
}

fn step(field: &Field) -> f64 {
    if field.div >= 100.0 && field.div < 1000.0 {
        0.01
    } else if field.div > 1.0 {
        0.1
    } else {
        1.0
    }
}

/// Builds the discovery messages for every value the model knows.
pub fn entities(model: &Model, config: &MqttConfig, read_only: bool) -> Vec<Entity> {
    let base = &config.base_topic;
    let node = slug(base);
    let device = json!({
        "identifiers": [node],
        "name": config.device_name,
        "manufacturer": "Stiebel Eltron / Tecalor",
        "model": format!("LWZ / THZ (firmware {})", model.firmware),
        "sw_version": format!("foehn {}", env!("CARGO_PKG_VERSION")),
    });
    let raw_field = Field {
        name: "raw".into(),
        pos: 0,
        len: 0,
        kind: FieldKind::Raw,
        div: 1.0,
    };

    let mut out = Vec::new();
    for register in model.registers.values() {
        if register.category == Category::Technician {
            continue;
        }
        let fields = model.fields(register);
        let fields: Vec<&Field> = if fields.is_empty() {
            vec![&raw_field]
        } else {
            fields.iter().filter(|f| f.kind != FieldKind::Na).collect()
        };
        let single = model.is_single(register);
        let writable = single && register.writable && !read_only;

        for field in fields {
            let key = model.key(register, &field.name);
            let unit = model.unit(register, field);
            let live = matches!(
                register.category,
                Category::Status | Category::Energy | Category::Slow
            );
            let obscure = field.kind == FieldKind::Raw
                || field.name.starts_with('x')
                    && field.name[1..].chars().all(|c| c.is_ascii_digit());
            let enabled = match register.category {
                Category::Program => false,
                Category::Parameter => !obscure,
                _ => live && !obscure,
            };

            let mut entity = json!({
                "name": key.replace('.', " "),
                "unique_id": format!("{node}_{}", slug(&key)),
                "state_topic": state_topic(base, &key),
                "availability_topic": format!("{base}/status"),
                "enabled_by_default": enabled,
                "device": device,
            });
            let command_topic = json!(format!("{base}/{}/set", register.name));
            let numeric_limits = || {
                let parse = |t: &Option<String>| t.as_deref().and_then(|t| t.parse::<f64>().ok());
                Some((parse(&register.min)?, parse(&register.max)?))
            };

            let component = if field.kind.is_bit() {
                "binary_sensor"
            } else if writable && matches!(field.kind, FieldKind::Hex | FieldKind::Hex2int) {
                entity["command_topic"] = command_topic;
                entity["entity_category"] = json!("config");
                entity["mode"] = json!("box");
                entity["step"] = json!(step(field));
                if let Some((min, max)) = numeric_limits() {
                    entity["min"] = json!(min);
                    entity["max"] = json!(max);
                }
                if let Some(unit) = &unit {
                    entity["unit_of_measurement"] = json!(classify(unit, &field.name).0);
                }
                "number"
            } else if writable && field.kind == FieldKind::Opmode {
                entity["command_topic"] = command_topic;
                entity["entity_category"] = json!("config");
                entity["options"] = json!(model.maps.opmode.values().collect::<Vec<_>>());
                "select"
            } else if writable && field.kind == FieldKind::Quater {
                entity["command_topic"] = command_topic;
                entity["entity_category"] = json!("config");
                "text"
            } else {
                if !live {
                    entity["entity_category"] = json!("diagnostic");
                }
                if field.kind.is_numeric() {
                    let (unit, class, state_class) = match &unit {
                        Some(unit) => {
                            let (unit, class, state_class) = classify(unit, &field.name);
                            (Some(unit), class, state_class)
                        }
                        None => (None, None, "measurement"),
                    };
                    entity["state_class"] = json!(state_class);
                    if let Some(unit) = unit {
                        entity["unit_of_measurement"] = json!(unit);
                    }
                    if let Some(class) = class {
                        entity["device_class"] = json!(class);
                    }
                }
                "sensor"
            };

            out.push(Entity {
                registers: vec![register.name.clone()],
                topic: format!(
                    "{}/{component}/{node}/{}/config",
                    config.discovery_prefix,
                    slug(&key)
                ),
                config: entity,
            });
        }
    }
    out.extend(combined(model, config, read_only, &device));
    out
}

/// Operating mode of the heat pump -> HVAC mode of Home Assistant, and back.
const HVAC_MODE_STATE: &str = "{{ {'standby': 'off', 'automatic': 'auto'}.get(value, 'heat') }}";
const HVAC_MODE_COMMAND: &str =
    "{{ {'off': 'standby', 'auto': 'automatic', 'heat': 'DAYmode'}[value] }}";
const HVAC_ACTION: &str = "{{ 'heating' if value == 'ON' else 'idle' }}";
const DHW_MODE_STATE: &str = "{{ 'off' if value == 'standby' else 'heat_pump' }}";
const DHW_MODE_COMMAND: &str = "{{ 'standby' if value == 'off' else 'automatic' }}";

/// The `climate` and `water_heater` entities. Each one combines several registers that
/// are also announced on their own. Firmware without one of the registers gets none.
fn combined(model: &Model, config: &MqttConfig, read_only: bool, device: &Json) -> Vec<Entity> {
    let base = &config.base_topic;
    let node = slug(base);
    let topic = |key: &str| state_topic(base, key);
    let set_topic = |register: &str| format!("{base}/{register}/set");
    let writable =
        |register: &str| !read_only && model.register(register).is_some_and(|r| r.writable);
    // State topic of a field, if this firmware has it.
    let field = |register: &str, name: &str| {
        let register = model.register(register)?;
        let found = model.fields(register).iter().find(|f| f.name == name)?;
        (found.kind != FieldKind::Na).then(|| topic(&model.key(register, name)))
    };
    // A setpoint: state topic, limits and step.
    let setpoint = |name: &str| {
        let register = model.register(name)?;
        let value = model
            .is_single(register)
            .then(|| &model.fields(register)[0])?;
        let parse = |t: &Option<String>| t.as_deref().and_then(|t| t.parse::<f64>().ok());
        Some((
            topic(name),
            parse(&register.min)?,
            parse(&register.max)?,
            step(value),
        ))
    };
    let modes: Vec<&str> = model.maps.opmode.values().map(String::as_str).collect();
    let op_mode = field("pOpMode", "value").filter(|_| {
        ["standby", "automatic", "DAYmode"]
            .iter()
            .all(|m| modes.contains(m))
    });

    let entity = |component: &str, id: &str, object: &str, name: &str| {
        (
            format!(
                "{}/{component}/{node}/{object}/config",
                config.discovery_prefix
            ),
            json!({
                "name": name,
                "unique_id": format!("{node}_{id}"),
                "availability_topic": format!("{base}/status"),
                "temperature_unit": "C",
                "precision": 0.1,
                "device": device,
            }),
        )
    };

    let mut out = Vec::new();

    let room = "p01RoomTempDayHC1";
    if let (Some((state, min, max, step)), Some(inside), Some(mode)) =
        (setpoint(room), field("sGlobal", "insideTemp"), &op_mode)
    {
        let (discovery, mut entity) = entity("climate", "climate_hc1", "hc1", "Heating");
        let mut registers = vec![room.to_string(), "sGlobal".into(), "pOpMode".into()];
        let presets: Vec<&str> = modes
            .iter()
            .copied()
            .filter(|m| !["standby", "automatic"].contains(m))
            .collect();
        entity["current_temperature_topic"] = json!(inside);
        entity["temperature_state_topic"] = json!(state);
        entity["min_temp"] = json!(min);
        entity["max_temp"] = json!(max);
        entity["temp_step"] = json!(step);
        entity["modes"] = json!(["off", "auto", "heat"]);
        entity["mode_state_topic"] = json!(mode);
        entity["mode_state_template"] = json!(HVAC_MODE_STATE);
        if let Some(heating) = field("sDisplay", "heatingHC") {
            entity["action_topic"] = json!(heating);
            entity["action_template"] = json!(HVAC_ACTION);
            registers.push("sDisplay".into());
        }
        if writable(room) {
            entity["temperature_command_topic"] = json!(set_topic(room));
        }
        if writable("pOpMode") {
            entity["mode_command_topic"] = json!(set_topic("pOpMode"));
            entity["mode_command_template"] = json!(HVAC_MODE_COMMAND);
            // Home Assistant takes `preset_modes` and `preset_mode_command_topic` only
            // together. One without the other and it rejects the whole entity, so a
            // read-only climate has no presets. Its mode still shows the operating mode.
            entity["preset_modes"] = json!(presets);
            entity["preset_mode_state_topic"] = json!(mode);
            entity["preset_mode_value_template"] = json!(format!(
                "{{{{ value if value in {} else 'none' }}}}",
                json!(presets)
            ));
            entity["preset_mode_command_topic"] = json!(set_topic("pOpMode"));
            entity["preset_mode_command_template"] =
                json!("{{ 'automatic' if value == 'none' else value }}");
        }
        out.push(Entity {
            registers,
            topic: discovery,
            config: entity,
        });
    }

    let dhw = "p04DHWsetDayTemp";
    if let (Some((state, min, max, _)), Some(tank), Some(mode)) =
        (setpoint(dhw), field("sGlobal", "dhwTemp"), &op_mode)
    {
        let (discovery, mut entity) = entity("water_heater", "water_heater", "dhw", "Hot water");
        entity["current_temperature_topic"] = json!(tank);
        entity["temperature_state_topic"] = json!(state);
        entity["min_temp"] = json!(min);
        entity["max_temp"] = json!(max);
        entity["modes"] = json!(["off", "heat_pump"]);
        entity["mode_state_topic"] = json!(mode);
        entity["mode_state_template"] = json!(DHW_MODE_STATE);
        if writable(dhw) {
            entity["temperature_command_topic"] = json!(set_topic(dhw));
        }
        if writable("pOpMode") {
            entity["mode_command_topic"] = json!(set_topic("pOpMode"));
            entity["mode_command_template"] = json!(DHW_MODE_COMMAND);
        }
        out.push(Entity {
            registers: vec![dhw.to_string(), "sGlobal".into(), "pOpMode".into()],
            topic: discovery,
            config: entity,
        });
    }
    out
}

struct Context {
    client: AsyncClient,
    config: MqttConfig,
    read_only: bool,
    model: Arc<Model>,
    store: Arc<Store>,
    device: DeviceHandle,
}

impl Context {
    async fn publish(&self, topic: String, payload: String) {
        if let Err(e) = self
            .client
            .publish(topic, QoS::AtLeastOnce, true, payload)
            .await
        {
            debug!("mqtt publish failed: {e}");
        }
    }

    async fn publish_reading(&self, reading: &Reading) {
        let topic = state_topic(&self.config.base_topic, &reading.key);
        self.publish(topic, reading.value.to_plain()).await;
    }

    async fn publish_status(&self) {
        let online = self.store.status().connected;
        let topic = format!("{}/status", self.config.base_topic);
        self.publish(topic, if online { "online" } else { "offline" }.into())
            .await;
    }

    /// Once per connection. Subscribing again makes the broker send its retained
    /// messages again, so this must not happen in `announce`.
    async fn subscribe(&self) {
        for topic in [
            format!("{}/+/set", self.config.base_topic),
            format!("{}/status", self.config.discovery_prefix),
        ] {
            if let Err(e) = self.client.subscribe(topic, QoS::AtLeastOnce).await {
                warn!("mqtt subscribe failed: {e}");
            }
        }
    }

    /// Everything a freshly connected broker (or a restarted Home Assistant) needs.
    async fn announce(&self) {
        if self.config.discovery {
            let unsupported = self.store.status().unsupported;
            for entity in entities(&self.model, &self.config, self.read_only) {
                // An empty config removes an entity that was announced earlier.
                let payload = if entity.registers.iter().any(|r| unsupported.contains(r)) {
                    String::new()
                } else {
                    entity.config.to_string()
                };
                self.publish(entity.topic, payload).await;
            }
        }
        self.publish_status().await;
        for reading in self.store.all() {
            self.publish_reading(&reading).await;
        }
    }

    async fn remove_entities(&self, register: &str) {
        if !self.config.discovery {
            return;
        }
        for entity in entities(&self.model, &self.config, self.read_only) {
            if entity.registers.iter().any(|r| r == register) {
                self.publish(entity.topic, String::new()).await;
            }
        }
    }

    async fn on_message(self: &Arc<Self>, topic: &str, payload: &[u8], retained: bool) {
        let text = String::from_utf8_lossy(payload).trim().to_string();
        if topic == format!("{}/status", self.config.discovery_prefix) {
            // A retained `online` only repeats what was true before we connected, and
            // connecting already announces everything.
            if text == "online" && !retained {
                info!("Home Assistant came online, announcing entities again");
                let ctx = self.clone();
                tokio::spawn(async move { ctx.announce().await });
            }
            return;
        }
        let register = topic
            .strip_prefix(&format!("{}/", self.config.base_topic))
            .and_then(|t| t.strip_suffix("/set"));
        let Some(register) = register else {
            return;
        };
        if retained {
            // A retained command would be executed again after every reconnect.
            warn!(topic, "ignoring retained set command");
            return;
        }
        let (ctx, register) = (self.clone(), register.to_string());
        tokio::spawn(async move {
            match ctx.device.set(&register, &text).await {
                Ok(_) => info!(register, value = text, "set via mqtt"),
                Err(e) => {
                    warn!(register, value = text, "set via mqtt failed: {e}");
                    let topic = format!("{}/error", ctx.config.base_topic);
                    let payload =
                        json!({ "register": register, "value": text, "error": e.to_string() });
                    let _ = ctx
                        .client
                        .publish(topic, QoS::AtLeastOnce, false, payload.to_string())
                        .await;
                }
            }
        });
    }
}

/// Runs the MQTT side forever. Reconnects on its own.
pub async fn run(
    config: MqttConfig,
    read_only: bool,
    model: Arc<Model>,
    store: Arc<Store>,
    device: DeviceHandle,
) {
    let mut options = MqttOptions::new(&config.client_id, &config.host, config.port);
    options.set_keep_alive(Duration::from_secs(30));
    options.set_last_will(LastWill::new(
        format!("{}/status", config.base_topic),
        "offline",
        QoS::AtLeastOnce,
        true,
    ));
    if let Some(username) = &config.username {
        options.set_credentials(username, config.password.clone().unwrap_or_default());
    }
    let (client, mut eventloop) = AsyncClient::new(options, 256);
    let ctx = Arc::new(Context {
        client,
        config,
        read_only,
        model,
        store,
        device,
    });

    // Forward new readings.
    let forward = ctx.clone();
    tokio::spawn(async move {
        let mut events = forward.store.subscribe();
        loop {
            match events.recv().await {
                Ok(Event::Reading(reading)) => forward.publish_reading(&reading).await,
                Ok(Event::Unsupported(register)) => forward.remove_entities(&register).await,
                Err(RecvError::Lagged(_)) => {
                    for reading in forward.store.all() {
                        forward.publish_reading(&reading).await;
                    }
                }
                Err(RecvError::Closed) => return,
            }
        }
    });

    // Mirror the state of the connection to the heat pump.
    let status = ctx.clone();
    tokio::spawn(async move {
        let mut connected = status.store.watch_connected();
        while connected.changed().await.is_ok() {
            status.publish_status().await;
        }
    });

    loop {
        match eventloop.poll().await {
            Ok(MqttEvent::Incoming(Packet::ConnAck(_))) => {
                info!(host = %ctx.config.host, port = ctx.config.port, "mqtt connected");
                let ctx = ctx.clone();
                tokio::spawn(async move {
                    ctx.subscribe().await;
                    ctx.announce().await;
                });
            }
            Ok(MqttEvent::Incoming(Packet::Publish(publish))) => {
                ctx.on_message(&publish.topic, &publish.payload, publish.retain)
                    .await;
            }
            Ok(_) => {}
            Err(e) => {
                warn!("mqtt: {e}, retrying in 5s");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::registers::Firmware;

    fn find<'a>(entities: &'a [Entity], unique_id: &str) -> &'a Entity {
        entities
            .iter()
            .find(|e| e.config["unique_id"] == unique_id)
            .unwrap_or_else(|| panic!("no entity {unique_id}"))
    }

    #[test]
    fn discovery_topics_and_ids_are_unique_for_every_firmware() {
        for firmware in Firmware::ALL {
            let entities = entities(&Model::new(firmware), &MqttConfig::default(), false);
            assert!(entities.len() > 50, "{firmware}");
            let topics: BTreeSet<_> = entities.iter().map(|e| &e.topic).collect();
            let ids: BTreeSet<_> = entities
                .iter()
                .map(|e| e.config["unique_id"].as_str().unwrap())
                .collect();
            assert_eq!(topics.len(), entities.len(), "{firmware}");
            assert_eq!(ids.len(), entities.len(), "{firmware}");
        }
    }

    #[test]
    fn entity_types_match_the_registers() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), false);

        let outside = find(&all, "foehn_sglobal_outsidetemp");
        assert!(outside.topic.starts_with("homeassistant/sensor/foehn/"));
        assert_eq!(outside.config["state_topic"], "foehn/sGlobal/outsideTemp");
        assert_eq!(outside.config["device_class"], "temperature");
        assert_eq!(outside.config["unit_of_measurement"], "°C");

        let compressor = find(&all, "foehn_sglobal_compressor");
        assert!(compressor.topic.starts_with("homeassistant/binary_sensor/"));

        let room = find(&all, "foehn_p01roomtempdayhc1");
        assert!(room.topic.starts_with("homeassistant/number/"));
        assert_eq!(room.config["command_topic"], "foehn/p01RoomTempDayHC1/set");
        assert_eq!(room.config["min"], 12.0);
        assert_eq!(room.config["max"], 30.0);
        assert_eq!(room.config["step"], 0.1);

        let mode = find(&all, "foehn_popmode");
        assert!(mode.topic.starts_with("homeassistant/select/"));
        assert!(
            mode.config["options"]
                .as_array()
                .unwrap()
                .contains(&json!("automatic"))
        );

        let energy = find(&all, "foehn_sheathctotal");
        assert_eq!(energy.config["device_class"], "energy");
        assert_eq!(energy.config["state_class"], "total_increasing");
    }

    #[test]
    fn climate_combines_room_setpoint_inside_temperature_and_operating_mode() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), false);

        let climate = find(&all, "foehn_climate_hc1");
        assert_eq!(climate.topic, "homeassistant/climate/foehn/hc1/config");
        let config = &climate.config;
        assert_eq!(
            config["current_temperature_topic"],
            "foehn/sGlobal/insideTemp"
        );
        assert_eq!(config["temperature_state_topic"], "foehn/p01RoomTempDayHC1");
        assert_eq!(
            config["temperature_command_topic"],
            "foehn/p01RoomTempDayHC1/set"
        );
        assert_eq!(config["min_temp"], 12.0);
        assert_eq!(config["max_temp"], 30.0);
        assert_eq!(config["temp_step"], 0.1);
        assert_eq!(config["temperature_unit"], "C");
        assert_eq!(config["modes"], json!(["off", "auto", "heat"]));
        assert_eq!(config["mode_state_topic"], "foehn/pOpMode");
        assert_eq!(config["mode_command_topic"], "foehn/pOpMode/set");
        assert_eq!(
            config["preset_modes"],
            json!(["emergency", "manual", "DAYmode", "setback", "DHWmode"])
        );
        assert_eq!(config["preset_mode_command_topic"], "foehn/pOpMode/set");
        assert_eq!(config["action_topic"], "foehn/sDisplay/heatingHC");
        assert_eq!(config["availability_topic"], "foehn/status");
        assert_eq!(config["device"]["identifiers"], json!(["foehn"]));
    }

    #[test]
    fn water_heater_combines_dhw_setpoint_and_tank_temperature() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), false);

        let dhw = find(&all, "foehn_water_heater");
        assert_eq!(dhw.topic, "homeassistant/water_heater/foehn/dhw/config");
        let config = &dhw.config;
        assert_eq!(config["current_temperature_topic"], "foehn/sGlobal/dhwTemp");
        assert_eq!(config["temperature_state_topic"], "foehn/p04DHWsetDayTemp");
        assert_eq!(
            config["temperature_command_topic"],
            "foehn/p04DHWsetDayTemp/set"
        );
        assert_eq!(config["min_temp"], 10.0);
        assert_eq!(config["max_temp"], 55.0);
        assert_eq!(config["modes"], json!(["off", "heat_pump"]));
        assert_eq!(config["mode_state_topic"], "foehn/pOpMode");
        assert_eq!(config["mode_command_topic"], "foehn/pOpMode/set");
    }

    /// Renders a template of an entity the way Home Assistant does, with `value` set.
    fn render(entity: &Entity, template: &str, value: &str) -> String {
        let source = entity.config[template]
            .as_str()
            .unwrap_or_else(|| panic!("no {template}"));
        let mut jinja = minijinja::Environment::new();
        // Python methods such as `dict.get`, which Home Assistant's Jinja has.
        jinja.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
        jinja
            .render_str(source, minijinja::context! { value })
            .unwrap_or_else(|e| panic!("{template} with {value}: {e:#}"))
    }

    #[test]
    fn climate_templates_translate_the_operating_mode() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), false);
        let climate = find(&all, "foehn_climate_hc1");

        for (op_mode, hvac, preset) in [
            ("standby", "off", "none"),
            ("automatic", "auto", "none"),
            ("DAYmode", "heat", "DAYmode"),
            ("setback", "heat", "setback"),
            ("DHWmode", "heat", "DHWmode"),
            ("manual", "heat", "manual"),
            ("emergency", "heat", "emergency"),
        ] {
            assert_eq!(render(climate, "mode_state_template", op_mode), hvac);
            assert_eq!(
                render(climate, "preset_mode_value_template", op_mode),
                preset
            );
        }
        for (hvac, op_mode) in [
            ("off", "standby"),
            ("auto", "automatic"),
            ("heat", "DAYmode"),
        ] {
            assert_eq!(render(climate, "mode_command_template", hvac), op_mode);
        }
        for (preset, op_mode) in [("none", "automatic"), ("setback", "setback")] {
            assert_eq!(
                render(climate, "preset_mode_command_template", preset),
                op_mode
            );
        }
        // Every preset reaches the heat pump as an operating mode it can encode.
        let op = model.register("pOpMode").unwrap();
        let presets = climate.config["preset_modes"].as_array().unwrap();
        for preset in presets.iter().map(|p| p.as_str().unwrap()).chain(["none"]) {
            let value = render(climate, "preset_mode_command_template", preset);
            assert!(
                crate::codec::encode_set(&model, op, &value).is_ok(),
                "{preset}"
            );
        }
        assert_eq!(render(climate, "action_template", "ON"), "heating");
        assert_eq!(render(climate, "action_template", "OFF"), "idle");
    }

    #[test]
    fn water_heater_templates_translate_the_operating_mode() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), false);
        let dhw = find(&all, "foehn_water_heater");

        assert_eq!(render(dhw, "mode_state_template", "standby"), "off");
        assert_eq!(render(dhw, "mode_state_template", "automatic"), "heat_pump");
        assert_eq!(render(dhw, "mode_state_template", "DHWmode"), "heat_pump");
        assert_eq!(render(dhw, "mode_command_template", "off"), "standby");
        assert_eq!(
            render(dhw, "mode_command_template", "heat_pump"),
            "automatic"
        );
    }

    #[test]
    fn climate_and_water_heater_depend_on_all_their_registers() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), false);
        assert_eq!(
            find(&all, "foehn_climate_hc1").registers,
            ["p01RoomTempDayHC1", "sGlobal", "pOpMode", "sDisplay"]
        );
        assert_eq!(
            find(&all, "foehn_water_heater").registers,
            ["p04DHWsetDayTemp", "sGlobal", "pOpMode"]
        );
    }

    #[test]
    fn old_firmware_announces_no_climate_or_water_heater() {
        for firmware in Firmware::ALL.into_iter().filter(|f| f.is_v2()) {
            let all = entities(&Model::new(firmware), &MqttConfig::default(), false);
            assert!(
                all.iter()
                    .all(|e| !e.topic.contains("/climate/") && !e.topic.contains("/water_heater/")),
                "{firmware}"
            );
        }
    }

    /// Fields that Home Assistant accepts only as a group. One without the other makes
    /// it reject the discovery message.
    #[test]
    fn preset_modes_come_only_with_their_command_topic() {
        for firmware in Firmware::ALL {
            for read_only in [false, true] {
                let all = entities(&Model::new(firmware), &MqttConfig::default(), read_only);
                for entity in &all {
                    assert_eq!(
                        entity.config.get("preset_modes").is_some(),
                        entity.config.get("preset_mode_command_topic").is_some(),
                        "{firmware} read_only={read_only} {}",
                        entity.topic
                    );
                }
            }
        }
    }

    #[test]
    fn read_only_announces_no_controls() {
        let model = Model::new(Firmware::V539);
        let all = entities(&model, &MqttConfig::default(), true);
        for entity in &all {
            for key in entity.config.as_object().unwrap().keys() {
                assert!(!key.ends_with("command_topic"), "{} {key}", entity.topic);
            }
        }
        // Home Assistant takes `preset_modes` and `preset_mode_command_topic` only
        // together and drops the whole entity otherwise.
        let climate = &find(&all, "foehn_climate_hc1").config;
        for key in [
            "preset_modes",
            "preset_mode_state_topic",
            "preset_mode_value_template",
        ] {
            assert!(climate.get(key).is_none(), "{key}");
        }
        assert_eq!(climate["mode_state_topic"], "foehn/pOpMode");
        // Still there, as displays.
        assert_eq!(
            find(&all, "foehn_climate_hc1").config["temperature_state_topic"],
            "foehn/p01RoomTempDayHC1"
        );
        find(&all, "foehn_water_heater");
        assert!(all.iter().all(|e| e.config.get("command_topic").is_none()));
        assert!(
            find(&all, "foehn_popmode")
                .topic
                .starts_with("homeassistant/sensor/")
        );
    }
}
