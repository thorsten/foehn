//! The MQTT side against a minimal broker that lives in the test.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::BytesMut;
use rumqttc::QoS;
use rumqttc::mqttbytes::Error;
use rumqttc::mqttbytes::v4::{
    ConnAck, ConnectReturnCode, Packet, PingResp, PubAck, Publish, SubAck, SubscribeReasonCode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use foehn::config::{DeviceConfig, MqttConfig, PollConfig};
use foehn::device::Device;
use foehn::mqtt;
use foehn::registers::{Firmware, Model};
use foehn::store::Store;

/// Accepts one client. Answers like a broker that holds a retained
/// `homeassistant/status = online`, which is what Home Assistant leaves behind when its
/// birth message is retained. Counts the subscriptions to that topic.
async fn broker(listener: TcpListener, status_subscriptions: Arc<AtomicUsize>) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut input = BytesMut::new();
    loop {
        if socket.read_buf(&mut input).await.unwrap_or(0) == 0 {
            return;
        }
        loop {
            let packet = match Packet::read(&mut input, 1 << 20) {
                Ok(packet) => packet,
                Err(Error::InsufficientBytes(_)) => break,
                Err(e) => panic!("broker: {e}"),
            };
            let mut output = BytesMut::new();
            match packet {
                Packet::Connect(_) => {
                    ConnAck::new(ConnectReturnCode::Success, false)
                        .write(&mut output)
                        .unwrap();
                }
                Packet::Subscribe(subscribe) => {
                    let codes = subscribe
                        .filters
                        .iter()
                        .map(|f| SubscribeReasonCode::Success(f.qos))
                        .collect();
                    SubAck::new(subscribe.pkid, codes)
                        .write(&mut output)
                        .unwrap();
                    if subscribe
                        .filters
                        .iter()
                        .any(|f| f.path == "homeassistant/status")
                    {
                        status_subscriptions.fetch_add(1, Ordering::SeqCst);
                        let mut online =
                            Publish::new("homeassistant/status", QoS::AtMostOnce, "online");
                        online.retain = true;
                        online.write(&mut output).unwrap();
                    }
                }
                Packet::Publish(publish) if publish.qos == QoS::AtLeastOnce => {
                    PubAck::new(publish.pkid).write(&mut output).unwrap();
                }
                Packet::PingReq => {
                    PingResp.write(&mut output).unwrap();
                }
                _ => {}
            }
            if socket.write_all(&output).await.is_err() {
                return;
            }
        }
    }
}

#[tokio::test]
async fn retained_home_assistant_status_does_not_cause_an_announce_loop() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let subscriptions = Arc::new(AtomicUsize::new(0));
    tokio::spawn(broker(listener, subscriptions.clone()));

    let device_config = DeviceConfig {
        port: "sim://".into(),
        firmware: Firmware::V539,
        request_gap_ms: 0,
        ..DeviceConfig::default()
    };
    let model = Arc::new(Model::new(device_config.firmware));
    let store = Arc::new(Store::new());
    let (device, handle) = Device::new(
        device_config,
        PollConfig::default(),
        model.clone(),
        store.clone(),
    );
    tokio::spawn(device.run());

    let config = MqttConfig {
        enabled: true,
        host: "127.0.0.1".into(),
        port,
        ..MqttConfig::default()
    };
    tokio::spawn(mqtt::run(config, true, model, store, handle));

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(subscriptions.load(Ordering::SeqCst), 1);
}
