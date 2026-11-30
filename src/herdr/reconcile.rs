use crate::model::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

#[derive(PartialEq, Eq)]
pub(crate) struct Focus {
    pub(super) socket: String,
    pub(super) pane_id: String,
}

impl Focus {
    pub(super) fn new(socket: &str, pane_id: &str) -> Self {
        Self {
            socket: socket.into(),
            pane_id: pane_id.into(),
        }
    }

    pub(crate) fn session_id<'a>(&self, sessions: &'a [Session]) -> Option<&'a str> {
        sessions
            .iter()
            .find(|s| {
                s.online
                    && s.context.herdr_socket.as_deref() == Some(self.socket.as_str())
                    && s.context.pane_id.as_deref() == Some(self.pane_id.as_str())
            })
            .map(|s| s.id.as_str())
    }
}

pub(super) struct FocusWatch {
    pub(super) live_events: bool,
    snapshot_pane: Option<String>,
}

impl FocusWatch {
    pub(super) fn observe(
        watch: &mut Option<Self>,
        socket: &str,
        snapshot: &Value,
        sessions: &[Session],
        events_ready: bool,
        focus: Option<&Focus>,
    ) -> Option<Option<Focus>> {
        let snapshot_pane = snapshot["focused_pane_id"].as_str().filter(|pane| {
            sessions
                .iter()
                .any(|s| s.context.pane_id.as_deref() == Some(*pane))
        });
        let watch = watch.get_or_insert_with(|| Self {
            // Older Herdr replays retained focus events. 0.9.1 restored
            // notifications from independent client views.
            live_events: snapshot["version"]
                .as_str()
                .and_then(|version| semver::Version::parse(version).ok())
                .is_some_and(|version| version >= semver::Version::new(0, 9, 1)),
            snapshot_pane: snapshot_pane.map(str::to_owned),
        });
        let own_focus = focus.filter(|focus| focus.socket == socket);
        let default_changed = (!watch.live_events || !events_ready)
            && watch.snapshot_pane.as_deref() != snapshot_pane;
        watch.snapshot_pane = snapshot_pane.map(str::to_owned);
        (focus.is_none()
            || own_focus.is_some_and(|focus| focus.session_id(sessions).is_none())
            || (default_changed && (snapshot_pane.is_some() || own_focus.is_some())))
        .then(|| snapshot_pane.map(|pane| Focus::new(socket, pane)))
    }
}

fn fingerprint(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))[..24].into()
}

pub(crate) fn provisional_id(context: &Context) -> String {
    let identity = json!([
        context.host,
        context.herdr_socket,
        context.pane_id,
        agent_key(&context.agent),
        context.native_session_id
    ]);
    format!("herdr-pending-{}", fingerprint(&identity.to_string()))
}
pub fn sessions_from_snapshot(socket: &str, snapshot: &Value, old: &[Session]) -> Vec<Session> {
    let socket = canonical_socket(Path::new(socket));
    let socket = socket.to_string_lossy();
    let old: Vec<_> = old
        .iter()
        .filter(|s| {
            s.context.is_local()
                && s.context.herdr_socket.as_ref().is_some_and(|old_socket| {
                    old_socket == socket.as_ref()
                        || canonical_socket(Path::new(old_socket)) == Path::new(socket.as_ref())
                })
        })
        .collect();
    reconcile_snapshot(&socket, snapshot, &old, unix_millis())
}

fn reconcile_snapshot(
    socket: &str,
    snapshot: &Value,
    old: &[&Session],
    timestamp: i64,
) -> Vec<Session> {
    let panes: Vec<_> = snapshot["panes"].as_array().into_iter().flatten().collect();
    let terminals: HashSet<_> = panes
        .iter()
        .filter_map(|pane| {
            pane["terminal_id"]
                .as_str()
                .or_else(|| pane["pane_id"].as_str())
        })
        .collect();
    let mut used = HashSet::new();
    let mut workspaces = HashMap::new();
    if let Some(ws) = snapshot["workspaces"].as_array() {
        for (index, w) in ws.iter().enumerate() {
            workspaces.insert(
                w["workspace_id"].as_str().unwrap_or(""),
                (w["label"].as_str().unwrap_or("Workspace"), index),
            );
        }
    }
    let text = |v: &Value, k: &str| v[k].as_str().map(str::to_owned);
    let agents: HashMap<_, _> = snapshot["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|agent| Some((agent["pane_id"].as_str()?, agent)))
        .collect();
    let tabs: Vec<_> = snapshot["tabs"].as_array().into_iter().flatten().collect();
    panes
        .into_iter()
        .enumerate()
        .filter_map(|(pane_order, p)| {
            let agent = text(p, "agent").unwrap_or_else(|| "Shell".into());
            let agent_identity = agent_key(&agent);
            let pane = text(p, "pane_id")?;
            let terminal = text(p, "terminal_id").unwrap_or_else(|| pane.clone());
            let native = text(&p["agent_session"], "value");
            let previous = old
                .iter()
                .copied()
                .filter(|s| {
                    !used.contains(&s.id)
                        && native.as_ref().is_none_or(|n| {
                            s.context.native_session_id.as_ref().is_none_or(|o| o == n)
                        })
                })
                .filter_map(|s| {
                    let same_agent = agent_key(&s.context.agent) == agent_identity;
                    let exact_native = native.is_some() && s.context.native_session_id == native;
                    let provisional = s.terminal_id.starts_with("provisional:")
                        && s.context.pane_id.as_deref() == Some(&pane)
                        && (same_agent || s.context.agent == "Agent" || exact_native);
                    let rank = if s.terminal_id == terminal && (same_agent || exact_native) {
                        3
                    } else if provisional {
                        2
                    } else if same_agent
                        && exact_native
                        && !terminals.contains(s.terminal_id.as_str())
                    {
                        1
                    } else {
                        return None;
                    };
                    Some(((rank, exact_native, s.online, s.last_activity_at), s))
                })
                .max_by_key(|(rank, _)| *rank)
                .map(|(_, session)| session);
            let native =
                native.or_else(|| previous.and_then(|s| s.context.native_session_id.clone()));
            let identity = native.clone().unwrap_or_else(|| terminal.clone());
            let id = previous.map(|s| s.id.clone()).unwrap_or_else(|| {
                let base = format!(
                    "herdr-{}",
                    fingerprint(&format!("{socket}:{agent_identity}:{identity}"))
                );
                if used.contains(&base) || old.iter().any(|s| s.id == base) {
                    format!(
                        "{base}-{}",
                        fingerprint(&json!([terminal, pane, pane_order]).to_string())
                    )
                } else {
                    base
                }
            });
            used.insert(id.clone());
            let workspace = text(p, "workspace_id");
            let workspace_info = workspace.as_deref().and_then(|w| workspaces.get(w));
            let label = workspace_info
                .map_or("Workspace", |(label, _)| label)
                .to_string();
            let label = text(p, "title")
                .or_else(|| text(p, "terminal_title_stripped"))
                .filter(|s| !s.is_empty())
                .unwrap_or(label);
            let agent_info = agents.get(pane.as_str());
            let state_change_seq = agent_info
                .and_then(|agent| agent["state_change_seq"].as_u64())
                .unwrap_or_default();
            let status = agent_info
                .and_then(|agent| text(agent, "agent_status"))
                .or_else(|| text(p, "agent_status"))
                .unwrap_or_else(|| "unknown".into());
            let tab = tabs.iter().find(|t| t["tab_id"] == p["tab_id"]);
            let display_name = workspace_info.map(|(name, _)| {
                let tab = tab.filter(|t| {
                    t["custom_label"].as_bool().unwrap_or_else(|| {
                        t["number"].as_u64().is_some_and(|number| {
                            t["label"]
                                .as_str()
                                .is_some_and(|label| label != number.to_string())
                        })
                    }) || tabs
                        .iter()
                        .filter(|other| other["workspace_id"] == p["workspace_id"])
                        .count()
                        > 1
                });
                match tab
                    .and_then(|t| t["label"].as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(tab) => format!("{name} · {tab}"),
                    None => (*name).to_string(),
                }
            });
            let display_agent = agent_info.and_then(|info| {
                ["display_agent", "name", "agent"]
                    .into_iter()
                    .find_map(|field| text(info, field).filter(|s| !s.trim().is_empty()))
            });
            // Terminal-only identities are deterministic too. On broker restart
            // they are initially offline, so identity matching above may not
            // select a predecessor even though the same durable ID exists.
            let activity_previous = previous.or_else(|| old.iter().copied().find(|s| s.id == id));
            let last_activity_at = activity_previous.and_then(|old| {
                let changed = (old.status != "offline" && old.status != status)
                    || (old.state_change_seq > 0 && state_change_seq > old.state_change_seq);
                if changed {
                    old.last_activity_at.max(Some(timestamp))
                } else {
                    old.last_activity_at
                }
            });
            Some(Session {
                id,
                workspace_label: workspace_info.map(|(label, _)| (*label).to_string()),
                workspace_order: workspace_info.map_or(0, |(_, order)| *order),
                pane_order,
                state_change_seq,
                display_name,
                display_agent,
                last_activity_at,
                has_posts: activity_previous.is_some_and(|s| s.has_posts),
                context: Context {
                    host: local_host(),
                    herdr_socket: Some(socket.to_string()),
                    workspace_id: workspace,
                    tab_id: text(p, "tab_id"),
                    pane_id: Some(pane),
                    native_session_id: native,
                    agent,
                    label,
                    cwd: text(p, "foreground_cwd")
                        .or_else(|| text(p, "cwd"))
                        .unwrap_or_default(),
                },
                status,
                online: true,
                terminal_id: terminal,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_to_the_same_socket_keep_existing_session_ids() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("herdr.sock");
        let alias = directory.path().join("alias.sock");
        std::fs::File::create(&socket).unwrap();
        std::os::unix::fs::symlink(&socket, &alias).unwrap();
        let snapshot = json!({"panes":[{"pane_id":"left","agent":"codex"}]});
        let mut existing = sessions_from_snapshot(socket.to_str().unwrap(), &snapshot, &[]);
        existing[0].context.herdr_socket = Some(alias.display().to_string());
        let observed = sessions_from_snapshot(alias.to_str().unwrap(), &snapshot, &existing);
        assert_eq!(existing[0].id, observed[0].id);
        assert_eq!(
            observed[0].context.herdr_socket.as_deref(),
            socket.canonicalize().unwrap().to_str()
        );
    }

    #[test]
    fn duplicate_native_ids_survive_reorder_and_agent_detection_flicker() {
        let socket = "/synthetic/herdr.sock";
        let mut snapshot = json!({"panes":[
            {"pane_id":"left", "terminal_id":"a", "agent":"Claude", "agent_session":{"value":"dup"}},
            {"pane_id":"right", "terminal_id":"b", "agent":"CLAUDE CODE", "agent_session":{"value":"dup"}}
        ]});
        let mut old = sessions_from_snapshot(socket, &snapshot, &[]);
        assert_ne!(old[0].id, old[1].id);
        old.iter_mut().for_each(|session| session.online = false);
        let panes = snapshot["panes"].as_array_mut().unwrap();
        panes.swap(0, 1);
        panes[0]["agent_session"] = Value::Null;
        panes[1]["agent"] = Value::Null;
        let flicker = sessions_from_snapshot(socket, &snapshot, &old);
        assert_eq!(flicker[0].id, old[1].id);
        assert_eq!(flicker[0].context.native_session_id.as_deref(), Some("dup"));
        snapshot["panes"][1]["agent"] = "claude".into();
        old.extend(flicker);
        let recovered = sessions_from_snapshot(socket, &snapshot, &old);
        assert_eq!(recovered[0].id, old[1].id);
        assert_eq!(recovered[1].id, old[0].id);
    }
}
