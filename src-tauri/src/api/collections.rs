//! `/collections` (server capability `collections`): the player's favourites
//! and named collections. The rules for offline changes are in
//! `crate::collections`.

use serde::{Deserialize, Serialize};

use super::ApiClient;
use crate::error::Result;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct Collection {
    pub id: String,
    pub name: String,
    // May list games the library doesn't have right now; they are kept.
    #[serde(default)]
    pub game_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export)]
pub struct CollectionLimits {
    pub max_collections: u32,
    pub max_games_per_collection: u32,
    pub max_name_length: u32,
}

impl Default for CollectionLimits {
    fn default() -> Self {
        Self {
            max_collections: 100,
            max_games_per_collection: 1000,
            max_name_length: 64,
        }
    }
}

/// `GET /collections`.
#[derive(Debug, Deserialize)]
pub struct CollectionList {
    pub collections: Vec<Collection>,
    #[serde(default)]
    pub limits: CollectionLimits,
}

impl ApiClient {
    pub async fn collections(&self) -> Result<CollectionList> {
        Self::json(self.authed(self.http.get(self.endpoint(&["collections"])))?).await
    }

    /// Creates the collection, or renames it. The id is chosen here.
    pub async fn put_collection(&self, id: &str, name: &str) -> Result<()> {
        let rb = self.authed(self.http.put(self.endpoint(&["collections", id])))?;
        // `.json` sets the `Content-Type` the server insists on.
        Self::no_content(rb.json(&serde_json::json!({ "name": name }))).await
    }

    pub async fn delete_collection(&self, id: &str) -> Result<()> {
        let url = self.endpoint(&["collections", id]);
        Self::no_content(self.authed(self.http.delete(url))?).await
    }

    pub async fn add_to_collection(&self, id: &str, game_id: &str) -> Result<()> {
        let url = self.endpoint(&["collections", id, "games", game_id]);
        Self::no_content(self.authed(self.http.put(url))?).await
    }

    pub async fn remove_from_collection(&self, id: &str, game_id: &str) -> Result<()> {
        let url = self.endpoint(&["collections", id, "games", game_id]);
        Self::no_content(self.authed(self.http.delete(url))?).await
    }
}
