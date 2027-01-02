//! A signed-in browser, the data it looks at, and how a page is read.

use std::time::Duration;

use torii::clock::Clock;
use torii::limits::parse_rule;
use torii::store::LedgerRow;
use torii::usage::Usage;
use torii::wire::Wire;

use crate::common::ui::*;

/// Nothing is sent to these; `spare` has no account.
pub const PROVIDERS: &str = "
[providers.prov]
base_url = \"http://127.0.0.1:1\"
[providers.spare]
base_url = \"http://127.0.0.1:1\"
";

pub const DAY: Duration = Duration::from_secs(86_400);

pub struct Browser {
    pub ui: Ui,
    pub session: Signed,
}

impl Browser {
    pub async fn open() -> Browser {
        let ui = Ui::over(PROVIDERS).await;
        let session = ui.sign_in().await;
        Browser { ui, session }
    }

    /// The page at `page`, which is relative to the session's path.
    pub async fn get(&self, page: &str) -> Reply {
        let target = format!("{}{page}", self.session.path);
        self.ui.get(&target, Some(&self.session.cookie)).await
    }

    pub async fn page(&self, page: &str) -> String {
        let reply = self.get(page).await;
        assert_eq!(reply.status, 200, "{page}: {}", reply.body);
        reply.body
    }

    pub async fn project(&self, name: &str, limits: &[&str]) {
        let rules: Vec<_> = limits
            .iter()
            .map(|text| parse_rule(text).unwrap())
            .collect();
        let store = &self.ui.gateway.store;
        store.create_project(name, None, &rules).await.unwrap();
    }

    /// Returns the key's id.
    pub async fn key(&self, project: &str, label: &str, limits: &[&str]) -> i64 {
        let rules: Vec<_> = limits
            .iter()
            .map(|text| parse_rule(text).unwrap())
            .collect();
        let store = &self.ui.gateway.store;
        let made = store.create_key_in(project, label, None, &rules).await;
        made.unwrap().0.id
    }

    /// Stores `count` requests like `row`.
    pub async fn record(&self, count: u64, row: LedgerRow) {
        let store = &self.ui.gateway.store;
        for _ in 0..count {
            store.record(row.clone());
        }
        assert!(store.flush(Duration::from_secs(30)).await);
    }

    /// An answered request of the key, `ago`, with no counts and no cost.
    pub fn row(&self, key_id: i64, ago: Duration) -> LedgerRow {
        LedgerRow {
            at: self.ui.gateway.clock.now() - ago,
            key_id,
            project_id: 0,
            tag: None,
            provider: "prov".to_string(),
            account_id: None,
            wire: Wire::AnthropicMessages,
            model: Some("small".to_string()),
            status: 200,
            latency_ms: 5,
            completed: true,
            usage: Usage::default(),
            cost_usd: None,
            billable: false,
            provider_request_id: None,
        }
    }
}

/// One that may cost money.
pub fn billed(row: LedgerRow) -> LedgerRow {
    LedgerRow {
        billable: true,
        ..row
    }
}

/// A request just made, with `tokens` of input and the cost if it had a price.
pub fn used(mut row: LedgerRow, tokens: u64, cost_usd: Option<f64>) -> LedgerRow {
    row.usage.input = Some(tokens);
    row.cost_usd = cost_usd;
    row
}

/// What a reader sees: no tags, and single spaces.
pub fn text(html: &str) -> String {
    let mut seen = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => {
                tag = false;
                seen.push(' ');
            }
            c if !tag => seen.push(c),
            _ => {}
        }
    }
    seen.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first part of the page from `start` to the next `end`.
pub fn between<'a>(body: &'a str, start: &str, end: &str) -> &'a str {
    let at = body.find(start);
    let rest = &body[at.unwrap_or_else(|| panic!("no {start} in {body}"))..];
    &rest[..rest.find(end).expect(end)]
}

/// The text of the table row headed `name`.
pub fn row_of(body: &str, name: &str) -> String {
    let rows = body
        .split("<tr")
        .map(|row| row.split("</tr>").next().unwrap())
        // The last cell holds links and buttons, not what the row says.
        .map(|row| row.split("<td class=\"actions\"").next().unwrap());
    let headed = rows.filter(|row| row.contains("scope=\"row\""));
    let found: Vec<String> = headed
        .map(|row| text(&format!("<tr{row}")))
        .filter(|row| row.split(' ').next() == Some(name))
        .collect();
    assert_eq!(found.len(), 1, "rows of {name}: {found:?} in {body}");
    found[0].clone()
}

/// The text of the side list's projects.
pub fn side(body: &str) -> String {
    text(between(body, "<nav aria-label=\"Projects\"", "</nav>"))
}
