use anyhow::{Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

pub use unix_millis as now;

pub fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) enum AgeFormat {
    Compact,
    Sidebar,
}

pub(crate) fn relative_age(timestamp: i64, current: i64, format: AgeFormat) -> String {
    let minutes = current.saturating_sub(timestamp).max(0) / 60_000;
    match (minutes, format) {
        (0, AgeFormat::Compact) => "Just now".into(),
        (0, AgeFormat::Sidebar) => "now".into(),
        (1..60, AgeFormat::Compact) => format!("{minutes}m ago"),
        (1..60, AgeFormat::Sidebar) => format!("{minutes} min ago"),
        (60..1440, _) => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

pub fn local_host() -> String {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(|| {
        hostname::get()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    })
    .clone()
}
pub(crate) fn agent_key(agent: &str) -> String {
    match agent.trim().to_ascii_lowercase().as_str() {
        "claude code" | "claude-code" => "claude".into(),
        "open code" | "open-code" => "opencode".into(),
        name => name.into(),
    }
}

pub(crate) fn agent_display(agent: &str, compact: bool) -> &str {
    match agent_key(agent).as_str() {
        "claude" if compact => "Claude",
        "claude" => "Claude Code",
        "codex" => "Codex",
        "opencode" => "OpenCode",
        "shell" => "Shell",
        _ => agent,
    }
}

pub(crate) fn canonical_socket(path: &Path) -> PathBuf {
    if !path.is_absolute() {
        return path.into();
    }
    path.canonicalize().unwrap_or_else(|_| {
        path.parent()
            .zip(path.file_name())
            .and_then(|(parent, name)| parent.canonicalize().ok().map(|parent| parent.join(name)))
            .unwrap_or_else(|| path.components().collect())
    })
}
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(default)]
pub struct Context {
    pub host: String,
    pub herdr_socket: Option<String>,
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
    pub pane_id: Option<String>,
    pub native_session_id: Option<String>,
    pub agent: String,
    pub label: String,
    pub cwd: String,
}
impl Default for Context {
    fn default() -> Self {
        Self {
            host: local_host(),
            herdr_socket: None,
            workspace_id: None,
            tab_id: None,
            pane_id: None,
            native_session_id: None,
            agent: "Agent".into(),
            label: "Unassigned".into(),
            cwd: String::new(),
        }
    }
}
impl Context {
    pub fn from_env() -> Self {
        let env = |k| std::env::var(k).ok().filter(|s| !s.is_empty());
        let mut context = Self {
            herdr_socket: env("HERDR_SOCKET_PATH"),
            workspace_id: env("HERDR_WORKSPACE_ID"),
            tab_id: env("HERDR_TAB_ID"),
            pane_id: env("HERDR_PANE_ID"),
            cwd: std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            ..Self::default()
        };
        if let Some(agent) = env("FEEDR_AGENT") {
            context.agent = agent;
            if context.herdr_socket.is_none() || context.pane_id.is_none() {
                context.label = Path::new(&context.cwd)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
            }
            context.native_session_id = (agent_key(&context.agent) == "codex")
                .then(|| env("CODEX_THREAD_ID"))
                .flatten();
        }
        context
    }
    pub fn is_local(&self) -> bool {
        self.host == local_host()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    File,
    Folder,
    Url,
    App,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ResourceInput {
    /// Absolute path, path relative to context.cwd, file URI, or HTTP(S) URL.
    pub uri: String,
    #[serde(default)]
    pub kind: Option<ResourceKind>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Resource {
    pub original: String,
    pub target: String,
    pub kind: ResourceKind,
    pub name: String,
}
impl Resource {
    pub fn resolve(input: ResourceInput, context: &Context) -> Result<Self> {
        ensure!(
            !input.uri.trim().is_empty() && input.uri.len() <= 16_384,
            "Resource URI is empty or too long"
        );
        ensure!(
            !input.uri.contains('\0'),
            "Resource URI contains a NUL byte"
        );
        if input.uri.starts_with("https://") || input.uri.starts_with("http://") {
            let u = url::Url::parse(&input.uri)?;
            ensure!(u.host_str().is_some(), "URL must have a host");
            ensure!(
                input.kind.is_none() || input.kind == Some(ResourceKind::Url),
                "HTTP resources must have kind url"
            );
            return Ok(Self {
                name: u.host_str().unwrap_or("Web page").into(),
                original: input.uri,
                target: u.to_string(),
                kind: ResourceKind::Url,
            });
        }
        ensure!(
            input.kind != Some(ResourceKind::Url),
            "Only HTTP(S) URLs are supported"
        );
        let raw = if input.uri.starts_with("file:") {
            url::Url::parse(&input.uri)?
                .to_file_path()
                .map_err(|_| anyhow::anyhow!("Invalid or remote file URI"))?
        } else {
            if input.uri.contains("://") {
                bail!("Unsupported URI scheme");
            }
            if input.uri == "~" || input.uri.starts_with("~/") {
                ensure!(
                    context.is_local(),
                    "Use absolute paths for remote resources"
                );
                dirs::home_dir()
                    .ok_or_else(|| anyhow::anyhow!("Home directory unavailable"))?
                    .join(input.uri.strip_prefix("~/").unwrap_or(""))
            } else {
                PathBuf::from(&input.uri)
            }
        };
        let path = if raw.is_absolute() {
            raw
        } else {
            ensure!(
                Path::new(&context.cwd).is_absolute(),
                "Relative paths require an absolute context.cwd"
            );
            Path::new(&context.cwd).join(raw)
        };
        // Canonicalize existing local paths using filesystem semantics. Lexical
        // removal of '..' would select the wrong file below a symlink.
        let clean = if context.is_local() {
            // Canonicalize the existing prefix even when the output file is
            // still being created. Components removes harmless './' segments
            // while preserving '..' below missing directories or symlinks.
            let path: PathBuf = path.components().collect();
            path.ancestors()
                .find_map(|parent| {
                    parent.canonicalize().ok().map(|resolved| {
                        let suffix = path.strip_prefix(parent).unwrap();
                        if suffix.as_os_str().is_empty() {
                            resolved
                        } else {
                            resolved.join(suffix)
                        }
                    })
                })
                .unwrap_or(path)
        } else {
            path.components().collect()
        };
        let kind = input.kind.unwrap_or_else(|| {
            if clean.extension().is_some_and(|e| e == "app") {
                ResourceKind::App
            } else if context.is_local() && clean.is_dir() {
                ResourceKind::Folder
            } else {
                ResourceKind::File
            }
        });
        Ok(Self {
            name: clean
                .file_name()
                .unwrap_or(clean.as_os_str())
                .to_string_lossy()
                .into_owned(),
            original: input.uri,
            target: clean.to_string_lossy().into_owned(),
            kind,
        })
    }
    pub fn file_type(&self) -> &'static str {
        if self.kind == ResourceKind::Url {
            return "Web";
        }
        if self.kind == ResourceKind::App {
            return "App";
        }
        if self.kind == ResourceKind::Folder {
            return "Folder";
        }
        match Path::new(&self.target)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_lowercase()
            .as_str()
        {
            "md" | "markdown" => "Markdown",
            "png" | "jpg" | "jpeg" | "gif" | "webp" => "Image",
            "pdf" => "PDF",
            "html" | "htm" => "Web",
            "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" | "mpg" | "mpeg" | "ogv" => "Video",
            "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "aif" | "aiff"
            | "alac" | "wma" => "Audio",
            _ => "File",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct PostInput<C = Context> {
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub resources: Vec<ResourceInput>,
    #[serde(default)]
    pub context: Option<C>,
    /// Use an ID from feedr.sessions to bind a global MCP client to a session.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default = "ready")]
    pub readiness: String,
}
fn ready() -> String {
    "ready".into()
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SharedResourceQuery {
    pub context: Context,
    pub target: String,
    pub modified_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct UpdateInput {
    pub id: String,
    pub expected_revision: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub resources: Option<Vec<ResourceInput>>,
    #[serde(default)]
    pub readiness: Option<String>,
    #[serde(default)]
    pub pinned: Option<bool>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub read: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Post {
    #[serde(default)]
    pub discovery: Option<crate::discovery::Origin>,
    // Keep clipboard contents separate from the agent-authored body. Older
    // versions ignore this field when reading the database after rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clipboard: Option<String>,
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub body: String,
    pub resources: Vec<Resource>,
    pub context: Context,
    pub readiness: String,
    pub revision: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub pinned: bool,
    pub archived: bool,
    pub read: bool,
}
pub const CLIPBOARD_TYPE: &str = "Clipboard";
pub(crate) const CLIPBOARD_LIMIT: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct HerdrCopy {
    pub socket: PathBuf,
    pub pane_id: String,
    pub terminal_id: Option<String>,
    pub text: String,
}

impl Post {
    pub(crate) fn item_targets(&self) -> impl Iterator<Item = &str> {
        self.clipboard.iter().map(|_| CLIPBOARD_TYPE).chain(
            self.resources
                .iter()
                .map(|resource| resource.target.as_str()),
        )
    }

    pub(crate) fn matching_items<'a>(
        &'a self,
        query: &'a FeedQuery,
    ) -> impl Iterator<Item = (usize, Option<&'a Resource>)> + 'a {
        self.items().filter(|(_, resource)| {
            query.matches_type(resource.map_or(CLIPBOARD_TYPE, Resource::file_type))
        })
    }

    pub(crate) fn items(&self) -> impl Iterator<Item = (usize, Option<&Resource>)> {
        self.clipboard
            .is_some()
            .then_some((0, None))
            .into_iter()
            .chain(self.resources.iter().map(Some).enumerate())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub context: Context,
    pub status: String,
    pub online: bool,
    pub terminal_id: String,
    #[serde(default)]
    pub workspace_label: Option<String>,
    #[serde(default)]
    pub workspace_order: usize,
    #[serde(default)]
    pub pane_order: usize,
    #[serde(default)]
    pub state_change_seq: u64,
    /// Herdr's workspace/tab presentation, separate from the detailed pane title.
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub display_agent: Option<String>,
    /// Latest observed agent state change or publication, never a poll/last-seen time.
    #[serde(default)]
    pub last_activity_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_posts: bool,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(default)]
pub struct FeedQuery {
    pub search: String,
    pub session_id: Option<String>,
    /// Legacy single-type filter. Combined with kinds when both are supplied.
    pub kind: Option<String>,
    /// Include any of these resource types, e.g. ["Image", "PDF", "HTML"].
    /// An empty list and no kind include every type.
    pub kinds: Vec<String>,
    pub pinned_only: bool,
    pub archived: bool,
    pub limit: usize,
    /// Hide unavailable attachments and posts with no available resources.
    /// HTTP(S) links remain visible; remote file paths cannot be verified locally.
    pub available_only: bool,
}
impl FeedQuery {
    pub fn selected_types(&self) -> impl Iterator<Item = &str> {
        self.kind
            .as_deref()
            .into_iter()
            .chain(self.kinds.iter().map(String::as_str))
            // Keep Web as the stored filter key for older clients and settings.
            .map(|kind| if kind == "HTML" { "Web" } else { kind })
    }

    pub fn matches_type(&self, kind: &str) -> bool {
        let mut types = self.selected_types().peekable();
        types.peek().is_none() || types.any(|selected| selected == kind)
    }

    pub(crate) fn page_limit(&self) -> usize {
        if self.limit == 0 {
            200
        } else {
            self.limit.clamp(1, 2000)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    #[default]
    Forever,
    Year,
    SixMonths,
    Days90,
    Days30,
    Days14,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClipboardSync(pub bool);
impl Default for ClipboardSync {
    fn default() -> Self {
        Self(true)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub discovery: crate::discovery::Config,
    #[serde(default)]
    pub discovery_error: Option<String>,
    #[serde(default)]
    pub herdr_focused_session: Option<String>,
    #[serde(default)]
    pub retention: Retention,
    #[serde(default)]
    pub clipboard_sync: ClipboardSync,
    pub sequence: i64,
    pub posts: Vec<Post>,
    pub sessions: Vec<Session>,
    pub total: usize,
    pub unread: usize,
    pub connections: Vec<ConnectionStatus>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub socket: String,
    pub connected: bool,
    pub message: String,
    #[serde(default)]
    pub last_sync_at: Option<i64>,
    #[serde(default)]
    pub last_event_at: Option<i64>,
    #[serde(default)]
    pub reconnect_count: u64,
    #[serde(default)]
    pub subscription_active: bool,
}

pub fn validate_post(title: &str, body: &str, resources: usize, readiness: &str) -> Result<()> {
    ensure!(
        !title.trim().is_empty() && title.chars().count() <= 240,
        "Title must contain 1–240 characters"
    );
    ensure!(body.len() <= 65_536, "Body exceeds 64 KiB");
    ensure!((1..=32).contains(&resources), "A post needs 1–32 resources");
    ensure!(
        ["creating", "ready", "failed", "unresolved"].contains(&readiness),
        "Readiness must be creating, ready, failed or unresolved"
    );
    Ok(())
}
