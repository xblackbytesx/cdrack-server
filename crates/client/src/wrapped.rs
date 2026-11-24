//! Wrapped on the phone (phase 5 step 4, decisions 74 to 80): passed
//! through from the server, never stored (it is computed there on
//! request; offline it says so). A year too thin or not open yet is a
//! note, not an error: the server's sentence for the person.

use std::path::Path;

use cdrack_core::api;

use crate::{Client, ClientError, Result, check, json};

/// A year's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrappedAnswer {
    Ready(Box<api::Wrapped>),
    /// `not_enough` or `not_yet`, and what to tell the person.
    Note {
        kind: String,
        message: String,
    },
}

impl Client {
    /// The years with a Wrapped open, and the one home announces now.
    pub async fn wrapped_years(&self) -> Result<api::WrappedYears> {
        json(self.get("/wrapped").send().await?).await
    }

    pub async fn wrapped(&self, year: i32) -> Result<WrappedAnswer> {
        match json::<api::Wrapped>(self.get(&format!("/wrapped/{year}")).send().await?).await {
            Ok(w) => Ok(WrappedAnswer::Ready(Box::new(w))),
            Err(ClientError::Server { status: 404, error, message }) if error == "not_enough" || error == "not_yet" => {
                Ok(WrappedAnswer::Note { kind: error, message })
            }
            Err(e) => Err(e),
        }
    }

    /// The summary image (decision 79) written to `to` (the app's cache,
    /// for the share sheet).
    pub async fn wrapped_image(&self, year: i32, to: &Path) -> Result<()> {
        let r = check(self.get(&format!("/wrapped/{year}/summary.png")).send().await?).await?;
        let bytes = r.bytes().await?;
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(to, &bytes)?;
        Ok(())
    }

    /// "Save as playlist" (decision 80): the playlist's id; the store
    /// follows with a sync, as after any playlist change.
    pub async fn save_wrapped_playlist(&self, year: i32) -> Result<i64> {
        let s: api::WrappedSaved = json(self.post(&format!("/wrapped/{year}/playlist")).send().await?).await?;
        self.follow().await;
        Ok(s.playlist)
    }
}
