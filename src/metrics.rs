//! What a collector such as Prometheus reads, in its text format. All of it is
//! counted in memory since the start, for this instance: a scrape asks the
//! database nothing. The labels are ids and words of torii's own, so there are
//! only so many, and none tells who uses it or for what.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::net::SocketAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::attempts::Ended;
use crate::refusals::Reason;
use crate::server::{self, Bounds};
use crate::ui::loopback_host;
use crate::{AppState, Gateway};

const FORMAT: &str = "text/plain; version=0.0.4; charset=utf-8";
const BOUNDS: Bounds = Bounds {
    port: "metrics",
    connections: 16,
    head: Duration::from_secs(60),
    unread: Duration::from_secs(30),
};

const LEFT: &str = "left";
const CLASSES: [&str; 6] = ["1xx", "2xx", "3xx", "4xx", "5xx", LEFT];

/// The requests that have ended, by provider and class of status.
#[derive(Default)]
pub struct Requests(Mutex<BTreeMap<(Option<String>, &'static str), u64>>);

impl Requests {
    /// `provider` is a configured one, or `None`; `status` is `None` when the
    /// caller left before there was one.
    pub(crate) fn ended(&self, provider: Option<&str>, status: Option<u16>) {
        let class = match status {
            None => LEFT,
            Some(100..200) => "1xx",
            Some(200..300) => "2xx",
            Some(300..400) => "3xx",
            Some(400..500) => "4xx",
            Some(_) => "5xx",
        };
        // Nothing that holds it can leave a count half changed.
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let of = (provider.map(str::to_string), class);
        *counts.entry(of).or_default() += 1;
    }

    fn counts(&self) -> BTreeMap<(Option<String>, &'static str), u64> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Opens the port. One that cannot be opened is logged, and the gateway serves
/// without it.
pub(crate) async fn open(listen: Option<SocketAddr>) -> Option<TcpListener> {
    let listen = listen?;
    let listener = match TcpListener::bind(listen).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(address = %listen, %error, "cannot open the metrics; serving without");
            return None;
        }
    };
    let address = listener.local_addr().unwrap_or(listen);
    if !address.ip().is_loopback() {
        tracing::warn!("the metrics can be read from other machines, without a key");
    }
    tracing::info!(%address, "metrics open");
    Some(listener)
}

/// Serves the port, if it is open, for as long as the callers' port is served.
pub(crate) async fn serve(
    listener: Option<TcpListener>,
    gateway: Gateway,
    stopped: watch::Receiver<bool>,
    expired: watch::Receiver<bool>,
) {
    let Some(listener) = listener else {
        return;
    };
    // A port for this machine only has no business with another name: a page of
    // another site could have made it lead here.
    let alone = listener.local_addr().is_ok_and(|at| at.ip().is_loopback());
    let guard = move |request: Request, next: Next| async move {
        match alone && loopback_host(request.headers()).is_none() {
            true => StatusCode::FORBIDDEN.into_response(),
            false => next.run(request).await,
        }
    };
    let app = Router::new()
        .route("/metrics", get(page))
        .layer(middleware::from_fn(guard))
        .with_state(gateway);
    server::run(
        listener,
        move |_| app.clone(),
        stopped,
        expired,
        Some(BOUNDS),
    )
    .await;
}

async fn page(State(state): State<AppState>) -> impl IntoResponse {
    ([(CONTENT_TYPE, FORMAT)], text(&state))
}

/// The page as it is now.
pub fn text(state: &AppState) -> String {
    let mut page = Page::default();
    page.family(
        "torii_build_info",
        "gauge",
        "The version that runs; always 1.",
    );
    page.sample("torii_build_info", &[("version", crate::VERSION)], 1);
    page.family(
        "process_start_time_seconds",
        "gauge",
        "When the counting began, in seconds since 1970.",
    );
    let started = state.attempts.started();
    let started = started.duration_since(UNIX_EPOCH).unwrap_or_default();
    page.sample("process_start_time_seconds", &[], started.as_secs());

    let name = "torii_requests_total";
    page.family(
        name,
        "counter",
        "Requests that have ended, by the class of their status; `left` when the caller left \
         before there was one. No provider when none of that name is configured.",
    );
    // All from the start, as a collector sees no rise in what was not there.
    let configured = state.config.providers.keys();
    let mut counts: BTreeMap<_, u64> = configured
        .flat_map(|id| CLASSES.map(|class| ((Some(id.clone()), class), 0)))
        .collect();
    counts.extend(state.requests.counts());
    for ((provider, status), count) in counts {
        let provider = provider.unwrap_or_default();
        page.sample(name, &[("provider", &provider), ("status", status)], count);
    }
    attempts(&mut page, state);

    let name = "torii_refusals_total";
    page.family(
        name,
        "counter",
        "Requests that torii refused itself, by reason.",
    );
    for (reason, count) in Reason::ALL.into_iter().zip(state.refusals.since_start()) {
        page.sample(name, &[("reason", reason.name())], count);
    }
    for (name, help, value) in [
        (
            "torii_requests_under_way",
            "Requests that were accepted and whose reply has not ended.",
            state.load.all_under_way(),
        ),
        (
            "torii_body_memory_bytes",
            "Memory taken by request bodies that are kept for another attempt.",
            state.load.body_bytes(),
        ),
        (
            "torii_usage_rows_waiting",
            "Usage rows that wait to be stored in the database.",
            state.store.unstored_rows(),
        ),
    ] {
        page.family(name, "gauge", help);
        page.sample(name, &[], value);
    }
    page.0
}

/// What belongs to an account, by its id: its name may say whose it is.
fn attempts(page: &mut Page, state: &AppState) {
    let accounts: Vec<(String, String, i64, Ended)> = state
        .attempts
        .since_start()
        .into_iter()
        .map(|((provider, id), ended)| (provider, id.to_string(), id, ended))
        .collect();
    let name = "torii_attempts_total";
    page.family(
        name,
        "counter",
        "Requests sent to an account, by what came of them, as in `torii health`.",
    );
    for (provider, account, _, ended) in &accounts {
        for (came, count) in ended.came() {
            let labels = [
                ("provider", provider.as_str()),
                ("account_id", account),
                ("came", came.name()),
            ];
            page.sample(name, &labels, count);
        }
    }
    page.family(
        "torii_reply_start_seconds",
        "histogram",
        "Time until the status and headers of a good reply.",
    );
    for (provider, account, _, ended) in &accounts {
        let of = [
            ("provider", provider.as_str()),
            ("account_id", account.as_str()),
        ];
        let mut sum = 0;
        for (seconds, count) in ended.steps() {
            sum += count;
            let le = seconds.map_or("+Inf".to_string(), |seconds| seconds.to_string());
            let labels = [of[0], of[1], ("le", le.as_str())];
            page.sample("torii_reply_start_seconds_bucket", &labels, sum);
        }
        page.sample("torii_reply_start_seconds_sum", &of, ended.seconds());
        page.sample("torii_reply_start_seconds_count", &of, sum);
    }
    let name = "torii_account_resting";
    page.family(
        name,
        "gauge",
        "1 while an account rests after a failure. Of accounts tried since the start.",
    );
    for (provider, account, id, _) in &accounts {
        let rests = state.pool.cooling_until(*id).is_some();
        let labels = [("provider", provider.as_str()), ("account_id", account)];
        page.sample(name, &labels, u8::from(rests));
    }
}

#[derive(Default)]
struct Page(String);

impl Page {
    fn family(&mut self, name: &str, kind: &str, help: &str) {
        // Writing to a string cannot fail.
        let _ = writeln!(self.0, "# HELP {name} {help}\n# TYPE {name} {kind}");
    }

    /// The values of labels are ids and words that need no escaping.
    fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: impl std::fmt::Display) {
        let labels: Vec<String> = labels
            .iter()
            .map(|(name, value)| format!("{name}=\"{value}\""))
            .collect();
        let labels = match labels.is_empty() {
            true => String::new(),
            false => format!("{{{}}}", labels.join(",")),
        };
        let _ = writeln!(self.0, "{name}{labels} {value}");
    }
}
