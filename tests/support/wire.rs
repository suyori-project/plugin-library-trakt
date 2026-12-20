//! Run the actual service against a scriptable, loopback-only Trakt fixture.
//! Set SUYORI_TEST_IMAGE to exercise the built OCI image using rootless Podman.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, Method, StatusCode, Uri},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader},
    net::SocketAddr,
    process::{Child, ChildStdout, Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
struct Script {
    responses: VecDeque<(u16, Value, HeaderMap)>,
    calls: Vec<Call>,
}

#[derive(Clone)]
pub struct Call {
    pub path: String,
    pub query: HashMap<String, String>,
    pub profile: &'static str,
    pub data: Value,
    pub timestamp: Instant,
}

async fn respond(
    State(script): State<Arc<Mutex<Script>>>,
    method: Method,
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, HeaderMap, Json<Value>) {
    let mut script = script.lock().expect("script");
    if uri.path() != "/oauth/token" {
        assert_eq!(
            headers
                .get("trakt-api-key")
                .expect("application identifier"),
            "fixture"
        );
        assert_eq!(headers["trakt-api-version"], "2");
        assert_eq!(headers["content-type"], "application/json");
        assert!(!query.contains_key("access_token"));
    }
    let profile = match headers.get("authorization").and_then(|v| v.to_str().ok()) {
        Some("Bearer alice") => "a",
        Some("Bearer bob") => "b",
        None => "anonymous",
        _ => panic!("unknown test profile"),
    };
    let data = if method == Method::POST {
        serde_json::from_slice(&body).expect("POSTed JSON")
    } else {
        assert_eq!(method, Method::GET);
        Value::Null
    };
    if uri.path() == "/oauth/token" {
        assert_eq!(data["client_id"], "fixture");
        assert!(data.get("client_secret").is_none());
        assert_eq!(profile, "anonymous");
    }
    script.calls.push(Call {
        path: uri.path().to_owned(),
        query,
        profile,
        data,
        timestamp: Instant::now(),
    });
    let (code, value, mut headers) = script
        .responses
        .pop_front()
        .expect("unplanned Trakt API request");

    if code == 200 {
        headers.insert("x-ratelimit",r#"{"name":"AUTHED_API_GET_LIMIT","period":300,"limit":500,"remaining":488,"until":"2026-07-03T19:00:00Z"}"#.parse().expect("quota"));
    }
    if code == 429 {
        headers.insert("retry-after", "120".parse().expect("seconds"));
    }
    (
        StatusCode::from_u16(code).expect("fixture HTTP status"),
        headers,
        Json(value),
    )
}

// The service owns the port from the moment it is allocated. A TCP probe
// on a port released by the test could reach another parallel fixture.
fn bound_address(output: ChildStdout) -> tokio::sync::oneshot::Receiver<SocketAddr> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut sender = Some(sender);
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            // Drain stdout for the lifetime of the child, without logging it.
            if sender.is_none() {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let fields = &event["fields"];
            if fields["message"] == "suyori plugin listening"
                && let Some(addr) = fields["addr"]
                    .as_str()
                    .and_then(|a| a.parse::<SocketAddr>().ok())
                && addr.ip().is_loopback()
                && addr.port() != 0
                && let Some(tx) = sender.take()
            {
                let _ = tx.send(addr);
            }
        }
    });
    receiver
}

struct Service {
    child: Child,
    container: Option<String>,
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(name) = &self.container {
            let _ = Command::new("podman")
                .args(["stop", "--time=2", name])
                .stdout(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Wire {
    service: Option<Service>,
    script: Arc<Mutex<Script>>,
    endpoint: String,
    fixture: String,
    client: reqwest::Client,
}

impl Wire {
    pub async fn new() -> Self {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("fixture port");
        let fixture = format!("http://{}", server.local_addr().expect("fixture address"));
        let script = Arc::new(Mutex::new(Script::default()));
        let app = Router::new().fallback(respond).with_state(script.clone());
        tokio::spawn(async move {
            axum::serve(server, app).await.expect("upstream fixture");
        });
        let mut wire = Wire {
            script,
            fixture,
            service: None,
            endpoint: String::new(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .expect("test client"),
        };
        wire.restart().await;
        wire
    }

    pub async fn restart(&mut self) {
        drop(self.service.take());
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "trakt-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let config = [
            (
                "TRAKT_OAUTH_AUTHORIZE_URL",
                format!("{}/oauth/authorize", self.fixture),
            ),
            ("SUYORI_LISTEN_ADDR", "127.0.0.1:0".to_owned()),
            ("TOKIO_WORKER_THREADS", "2".to_owned()),
            ("TRAKT_API_BASE", self.fixture.clone()),
            ("TRAKT_CLIENT_ID", "fixture".to_owned()),
        ];
        let (mut cmd, container) = if let Ok(image) = std::env::var("SUYORI_TEST_IMAGE") {
            let mut cmd = Command::new("podman");
            cmd.args([
                "run",
                "--rm",
                "--pull=never",
                "--read-only",
                "--cap-drop=all",
                "--security-opt=no-new-privileges",
                "--network=host",
                "--name",
                &name,
            ]);
            for (k, v) in config {
                cmd.arg("--env").arg(format!("{k}={v}"));
            }
            cmd.arg(image);
            (cmd, Some(name))
        } else {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_suyori-plugin-library-trakt"));
            cmd.env_clear().envs(config);
            (cmd, None)
        };
        let mut child = cmd.stdout(Stdio::piped()).spawn().expect("start service");
        let bound = bound_address(child.stdout.take().expect("piped stdout"));
        self.service = Some(Service { child, container });
        let addr = tokio::time::timeout(Duration::from_secs(15), bound)
            .await
            .expect("service did not announce a listener")
            .expect("service exited before binding");
        self.endpoint = format!("http://{addr}/suyori.plugin.v1");
        assert_eq!(
            self.rpc("GetManifest", json!({})).await["manifest"]["id"],
            "library_trakt"
        );
    }

    pub fn queue(&self, code: u16, data: Value) {
        self.script
            .lock()
            .expect("script")
            .responses
            .push_back((code, data, HeaderMap::new()));
    }

    pub fn page(&self, data: Value, page: usize, pages: usize, total: usize) {
        let mut headers = HeaderMap::new();
        for (key, n) in [
            ("x-pagination-page", page),
            ("x-pagination-page-count", pages),
            ("x-pagination-item-count", total),
            (
                "x-pagination-limit",
                if total > 250 {
                    250
                } else {
                    total.div_ceil(pages.max(1)).max(1)
                },
            ),
        ] {
            headers.insert(key, n.to_string().parse().expect("number"));
        }
        self.script
            .lock()
            .expect("script")
            .responses
            .push_back((200, data, headers));
    }

    pub fn calls(&self) -> Vec<Call> {
        let mut state = self.script.lock().expect("script");
        assert!(
            state.responses.is_empty(),
            "an expected HTTP request was skipped"
        );
        std::mem::take(&mut state.calls)
    }

    pub async fn rpc(&self, name: &str, data: Value) -> Value {
        let service = if matches!(name, "HealthCheck" | "GetManifest" | "GetRateLimitStatus") {
            "PluginService"
        } else {
            "LibraryPluginService"
        };
        let response = self
            .client
            .post(format!("{}.{service}/{name}", self.endpoint))
            .header("connect-protocol-version", "1")
            .json(&data)
            .send()
            .await
            .expect("wire response");
        let status = response.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(
                response
                    .headers()
                    .get("retry-after")
                    .expect("retry metadata"),
                "120"
            );
        }
        let out: Value = response.json().await.expect("Connect JSON");
        assert_eq!(
            status.is_success(),
            out.get("code").is_none(),
            "Connect status and error code"
        );
        out
    }

    pub async fn library(&self, name: &str, mut data: Value) -> Value {
        data["auth"] = json!({"accessToken":"alice"});
        self.rpc(name, data).await
    }

    pub async fn delta(&self, domain: &str, cursor: &str, page: &str) -> Value {
        self.library(
            "ListRemoteDelta",
            json!({"domain":domain,"sinceCursor":cursor,"pageToken":page}),
        )
        .await
    }
}
