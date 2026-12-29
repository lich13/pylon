use crate::{
    config::{Bot, Config},
    db::Store,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::watch;

static PROXY_INVALID: AtomicU64 = AtomicU64::new(0);
static RESPONSE_INVALID: AtomicU64 = AtomicU64::new(0);
pub(crate) fn invalid_responses() -> (u64, u64) {
    (
        PROXY_INVALID.load(Ordering::Relaxed),
        RESPONSE_INVALID.load(Ordering::Relaxed),
    )
}
fn invalid_response(status: u16, read_only: bool) {
    if !read_only {
        let counter = if matches!(status, 502..=504) {
            &PROXY_INVALID
        } else {
            &RESPONSE_INVALID
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn numeric_id(value: &Value) -> String {
    value
        .as_i64()
        .map(|v| v.to_string())
        .or_else(|| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}
pub fn authorized(owner: &str, message: &Value) -> bool {
    !owner.is_empty()
        && message["chat"]["type"] == "private"
        && numeric_id(&message["chat"]["id"]) == owner
        && numeric_id(&message["from"]["id"]) == owner
        && message["from"]["is_bot"] != true
}
#[derive(Debug)]
pub struct Failure {
    pub status: &'static str,
    pub reason: String,
    pub delay: f64,
    /// Stable connection class (see `crate::connection::CLASSES`); empty when
    /// the failure did not come from a Telegram request.
    pub class: &'static str,
    pub http_status: Option<u16>,
    pub telegram_error_code: Option<i64>,
    /// Why Telegram refused an edit (see `edit_refusal`); empty otherwise.
    pub edit_refusal: &'static str,
}
impl Default for Failure {
    fn default() -> Self {
        Self {
            status: "failed",
            reason: String::new(),
            delay: 0.0,
            class: "",
            http_status: None,
            telegram_error_code: None,
            edit_refusal: "",
        }
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}
impl std::error::Error for Failure {}

#[derive(Clone)]
pub struct Telegram {
    http: reqwest::Client,
    token: String,
    base: String,
    config: Config,
}
impl Telegram {
    #[cfg(test)]
    pub(crate) fn fixture(base: String) -> Self {
        assert_eq!(
            reqwest::Url::parse(&base).unwrap().host_str(),
            Some("127.0.0.1")
        );
        Self {
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(4))
                .build()
                .unwrap(),
            token: "fixture".into(),
            base,
            config: Config::new(Default::default()),
        }
    }
    pub fn new(config: &Config, bot: &Bot) -> Result<Self> {
        Self::with_family(config, bot, &config.settings()?.telegram_ip_family)
    }
    pub fn with_family(config: &Config, bot: &Bot, family: &str) -> Result<Self> {
        Self::with_token(config, family, config.token(bot)?)
    }
    pub(crate) fn with_token(config: &Config, family: &str, token: String) -> Result<Self> {
        let base = if config.offline {
            std::env::var("PYLON_TEST_TELEGRAM").context("offline Telegram endpoint required")?
        } else {
            "https://api.telegram.org".into()
        };
        if config.offline {
            anyhow::ensure!(
                reqwest::Url::parse(&base)?.host_str() == Some("127.0.0.1"),
                "test endpoint must use loopback"
            )
        }
        let builder = reqwest::Client::builder();
        let builder = match family {
            "ipv4" => builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
            "ipv6" => builder.local_address(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
            _ => builder,
        };
        let http = builder
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(45))
            .build()?;
        Ok(Self {
            http,
            token,
            base,
            config: config.clone(),
        })
    }
    async fn response(
        &self,
        result: std::result::Result<reqwest::Response, reqwest::Error>,
        read_only: bool,
    ) -> std::result::Result<Value, Failure> {
        let response = result.map_err(|error| {
            // The request URL carries the bot token. Drop it before anything
            // can inspect or display this error.
            let error = error.without_url();
            let class = crate::connection::transport_class(&error);
            Failure {
                status: if error.is_connect() || read_only {
                    "pending"
                } else {
                    "uncertain"
                },
                reason: if error.is_connect() {
                    "连接 Telegram 失败"
                } else {
                    "Telegram 回执未确认"
                }
                .into(),
                delay: 30.0,
                class,
                ..Default::default()
            }
        })?;
        let status = response.status().as_u16();
        let invalid = || Failure {
            status: if read_only { "pending" } else { "uncertain" },
            reason: format!("Telegram HTTP {status}: invalid response"),
            delay: 30.0,
            class: "invalid_response",
            http_status: Some(status),
            ..Default::default()
        };
        let value: Value = response.json().await.map_err(|_| {
            invalid_response(status, read_only);
            invalid()
        })?;
        if value["ok"] == true
            && value.get("result").is_some_and(|v| !v.is_null())
            && (200..300).contains(&status)
        {
            return Ok(value["result"].clone());
        }
        if value["ok"] != false || value["error_code"].as_u64().is_none() {
            invalid_response(status, read_only);
            return Err(invalid());
        }
        let code = value["error_code"].as_u64().unwrap_or(status as u64);
        // Telegram descriptions can contain request data. Persist only the code
        // and the fixed reason an edit was refused.
        Err(Failure {
            status: if code == 429 {
                "pending"
            } else if code >= 500 {
                if read_only { "pending" } else { "uncertain" }
            } else {
                "failed"
            },
            reason: format!("Telegram API {code}"),
            delay: if code == 429 {
                value["parameters"]["retry_after"]
                    .as_u64()
                    .filter(|value| *value <= 31_536_000)
                    .unwrap_or(30)
                    .max(1) as f64
            } else {
                30.0
            },
            class: crate::connection::api_class(code),
            http_status: Some(status),
            telegram_error_code: i64::try_from(code).ok(),
            edit_refusal: if code == 400 {
                edit_refusal(value["description"].as_str().unwrap_or(""))
            } else {
                ""
            },
        })
    }
    pub async fn call(
        &self,
        method: &str,
        value: &Value,
        read_only: bool,
    ) -> std::result::Result<Value, Failure> {
        self.response(
            self.http
                .post(format!("{}/bot{}/{method}", self.base, self.token))
                .json(value)
                .send()
                .await,
            read_only,
        )
        .await
    }
    pub async fn document(&self, chat: &str, payload: &Value) -> Result<Value> {
        let path =
            std::path::PathBuf::from(payload["path"].as_str().context("attachment missing")?);
        let config = self.config.clone();
        let expected = payload["sha256"].as_str().unwrap_or("").to_owned();
        let (bytes, name) = crate::blocking(move || {
            use std::io::Read;
            let mut file = config.attachment(&path)?;
            const LIMIT: u64 = 50 * 1024 * 1024;
            anyhow::ensure!(file.metadata()?.len() <= LIMIT, "attachment too large");
            let mut bytes = Vec::new();
            (&mut file).take(LIMIT + 1).read_to_end(&mut bytes)?;
            anyhow::ensure!(bytes.len() as u64 <= LIMIT, "attachment too large");
            anyhow::ensure!(
                crate::digest(&bytes) == expected,
                "attachment checksum mismatch"
            );
            let name = path
                .file_name()
                .context("invalid attachment")?
                .to_string_lossy()
                .into_owned();
            Ok((bytes, name))
        })
        .await?;
        let form = reqwest::multipart::Form::new()
            .text("chat_id", chat.to_owned())
            .text(
                "caption",
                payload["caption"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(1024)
                    .collect::<String>(),
            )
            .part(
                "document",
                reqwest::multipart::Part::bytes(bytes).file_name(name),
            );
        Ok(self
            .response(
                self.http
                    .post(format!("{}/bot{}/sendDocument", self.base, self.token))
                    .multipart(form)
                    .send()
                    .await,
                false,
            )
            .await?)
    }
    pub async fn download(&self, file_id: &str) -> Result<String> {
        let info = self
            .call("getFile", &json!({"file_id":file_id}), true)
            .await?;
        let path = info["file_path"].as_str().context("file unavailable")?;
        anyhow::ensure!(
            path.len() < 1024
                && !path.starts_with('/')
                && !path.contains("..")
                && path
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c)),
            "invalid download path"
        );
        anyhow::ensure!(
            info["file_size"].as_u64().unwrap_or(u64::MAX) <= 2_000_000,
            "document too large"
        );
        let mut response = self
            .http
            .get(format!("{}/file/bot{}/{path}", self.base, self.token))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("download unavailable"))?;
        anyhow::ensure!(response.status().is_success(), "download unavailable");
        let mut bytes = vec![];
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("download incomplete"))?
        {
            anyhow::ensure!(bytes.len() + chunk.len() <= 2_000_000, "document too large");
            bytes.extend_from_slice(&chunk);
        }
        String::from_utf8(bytes).context("document must contain UTF-8 text")
    }
}

/// Fixed class of a refused `editMessageText`; the description itself is never
/// kept. Empty means any other refusal.
fn edit_refusal(description: &str) -> &'static str {
    let reason = description
        .strip_prefix("Bad Request: ")
        .unwrap_or(description);
    if reason.starts_with("message is not modified") {
        "not_modified"
    } else if [
        "message to edit not found",
        "message can't be edited",
        "there is no text in the message to edit",
        "MESSAGE_ID_INVALID",
    ]
    .iter()
    .any(|known| reason.starts_with(known))
    {
        "not_found_or_uneditable"
    } else {
        ""
    }
}

/// Whether the sender no longer wants this notification delivered.
pub(crate) fn expired(payload: &Value, now: f64) -> bool {
    payload["expires_at"].as_f64().is_some_and(|at| at <= now)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
/// Split rendered text on UTF-16 boundaries, closing and reopening formatting.
pub fn chunks(text: &str) -> Vec<String> {
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    struct Split {
        parts: Vec<String>,
        buf: String,
        stack: Vec<(&'static str, String)>,
        count: usize,
    }
    impl Split {
        fn flush(&mut self) {
            if self.count == 0 {
                return;
            }
            let mut s = self.buf.clone();
            for (t, _) in self.stack.iter().rev() {
                s.push_str(&format!("</{t}>"))
            }
            self.parts.push(s);
            self.buf = self.stack.iter().map(|(_, s)| s.as_str()).collect();
            self.count = 0;
        }
        fn text(&mut self, s: &str) {
            for c in s.chars() {
                if self.count + c.len_utf16() > 3900 {
                    self.flush()
                }
                self.buf.push_str(&escape(&c.to_string()));
                self.count += c.len_utf16();
            }
        }
        fn open(&mut self, tag: &'static str, html: String) {
            self.buf.push_str(&html);
            self.stack.push((tag, html));
        }
        fn close(&mut self) {
            if let Some((t, _)) = self.stack.pop() {
                self.buf.push_str(&format!("</{t}>"))
            }
        }
    }
    let mut s = Split {
        parts: vec![],
        buf: String::new(),
        stack: vec![],
        count: 0,
    };
    let mut lists: Vec<Option<u64>> = vec![];
    for e in Parser::new(text) {
        match e {
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => s.text(&t),
            Event::Code(t) => {
                s.open("code", "<code>".into());
                s.text(&t);
                s.close()
            }
            Event::Start(Tag::Strong | Tag::Heading { .. }) => s.open("b", "<b>".into()),
            Event::Start(Tag::Emphasis) => s.open("i", "<i>".into()),
            Event::Start(Tag::Link { dest_url, .. }) => {
                s.open("a", format!("<a href=\"{}\">", escape(&dest_url)))
            }
            Event::Start(Tag::CodeBlock(_)) => s.open("pre", "<pre>".into()),
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Link) => s.close(),
            Event::End(TagEnd::Heading(_) | TagEnd::CodeBlock) => {
                s.close();
                s.text("\n")
            }
            Event::Start(Tag::List(n)) => lists.push(n),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
                s.text("\n")
            }
            Event::Start(Tag::Item) => {
                s.text(&"  ".repeat(lists.len().saturating_sub(1)));
                if let Some(Some(n)) = lists.last_mut() {
                    s.text(&format!("{n}. "));
                    *n += 1
                } else {
                    s.text("• ")
                }
            }
            Event::SoftBreak
            | Event::HardBreak
            | Event::Rule
            | Event::End(TagEnd::Paragraph | TagEnd::Item) => s.text("\n"),
            _ => {}
        }
    }
    s.flush();
    if s.parts.is_empty() {
        s.parts.push("（空消息）".into())
    }
    s.parts
}

fn valid_receipt(value: &Value, owner: &str) -> Result<()> {
    if !value["message_id"].as_i64().is_some_and(|id| id > 0)
        || value["chat"]["id"].as_i64().is_none()
        || numeric_id(&value["chat"]["id"]) != owner
    {
        return Err(invalid_receipt().into());
    }
    Ok(())
}

fn invalid_receipt() -> Failure {
    Failure {
        status: "uncertain",
        reason: "Telegram receipt invalid".into(),
        delay: 0.0,
        ..Default::default()
    }
}

pub async fn deliver(store: &Store, telegram: &Telegram, bot: &Bot, event: &Value) -> Result<f64> {
    let (_sender, mut stop) = watch::channel(false);
    deliver_with_stop(store, telegram, bot, event, &mut stop).await
}

#[derive(Debug)]
struct Deferred;
impl std::fmt::Display for Deferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("delivery completion deferred")
    }
}
impl std::error::Error for Deferred {}

fn interrupted() -> anyhow::Error {
    Failure {
        status: "uncertain",
        reason: "delivery interrupted before acknowledgement".into(),
        delay: 0.0,
        ..Default::default()
    }
    .into()
}

async fn write_with_stop(
    request: impl std::future::Future<Output = Result<Value>>,
    stop: &mut watch::Receiver<bool>,
) -> Result<Value> {
    tokio::pin!(request);
    tokio::select! {
        biased;
        result = &mut request => result,
        _ = stop.changed() => {
            // A response already arriving at shutdown can still establish a
            // receipt. Bound that drain; never issue a second network request.
            tokio::time::timeout(Duration::from_secs(1), &mut request)
                .await.unwrap_or_else(|_| Err(interrupted()))
        },
    }
}

/// Edits one delivered message; false means Telegram can no longer edit it.
/// Repeating an edit is harmless, so an unclear outcome is retried like a read.
async fn edit(
    telegram: &Telegram,
    target: &Value,
    text: &str,
    markup: &Value,
    stop: &mut watch::Receiver<bool>,
) -> Result<bool> {
    let mut data = json!({"chat_id":target["chat_id"],"message_id":target["message_id"],"text":text,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}});
    if !markup.is_null() {
        data["reply_markup"] = markup.clone();
    }
    let request = async { Ok(telegram.call("editMessageText", &data, true).await?) };
    match write_with_stop(request, stop).await {
        Ok(edited) => {
            valid_receipt(&edited, &numeric_id(&target["chat_id"]))?;
            if edited["message_id"] != target["message_id"] {
                return Err(invalid_receipt().into());
            }
            Ok(true)
        }
        Err(error) => match error.downcast_ref::<Failure>().map(|f| f.edit_refusal) {
            Some("not_modified") => Ok(true),
            Some("not_found_or_uneditable") => Ok(false),
            _ => Err(error),
        },
    }
}

async fn checkpoint(
    store: &Store,
    event: &Value,
    status: &str,
    receipt: Option<Value>,
    reason: &str,
    delay: f64,
    stop: &mut watch::Receiver<bool>,
) -> Result<()> {
    let record = crate::completion::Completion::delivery(event, status, receipt, reason, delay)?;
    match crate::completion::persist(store, record, stop).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(Deferred.into()),
        Err(error) => {
            // Never reinterpret a completion-write failure as a failed remote send.
            crate::errors::log("delivery-checkpoint", &error);
            Err(crate::errors::ReconcileRequired.into())
        }
    }
}

pub(crate) async fn deliver_with_stop(
    store: &Store,
    telegram: &Telegram,
    bot: &Bot,
    event: &Value,
    stop: &mut watch::Receiver<bool>,
) -> Result<f64> {
    // The row is already claimed `sending`; an interruption before the final
    // write leaves it for uncertain reconciliation, never a resend.
    let payload = &event["payload"];
    let mut editing = false;
    let result: Result<Value> = async {
        let check_expiry = || -> Result<()> {
            if expired(payload, crate::now()) {
                return Err(Failure { status: "suppressed", reason: "notification expired".into(), delay: 0.0, ..Default::default() }.into());
            }
            Ok(())
        };
        if *stop.borrow() {
            return Err(Failure { status: "pending", reason: "stopped before send".into(), delay: 0.0, ..Default::default() }.into());
        }
        check_expiry()?;
        match event["kind"].as_str().unwrap_or("") {
            "text" => {
                let mut receipt = event["receipt"].as_array().cloned().unwrap_or_default();
                let parts = chunks(payload["text"].as_str().unwrap_or(""));
                if receipt.len() == parts.len() {
                    checkpoint(store, event, "delivered", Some(json!(receipt)), "", 0.0, stop).await?;
                    return Ok(json!(receipt));
                }
                anyhow::ensure!(receipt.len() < parts.len(), "receipt exceeds message parts");
                let target = &event["edit_target"];
                if parts.len() == 1 && target["message_id"].is_i64() && numeric_id(&target["chat_id"]) == bot.owner {
                    editing = true;
                    if edit(telegram, target, &parts[0], &payload["reply_markup"], stop).await? {
                        let receipt = json!([{"message_id":target["message_id"],"chat_id":target["chat_id"]}]);
                        checkpoint(store, event, "delivered", Some(receipt.clone()), "", 0.0, stop).await?;
                        return Ok(receipt);
                    }
                    editing = false;
                }
                if payload["edit_only"] == true {
                    return Err(Failure { status: "suppressed", reason: "message can no longer be edited".into(), delay: 0.0, ..Default::default() }.into());
                }
                for (i,part) in parts.iter().enumerate().skip(receipt.len()) {
                    check_expiry()?;
                    let mut data=json!({"chat_id":bot.owner,"text":part,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}});
                    if i+1==parts.len() && !payload["reply_markup"].is_null(){data["reply_markup"]=payload["reply_markup"].clone()}
                    if i==0 && payload["reply_to_message_id"].is_number(){data["reply_parameters"]=json!({"message_id":payload["reply_to_message_id"],"allow_sending_without_reply":true})}
                    if *stop.borrow() { return Err(interrupted()); }
                    let sent = write_with_stop(async { Ok(telegram.call("sendMessage", &data, false).await?) }, stop).await?;
                    valid_receipt(&sent, &bot.owner)?;
                    receipt.push(json!({"message_id":sent["message_id"],"chat_id":sent["chat"]["id"]}));
                    let status = if i + 1 == parts.len() { "delivered" } else { "sending" };
                    checkpoint(store, event, status, Some(json!(receipt)), "", 0.0, stop).await?;
                    if i + 1 < parts.len() {
                        tokio::select! {
                            _ = stop.changed() => return Err(interrupted()),
                            _ = tokio::time::sleep(Duration::from_millis(1100)) => {},
                        }
                    }
                }
                Ok(json!(receipt))
            },
            "document" => {
                let sent = write_with_stop(telegram.document(&bot.owner, payload), stop).await?;
                valid_receipt(&sent, &bot.owner)?;
                Ok(json!({"message_id":sent["message_id"],"chat_id":sent["chat"]["id"],"document":sent["document"]}))
            },
            "bark" => write_with_stop(async {
                match tokio::time::timeout(Duration::from_secs(60), crate::bark::send(payload)).await {
                    Ok(result) => result,
                    Err(_) => Err(Failure { status:"uncertain", reason:"Bark total deadline exceeded; reconcile before retry".into(), delay:0.0, ..Default::default() }.into()),
                }
            }, stop).await,
            _=>anyhow::bail!("unsupported delivery kind")
        }
    }.await;
    match result {
        Ok(receipt) => {
            if event["kind"] != "text" {
                let result =
                    checkpoint(store, event, "delivered", Some(receipt), "", 0.0, stop).await;
                if let Err(error) = result
                    && !error.is::<Deferred>()
                {
                    return Err(error);
                }
            }
            Ok(1.1)
        }
        Err(error) => {
            if error.is::<Deferred>() {
                return Ok(1.1);
            }
            if error.is::<crate::errors::ReconcileRequired>() {
                return Err(error);
            }
            let failure = error.downcast_ref::<Failure>();
            let status = match failure.map(|f| f.status).unwrap_or("failed") {
                "uncertain" if editing => "pending",
                status => status,
            };
            let reason = failure
                .map(|f| f.reason.as_str())
                .unwrap_or("delivery validation failed");
            let mut delay = failure.map(|f| f.delay).unwrap_or(0.0);
            if status == "pending" {
                let attempts = event["attempts"]
                    .as_u64()
                    .unwrap_or(1)
                    .saturating_sub(1)
                    .min(4);
                delay = delay.max((30.0 * 2_f64.powi(attempts as i32)).min(300.0));
            }
            let result = checkpoint(store, event, status, None, reason, delay, stop).await;
            if let Err(error) = result
                && !error.is::<Deferred>()
            {
                return Err(error);
            }
            // One edit Telegram keeps failing must not hold back other messages.
            let limited = failure.is_some_and(|f| f.class == "rate_limited");
            Ok(if status == "pending" && (!editing || limited) {
                delay.max(1.1)
            } else {
                1.1
            })
        }
    }
}

#[cfg(test)]
mod stability_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn receipt_is_retained_while_database_is_locked() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let temporary = tempfile::tempdir().unwrap();
        let store = Store::new(&temporary.path().join("state.sqlite3")).unwrap();
        store
            .submit(
                "fixture",
                &json!({"id":"receipt-fixture","kind":"text","payload":{"text":"fixture"}}),
                "fixture",
            )
            .unwrap();
        let event = store.claim("fixture").unwrap().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let blocked = store.connect().unwrap();
        blocked.execute_batch("BEGIN IMMEDIATE").unwrap();
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = [0; 8192];
            assert!(connection.read(&mut request).await.unwrap() > 0);
            let body = r#"{"ok":true,"result":{"message_id":7,"chat":{"id":101}}}"#;
            connection
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            // A repeated HTTP send would be accepted here and fail the regression.
            assert!(
                tokio::time::timeout(Duration::from_millis(1300), listener.accept())
                    .await
                    .is_err()
            );
        });
        let client = Telegram {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            token: "fixture".into(),
            base: format!("http://{address}"),
            config: Config::new(Default::default()),
        };
        let bot = Bot {
            require_start: false,
            owner: "101".into(),
            credential: "fixture".into(),
            username: String::new(),
            enabled: true,
            menus: vec![],
        };
        let sending_store = store.clone();
        let send =
            tokio::spawn(async move { deliver(&sending_store, &client, &bot, &event).await });
        tokio::time::sleep(Duration::from_millis(900)).await;
        assert!(!send.is_finished());
        blocked.execute_batch("ROLLBACK").unwrap();
        send.await.unwrap().unwrap();
        server.await.unwrap();
        let result = store.event("receipt-fixture").unwrap();
        assert_eq!(result["status"], "delivered");
        assert_eq!(result["receipt"][0]["message_id"], 7);
        assert_eq!(result["attempts"], 1);
    }
}

#[cfg(test)]
mod classification_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const TOKEN: &str = "123456:SECRET-fixture-token";

    fn client(base: String, timeout: Duration) -> Telegram {
        Telegram {
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(timeout)
                .build()
                .unwrap(),
            token: TOKEN.into(),
            base,
            config: Config::new(Default::default()),
        }
    }

    async fn respond(status: &str, body: &str) -> Failure {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = [0; 8192];
            let _ = connection.read(&mut request).await.unwrap();
            connection.write_all(response.as_bytes()).await.unwrap();
        });
        let failure = client(format!("http://{address}"), Duration::from_secs(4))
            .call("getUpdates", &json!({}), true)
            .await
            .unwrap_err();
        server.await.unwrap();
        failure
    }

    fn assert_redacted(failure: &Failure) {
        let text = format!("{failure:?} {failure}");
        assert!(!text.contains("SECRET"), "{text}");
        assert!(!text.contains("127.0.0.1"), "{text}");
        assert!(crate::connection::CLASSES.contains(&failure.class));
    }

    #[tokio::test]
    async fn api_errors_are_classified() {
        let failure = respond(
            "502 Bad Gateway",
            r#"{"ok":false,"error_code":502,"description":"Bad Gateway"}"#,
        )
        .await;
        assert_eq!(
            (
                failure.class,
                failure.http_status,
                failure.telegram_error_code
            ),
            ("http_status", Some(502), Some(502))
        );
        assert_eq!(failure.status, "pending");
        assert_eq!(failure.reason, "Telegram API 502");
        assert_redacted(&failure);
        let failure = respond("502 Bad Gateway", "<html>bad gateway</html>").await;
        assert_eq!(
            (
                failure.class,
                failure.http_status,
                failure.telegram_error_code
            ),
            ("invalid_response", Some(502), None)
        );
        assert_redacted(&failure);
        let failure = respond(
            "401 Unauthorized",
            r#"{"ok":false,"error_code":401,"description":"Unauthorized"}"#,
        )
        .await;
        assert_eq!(failure.class, "unauthorized");
        assert_eq!(failure.status, "failed");
        let failure = respond(
            "409 Conflict",
            r#"{"ok":false,"error_code":409,"description":"Conflict"}"#,
        )
        .await;
        assert_eq!(failure.class, "conflict");
        let failure = respond(
            "429 Too Many Requests",
            r#"{"ok":false,"error_code":429,"parameters":{"retry_after":7}}"#,
        )
        .await;
        assert_eq!(failure.class, "rate_limited");
        assert_eq!(failure.delay, 7.0);
        assert_redacted(&failure);
    }

    #[tokio::test]
    async fn transport_errors_are_classified_without_the_token() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let failure = client(format!("http://{address}"), Duration::from_secs(2))
            .call("getUpdates", &json!({}), true)
            .await
            .unwrap_err();
        assert_eq!(failure.class, "connect");
        assert_eq!(failure.status, "pending");
        assert_redacted(&failure);

        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = silent.local_addr().unwrap();
        let hold = tokio::spawn(async move {
            let (connection, _) = silent.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(connection);
        });
        let failure = client(format!("http://{address}"), Duration::from_millis(300))
            .call("sendMessage", &json!({}), false)
            .await
            .unwrap_err();
        assert_eq!(failure.class, "timeout");
        assert_eq!(failure.status, "uncertain");
        assert_redacted(&failure);
        hold.abort();
    }
}
