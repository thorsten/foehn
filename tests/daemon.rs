//! End-to-end tests against the built-in simulator: device task, store and REST API.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

use foehn::api::{self, AppState};
use foehn::codec::Value as Reading;
use foehn::config::{DeviceConfig, PollConfig};
use foehn::device::{Device, DeviceError, DeviceHandle};
use foehn::registers::{Firmware, Model};
use foehn::store::Store;

struct Rig {
    handle: DeviceHandle,
    store: Arc<Store>,
    model: Arc<Model>,
    read_only: bool,
}

impl Rig {
    fn start(port: &str, read_only: bool) -> Self {
        let config = DeviceConfig {
            port: port.into(),
            firmware: Firmware::V539,
            read_only,
            request_gap_ms: 0,
            ..DeviceConfig::default()
        };
        let model = Arc::new(Model::new(config.firmware));
        let store = Arc::new(Store::new());
        let (device, handle) =
            Device::new(config, PollConfig::default(), model.clone(), store.clone());
        tokio::spawn(device.run());
        Self {
            handle,
            store,
            model,
            read_only,
        }
    }

    /// Waits until the first poll round has reached `key`.
    async fn wait_for(&self, key: &str) -> Reading {
        for _ in 0..400 {
            if let Some(reading) = self.store.get(key) {
                return reading.value;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no reading for {key}");
    }

    fn app(&self, token: Option<&str>) -> axum::Router {
        api::router(AppState {
            device: self.handle.clone(),
            store: self.store.clone(),
            model: self.model.clone(),
            token: token.map(str::to_string),
            read_only: self.read_only,
        })
    }
}

async fn call(app: axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn get(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).unwrap()
}

fn put(uri: &str, body: Value, token: Option<&str>) -> Request<Body> {
    let mut request = Request::put(uri).header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    request.body(Body::from(body.to_string())).unwrap()
}

#[tokio::test]
async fn polls_all_register_kinds() {
    let rig = Rig::start("sim://", true);
    assert_eq!(
        rig.wait_for("sGlobal.outsideTemp").await,
        Reading::Number(3.2)
    );
    assert_eq!(
        rig.wait_for("sGlobal.evaporatorTemp").await,
        Reading::Number(-1.5)
    );
    assert_eq!(
        rig.wait_for("sGlobal.compressor").await,
        Reading::Bool(true)
    );
    assert_eq!(rig.wait_for("sGlobal.dhwPump").await, Reading::Bool(false));
    assert_eq!(
        rig.wait_for("sGlobal.actualPower_Qc").await,
        Reading::Number(4.2)
    );
    assert_eq!(
        rig.wait_for("sHC1.seasonMode").await,
        Reading::Text("winter".into())
    );
    assert_eq!(
        rig.wait_for("sFirmware.version").await,
        Reading::Text("05.39".into())
    );
    // Counters are put together from two registers.
    assert_eq!(rig.wait_for("sHeatHCTotal").await, Reading::Number(12345.0));
    assert_eq!(
        rig.wait_for("pOpMode").await,
        Reading::Text("automatic".into())
    );
    assert_eq!(
        rig.wait_for("p01RoomTempDayHC1").await,
        Reading::Number(21.5)
    );

    let reading = rig.store.get("sGlobal.outsideTemp").unwrap();
    assert_eq!(reading.unit.as_deref(), Some("°C"));
    assert_eq!(reading.field.as_deref(), Some("outsideTemp"));
    let status = rig.store.status();
    assert!(status.connected);
    assert_eq!(status.errors, 0);
}

#[tokio::test]
async fn writes_and_reads_back() {
    let rig = Rig::start("sim://", false);
    rig.wait_for("sGlobal.outsideTemp").await;

    let readings = rig.handle.set("p01RoomTempDayHC1", "22.5").await.unwrap();
    assert_eq!(readings[0].value, Reading::Number(22.5));
    assert_eq!(
        rig.store.get("p01RoomTempDayHC1").unwrap().value,
        Reading::Number(22.5)
    );

    let readings = rig.handle.set("pOpMode", "DHWmode").await.unwrap();
    assert_eq!(readings[0].value, Reading::Text("DHWmode".into()));

    let readings = rig
        .handle
        .set("p86OutTempCorrection", "-1.5")
        .await
        .unwrap();
    assert_eq!(readings[0].value, Reading::Number(-1.5));

    // Out of range: refused before anything is sent.
    assert!(matches!(
        rig.handle.set("p01RoomTempDayHC1", "99").await,
        Err(DeviceError::Encode(_))
    ));
    assert!(matches!(
        rig.handle.set("nope", "1").await,
        Err(DeviceError::UnknownRegister(_))
    ));
    assert_eq!(rig.store.status().errors, 0);
}

#[tokio::test]
async fn weekly_program_cascades_to_single_days() {
    let rig = Rig::start("sim://", false);
    rig.wait_for("sGlobal.outsideTemp").await;

    let readings = rig
        .handle
        .set("programHC1_Mo-Fr_0", "06:00--22:00")
        .await
        .unwrap();
    // Mo-Fr itself plus five days, start and end each.
    assert_eq!(readings.len(), 12);
    let friday = rig.handle.refresh("programHC1_Fr_0").await.unwrap();
    assert_eq!(friday[0].value, Reading::Text("06:00".into()));
    assert_eq!(friday[1].value, Reading::Text("22:00".into()));
    let saturday = rig.handle.refresh("programHC1_Sa_0").await.unwrap();
    assert_eq!(saturday[0].value, Reading::Text("00:00".into()));
}

#[tokio::test]
async fn read_only_refuses_writes() {
    let rig = Rig::start("sim://", true);
    rig.wait_for("p01RoomTempDayHC1").await;
    assert!(matches!(
        rig.handle.set("p01RoomTempDayHC1", "22").await,
        Err(DeviceError::ReadOnly)
    ));
    assert_eq!(
        rig.wait_for("p01RoomTempDayHC1").await,
        Reading::Number(21.5)
    );
}

#[tokio::test]
async fn missing_registers_are_dropped_from_polling() {
    let rig = Rig::start("sim://?missing=sSol,sFlowRate", true);
    rig.wait_for("sGlobal.outsideTemp").await;
    rig.wait_for("p01RoomTempDayHC1").await;
    let status = rig.store.status();
    assert_eq!(status.unsupported, ["sFlowRate", "sSol"]);
    assert_eq!(status.errors, 0);
    assert!(status.connected);
    assert!(rig.store.of_register("sSol").is_empty());
}

#[tokio::test]
async fn unreachable_port_reports_disconnected() {
    let rig = Rig::start("tcp://127.0.0.1:1", true);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!rig.store.status().connected);
    assert!(matches!(
        rig.handle.refresh("sGlobal").await,
        Err(DeviceError::NotConnected)
    ));
    let (status, body) = call(rig.app(None), get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["status"], "disconnected");
}

#[tokio::test]
async fn rest_api_reads() {
    let rig = Rig::start("sim://", true);
    rig.wait_for("p01RoomTempDayHC1").await;

    let (status, body) = call(rig.app(None), get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["firmware"], "5.39");

    let (status, body) = call(rig.app(None), get("/api/v1/readings/sGlobal.outsideTemp")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["value"], 3.2);
    assert_eq!(body["unit"], "°C");

    let (_, body) = call(rig.app(None), get("/api/v1/readings?register=sGlobal")).await;
    assert!(body.as_array().unwrap().len() > 30);

    let (_, body) = call(rig.app(None), get("/api/v1/registers/p01RoomTempDayHC1")).await;
    assert_eq!(body["cmd"], "0B0005");
    assert_eq!(body["min"], "12");
    // The register can be written in principle, but this instance is read-only.
    assert_eq!(body["writable"], false);
    assert_eq!(body["readings"][0]["value"], 21.5);

    let (status, body) = call(rig.app(None), get("/api/v1/raw/FD")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["answer"], "1BFD021B");

    let (status, _) = call(rig.app(None), get("/api/v1/readings/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(rig.app(None), get("/api/v1/raw/xyz")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let refresh = Request::post("/api/v1/registers/sDHW/refresh")
        .body(Body::empty())
        .unwrap();
    let (status, body) = call(rig.app(None), refresh).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body.as_array()
            .unwrap()
            .iter()
            .any(|r| r["key"] == "sDHW.dhwTemp" && r["value"] == 47.8)
    );
}

#[tokio::test]
async fn rest_api_writes_need_permission() {
    let uri = "/api/v1/registers/p04DHWsetDayTemp";

    let locked = Rig::start("sim://", true);
    locked.wait_for("sGlobal.outsideTemp").await;
    let (status, _) = call(locked.app(None), put(uri, json!({"value": 50}), None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let rig = Rig::start("sim://", false);
    rig.wait_for("sGlobal.outsideTemp").await;
    let (status, _) = call(
        rig.app(Some("secret")),
        put(uri, json!({"value": 50}), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        rig.app(Some("secret")),
        put(uri, json!({"value": 50}), Some("wrong")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(
        rig.app(Some("secret")),
        put(uri, json!({"value": 50}), Some("secret")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["value"], 50.0);

    // The token guards everything that talks to the heat pump, reading stays open.
    let refresh = || {
        Request::post("/api/v1/registers/sDHW/refresh")
            .body(Body::empty())
            .unwrap()
    };
    let (status, _) = call(rig.app(Some("secret")), refresh()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(rig.app(Some("secret")), get("/api/v1/raw/FD")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(rig.app(Some("secret")), get("/api/v1/registers/sDHW")).await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(rig.app(None), put(uri, json!({"value": 80}), None)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("outside the allowed range")
    );

    let (status, _) = call(
        rig.app(None),
        put("/api/v1/registers/sGlobal", json!({"value": 1}), None),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _) = call(
        rig.app(None),
        put("/api/v1/registers/nope", json!({"value": 1}), None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        rig.app(None),
        put(
            "/api/v1/registers/pOpMode",
            json!({"value": "automatic"}),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}
