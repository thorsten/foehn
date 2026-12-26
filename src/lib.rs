//! Föhn: a small bridge between Stiebel Eltron LWZ / Tecalor THZ heat pumps and
//! the rest of the house (REST API, MQTT, Home Assistant).

pub mod api;
pub mod codec;
pub mod config;
pub mod device;
pub mod frame;
pub mod link;
pub mod mqtt;
pub mod registers;
pub mod sim;
pub mod store;
