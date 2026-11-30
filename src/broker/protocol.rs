//! Typed v1 calls inside Feedr, with the original JSON request and reply envelope.
use crate::{discovery, model::*, store::desktop::BatchQuery};
use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize)]
pub(super) struct Request {
    pub version: u32,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Reply<T> {
    pub version: u32,
    pub ok: bool,
    pub result: Option<T>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Scoped<T> {
    #[serde(flatten)]
    pub input: T,
    #[serde(default)]
    pub include_clipboard: bool,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Get {
    pub id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Mention {
    pub id: String,
    pub expected_revision: i64,
}

pub(crate) struct Wait {
    pub after: i64,
    pub generation: Option<u64>,
    pub timeout_ms: u64,
}

#[derive(Serialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub(crate) enum Call {
    Ping,
    Shutdown,
    Doctor,
    Post(Box<PostInput>),
    Update(Scoped<UpdateInput>),
    Snapshot(Scoped<FeedQuery>),
    Get(Scoped<Get>),
    Sessions,
    #[serde(rename = "post.shared")]
    Shared(Box<SharedResourceQuery>),
    #[serde(rename = "desktop.snapshot")]
    DesktopSnapshot(BatchQuery),
    #[serde(rename = "desktop.subscribe")]
    Subscribe,
    #[serde(skip)]
    Wait(Wait),
    #[serde(rename = "retention.set")]
    Retention(Retention),
    #[serde(rename = "clipboard.configure")]
    ClipboardConfigure(ClipboardSync),
    #[serde(rename = "clipboard.ingest")]
    ClipboardIngest(HerdrCopy),
    #[serde(rename = "discovery.config")]
    DiscoveryConfig,
    #[serde(rename = "discovery.configure")]
    DiscoveryConfigure(discovery::Config),
    #[serde(rename = "discovery.ingest")]
    DiscoveryIngest(discovery::Input),
    #[serde(rename = "discovery.keep")]
    DiscoveryKeep(Mention),
}

impl Call {
    pub(super) fn decode(request: Request) -> Result<Self> {
        let Request { method, params, .. } = request;
        Ok(match method.as_str() {
            "ping" => Self::Ping,
            "shutdown" => Self::Shutdown,
            "doctor" => Self::Doctor,
            "post" => Self::Post(serde_json::from_value(params)?),
            "update" => Self::Update(serde_json::from_value(params)?),
            "snapshot" => Self::Snapshot(serde_json::from_value(params)?),
            "get" => Self::Get(serde_json::from_value(params).context("Missing post id")?),
            "sessions" => Self::Sessions,
            "post.shared" => Self::Shared(serde_json::from_value(params)?),
            "desktop.snapshot" => Self::DesktopSnapshot(serde_json::from_value(params)?),
            "desktop.subscribe" => Self::Subscribe,
            "wait" => Self::Wait(Wait {
                after: params["after"].as_i64().unwrap_or(-1),
                generation: params["desktop_after"].as_u64(),
                timeout_ms: params["timeout_ms"].as_u64().unwrap_or(1000).min(4000),
            }),
            "retention.set" => Self::Retention(serde_json::from_value(params)?),
            "clipboard.configure" => Self::ClipboardConfigure(serde_json::from_value(params)?),
            "clipboard.ingest" => Self::ClipboardIngest(serde_json::from_value(params)?),
            "discovery.config" => Self::DiscoveryConfig,
            "discovery.configure" => Self::DiscoveryConfigure(serde_json::from_value(params)?),
            "discovery.ingest" => Self::DiscoveryIngest(serde_json::from_value(params)?),
            "discovery.keep" => Self::DiscoveryKeep(serde_json::from_value(params)?),
            _ => bail!("Unknown method {method}"),
        })
    }

    pub(super) fn encode(self) -> Result<Request> {
        let mut wire = serde_json::to_value(self)?;
        let method = wire["method"]
            .as_str()
            .context("Missing method")?
            .to_owned();
        let params = wire["params"].take();
        Ok(Request {
            version: 1,
            method,
            params,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scoped_snapshot_preserves_the_v1_flat_params_shape() {
        let call = Call::Snapshot(Scoped {
            input: FeedQuery {
                kinds: vec!["Image".into()],
                ..Default::default()
            },
            include_clipboard: true,
        });
        let wire = serde_json::to_value(call.encode().unwrap()).unwrap();
        assert_eq!(wire["version"], 1);
        assert_eq!(wire["method"], "snapshot");
        assert_eq!(wire["params"]["include_clipboard"], true);
        assert_eq!(wire["params"]["kinds"], json!(["Image"]));
        assert!(wire["params"].get("input").is_none());
        assert!(matches!(
            Call::decode(
                serde_json::from_value(json!({"version":1, "method":"snapshot", "params":{}}))
                    .unwrap()
            )
            .unwrap(),
            Call::Snapshot(Scoped {
                include_clipboard: false,
                ..
            })
        ));
    }
}
