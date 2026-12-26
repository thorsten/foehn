//! Owns the connection to the heat pump: polls registers and executes commands.
//!
//! Only one telegram can be on the wire at a time, so a single task talks to the
//! heat pump and everybody else sends it commands through a [`DeviceHandle`].

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_serial::SerialPortBuilderExt;
use tracing::{debug, info, warn};

use crate::codec::{self, EncodeError, Value};
use crate::config::{DeviceConfig, PollConfig};
use crate::frame::{self, STATUS_GET, STATUS_SET};
use crate::link::{Link, LinkError, Transport};
use crate::registers::{Model, Register};
use crate::sim::{self, SimOptions};
use crate::store::{Reading, Store, now_rfc3339};

#[derive(Debug, Error)]
pub enum DeviceError {
    #[error("unknown register '{0}'")]
    UnknownRegister(String),
    #[error("writing is disabled (device.read_only = true)")]
    ReadOnly,
    #[error("not connected to the heat pump")]
    NotConnected,
    #[error(transparent)]
    Encode(#[from] EncodeError),
    #[error(transparent)]
    Link(#[from] LinkError),
    #[error("heat pump answered for a different register: {0}")]
    Mismatch(String),
}

/// The connection plus the pause that has to pass between two requests.
pub struct Port {
    link: Link,
    gap: Duration,
    next_allowed: Instant,
}

impl Port {
    pub fn new(io: Box<dyn Transport>, config: &DeviceConfig) -> Self {
        Self {
            link: Link::new(io, Duration::from_millis(config.timeout_ms)),
            gap: Duration::from_millis(config.request_gap_ms),
            next_allowed: Instant::now(),
        }
    }

    /// Opens the port named in the configuration.
    pub async fn open(config: &DeviceConfig, model: &Model) -> anyhow::Result<Self> {
        let io: Box<dyn Transport> = if let Some(options) = config.port.strip_prefix("sim://") {
            // "sim://?missing=sSol,sHC2" pretends the heat pump lacks these registers.
            let missing = options
                .strip_prefix("?missing=")
                .map(|list| list.split(',').map(str::to_string).collect())
                .unwrap_or_default();
            Box::new(sim::spawn(model, SimOptions { missing }))
        } else if let Some(addr) = config.port.strip_prefix("tcp://") {
            let stream = timeout(Duration::from_secs(5), TcpStream::connect(addr))
                .await
                .with_context(|| format!("timeout connecting to {addr}"))?
                .with_context(|| format!("cannot connect to {addr}"))?;
            stream.set_nodelay(true).ok();
            Box::new(stream)
        } else {
            let serial = tokio_serial::new(&config.port, config.baud)
                .data_bits(tokio_serial::DataBits::Eight)
                .parity(tokio_serial::Parity::None)
                .stop_bits(tokio_serial::StopBits::One)
                .flow_control(tokio_serial::FlowControl::None)
                .open_native_async()
                .with_context(|| format!("cannot open serial port {}", config.port))?;
            Box::new(serial)
        };
        Ok(Self::new(io, config))
    }

    async fn exchange(&mut self, status: u8, payload: &[u8]) -> Result<frame::Telegram, LinkError> {
        sleep_until(self.next_allowed).await;
        let result = self.link.request(&frame::encode(status, payload)).await;
        // After a failed exchange the heat pump needs a moment to calm down.
        let pause = if result.is_ok() {
            self.gap
        } else {
            self.gap.max(Duration::from_secs(1))
        };
        self.next_allowed = Instant::now() + pause;
        result
    }

    /// Reads a raw register and returns checksum + payload of the answer.
    pub async fn read_raw(&mut self, cmd: &[u8]) -> Result<Vec<u8>, DeviceError> {
        let answer = self.exchange(STATUS_GET, cmd).await?;
        if !answer.payload().starts_with(cmd) {
            return Err(DeviceError::Mismatch(frame::hex(&answer.message)));
        }
        Ok(answer.message)
    }

    /// Reads a register and decodes all its fields.
    pub async fn read(
        &mut self,
        model: &Model,
        register: &Register,
    ) -> Result<Vec<Reading>, DeviceError> {
        let message = self.read_raw(&register.cmd).await?;
        let mut values = codec::parse(model, register, &message);

        if let Some(high) = &register.cmd_high {
            // Counters are split over two registers: units and thousands.
            let message = self.read_raw(high).await?;
            let thousands = codec::parse(model, register, &message);
            if let (Some((_, Value::Number(low))), Some((_, Value::Number(high)))) =
                (values.first_mut(), thousands.first())
            {
                *low += high * 1000.0;
            }
        }

        let updated = now_rfc3339();
        let single = model.is_single(register);
        Ok(values
            .into_iter()
            .map(|(name, value)| {
                let unit = model
                    .fields(register)
                    .iter()
                    .find(|f| f.name == name)
                    .and_then(|f| model.unit(register, f))
                    .filter(|_| matches!(value, Value::Number(_)));
                Reading {
                    key: model.key(register, &name),
                    register: register.name.clone(),
                    field: (!single).then_some(name),
                    value,
                    unit,
                    updated: updated.clone(),
                }
            })
            .collect())
    }

    /// Writes a value and reads the register back.
    pub async fn write(
        &mut self,
        model: &Model,
        register: &Register,
        value: &str,
    ) -> Result<Vec<Reading>, DeviceError> {
        let payload = codec::encode_set(model, register, value)?;
        self.exchange(STATUS_SET, &payload).await?;
        // Like FHEM: give the heat pump a moment before reading the value back.
        self.next_allowed = self
            .next_allowed
            .max(Instant::now() + Duration::from_millis(250));
        self.read(model, register).await
    }
}

/// Registers that FHEM writes along with a combined weekly program:
/// `Mo-So` also sets `Mo-Fr` and `Sa-So`, and those set the single days.
pub fn cascade(model: &Model, name: &str) -> Vec<String> {
    const GROUPS: [(&str, &[&str]); 3] = [
        ("_Mo-So_", &["_Mo-Fr_", "_Sa-So_"]),
        ("_Mo-Fr_", &["_Mo_", "_Tu_", "_We_", "_Th_", "_Fr_"]),
        ("_Sa-So_", &["_Sa_", "_So_"]),
    ];
    let mut names = vec![name.to_string()];
    let mut i = 0;
    while i < names.len() {
        for (group, members) in GROUPS {
            if names[i].contains(group) {
                for member in members {
                    let child = names[i].replace(group, member);
                    if model.register(&child).is_some() {
                        names.push(child);
                    }
                }
            }
        }
        i += 1;
    }
    names
}

type Reply<T> = oneshot::Sender<Result<T, DeviceError>>;

enum Command {
    Refresh {
        name: String,
        reply: Reply<Vec<Reading>>,
    },
    Set {
        name: String,
        value: String,
        reply: Reply<Vec<Reading>>,
    },
    Raw {
        cmd: Vec<u8>,
        reply: Reply<String>,
    },
}

/// Cheap, clonable access to the device task.
#[derive(Clone)]
pub struct DeviceHandle {
    tx: mpsc::Sender<Command>,
}

impl DeviceHandle {
    async fn call<T>(&self, make: impl FnOnce(Reply<T>) -> Command) -> Result<T, DeviceError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(make(reply))
            .await
            .map_err(|_| DeviceError::NotConnected)?;
        rx.await.map_err(|_| DeviceError::NotConnected)?
    }

    /// Reads a register now.
    pub async fn refresh(&self, name: &str) -> Result<Vec<Reading>, DeviceError> {
        let name = name.to_string();
        self.call(|reply| Command::Refresh { name, reply }).await
    }

    /// Writes a register and returns what the heat pump reports afterwards.
    pub async fn set(&self, name: &str, value: &str) -> Result<Vec<Reading>, DeviceError> {
        let (name, value) = (name.to_string(), value.to_string());
        self.call(|reply| Command::Set { name, value, reply }).await
    }

    /// Reads an arbitrary register address and returns the answer as hex.
    pub async fn raw(&self, cmd: Vec<u8>) -> Result<String, DeviceError> {
        self.call(|reply| Command::Raw { cmd, reply }).await
    }
}

struct Due {
    at: Instant,
    name: String,
    every: Option<Duration>,
}

pub struct Device {
    config: DeviceConfig,
    poll: PollConfig,
    model: Arc<Model>,
    store: Arc<Store>,
    rx: mpsc::Receiver<Command>,
}

/// Why a session ended.
enum End {
    /// All handles are gone, the program is shutting down.
    Shutdown,
    /// The connection is broken.
    Lost(String),
}

const RETRY_AFTER_ERROR: Duration = Duration::from_secs(60);
const MAX_ERRORS_IN_A_ROW: u32 = 10;

impl Device {
    pub fn new(
        config: DeviceConfig,
        poll: PollConfig,
        model: Arc<Model>,
        store: Arc<Store>,
    ) -> (Self, DeviceHandle) {
        let (tx, rx) = mpsc::channel(32);
        let device = Self {
            config,
            poll,
            model,
            store,
            rx,
        };
        (device, DeviceHandle { tx })
    }

    /// Runs until every [`DeviceHandle`] is dropped. Reconnects on its own.
    pub async fn run(mut self) {
        let mut backoff = Duration::from_secs(1);
        loop {
            match Port::open(&self.config, &self.model).await {
                Ok(mut port) => {
                    info!(port = %self.config.port, firmware = %self.model.firmware, "connected");
                    self.store.set_connected(true);
                    let end = self.session(&mut port).await;
                    self.store.set_connected(false);
                    match end {
                        End::Shutdown => return,
                        End::Lost(reason) => warn!("connection lost: {reason}"),
                    }
                    backoff = Duration::from_secs(1);
                }
                Err(e) => {
                    warn!("{e:#}, next attempt in {}s", backoff.as_secs());
                    self.store.record_error(&format!("{e:#}"));
                }
            }

            // While disconnected, answer commands right away instead of letting them hang.
            let retry_at = Instant::now() + backoff;
            loop {
                tokio::select! {
                    _ = sleep_until(retry_at) => break,
                    command = self.rx.recv() => match command {
                        None => return,
                        Some(Command::Refresh { reply, .. } | Command::Set { reply, .. }) => {
                            let _ = reply.send(Err(DeviceError::NotConnected));
                        }
                        Some(Command::Raw { reply, .. }) => {
                            let _ = reply.send(Err(DeviceError::NotConnected));
                        }
                    }
                }
            }
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    }

    fn schedule(&self) -> Vec<Due> {
        let mut registers: Vec<&Register> = self.model.registers.values().collect();
        registers.sort_by_key(|r| (r.category, r.name.clone()));
        let now = Instant::now();
        registers
            .into_iter()
            .filter_map(|r| {
                let secs = self.poll.interval(&r.name, r.category)?;
                Some((r, (secs > 0).then(|| Duration::from_secs(secs))))
            })
            .enumerate()
            // A tiny offset keeps the first round in category order.
            .map(|(i, (r, every))| Due {
                at: now + Duration::from_micros(i as u64),
                name: r.name.clone(),
                every,
            })
            .collect()
    }

    async fn session(&mut self, port: &mut Port) -> End {
        let mut schedule = self.schedule();
        info!("polling {} registers", schedule.len());
        let mut errors_in_a_row = 0u32;

        loop {
            let next = schedule
                .iter()
                .enumerate()
                .min_by_key(|(_, due)| due.at)
                .map(|(i, due)| (i, due.at));
            let wake = next.map(|(_, at)| at.max(port.next_allowed));

            // Not biased: a flood of commands must not keep the poller from its turn.
            let outcome = tokio::select! {
                command = self.rx.recv() => match command {
                    None => return End::Shutdown,
                    Some(command) => self.execute(port, command).await,
                },
                _ = async { sleep_until(wake.unwrap()).await }, if wake.is_some() => {
                    let due = schedule.swap_remove(next.unwrap().0);
                    let outcome = self.poll_one(port, &due.name).await;
                    match &outcome {
                        Outcome::Done => {
                            if let Some(every) = due.every {
                                schedule.push(Due { at: Instant::now() + every, ..due });
                            }
                        }
                        Outcome::Unsupported => {
                            warn!(register = %due.name, "not supported by this heat pump, no longer polled");
                            self.store.mark_unsupported(&due.name);
                        }
                        Outcome::Failed { .. } | Outcome::Rejected => {
                            let retry = due.every.unwrap_or(RETRY_AFTER_ERROR).max(RETRY_AFTER_ERROR);
                            schedule.push(Due { at: Instant::now() + retry, ..due });
                        }
                    }
                    outcome
                }
            };

            match outcome {
                Outcome::Done => {
                    errors_in_a_row = 0;
                    self.store.record_success();
                }
                // The heat pump answered properly, it just does not have the register.
                Outcome::Unsupported => errors_in_a_row = 0,
                // Wrong input and the like: nothing went over the wire.
                Outcome::Rejected => {}
                Outcome::Failed { fatal, message } => {
                    self.store.record_error(&message);
                    errors_in_a_row += 1;
                    if fatal {
                        return End::Lost(message);
                    }
                    if errors_in_a_row >= MAX_ERRORS_IN_A_ROW {
                        return End::Lost(format!(
                            "{errors_in_a_row} failed requests in a row, last: {message}"
                        ));
                    }
                }
            }
        }
    }

    async fn poll_one(&self, port: &mut Port, name: &str) -> Outcome {
        let Some(register) = self.model.register(name) else {
            return Outcome::Rejected;
        };
        let result = port.read(&self.model, register).await;
        match &result {
            Ok(readings) => {
                debug!(register = name, values = readings.len(), "read");
                self.store.put(readings);
            }
            Err(e) => debug!(register = name, "read failed: {e}"),
        }
        Outcome::of(&result)
    }

    /// Runs a command and answers the caller.
    async fn execute(&self, port: &mut Port, command: Command) -> Outcome {
        fn finish<T>(result: Result<T, DeviceError>, reply: Reply<T>) -> Outcome {
            let outcome = Outcome::of(&result);
            // The caller may have given up waiting, that is fine.
            let _ = reply.send(result);
            outcome
        }

        match command {
            Command::Refresh { name, reply } => {
                let result = match self.model.register(&name) {
                    None => Err(DeviceError::UnknownRegister(name)),
                    Some(register) => port.read(&self.model, register).await,
                };
                if let Ok(readings) = &result {
                    self.store.put(readings);
                }
                finish(result, reply)
            }
            Command::Set { name, value, reply } => {
                let result = self.set(port, &name, &value).await;
                if let Err(e) = &result {
                    warn!(register = %name, value = %value, "set failed: {e}");
                }
                finish(result, reply)
            }
            Command::Raw { cmd, reply } => {
                let result = port.read_raw(&cmd).await.map(|m| frame::hex(&m));
                finish(result, reply)
            }
        }
    }

    async fn set(
        &self,
        port: &mut Port,
        name: &str,
        value: &str,
    ) -> Result<Vec<Reading>, DeviceError> {
        if self.config.read_only {
            return Err(DeviceError::ReadOnly);
        }
        let model = &self.model;
        let unknown = || DeviceError::UnknownRegister(name.to_string());
        let targets: Vec<&Register> = cascade(model, name)
            .iter()
            .map(|n| model.register(n).ok_or_else(unknown))
            .collect::<Result<_, _>>()?;
        // Check the value against every target before anything is written.
        for register in &targets {
            codec::encode_set(model, register, value)?;
        }
        let mut all = Vec::new();
        for register in targets {
            let readings = port.write(model, register, value).await?;
            info!(register = %register.name, value, "written");
            self.store.put(&readings);
            all.extend(readings);
        }
        Ok(all)
    }
}

/// How a request ended, as far as the health of the connection is concerned.
enum Outcome {
    Done,
    /// The heat pump does not have this register.
    Unsupported,
    /// Something went wrong on the wire.
    Failed {
        fatal: bool,
        message: String,
    },
    /// We refused the request ourselves, nothing was sent.
    Rejected,
}

impl Outcome {
    fn of<T>(result: &Result<T, DeviceError>) -> Self {
        match result {
            Ok(_) => Self::Done,
            Err(DeviceError::Link(LinkError::Frame(e))) if e.is_unsupported() => Self::Unsupported,
            Err(DeviceError::Link(e)) => Self::Failed {
                fatal: e.is_fatal(),
                message: e.to_string(),
            },
            Err(e @ DeviceError::Mismatch(_)) => Self::Failed {
                fatal: false,
                message: e.to_string(),
            },
            Err(_) => Self::Rejected,
        }
    }
}
