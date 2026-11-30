use crate::{
    broker::{Call, Client, Get, Scoped},
    model::*,
};
use anyhow::Result;
use rmcp::{
    ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, Content, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Clone)]
pub struct FeedrMcp {
    client: Client,
    context: Context,
    session_id: Option<String>,
    tool_router: ToolRouter<Self>,
}
#[derive(Deserialize, JsonSchema)]
struct GetInput {
    id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(default)]
struct ContextOverrides {
    host: Option<String>,
    #[serde(deserialize_with = "nullable_override")]
    herdr_socket: Option<Option<String>>,
    #[serde(deserialize_with = "nullable_override")]
    workspace_id: Option<Option<String>>,
    #[serde(deserialize_with = "nullable_override")]
    tab_id: Option<Option<String>>,
    #[serde(deserialize_with = "nullable_override")]
    pane_id: Option<Option<String>>,
    #[serde(deserialize_with = "nullable_override")]
    native_session_id: Option<Option<String>>,
    agent: Option<String>,
    label: Option<String>,
    cwd: Option<String>,
}

fn nullable_override<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

impl ContextOverrides {
    fn apply(self, defaults: Context) -> Context {
        Context {
            host: self.host.unwrap_or(defaults.host),
            herdr_socket: self.herdr_socket.unwrap_or(defaults.herdr_socket),
            workspace_id: self.workspace_id.unwrap_or(defaults.workspace_id),
            tab_id: self.tab_id.unwrap_or(defaults.tab_id),
            pane_id: self.pane_id.unwrap_or(defaults.pane_id),
            native_session_id: self.native_session_id.unwrap_or(defaults.native_session_id),
            agent: self.agent.unwrap_or(defaults.agent),
            label: self.label.unwrap_or(defaults.label),
            cwd: self.cwd.unwrap_or(defaults.cwd),
        }
    }
}

fn prepare_post(
    input: PostInput<ContextOverrides>,
    inherited: &Context,
    bound_session: Option<&str>,
) -> PostInput {
    let session_id = input
        .session_id
        .or_else(|| bound_session.map(str::to_owned));
    let defaults = if session_id.is_some() {
        Context {
            cwd: inherited.cwd.clone(),
            ..Context::default()
        }
    } else {
        inherited.clone()
    };
    let mut context = input.context.unwrap_or_default().apply(defaults);
    if context.label == "Unassigned"
        && context.agent != "Agent"
        && context.pane_id.is_none()
        && let Some(name) = std::path::Path::new(&context.cwd).file_name()
    {
        context.label = name.to_string_lossy().into_owned();
    }
    PostInput {
        title: input.title,
        body: input.body,
        resources: input.resources,
        context: Some(context),
        session_id,
        idempotency_key: input.idempotency_key.or_else(|| Some(new_id())),
        readiness: input.readiness,
    }
}

#[tool_router]
impl FeedrMcp {
    pub fn new(client: Client, context: Context, session_id: Option<String>) -> Self {
        Self {
            client,
            context,
            session_id,
            tool_router: Self::tool_router(),
        }
    }
    async fn invoke(&self, call: Call) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        let client = self.client.clone();
        Ok(
            match tokio::task::spawn_blocking(move || client.retry_rpc(call)).await {
                Ok(Ok(v)) => CallToolResult::success(vec![Content::text(v.to_string())]),
                Ok(Err(e)) => CallToolResult::error(vec![Content::text(format!("{e:#}"))]),
                Err(e) => CallToolResult::error(vec![Content::text(e.to_string())]),
            },
        )
    }
    #[tool(
        name = "feedr_post",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "Share an important deliverable with the user. Call this BEFORE saying a report, document, image, video, audio, runnable build, output folder or preview/download URL is ready. Group related outputs; skip routine source edits and logs. Verify files exist, use absolute paths and an idempotency_key. Works WITHOUT herdr or discovery: session_id is optional; supply context.cwd and context.agent when known. Never guess another session. A successful result returns the durable post ID and revision."
    )]
    async fn post(
        &self,
        Parameters(input): Parameters<PostInput<ContextOverrides>>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        let input = prepare_post(input, &self.context, self.session_id.as_deref());
        self.invoke(Call::Post(Box::new(input))).await
    }
    #[tool(
        name = "feedr_update",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "Update an existing artifact card. Supply the revision returned by feedr_get as expected_revision; a conflict requires rereading. Use this for deliverable revisions rather than posting duplicate cards."
    )]
    async fn update(
        &self,
        Parameters(input): Parameters<UpdateInput>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.invoke(Call::Update(Scoped {
            input,
            include_clipboard: false,
        }))
        .await
    }
    #[tool(
        name = "feedr_list",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "Read the newest Feedr cards. Filter by session_id, search, type, pinned or archived. Defaults to at most 200 cards."
    )]
    async fn list(
        &self,
        Parameters(input): Parameters<FeedQuery>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.invoke(Call::Snapshot(Scoped {
            input,
            include_clipboard: false,
        }))
        .await
    }
    #[tool(
        name = "feedr_get",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "Read a Feedr card and its current revision by ID."
    )]
    async fn get(
        &self,
        Parameters(input): Parameters<GetInput>,
    ) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.invoke(Call::Get(Scoped {
            input: Get { id: input.id },
            include_clipboard: false,
        }))
        .await
    }
    #[tool(
        name = "feedr_sessions",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        ),
        description = "List Feedr producer sessions, including standalone agents and optional herdr sessions. Explicit session_id is optional when posting; do not look up or guess a herdr session for standalone work."
    )]
    async fn sessions(&self) -> std::result::Result<CallToolResult, rmcp::ErrorData> {
        self.invoke(Call::Sessions).await
    }
}
#[tool_handler]
impl rmcp::ServerHandler for FeedrMcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo {
            server_info: rmcp::model::Implementation {
                name: "feedr".into(),
                title: Some("Feedr artifact feed".into()),
                version: env!("CARGO_PKG_VERSION").into(),
                ..Default::default()
            },
            instructions: Some(crate::agent_setup::POLICY.into()),
            capabilities: ServerCapabilities::builder().enable_tools().build(),
            ..Default::default()
        }
    }
}
pub async fn run(client: Client, context: Context, session_id: Option<String>) -> Result<()> {
    let service = FeedrMcp::new(client, context, session_id)
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Paths, bounded_line},
        store::Store,
    };
    use serde_json::{Value, json};
    use std::{io::Write, os::unix::net::UnixListener};

    fn inherited() -> Context {
        Context {
            herdr_socket: Some("/tmp/herdr.sock".into()),
            workspace_id: Some("w1".into()),
            tab_id: Some("t1".into()),
            pane_id: Some("p1".into()),
            native_session_id: Some("native".into()),
            agent: "Codex".into(),
            cwd: "/repo".into(),
            ..Context::default()
        }
    }

    fn input(context: Value) -> PostInput<ContextOverrides> {
        serde_json::from_value(json!({
            "title":"Result","resources":[{"uri":"https://example.invalid/report"}],"context":context
        }))
        .unwrap()
    }

    #[test]
    fn partial_context_inherits_pane_identity_and_standalone_defaults() {
        let inherited = inherited();
        let post = prepare_post(
            input(json!({"cwd":"/repo/sub","agent":"OpenCode"})),
            &inherited,
            None,
        );
        assert!(post.idempotency_key.is_some());
        assert_eq!(
            post.context.unwrap(),
            Context {
                cwd: "/repo/sub".into(),
                agent: "OpenCode".into(),
                ..inherited.clone()
            }
        );

        let post = prepare_post(
            input(json!({"cwd":"/repo/sub","agent":"Codex"})),
            &Context::default(),
            None,
        );
        let standalone = post.context.unwrap();
        assert_eq!(standalone.label, "sub");
        assert!(standalone.herdr_socket.is_none());

        let post = prepare_post(input(json!({"native_session_id":null})), &inherited, None);
        assert!(post.context.unwrap().native_session_id.is_none());
        let post = prepare_post(input(json!({})), &inherited, Some("selected"));
        assert_eq!(post.session_id.as_deref(), Some("selected"));
        assert!(post.context.unwrap().pane_id.is_none());
    }

    #[tokio::test]
    async fn lost_reply_retries_one_durable_post_with_the_same_key() {
        let root = tempfile::Builder::new()
            .prefix("fdr-")
            .tempdir_in("/tmp")
            .unwrap();
        let paths = Paths::new(Some(root.path().into())).unwrap();
        let server = UnixListener::bind(&paths.socket).unwrap();
        let worker = std::thread::spawn(move || {
            let mut store = Store::open(std::path::Path::new(":memory:")).unwrap();
            let mut original = None;
            for attempt in 0..2 {
                let (mut stream, _) = server.accept().unwrap();
                let request: Value = serde_json::from_str(&bounded_line(&stream).unwrap()).unwrap();
                assert_eq!(request["method"], "post");
                let post: PostInput = serde_json::from_value(request["params"].clone()).unwrap();
                assert!(post.idempotency_key.is_some());
                let saved = store.post(post).unwrap();
                if attempt == 0 {
                    original = Some(saved.id);
                    // The database commit succeeded but no reply reached MCP.
                    continue;
                }
                assert_eq!(original.as_deref(), Some(saved.id.as_str()));
                assert_eq!(store.snapshot(&FeedQuery::default()).unwrap().total, 1);
                writeln!(stream, "{}", json!({"version":1,"ok":true,"result":saved})).unwrap();
            }
        });
        let service = FeedrMcp::new(Client::new(paths), inherited(), None);
        let reply = service
            .post(Parameters(input(
                json!({"agent":"Codex","cwd":"/repo/sub"}),
            )))
            .await
            .unwrap();
        assert_ne!(reply.is_error, Some(true));
        worker.join().unwrap();
    }
}
