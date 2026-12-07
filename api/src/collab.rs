//! D38: api's copy of `regency_collab` (comments, saved views,
//! subscriptions, approval requests), kept from its `_changes` feed.

use std::collections::HashMap;
use std::sync::RwLock;

use regencylib::collab::{ApprovalDoc, CommentDoc, SavedView, SubscriptionDoc};
use regencylib::couch::Change;
use tracing::warn;

#[derive(Default)]
pub struct CollabStore {
    comments: RwLock<HashMap<String, CommentDoc>>,
    views: RwLock<HashMap<String, SavedView>>,
    subscriptions: RwLock<HashMap<String, SubscriptionDoc>>,
    approvals: RwLock<HashMap<String, ApprovalDoc>>,
}

fn parse<T: serde::de::DeserializeOwned>(change: &Change) -> Option<T> {
    let doc = change.doc.as_ref()?;
    serde_json::from_value(doc.clone())
        .map_err(|e| warn!(doc_id = %change.id, error = %e, "unreadable document ignored"))
        .ok()
}

fn put<T: serde::de::DeserializeOwned>(
    map: &RwLock<HashMap<String, T>>,
    id: &str,
    change: &Change,
) {
    let mut map = map.write().expect("collab");
    map.remove(id);
    if !change.deleted
        && let Some(doc) = parse::<T>(change)
    {
        map.insert(id.to_string(), doc);
    }
}

impl CollabStore {
    pub fn apply(&self, change: &Change) {
        let Some((kind, id)) = change.id.split_once(':') else {
            return;
        };
        match kind {
            "comment" => put(&self.comments, id, change),
            "view" => put(&self.views, id, change),
            "subscription" => put(&self.subscriptions, id, change),
            "approval" => put(&self.approvals, id, change),
            _ => {}
        }
    }

    pub fn comments(&self) -> Vec<CommentDoc> {
        self.comments
            .read()
            .expect("comments")
            .values()
            .cloned()
            .collect()
    }

    pub fn comment(&self, id: &str) -> Option<CommentDoc> {
        self.comments.read().expect("comments").get(id).cloned()
    }

    pub fn views(&self) -> Vec<SavedView> {
        self.views
            .read()
            .expect("views")
            .values()
            .cloned()
            .collect()
    }

    pub fn view(&self, id: &str) -> Option<SavedView> {
        self.views.read().expect("views").get(id).cloned()
    }

    pub fn subscriptions(&self) -> Vec<SubscriptionDoc> {
        self.subscriptions
            .read()
            .expect("subscriptions")
            .values()
            .cloned()
            .collect()
    }

    pub fn subscription(&self, id: &str) -> Option<SubscriptionDoc> {
        self.subscriptions
            .read()
            .expect("subscriptions")
            .get(id)
            .cloned()
    }

    pub fn approvals(&self) -> Vec<ApprovalDoc> {
        self.approvals
            .read()
            .expect("approvals")
            .values()
            .cloned()
            .collect()
    }

    pub fn approval(&self, id: &str) -> Option<ApprovalDoc> {
        self.approvals.read().expect("approvals").get(id).cloned()
    }
}
