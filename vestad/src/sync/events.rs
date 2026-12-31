use std::collections::HashMap;

use serde_json::Value;

use crate::text::{truncate_chars, REPORTED_TEXT_MAX_CHARS};

/// The most pending notifications kept for one agent; past it, the oldest goes. The agent still has
/// each one: this is only what the clients see as pending.
const PENDING_MAX: usize = 1000;
/// The longest name of a file, and so of a notification id.
const NOTIFICATION_ID_MAX_BYTES: usize = 255;
/// An event above this keeps only its short form.
const PENDING_EVENT_MAX_BYTES: usize = 8 * 1024;
const PENDING_TEXT_MAX_CHARS: usize = 500;
/// The fields of a `notification` event that a client needs to show it.
const PENDING_FIELDS: [&str; 9] =
    ["id", "ts", "type", "notif_id", "source", "summary", "notif_type", "sender", "decided"];

/// The agent's live activity state, present on both a `status` event and the connect `snapshot`
/// frame (top-level `state`). Keeps the roster's activityState fresh.
pub(crate) fn activity_state(frame: &Value) -> Option<String> {
    frame.get("state")?.as_str().map(|state| truncate_chars(state, REPORTED_TEXT_MAX_CHARS))
}

/// A change to an agent's pending-notification set derived from a live event. `notification` adds
/// (or refreshes) a pending entry; `notification_cleared` removes one. Any other type yields None.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NotificationChange {
    Added { notif_id: String, event: Value },
    Cleared { notif_id: String },
}

/// A notification can carry a whole message, and each one stays in memory until the agent clears it.
fn short_event(event: &Value) -> Value {
    if event.to_string().len() <= PENDING_EVENT_MAX_BYTES {
        return event.clone();
    }
    let short = PENDING_FIELDS.iter().filter_map(|field| {
        let value = match event.get(*field)? {
            Value::String(text) => Value::String(truncate_chars(text, PENDING_TEXT_MAX_CHARS)),
            Value::Number(number) => Value::Number(number.clone()),
            _ => return None,
        };
        Some(((*field).to_string(), value))
    });
    Value::Object(short.collect())
}

fn notification_id(event: &Value) -> Option<String> {
    let id = event.get("notif_id")?.as_str()?;
    (id.len() <= NOTIFICATION_ID_MAX_BYTES).then(|| id.to_string())
}

pub(crate) fn notification_change(event: &Value) -> Option<NotificationChange> {
    match event.get("type")?.as_str()? {
        "notification" => Some(NotificationChange::Added {
            notif_id: notification_id(event)?,
            event: short_event(event),
        }),
        "notification_cleared" => Some(NotificationChange::Cleared {
            notif_id: notification_id(event)?,
        }),
        _ => None,
    }
}

/// A per-agent pending-notification projection. Membership is authoritative from the agent's connect
/// snapshot (a list of file-stem ids); richness (full event fields) comes from live `notification`
/// events observed over the tap. An id present in the snapshot but never seen live is represented by
/// a minimal stub so the tree's `pending` is always a list of notification-shaped objects, each with
/// an id.
#[derive(Debug, Default, Clone)]
pub(crate) struct PendingNotifications {
    known: HashMap<String, Value>,
    order: Vec<String>,
}

const STUB_NOTIFICATION_ID: i64 = 0;

impl PendingNotifications {
    /// Reconcile membership to exactly `ids` (the snapshot's authoritative pending set), preserving
    /// known full events and stubbing ids not yet observed live. Returns whether the rendered list
    /// changed, so the caller emits a delta only on a real change.
    pub fn seed(&mut self, ids: &[String]) -> bool {
        let before = self.render();
        let kept = ids.iter().filter(|id| id.len() <= NOTIFICATION_ID_MAX_BYTES);
        let ids: Vec<String> = kept.skip(ids.len().saturating_sub(PENDING_MAX)).cloned().collect();
        self.known.retain(|id, _| ids.contains(id));
        for id in &ids {
            self.known.entry(id.clone()).or_insert_with(|| stub_notification(id));
        }
        self.order = ids;
        self.render() != before
    }

    /// Apply a live add/clear. Returns whether the rendered list changed.
    pub fn apply(&mut self, change: NotificationChange) -> bool {
        let before = self.render();
        match change {
            NotificationChange::Added { notif_id, event } => {
                if !self.order.contains(&notif_id) {
                    self.order.push(notif_id.clone());
                }
                if self.order.len() > PENDING_MAX {
                    let oldest = self.order.remove(0);
                    self.known.remove(&oldest);
                }
                self.known.insert(notif_id, event);
            }
            NotificationChange::Cleared { notif_id } => {
                self.order.retain(|id| id != &notif_id);
                self.known.remove(&notif_id);
            }
        }
        self.render() != before
    }

    pub fn render(&self) -> Vec<Value> {
        self.order.iter().filter_map(|id| self.known.get(id).cloned()).collect()
    }
}

fn stub_notification(notif_id: &str) -> Value {
    serde_json::json!({
        "id": STUB_NOTIFICATION_ID,
        "type": "notification",
        "notif_id": notif_id,
        "source": "",
        "summary": "",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loads the committed tap-read fixture. Returns None (test no-ops) in a standalone vestad checkout
    /// without the sibling `agent/` tree, mirroring `sync_fixture_file`'s skip-when-absent rule.
    fn union_fixture() -> Option<Value> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../agent/tests/fixtures/event-union.json");
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    #[test]
    fn every_union_event_yields_meta_with_the_right_id_sign() {
        let Some(fixture) = union_fixture() else { return };
        let events = fixture["events"].as_array().expect("events array");
        assert_eq!(events.len(), 3, "the fixture covers the tap-read subset");
        for event in events {
            let id = event.get("id").and_then(Value::as_i64).expect("every event carries an id");
            let kind = event.get("type").and_then(Value::as_str).expect("every event carries a type");
            let live = kind == "status" || kind == "notification_cleared";
            if live {
                assert!(id < 0, "live-only {kind} uses a negative id");
            } else {
                assert!(id > 0, "persisted {kind} uses a positive rowid");
            }
        }
    }

    #[test]
    fn classifies_notification_variants_from_the_seam() {
        let Some(fixture) = union_fixture() else { return };
        let events = fixture["events"].as_array().expect("events array");
        let added = events.iter().filter_map(notification_change).filter(|c| matches!(c, NotificationChange::Added { .. })).count();
        let cleared = events.iter().filter_map(notification_change).filter(|c| matches!(c, NotificationChange::Cleared { .. })).count();
        assert_eq!(added, 1, "one notification variant in the union");
        assert_eq!(cleared, 1, "one notification_cleared variant in the union");
    }

    #[test]
    fn snapshot_activity_state_is_readable() {
        let Some(fixture) = union_fixture() else { return };
        assert_eq!(activity_state(&fixture["snapshot"]).as_deref(), Some("idle"));
    }

    #[test]
    fn seed_stubs_unknown_ids_and_keeps_known_events() {
        let mut pending = PendingNotifications::default();
        assert!(pending.seed(&["a".into(), "b".into()]));
        let rendered = pending.render();
        assert_eq!(rendered.len(), 2);
        assert_eq!(rendered[0]["notif_id"], serde_json::json!("a"));
        // A live event enriches an already-pending id in place, keeping membership.
        let changed = pending.apply(NotificationChange::Added {
            notif_id: "a".into(),
            event: serde_json::json!({"id": 7, "type": "notification", "notif_id": "a", "source": "sms", "summary": "hi"}),
        });
        assert!(changed);
        assert_eq!(pending.render()[0]["source"], serde_json::json!("sms"));
    }

    #[test]
    fn reseed_drops_ids_cleared_while_disconnected_and_a_clear_removes_membership() {
        let mut pending = PendingNotifications::default();
        pending.seed(&["a".into(), "b".into()]);
        // On tap reconnect the fresh snapshot no longer lists "b": it is dropped.
        assert!(pending.seed(&["a".into()]));
        assert_eq!(pending.render().len(), 1);
        // An explicit clear of "a" empties the branch.
        assert!(pending.apply(NotificationChange::Cleared { notif_id: "a".into() }));
        assert!(pending.render().is_empty());
        // A no-op reseed to the same set reports no change.
        assert!(!pending.seed(&[]));
    }

    fn notification(id: &str, summary: &str) -> NotificationChange {
        let event = serde_json::json!({"id": 7, "type": "notification", "notif_id": id, "source": "sms",
            "summary": summary, "fields": {"chat": summary}});
        notification_change(&event).expect("a change")
    }

    #[test]
    fn a_large_notification_keeps_its_place_and_a_short_text() {
        let mut pending = PendingNotifications::default();
        pending.apply(notification("small", "hi"));
        pending.apply(notification("large", &"x".repeat(1_000_000)));
        let kept = pending.render();
        assert_eq!(kept[0]["fields"]["chat"], "hi");
        assert_eq!((&kept[1]["notif_id"], &kept[1]["source"]), (&"large".into(), &"sms".into()));
        assert!(kept[1].to_string().len() < 2000);
        assert!(pending.apply(NotificationChange::Cleared { notif_id: "large".into() }));
        assert_eq!(pending.render().len(), 1);
    }

    #[test]
    fn the_newest_pending_notifications_stay_when_there_are_too_many() {
        let ids: Vec<String> = (0..50_000).map(|index| format!("n{index}")).collect();
        let mut pending = PendingNotifications::default();
        pending.seed(&ids);
        pending.apply(notification("live", "hi"));
        let kept = pending.render();
        assert_eq!((kept.len(), &kept[999]["notif_id"]), (1000, &"live".into()));
        assert_eq!(kept[0]["notif_id"], "n49001");
        assert_eq!(pending.known.len(), 1000);
    }

    #[test]
    fn an_id_that_no_file_can_have_is_not_kept() {
        let event = serde_json::json!({"type": "notification", "notif_id": "n".repeat(256)});
        assert_eq!(notification_change(&event), None);
        let mut pending = PendingNotifications::default();
        assert!(!pending.seed(&["n".repeat(256)]));
    }
}
