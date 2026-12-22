//! Server bootstrap: identity discovery at startup, then the HTTP
//! server. Direct port of the Python `main()`.

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use tokio::net::TcpListener;

use crate::config::{Config, log, validate_scopes};
use crate::gadget::{Gadget, discover_muse_name};
use crate::http::Shim;
use crate::replies::ReplyWait;

/// Name the default model at startup: identity
/// discovery gives the agent name, lowercased and bound
/// to the main session. A declared model of the same
/// name wins and logs the collision. Token scopes are
/// validated against the exposed models and declared
/// decision models here, because a scope may name the
/// default, and a decision model named as the default
/// refuses startup. Refuses to start with no
/// discovered default, no declared model or decision
/// model, and no web credential: a web credential
/// alone lets the shim start in a web-only
/// configuration, and declared models or decision
/// models alone serve through the gadget adapter.
pub async fn startup<G: Gadget>(config: &mut Config, gadget: &G) -> Result<(), String> {
    let discovered = discover_muse_name(gadget, config.discovery_wait, config.discovery_poll).await;
    if let Some(name) = discovered {
        let name = name.to_ascii_lowercase();
        if config.models.iter().any(|model| model.name == name) {
            log(&format!(
                "declared model `{name}` collides with the default model; the declaration wins"
            ));
        }
        log(&format!("discovered Muse model `{name}`"));
        config.default_model = Some(name);
    }
    if config.default_model.is_none()
        && config.web_cookie.is_none()
        && config.models.is_empty()
        && config.dms.is_empty()
    {
        return Err(
            "no Muse model found: identity discovery failed, SHIM_WEB_COOKIE is not set, and no SHIM_MODEL_<NAME> model or SHIM_DM_<NAME> decision model is declared"
                .to_string(),
        );
    }
    validate_scopes(config)
}

/// Bind `addr` and serve the shim on it in the background; returns
/// the bound address. The accept loop runs until the process ends.
pub async fn bind_and_serve<G: Gadget + 'static, R: ReplyWait + 'static>(
    shim: Shim<G, R>,
    addr: SocketAddr,
) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let shim = shim.clone();
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = service_fn(move |req| {
                    let shim = shim.clone();
                    async move { Ok::<_, Infallible>(shim.handle(req).await) }
                });
                let _ = http1::Builder::new().serve_connection(io, service).await;
            });
        }
    });
    Ok(bound)
}

/// Serve the shim on `0.0.0.0:SHIM_PORT` until the process is killed.
pub async fn serve<G: Gadget + 'static, R: ReplyWait + 'static>(
    shim: Shim<G, R>,
) -> io::Result<()> {
    let addr = SocketAddr::from(([0, 0, 0, 0], shim.config.port));
    bind_and_serve(shim.clone(), addr).await?;
    log(&format!(
        "listening on :{}, socket={}, timeout={}s",
        shim.config.port,
        shim.config.socket_path,
        shim.config.timeout.as_secs()
    ));
    if !shim.config.api_keys.is_empty() {
        log(&format!(
            "api key auth enabled ({} key(s))",
            shim.config.api_keys.len()
        ));
    }
    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::gadget::fake::FakeGadget;
    use crate::http::Shim;
    use crate::replies::fake::FakeReplyWait;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn fake_with_identity(name: Option<&str>) -> FakeGadget {
        let mut gadget = FakeGadget::new();
        if let Some(name) = name {
            gadget.raw_replies =
                std::sync::Mutex::new(vec![Ok(json!({"ok": true, "muse_name": name}))].into());
        } else {
            gadget.raw_replies =
                std::sync::Mutex::new(vec![Ok(json!({"ok": false, "error": "down"}))].into());
        }
        gadget
    }

    #[tokio::test]
    async fn startup_names_default_model_lowercased() {
        let mut config = Config {
            default_model: None,
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(Some("Muse"));
        startup(&mut config, &gadget).await.unwrap();
        assert_eq!(config.default_model, Some("muse".to_string()));
    }

    #[tokio::test]
    async fn startup_declared_collision_keeps_declaration() {
        use crate::config::{CloseStrategy, ModelDecl, ModelKind};
        let mut config = Config {
            default_model: None,
            models: vec![ModelDecl {
                name: "muse".to_string(),
                kind: ModelKind::Volatile(CloseStrategy::Archive),
                prompt: None,
            }],
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(Some("Muse"));
        startup(&mut config, &gadget).await.unwrap();
        assert_eq!(config.default_model, Some("muse".to_string()));
        assert_eq!(config.models.len(), 1);
    }

    #[tokio::test]
    async fn startup_refuses_start_without_any_model() {
        let mut config = Config {
            default_model: None,
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(None);
        let err = startup(&mut config, &gadget).await.unwrap_err();
        assert!(err.contains("SHIM_WEB_COOKIE"));
        assert!(err.contains("SHIM_MODEL_<NAME>"));
    }

    #[tokio::test]
    async fn startup_starts_with_web_cookie_only() {
        let mut config = Config {
            default_model: None,
            web_cookie: Some("hatch_sess=test-seed".to_string()),
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(None);
        startup(&mut config, &gadget).await.unwrap();
        assert!(config.default_model.is_none());
    }

    #[tokio::test]
    async fn startup_starts_with_declared_models_only() {
        use crate::config::{CloseStrategy, ModelDecl, ModelKind};
        let mut config = Config {
            default_model: None,
            models: vec![ModelDecl {
                name: "scratch".to_string(),
                kind: ModelKind::Volatile(CloseStrategy::Archive),
                prompt: None,
            }],
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(None);
        startup(&mut config, &gadget).await.unwrap();
        assert!(config.default_model.is_none());
    }

    #[tokio::test]
    async fn startup_starts_with_declared_dms_only() {
        use crate::config::{DmChannel, DmDecl};
        let mut config = Config {
            default_model: None,
            dms: vec![DmDecl {
                name: "ops".to_string(),
                channel: DmChannel::Main,
                prompt: None,
            }],
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(None);
        startup(&mut config, &gadget).await.unwrap();
        assert!(config.default_model.is_none());
    }

    #[tokio::test]
    async fn startup_refuses_dm_named_as_default_model() {
        use crate::config::{DmChannel, DmDecl};
        let mut config = Config {
            default_model: None,
            dms: vec![DmDecl {
                name: "muse".to_string(),
                channel: DmChannel::Main,
                prompt: None,
            }],
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(Some("Muse"));
        let err = startup(&mut config, &gadget).await.unwrap_err();
        assert!(err.contains("SHIM_DM_MUSE"), "{err}");
        assert!(err.contains("default model"), "{err}");
    }

    #[tokio::test]
    async fn startup_validates_scopes_after_discovery() {
        use crate::config::parse_api_keys;
        let mut config = Config {
            default_model: None,
            api_keys: parse_api_keys("k1=muse").unwrap(),
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(Some("Muse"));
        startup(&mut config, &gadget).await.unwrap();
        let mut bad = Config {
            default_model: None,
            api_keys: parse_api_keys("k1=ghost").unwrap(),
            discovery_wait: Duration::from_secs(0),
            ..Config::test_default()
        };
        let gadget = fake_with_identity(Some("Muse"));
        let err = startup(&mut bad, &gadget).await.unwrap_err();
        assert!(err.contains("undeclared model"));
    }

    #[tokio::test]
    async fn main_starts_server() {
        // The server binds and answers /healthz on an ephemeral port.
        let config = Config::test_default();
        let gadget = Arc::new(FakeGadget::new());
        let shim = Shim::new(config, gadget, Arc::new(FakeReplyWait::new()));
        let addr = SocketAddr::from(([127, 0, 0, 1], 0));
        let bound = bind_and_serve(shim, addr).await.unwrap();
        let mut stream = TcpStream::connect(bound).await.unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        let response = String::from_utf8_lossy(&buf[..n]);
        assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    }
}
