//! The latest value of everything that was read, shared between poller, REST API and MQTT.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{broadcast, watch};

use crate::codec::Value;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reading {
    /// `register` or `register.field`.
    pub key: String,
    pub register: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub value: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// RFC 3339 timestamp (UTC) of the read.
    pub updated: String,
}

pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();
    OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LinkStatus {
    pub connected: bool,
    pub requests: u64,
    pub errors: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<String>,
    /// Registers the heat pump rejected as unknown. They are no longer polled.
    pub unsupported: Vec<String>,
}

/// What subscribers get told.
#[derive(Debug, Clone)]
pub enum Event {
    Reading(Reading),
    /// The heat pump turned out not to have this register.
    Unsupported(String),
}

pub struct Store {
    readings: RwLock<BTreeMap<String, Reading>>,
    status: RwLock<LinkStatus>,
    updates: broadcast::Sender<Event>,
    connected: watch::Sender<bool>,
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl Store {
    pub fn new() -> Self {
        Self {
            readings: RwLock::new(BTreeMap::new()),
            status: RwLock::new(LinkStatus::default()),
            updates: broadcast::channel(1024).0,
            connected: watch::channel(false).0,
        }
    }

    pub fn put(&self, readings: &[Reading]) {
        {
            let mut map = self.readings.write().unwrap();
            for reading in readings {
                map.insert(reading.key.clone(), reading.clone());
            }
        }
        for reading in readings {
            // Nobody listening is fine.
            let _ = self.updates.send(Event::Reading(reading.clone()));
        }
    }

    pub fn all(&self) -> Vec<Reading> {
        self.readings.read().unwrap().values().cloned().collect()
    }

    pub fn of_register(&self, register: &str) -> Vec<Reading> {
        self.readings
            .read()
            .unwrap()
            .values()
            .filter(|r| r.register == register)
            .cloned()
            .collect()
    }

    pub fn get(&self, key: &str) -> Option<Reading> {
        self.readings.read().unwrap().get(key).cloned()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.updates.subscribe()
    }

    pub fn status(&self) -> LinkStatus {
        self.status.read().unwrap().clone()
    }

    pub fn watch_connected(&self) -> watch::Receiver<bool> {
        self.connected.subscribe()
    }

    pub fn set_connected(&self, connected: bool) {
        self.status.write().unwrap().connected = connected;
        self.connected.send_replace(connected);
    }

    pub fn record_success(&self) {
        let mut status = self.status.write().unwrap();
        status.requests += 1;
        status.last_success_at = Some(now_rfc3339());
    }

    pub fn record_error(&self, error: &str) {
        let mut status = self.status.write().unwrap();
        status.requests += 1;
        status.errors += 1;
        status.last_error = Some(error.to_string());
        status.last_error_at = Some(now_rfc3339());
    }

    pub fn mark_unsupported(&self, register: &str) {
        let mut status = self.status.write().unwrap();
        if !status.unsupported.iter().any(|r| r == register) {
            status.unsupported.push(register.to_string());
            let _ = self.updates.send(Event::Unsupported(register.to_string()));
        }
    }
}
