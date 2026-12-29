//! In-place edits of delivered text messages (see `docs/extensions.md`).
//!
//! An edit is a delivery of its own: the original row is never rewritten, and
//! a successful edit's receipt repeats the message id, so the buttons it shows
//! pass the normal callback ownership check. Modules name the original by event
//! id. Only the gateway names a Telegram message, taken from the click that
//! passed that check.
use crate::{db::Store, event_history, telegram::expired};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Set by the gateway only; removed from everything a module submits.
pub(crate) const MESSAGE: &str = "edit_message_id";
const EVENT: &str = "edit_event_id";
const ONLY: &str = "edit_only";
/// An edit can arrive before its original while the SDK retries the original's
/// hand-off, which it does at least every five minutes.
const UNKNOWN_WAIT: f64 = 600.0;

/// A module reply may ask to edit only the message whose button was clicked.
/// Positions written by the module are dropped; any other reply is sent as new.
pub(crate) fn bind_reply(reply: &mut Value, clicked: Option<i64>) {
    let Some(fields) = reply.as_object_mut() else {
        return;
    };
    let wanted = fields.remove("edit") == Some(Value::Bool(true));
    for key in [EVENT, MESSAGE, ONLY] {
        fields.remove(key);
    }
    if let (true, Some(id)) = (wanted, clicked) {
        fields.insert(MESSAGE.into(), json!(id));
    }
}

/// Drops the message an edit points at. `edit_only` stays, so an edit that must
/// never become a new message is suppressed instead.
pub(crate) fn detach(payload: &mut Value) -> bool {
    payload
        .as_object_mut()
        .is_some_and(|p| p.remove(EVENT).is_some() | p.remove(MESSAGE).is_some())
}

/// Refuses a new edit whose original is known to be out of its reach.
pub(crate) fn validate(
    store: &Store,
    db: &Connection,
    module: &str,
    bot: &str,
    event: &Value,
) -> Result<()> {
    let target = &event["payload"][EVENT];
    if event["kind"] != "text" || target.is_null() {
        return Ok(());
    }
    let id = target.as_str().context("invalid edit target")?;
    ensure!(
        crate::identifier(id) && id.len() <= 64 && event["id"] != id,
        "invalid edit target"
    );
    original(store, db, module, bot, id)?;
    Ok(())
}

struct Original {
    status: String,
    next_attempt: f64,
    message: Option<Value>,
}

/// The original an edit names, if the gateway knows it. Staying within one
/// module and one bot also keeps the edit in the same chat.
fn original(
    store: &Store,
    db: &Connection,
    module: &str,
    bot: &str,
    id: &str,
) -> Result<Option<Original>> {
    let row = db
        .query_row(
            "SELECT module,profile,kind,status,next_attempt,payload,receipt FROM events WHERE id=?",
            [id],
            |r| {
                let payload = decode(r.get(5)?);
                let original = Original {
                    status: r.get(3)?,
                    next_attempt: r.get(4)?,
                    message: whole(&payload, &decode(r.get(6)?)),
                };
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    payload[EVENT].is_string(),
                    original,
                ))
            },
        )
        .optional()?;
    let (owner, profile, kind, is_edit, original) = match row {
        Some(row) => row,
        None => match store.history(db, id)? {
            Some(gone) => {
                let original = Original {
                    message: message(gone.whole_message()),
                    status: gone.status,
                    next_attempt: gone.next_attempt,
                };
                (gone.module, gone.profile, gone.kind, false, original)
            }
            None => return Ok(None),
        },
    };
    ensure!(owner == module, "edit target belongs to another module");
    ensure!(kind == "text", "only text messages can be edited");
    ensure!(!is_edit, "edit target is itself an edit");
    ensure!(
        profile == bot || matches!(original.status.as_str(), "failed" | "suppressed"),
        "edit target belongs to another bot"
    );
    Ok(Some(original))
}

fn decode(raw: Option<String>) -> Value {
    raw.and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

fn message(receipt: Value) -> Option<Value> {
    receipt["message_id"].is_i64().then_some(receipt)
}

/// The message of a delivery that was not split, as `{message_id, chat_id}`. An
/// interrupted split delivery can also end with a single receipt, so the text
/// itself must fit one message.
fn whole(payload: &Value, receipt: &Value) -> Option<Value> {
    let part = match receipt.as_array() {
        Some(parts) if parts.len() == 1 => &parts[0],
        Some(_) => return None,
        None => receipt,
    };
    let text = payload["text"].as_str().unwrap_or("");
    message(part.clone()).filter(|_| crate::telegram::chunks(text).len() == 1)
}

pub(crate) struct Claimed<'a> {
    pub id: &'a str,
    pub module: &'a str,
    pub bot: &'a str,
    pub payload: &'a Value,
    pub attempts: i64,
    pub created_at: f64,
    pub updated_at: f64,
}

pub(crate) enum Plan {
    /// Edit this message, or without one deliver like any other text.
    Deliver(Option<Value>),
    /// The original has no result yet; look again at this time.
    Wait(f64),
    /// A newer edit of the same message replaces this one.
    Superseded,
}

struct Edit {
    id: String,
    created_at: f64,
    status: String,
    attempts: i64,
    next_attempt: f64,
    payload: Value,
    receipt: Value,
}

/// Decides, inside the claim transaction, what a due text delivery changes.
pub(crate) fn plan(store: &Store, db: &Connection, due: &Claimed<'_>, now: f64) -> Result<Plan> {
    let named = due.payload[EVENT].as_str();
    let clicked = due.payload[MESSAGE].as_i64();
    if (named.is_none() && clicked.is_none()) || expired(due.payload, now) {
        return Ok(Plan::Deliver(None));
    }
    // Other edits of this bot that were or may still be applied, newest first.
    let edits = db
        .prepare("SELECT id,created_at,status,attempts,next_attempt,payload,receipt FROM events WHERE profile=? AND kind='text' AND status NOT IN ('failed','suppressed') AND instr(payload,'\"edit_')>0 AND id<>? ORDER BY created_at DESC,id DESC")?
        .query_map(params![due.bot, due.id], |r| {
            Ok(Edit {
                id: r.get(0)?,
                created_at: r.get(1)?,
                status: r.get(2)?,
                attempts: r.get(3)?,
                next_attempt: r.get(4)?,
                payload: decode(r.get(5)?),
                receipt: decode(r.get(6)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Originals whose edits address the same message as this one.
    let mut originals = BTreeSet::new();
    let target = if let Some(id) = named {
        originals.insert(id.to_owned());
        let original = original(store, db, due.module, due.bot, id)?;
        // The newest applied edit knows where the message is now: a new message
        // sent in place of a lost original takes over the later edits.
        let latest = edits
            .iter()
            .find(|e| e.status == "delivered" && !e.receipt.is_null() && e.payload[EVENT] == id);
        match (latest, original) {
            (Some(edit), _) => whole(&edit.payload, &edit.receipt),
            (None, Some(original)) => match original.status.as_str() {
                "delivered" => original.message,
                "failed" | "suppressed" => None,
                "pending" => {
                    let due = original.next_attempt.clamp(now, now + 30.0);
                    return Ok(Plan::Wait(due + 1.0));
                }
                _ => return Ok(Plan::Wait(now + 5.0)),
            },
            (None, None) if due.attempts == 0 && now - due.updated_at < UNKNOWN_WAIT => {
                return Ok(Plan::Wait(now + 5.0));
            }
            (None, None) => None,
        }
    } else {
        let clicked = clicked.context("edit target missing")?;
        let mut parts = Vec::new();
        for (id, payload, receipt) in crate::db::events_with_message(db, due.bot, clicked)? {
            originals.insert(payload[EVENT].as_str().unwrap_or(&id).to_owned());
            parts.push(whole(&payload, &receipt));
        }
        for gone in event_history::by_message(db, due.bot, clicked, now)? {
            parts.push(message(gone.whole_message()));
            originals.insert(gone.id);
        }
        // One split delivery among them makes the message a fragment.
        parts
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .and_then(|mut parts| parts.pop())
    };
    let changed = target.as_ref().and_then(|t| t["message_id"].as_i64());
    let superseded = edits.iter().any(|edit| {
        let delivered = edit.status == "delivered";
        let position = if delivered {
            whole(&edit.payload, &edit.receipt).and_then(|r| r["message_id"].as_i64())
        } else {
            edit.payload[MESSAGE].as_i64()
        };
        let same = edit.payload[EVENT]
            .as_str()
            .is_some_and(|id| originals.contains(id))
            || (changed.is_some() && position == changed);
        // A waiting edit counts only if it is about to be applied or was tried
        // already, since an unclear attempt may have changed the message. One
        // that may end suppressed cannot replace one that must reach the owner.
        let certain = delivered
            || ((due.payload[ONLY] == true || edit.payload[ONLY] != true)
                && (edit.status != "pending"
                    || ((edit.attempts > 0 || edit.next_attempt <= now)
                        && !expired(&edit.payload, now))));
        same && certain && (edit.created_at, edit.id.as_str()) > (due.created_at, due.id)
    });
    Ok(if superseded {
        Plan::Superseded
    } else {
        Plan::Deliver(target)
    })
}

#[cfg(test)]
#[path = "edits_tests.rs"]
mod tests;
