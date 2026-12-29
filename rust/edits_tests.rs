use super::*;
use crate::{
    api::{App, Snapshot},
    config::{Bot, Settings},
    db::Claim,
    telegram::Telegram,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

const DELETED: &str = "Bad Request: message to edit not found";

/// Telegram and executor state shared with the loopback servers.
#[derive(Default)]
struct Remote {
    calls: Vec<(String, Value)>,
    /// Scripted answers for the next calls of one method; others succeed.
    refusals: VecDeque<(&'static str, u16, Value)>,
    reply: Value,
    sent: i64,
}
type Shared = Arc<Mutex<Remote>>;

async fn telegram(
    Path(method): Path<String>,
    State(remote): State<Shared>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut remote = remote.lock().unwrap();
    remote.calls.push((method.clone(), body.clone()));
    if let Some((_, status, body)) = remote.refusals.pop_front_if(|r| r.0 == method) {
        return (StatusCode::from_u16(status).unwrap(), Json(body));
    }
    let result = match method.as_str() {
        "sendMessage" => {
            remote.sent += 1;
            json!({"message_id":remote.sent,"chat":{"id":101}})
        }
        "editMessageText" => json!({"message_id":body["message_id"],"chat":{"id":101}}),
        _ => json!(true),
    };
    (StatusCode::OK, Json(json!({"ok":true,"result":result})))
}

struct Fixture {
    _home: tempfile::TempDir,
    app: App,
    bot: Bot,
    tg: Telegram,
    remote: Shared,
}
impl Fixture {
    async fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let config = crate::config::Config::new(home.path().to_owned());
        let bot = Bot {
            owner: "101".into(),
            credential: "fixture".into(),
            username: String::new(),
            enabled: true,
            require_start: false,
            menus: vec![],
        };
        let mut settings = Settings::default();
        settings.bots.insert("bot".into(), bot.clone());
        let mut catalog = crate::catalog::Catalog::default();
        catalog.modules.insert(
            "alpha".into(),
            crate::catalog::Module {
                root: Default::default(),
                manifest: serde_json::from_value(json!({"api_version":2,"id":"alpha",
                    "handler":["true"],"callbacks":["alpha|"],"hooks":["text"]}))
                .unwrap(),
                hash: String::new(),
            },
        );
        let remote = Shared::default();
        remote.lock().unwrap().sent = 500;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tg = Telegram::fixture(format!("http://{}", listener.local_addr().unwrap()));
        let router = Router::new()
            .route("/botfixture/{method}", post(telegram))
            .with_state(remote.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        std::fs::create_dir_all(config.home.join("run")).unwrap();
        let socket = tokio::net::UnixListener::bind(config.home.join("run/executor.sock")).unwrap();
        async fn executor(State(remote): State<Shared>) -> Json<Value> {
            Json(json!({"ok":true,"value":remote.lock().unwrap().reply}))
        }
        let router = Router::new()
            .route("/invoke", post(executor))
            .with_state(remote.clone());
        tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let app = App {
            store: Store::new(&config.db()).unwrap(),
            config,
            snapshot: Arc::new(tokio::sync::RwLock::new(Arc::new(Snapshot {
                settings,
                catalog,
                credentials: BTreeMap::new(),
            }))),
            reload_guard: Arc::default(),
            reloaded: Arc::default(),
        };
        Self {
            _home: home,
            app,
            bot,
            tg,
            remote,
        }
    }
    fn submit(&self, id: &str, payload: Value) -> Result<Value> {
        let event = json!({"id":id,"kind":"text","payload":payload});
        self.app.store.submit("alpha", &event, "bot")
    }
    /// Delivers everything that is due; returns the longest lane pause.
    async fn drain(&self) -> f64 {
        let mut pause = 0.0_f64;
        loop {
            match self.app.store.claim_ready("bot", Some(false)).unwrap() {
                Claim::Event(event) => {
                    let store = &self.app.store;
                    let delay = crate::telegram::deliver(store, &self.tg, &self.bot, &event);
                    pause = pause.max(delay.await.unwrap());
                }
                Claim::Discarded => {}
                Claim::Empty(_) => return pause,
            }
        }
    }
    async fn send(&self, id: &str, payload: Value) -> Value {
        self.submit(id, payload).unwrap();
        self.drain().await;
        self.event(id)
    }
    /// Makes a waiting or backed-off delivery due now.
    fn wake(&self, id: &str) {
        self.sql("UPDATE events SET next_attempt=0 WHERE id=?", id);
    }
    fn sql(&self, statement: &str, id: &str) {
        let db = self.app.store.connect().unwrap();
        assert_eq!(db.execute(statement, [id]).unwrap(), 1);
    }
    fn event(&self, id: &str) -> Value {
        self.app.store.event(id).unwrap()
    }
    fn refuse(&self, method: &'static str, status: u16, description: &str) {
        let body = json!({"ok":false,"error_code":status,"description":description,
            "parameters":{"retry_after":7}});
        let mut remote = self.remote.lock().unwrap();
        remote.refusals.push_back((method, status, body));
    }
    fn calls(&self) -> Vec<(String, Value)> {
        std::mem::take(&mut self.remote.lock().unwrap().calls)
    }
    /// Method, message id and text of every message call since the last look.
    fn log(&self) -> Vec<(String, Option<i64>, String)> {
        self.calls()
            .into_iter()
            .filter(|(method, _)| method.ends_with("Message") || method.ends_with("Text"))
            .map(|(method, body)| {
                let text = body["text"].as_str().unwrap().trim_end().to_owned();
                (method, body["message_id"].as_i64(), text)
            })
            .collect()
    }
    async fn update(&self, uid: i64, kind: &str, message: Value, reply: Value) {
        self.remote.lock().unwrap().reply = reply;
        self.app
            .store
            .connect()
            .unwrap()
            .execute(
                "INSERT INTO updates(profile,update_id,payload,kind) VALUES('bot',?,?,?)",
                params![uid, message.to_string(), kind],
            )
            .unwrap();
        assert!(
            crate::daemon::command_once(&self.app, "bot", &self.tg)
                .await
                .unwrap()
        );
    }
    async fn click(&self, uid: i64, message: i64, data: &str, reply: Value) {
        self.update(uid, "callback_query", click(message, data), reply)
            .await;
    }
    fn owns(&self, message: i64, data: &str) -> bool {
        let store = &self.app.store;
        store
            .own_callback("bot", "101", &click(message, data))
            .unwrap()
    }
    /// Reclaims a delivered row the way the daily sweep does after seven days.
    fn retain(&self, id: &str) {
        let mut db = self.app.store.connect().unwrap();
        db.execute(
            "UPDATE events SET created_at=1,updated_at=1 WHERE id=?",
            [id],
        )
        .unwrap();
        let mut cursor = crate::retention::Cursor::default();
        let kind = crate::retention::Kind::Events;
        let policy = crate::retention::Policy::default();
        crate::retention::batch(&mut db, kind, &mut cursor, &policy, crate::now(), 500).unwrap();
        let left: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE id=?)",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!left);
    }
}
fn click(message: i64, data: &str) -> Value {
    json!({"id":"query","from":{"id":101},"data":data,
        "message":{"message_id":message,"chat":{"id":101,"type":"private"}}})
}
fn button(data: &str) -> Value {
    json!({"inline_keyboard":[[{"text":"fixture","callback_data":data}]]})
}
fn call(
    method: &str,
    message: impl Into<Option<i64>>,
    text: &str,
) -> (String, Option<i64>, String) {
    let method = match method {
        "send" => "sendMessage",
        _ => "editMessageText",
    };
    (method.into(), message.into(), text.into())
}
fn receipt(message: i64) -> Value {
    json!([{"message_id":message,"chat_id":101}])
}

#[tokio::test]
async fn a_button_reply_edits_the_clicked_message_and_its_new_buttons_work() {
    let f = Fixture::new().await;
    f.send(
        "menu",
        json!({"text":"menu","reply_markup":button("alpha|open")}),
    )
    .await;
    f.calls();
    // Positions written by the module never reach the delivery.
    let forged = json!({"text":"page","edit":true,"edit_message_id":77,"edit_event_id":"other",
        "edit_only":true,"reply_markup":button("alpha|back")});
    f.click(1, 501, "alpha|open", forged).await;
    f.drain().await;
    let calls = f.calls();
    let (method, body) = calls.last().unwrap();
    assert_eq!(method, "editMessageText");
    assert_eq!(
        (&body["message_id"], &body["chat_id"]),
        (&json!(501), &json!(101))
    );
    assert_eq!(body["reply_markup"], button("alpha|back"));
    assert_eq!(body["link_preview_options"]["is_disabled"], true);
    assert!(f.owns(501, "alpha|back"));
    // A click the client sent before it saw the edit is still the owner's own
    // button; anything never shown there stays refused.
    assert!(f.owns(501, "alpha|open"));
    assert!(!f.owns(501, "alpha|other") && !f.owns(502, "alpha|back"));

    f.click(
        2,
        501,
        "alpha|back",
        json!({"text":"menu again","edit":true}),
    )
    .await;
    f.drain().await;
    let calls = f.calls();
    let (_, body) = calls.last().unwrap();
    assert_eq!(body["message_id"], 501);
    assert!(
        body.get("reply_markup").is_none(),
        "omitted buttons are removed"
    );
}

#[tokio::test]
async fn replies_that_do_not_come_from_a_button_are_sent_as_new_messages() {
    let f = Fixture::new().await;
    f.send("menu", json!({"text":"menu"})).await;
    f.log();
    let message = json!({"message_id":9,"text":"hello","chat":{"id":101,"type":"private"},
        "from":{"id":101},"reply_to_message":{"message_id":501}});
    let reply = json!({"text":"answer","edit":true,"edit_message_id":501,"edit_event_id":"menu","edit_only":true});
    f.update(1, "message", message, reply).await;
    f.drain().await;
    assert_eq!(f.log(), [call("send", None, "answer")]);
    let button = json!({"text":"answer","reply_markup":button("alpha|x")});
    f.send("card", button).await;
    f.log();
    f.click(2, 503, "alpha|x", json!({"text":"plain reply"}))
        .await;
    f.drain().await;
    assert_eq!(f.log(), [call("send", None, "plain reply")]);
}

#[tokio::test]
async fn a_background_edit_waits_for_its_original_and_then_changes_it() {
    let f = Fixture::new().await;
    let later = crate::now() + 3600.0;
    let original = json!({"id":"news","kind":"text","payload":{"text":"one"},"next_attempt":later});
    f.app.store.submit("alpha", &original, "bot").unwrap();
    let edit = json!({"text":"two","edit_event_id":"news","edit_only":true});
    let waiting = f.send("news-2", edit.clone()).await;
    assert_eq!(
        (&waiting["status"], &waiting["attempts"]),
        (&json!("pending"), &json!(0))
    );
    let next = waiting["next_attempt"].as_f64().unwrap() - crate::now();
    assert!((1.0..=32.0).contains(&next), "{next}");
    assert!(f.log().is_empty());

    f.wake("news");
    f.wake("news-2");
    f.drain().await;
    assert_eq!(
        f.log(),
        [call("send", None, "one"), call("edit", 501, "two")]
    );
    assert_eq!(f.event("news-2")["receipt"], receipt(501));
    // The original row and a repeated hand-off are unchanged.
    assert_eq!(f.event("news")["receipt"], receipt(501));
    assert_eq!(f.submit("news-2", edit).unwrap()["status"], "delivered");
    assert!(
        f.submit("news-2", json!({"text":"three","edit_event_id":"news"}))
            .is_err()
    );

    // Editing to the same content is the wanted state, not a failure.
    f.refuse(
        "editMessageText",
        400,
        "Bad Request: message is not modified: PRIVATE",
    );
    let same = f
        .send("news-3", json!({"text":"two","edit_event_id":"news"}))
        .await;
    assert_eq!(
        (&same["status"], &same["receipt"]),
        (&json!("delivered"), &receipt(501))
    );
    // Any other refusal fails with the code alone.
    f.refuse("editMessageText", 400, "Bad Request: PRIVATE");
    let failed = f
        .send("news-4", json!({"text":"x","edit_event_id":"news"}))
        .await;
    assert_eq!(
        (&failed["status"], &failed["error"]),
        (&json!("failed"), &json!("Telegram API 400"))
    );
}

#[tokio::test]
async fn an_unknown_original_is_awaited_before_the_edit_is_sent_alone() {
    let f = Fixture::new().await;
    let edit = json!({"text":"two","edit_event_id":"late"});
    assert_eq!(f.send("late-2", edit).await["status"], "pending");
    assert_eq!(
        f.send("gone-2", json!({"text":"x","edit_event_id":"gone"}))
            .await["status"],
        "pending"
    );
    f.send("late", json!({"text":"one"})).await;
    f.wake("late-2");
    f.sql(
        "UPDATE events SET next_attempt=0,updated_at=updated_at-601 WHERE id=?",
        "gone-2",
    );
    f.drain().await;
    assert_eq!(
        f.log(),
        [
            call("send", None, "one"),
            call("edit", 501, "two"),
            call("send", None, "x")
        ]
    );

    // An edit that was tried does not wait for its original once more.
    f.submit("lost-2", json!({"text":"y","edit_event_id":"lost"}))
        .unwrap();
    f.sql(
        "UPDATE events SET attempts=1,updated_at=updated_at-1 WHERE id=?",
        "lost-2",
    );
    f.drain().await;
    assert_eq!(f.log(), [call("send", None, "y")]);
}

#[tokio::test]
async fn edits_of_an_undelivered_original_are_sent_as_new_unless_edit_only() {
    let f = Fixture::new().await;
    f.refuse("sendMessage", 403, "Forbidden");
    assert_eq!(
        f.send("news", json!({"text":"one"})).await["status"],
        "failed"
    );
    let only = json!({"text":"two","edit_event_id":"news","edit_only":true});
    let suppressed = f.send("news-2", only).await;
    assert_eq!(suppressed["status"], "suppressed");
    f.log();
    // A waiting `edit_only` cannot replace the one that must reach the owner.
    f.submit("news-3", json!({"text":"three","edit_event_id":"news"}))
        .unwrap();
    f.submit(
        "news-4",
        json!({"text":"four","edit_event_id":"news","edit_only":true}),
    )
    .unwrap();
    f.drain().await;
    assert_eq!(
        f.log(),
        [call("send", None, "three"), call("edit", 501, "four")]
    );
}

#[tokio::test]
async fn a_deleted_message_is_replaced_and_later_edits_follow_the_replacement() {
    let f = Fixture::new().await;
    f.send("news", json!({"text":"one"})).await;
    f.log();
    f.refuse("editMessageText", 400, DELETED);
    let only = json!({"text":"quiet","edit_event_id":"news","edit_only":true});
    assert_eq!(f.send("news-2", only).await["status"], "suppressed");
    f.refuse("editMessageText", 400, DELETED);
    let moved = f
        .send("news-3", json!({"text":"loud","edit_event_id":"news"}))
        .await;
    assert_eq!(moved["receipt"], receipt(502));
    f.send(
        "news-4",
        json!({"text":"more","edit_event_id":"news","edit_only":true}),
    )
    .await;
    assert_eq!(
        f.log(),
        [
            call("edit", 501, "quiet"),
            call("edit", 501, "loud"),
            call("send", None, "loud"),
            call("edit", 502, "more"),
        ]
    );
}

#[tokio::test]
async fn a_backed_off_edit_never_overwrites_a_newer_one() {
    let f = Fixture::new().await;
    f.send(
        "news",
        json!({"text":"one","reply_markup":button("alpha|x")}),
    )
    .await;
    f.log();
    f.refuse("editMessageText", 429, "Too Many Requests: retry after 7");
    f.submit("news-2", json!({"text":"two","edit_event_id":"news"}))
        .unwrap();
    assert!(f.drain().await >= 30.0, "a rate limit pauses the whole bot");
    assert_eq!(f.event("news-2")["status"], "pending");
    f.send("news-3", json!({"text":"three","edit_event_id":"news"}))
        .await;
    f.wake("news-2");
    f.drain().await;
    let old = f.event("news-2");
    assert_eq!(
        (&old["status"], &old["error"]),
        (&json!("suppressed"), &json!("superseded by a newer edit"))
    );
    assert_eq!(
        f.log(),
        [call("edit", 501, "two"), call("edit", 501, "three")]
    );

    // Both ways of editing are ordered by the message they change.
    f.refuse("editMessageText", 429, "Too Many Requests");
    f.send("news-4", json!({"text":"four","edit_event_id":"news"}))
        .await;
    f.click(1, 501, "alpha|x", json!({"text":"clicked","edit":true}))
        .await;
    f.drain().await;
    f.wake("news-4");
    f.drain().await;
    assert_eq!(f.event("news-4")["status"], "suppressed");
    assert_eq!(
        f.log(),
        [call("edit", 501, "four"), call("edit", 501, "clicked")]
    );

    // A newer edit that was tried may have changed the message already, so the
    // older one stays out while the newer one waits for its next attempt.
    for (id, text) in [("news-old", "old"), ("news-new", "new")] {
        f.refuse("editMessageText", 502, "Bad Gateway");
        f.send(id, json!({"text":text,"edit_event_id":"news"}))
            .await;
        assert_eq!(f.event(id)["status"], "pending");
    }
    f.wake("news-old");
    f.drain().await;
    assert_eq!(f.event("news-old")["status"], "suppressed");
    f.wake("news-new");
    f.drain().await;
    assert_eq!(
        f.log(),
        [
            call("edit", 501, "old"),
            call("edit", 501, "new"),
            call("edit", 501, "new")
        ]
    );

    // Edits queued together collapse into the newest one.
    f.click(
        2,
        501,
        "alpha|x",
        json!({"text":"clicked again","edit":true}),
    )
    .await;
    f.submit("news-5", json!({"text":"five","edit_event_id":"news"}))
        .unwrap();
    f.submit("news-6", json!({"text":"six","edit_event_id":"news"}))
        .unwrap();
    f.drain().await;
    assert_eq!(f.log(), [call("edit", 501, "six")]);
}

#[tokio::test]
async fn unclear_edit_outcomes_are_retried_without_holding_back_other_messages() {
    let f = Fixture::new().await;
    f.send("news", json!({"text":"one"})).await;
    f.log();
    f.refuse("editMessageText", 502, "Bad Gateway");
    f.submit("news-2", json!({"text":"two","edit_event_id":"news"}))
        .unwrap();
    assert_eq!(f.drain().await, 1.1);
    assert_eq!(f.event("news-2")["status"], "pending");
    f.wake("news-2");
    f.drain().await;
    assert_eq!(f.event("news-2")["receipt"], receipt(501));
    assert_eq!(
        f.log(),
        [call("edit", 501, "two"), call("edit", 501, "two")]
    );

    // An answer that does not confirm this very message is no confirmation.
    for (id, result) in [
        ("odd-1", json!(true)),
        ("odd-2", json!({"message_id":7,"chat":{"id":101}})),
        ("odd-3", json!({"message_id":501,"chat":{"id":9}})),
    ] {
        f.log();
        let body = json!({"ok":true,"result":result});
        let odd = ("editMessageText", 200, body);
        f.remote.lock().unwrap().refusals.push_back(odd);
        let edit = json!({"text":"odd","edit_event_id":"news"});
        assert_eq!(f.send(id, edit).await["status"], "pending");
        f.wake(id);
        f.drain().await;
        assert_eq!(f.event(id)["receipt"], receipt(501));
        assert_eq!(
            f.log(),
            [call("edit", 501, "odd"), call("edit", 501, "odd")]
        );
    }

    // A stop during the request leaves the edit pending, not uncertain.
    f.submit("news-3", json!({"text":"three","edit_event_id":"news"}))
        .unwrap();
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tg = Telegram::fixture(format!("http://{}", silent.local_addr().unwrap()));
    let event = f.app.store.claim("bot").unwrap().unwrap();
    let (stop, mut stopping) = tokio::sync::watch::channel(false);
    let sending =
        crate::telegram::deliver_with_stop(&f.app.store, &tg, &f.bot, &event, &mut stopping);
    let (result, _) = tokio::join!(sending, async {
        let _connection = silent.accept().await.unwrap();
        stop.send(true).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    });
    result.unwrap();
    assert_eq!(f.event("news-3")["status"], "pending");
}

#[tokio::test]
async fn split_messages_and_split_contents_are_not_editable() {
    let f = Fixture::new().await;
    let long = "x".repeat(4000);
    f.send(
        "long",
        json!({"text":long,"reply_markup":button("alpha|x")}),
    )
    .await;
    f.log();
    let only = json!({"text":"short","edit_event_id":"long","edit_only":true});
    assert_eq!(f.send("long-2", only.clone()).await["status"], "suppressed");
    f.click(1, 502, "alpha|x", json!({"text":"clicked","edit":true}))
        .await;
    f.drain().await;
    assert_eq!(f.log(), [call("send", None, "clicked")]);
    // Records written before v0.5.36 do not tell whether the text was split.
    f.retain("long");
    assert_eq!(f.send("long-3", only).await["status"], "suppressed");
    assert!(f.owns(502, "alpha|x"));
    f.click(2, 502, "alpha|x", json!({"text":"again","edit":true}))
        .await;
    f.drain().await;
    assert_eq!(f.log(), [call("send", None, "again")]);

    f.send("news", json!({"text":"one"})).await;
    let grown = json!({"text":long,"edit_event_id":"news","edit_only":true});
    assert_eq!(f.send("news-2", grown).await["status"], "suppressed");
    assert_eq!(f.log(), [call("send", None, "one")]);

    // Confirming an interrupted split delivery keeps the receipts it had.
    f.send("cut", json!({"text":long})).await;
    f.log();
    f.sql(
        "UPDATE events SET receipt=json_array(json_extract(receipt,'$[0]')) WHERE id=?",
        "cut",
    );
    let only = json!({"text":"short","edit_event_id":"cut","edit_only":true});
    assert_eq!(f.send("cut-2", only).await["status"], "suppressed");
    assert!(f.log().is_empty());
}

#[tokio::test]
async fn a_retained_original_can_still_be_edited() {
    let f = Fixture::new().await;
    f.send(
        "news",
        json!({"text":"one","reply_markup":button("alpha|x")}),
    )
    .await;
    f.retain("news");
    f.log();
    let edit = f
        .send(
            "news-2",
            json!({"text":"two","edit_event_id":"news","edit_only":true}),
        )
        .await;
    assert_eq!(edit["receipt"], receipt(501));
    f.click(1, 501, "alpha|x", json!({"text":"clicked","edit":true}))
        .await;
    f.drain().await;
    assert_eq!(
        f.log(),
        [call("edit", 501, "two"), call("edit", 501, "clicked")]
    );
    f.retain("news-2");
    assert!(f.submit("news-2", json!({"text":"other"})).is_err());
}

#[tokio::test]
async fn an_edit_stays_within_its_module_bot_and_message_kind() {
    let f = Fixture::new().await;
    f.send("news", json!({"text":"one"})).await;
    f.log();
    let store = &f.app.store;
    let edit = json!({"id":"edit","kind":"text","payload":{"text":"two","edit_event_id":"news"}});
    assert!(store.submit("beta", &edit, "bot").is_err());
    assert!(store.submit("alpha", &edit, "other").is_err());
    let alert = json!({"id":"alert","kind":"bark","payload":{}});
    store.submit("alpha", &alert, "bot").unwrap();
    for target in [
        json!("alert"),
        json!("edit"),
        json!(501),
        json!("no such id"),
    ] {
        let mut edit = edit.clone();
        edit["payload"]["edit_event_id"] = target;
        assert!(store.submit("alpha", &edit, "bot").is_err());
    }
    // Every edit names the first message, never another edit.
    f.send("news-2", json!({"text":"two","edit_event_id":"news"}))
        .await;
    f.log();
    assert!(
        f.submit("news-3", json!({"text":"three","edit_event_id":"news-2"}))
            .is_err()
    );
    f.submit("loop-a", json!({"text":"a","edit_event_id":"loop-b"}))
        .unwrap();
    assert!(
        f.submit("loop-b", json!({"text":"b","edit_event_id":"loop-a"}))
            .is_err()
    );
    // An original that turns out to be foreign fails the edit alone.
    f.submit("early", json!({"text":"two","edit_event_id":"foreign"}))
        .unwrap();
    let foreign = json!({"id":"foreign","kind":"text","payload":{"text":"theirs"}});
    store.submit("beta", &foreign, "bot").unwrap();
    f.drain().await;
    f.wake("early");
    f.drain().await;
    assert_eq!(f.event("early")["status"], "failed");
    assert_eq!(f.log(), [call("send", None, "theirs")]);
}

#[tokio::test]
async fn an_expired_edit_is_dropped() {
    let f = Fixture::new().await;
    f.send("news", json!({"text":"one"})).await;
    f.log();
    let late = json!({"text":"two","edit_event_id":"news","expires_at":crate::now() - 1.0});
    let event = f.send("news-2", late).await;
    assert_eq!(
        (&event["status"], &event["error"]),
        (&json!("suppressed"), &json!("notification expired"))
    );
    assert!(f.log().is_empty());
}

#[tokio::test]
async fn a_retargeted_edit_loses_its_message() {
    let f = Fixture::new().await;
    f.send("news", json!({"text":"one"})).await;
    f.submit("news-2", json!({"text":"two","edit_event_id":"news"}))
        .unwrap();
    f.submit(
        "news-3",
        json!({"text":"three","edit_event_id":"news","edit_only":true}),
    )
    .unwrap();
    let ids = ["news-2".to_owned(), "news-3".to_owned()];
    let store = &f.app.store;
    let moved = store
        .retarget_deliveries(&ids, "new", "101", &["new".to_owned()], "uid:0")
        .unwrap();
    assert_eq!(moved[0]["resolution"]["edit_reference_removed"], true);
    f.log();
    while let Claim::Event(event) = store.claim_ready("new", Some(false)).unwrap() {
        crate::telegram::deliver(store, &f.tg, &f.bot, &event)
            .await
            .unwrap();
    }
    assert_eq!(f.log(), [call("send", None, "two")]);
    assert_eq!(f.event("news-3")["status"], "suppressed");
}

#[tokio::test]
async fn replies_survive_a_deleted_message() {
    let f = Fixture::new().await;
    f.send("news", json!({"text":"one","reply_to_message_id":42}))
        .await;
    let calls = f.calls();
    assert_eq!(
        calls[0].1["reply_parameters"],
        json!({"message_id":42,"allow_sending_without_reply":true})
    );
}
