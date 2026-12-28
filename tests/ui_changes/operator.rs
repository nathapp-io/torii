//! A signed-in operator who sends forms, the admin API to look at what they
//! did, and the log.

use std::io::Write;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use torii::admin::client::Client;
use tracing::subscriber::NoSubscriber;

use crate::common::ui::*;

/// Nothing is sent to these.
pub const PROVIDERS: &str = "
[providers.prov]
base_url = \"http://127.0.0.1:1\"
[providers.spare]
base_url = \"http://127.0.0.1:1\"
";

pub struct Operator {
    pub ui: Ui,
    pub session: Signed,
}

/// The fields of a form, as a browser encodes them.
pub fn encode(fields: &[(&str, &str)]) -> String {
    let mut body = url::form_urlencoded::Serializer::new(String::new());
    body.extend_pairs(fields);
    body.finish()
}

impl Operator {
    pub async fn open() -> Operator {
        Operator::over(PROVIDERS).await
    }

    pub async fn over(providers_toml: &str) -> Operator {
        let ui = Ui::over(providers_toml).await;
        let session = ui.sign_in().await;
        Operator { ui, session }
    }

    pub async fn get(&self, page: &str) -> Reply {
        let target = format!("{}{page}", self.session.path);
        self.ui.get(&target, Some(&self.session.cookie)).await
    }

    pub async fn page(&self, page: &str) -> String {
        let reply = self.get(page).await;
        assert_eq!(reply.status, 200, "{page}: {}", reply.body);
        reply.body
    }

    /// A token from a page, as the forms of that page carry it.
    pub async fn token(&self, page: &str) -> String {
        token_of(&self.get(page).await.body)
    }

    /// Posts `fields` to `action` with `token`.
    pub async fn send(&self, action: &str, token: &str, fields: &[(&str, &str)]) -> Reply {
        let target = format!("{}{action}", self.session.path);
        let mut all = vec![("token", token)];
        all.extend_from_slice(fields);
        let cookie = Some(self.session.cookie.as_str());
        self.ui.post(&target, cookie, &encode(&all)).await
    }

    /// `send` with a token of a page fetched for it, and with what else the
    /// form of the page holds: the project's id, and what it showed.
    pub async fn post(&self, action: &str, fields: &[(&str, &str)]) -> Reply {
        let token = self.token("").await;
        let id = self.project_of(action).await;
        let mut all = fields.to_vec();
        all.extend(id.as_deref().map(|id| ("project_id", id)));
        let seen = self.seen_on(action, fields).await;
        all.extend(seen.as_deref().map(|seen| ("seen", seen)));
        self.send(action, &token, &all).await
    }

    async fn project_of(&self, action: &str) -> Option<String> {
        let (name, _) = action.strip_prefix("projects/")?.split_once('/')?;
        let found = self.find("projects", "name", name).await?;
        Some(found["id"].to_string())
    }

    /// What the edit form that `fields` belong to says it showed.
    async fn seen_on(&self, action: &str, fields: &[(&str, &str)]) -> Option<String> {
        let (_, part) = fields.iter().find(|(name, _)| *name == "part")?;
        let reply = self.get(action).await;
        (reply.status == 200).then(|| seen_of(&reply.body, part))
    }

    /// The id of a project, as the forms send it.
    pub async fn project_id(&self, name: &str) -> String {
        let found = self.find("projects", "name", name).await.unwrap();
        found["id"].to_string()
    }

    /// Where a change that worked leads, relative to the session's path.
    pub fn led_to(&self, reply: &Reply) -> String {
        assert_eq!(reply.status, 303, "{}", reply.body);
        let location = reply.header("location").expect("no location");
        location
            .strip_prefix(&self.session.path)
            .expect(location)
            .to_string()
    }

    fn client(&self) -> Client {
        Client::connect_to(&self.ui.gateway.home.path().join("admin.sock")).unwrap()
    }

    pub async fn listed(&self, what: &str) -> Vec<Value> {
        let Ok(listed) = self.client().get(&format!("/{what}")).await else {
            panic!("no listing of {what}");
        };
        listed
    }

    /// The entry of a listing whose `field` is `value`.
    pub async fn find(&self, what: &str, field: &str, value: &str) -> Option<Value> {
        let listed = self.listed(what).await;
        listed.into_iter().find(|entry| entry[field] == value)
    }

    pub async fn everything(&self) -> [Vec<Value>; 3] {
        [
            self.listed("keys").await,
            self.listed("projects").await,
            self.listed("accounts").await,
        ]
    }

    /// What the admin API, and so the command line, says to a request.
    pub async fn refusal(&self, method: &str, target: &str, body: Value) -> String {
        let method = method.parse().unwrap();
        let sent = self.client().send::<Value>(method, target, &body).await;
        match sent {
            Err(torii::admin::client::ClientError::Refused(message)) => message,
            other => panic!("not refused: {other:?}"),
        }
    }

    pub async fn project(&self, name: &str) {
        let store = &self.ui.gateway.store;
        store.create_project(name, None, &[]).await.unwrap();
    }

    /// Returns the key's id.
    pub async fn key(&self, project: &str, label: &str, providers: Option<&[&str]>) -> i64 {
        let providers: Option<Vec<String>> =
            providers.map(|list| list.iter().map(|name| name.to_string()).collect());
        let store = &self.ui.gateway.store;
        let made = store.create_key_in(project, label, providers.as_deref(), &[]);
        made.await.unwrap().0.id
    }

    pub async fn account(&self, provider: &str, name: &str) -> i64 {
        let secret = format!("secret-of-{name}");
        self.ui.gateway.account(provider, name, &secret).await;
        let entry = self.find("accounts", "name", name).await.unwrap();
        entry["id"].as_i64().unwrap()
    }

    pub async fn names(&self) -> Vec<String> {
        let listed = self.listed("accounts").await;
        let names = listed.iter().map(|a| a["name"].as_str().unwrap());
        names.map(String::from).collect()
    }
}

pub fn token_of(body: &str) -> String {
    let (_, rest) = body
        .split_once("name=\"token\" value=\"")
        .unwrap_or_else(|| panic!("no form in {body}"));
    rest.split('"').next().unwrap().to_string()
}

/// What the form for `part` of an edit page says it showed.
pub fn seen_of(body: &str, part: &str) -> String {
    let marker = format!("name=\"part\" value=\"{part}\"");
    let (before, after) = body.split_once(&marker).expect(&marker);
    let start = before.rfind("<form").unwrap();
    let form = [&before[start..], between(after, "", "</form>")].concat();
    let (_, rest) = form.split_once("name=\"seen\" value=\"").expect("no seen");
    rest.split('"').next().unwrap().to_string()
}

/// The key a page shows, from its readonly field.
pub fn key_of(body: &str) -> String {
    let (_, rest) = body.split_once("<textarea").expect("no key field");
    let (attributes, rest) = rest.split_once('>').unwrap();
    assert!(attributes.contains("readonly"), "{attributes}");
    rest.split("</textarea>").next().unwrap().to_string()
}

/// The first part of the page from `start` to the next `end`.
pub fn between<'a>(body: &'a str, start: &str, end: &str) -> &'a str {
    let at = body.find(start);
    let rest = &body[at.unwrap_or_else(|| panic!("no {start} in {body}"))..];
    &rest[..rest.find(end).expect(end)]
}

/// The page without its side list.
pub fn main_of(body: &str) -> &str {
    between(body, "<main", "</main>")
}

/// The tag of the input or option that holds `part`.
pub fn tag_with<'a>(body: &'a str, part: &str) -> &'a str {
    let at = body
        .find(part)
        .unwrap_or_else(|| panic!("no {part} in {body}"));
    let start = body[..at].rfind('<').unwrap();
    &body[start..at + body[at..].find('>').unwrap()]
}

#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Captured {
    pub fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    /// The lines of changes asked for in the web UI.
    pub fn changes(&self) -> Vec<String> {
        let text = self.text();
        let lines = text.lines().filter(|line| line.contains("by=\"ui\""));
        lines.map(String::from).collect()
    }
}

/// Captures what this thread logs until the guard is dropped.
pub fn capture() -> (Captured, impl Sized) {
    // Only this thread is captured; the test runtime runs everything on it.
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    // With a single scoped subscriber, a log site first reached by another
    // test's thread could be cached as disabled; a second one prevents that.
    let second = tracing::Dispatch::new(NoSubscriber::default());
    let guard = tracing::subscriber::set_default(subscriber);
    (captured, (guard, second))
}
