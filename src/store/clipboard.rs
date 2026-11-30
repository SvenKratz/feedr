use super::Store;
use crate::model::*;
use anyhow::{Context as _, Result};

const KEY: &str = "feed.clipboard_sync";

impl Store {
    pub(crate) fn clipboard_sync(&self) -> Result<ClipboardSync> {
        self.setting(KEY)
    }

    pub(crate) fn set_clipboard_sync(&mut self, setting: ClipboardSync) -> Result<()> {
        self.set_setting(KEY, &setting)
    }

    pub(crate) fn ingest_clipboard(&mut self, copy: HerdrCopy) -> Result<bool> {
        // Recheck under the broker lock after refreshing Herdr, in case the
        // user switched this off while the refresh was in progress.
        if !self.clipboard_sync()?.0 {
            return Ok(false);
        }
        let socket = copy.socket.to_str().context("Invalid Herdr socket path")?;
        let session = self
            .sessions()?
            .into_iter()
            .find(|session| {
                session.online
                    && session.context.is_local()
                    && session.context.herdr_socket.as_deref() == Some(socket)
                    && session.context.pane_id.as_deref() == Some(&copy.pane_id)
                    && copy
                        .terminal_id
                        .as_ref()
                        .is_none_or(|terminal| &session.terminal_id == terminal)
            })
            .context("The source Herdr pane is no longer available")?;
        let timestamp = now();
        let post = Post {
            discovery: None,
            clipboard: Some(copy.text),
            id: new_id(),
            session_id: session.id,
            title: CLIPBOARD_TYPE.into(),
            body: String::new(),
            resources: Vec::new(),
            context: session.context,
            readiness: "ready".into(),
            revision: 1,
            created_at: timestamp,
            updated_at: timestamp,
            pinned: false,
            archived: false,
            read: false,
        };
        let tx = self.db.transaction()?;
        Self::write_post(&tx, &post, None)?;
        Self::write_activity(&tx, &post.session_id, timestamp)?;
        Self::bump(&tx)?;
        tx.commit()?;
        Ok(true)
    }
}
