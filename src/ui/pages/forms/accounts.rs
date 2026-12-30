//! Stopping, waking, deleting and ordering provider accounts.

use axum::extract::State;
use axum::response::Response;

use super::{Context, Named, Question, Refusal, Sent, UNCHANGED, id, is_gone, named};
use crate::admin::{self, AccountInfo, ApiError, BY_UI};
use crate::ui::App;
use crate::ui::pages::layout::Current;
use crate::ui::signed_in::{Form, SignedIn};

const BACK: &str = "accounts";

/// The accounts as stored now, and where the one asked for is among them.
struct Found {
    ctx: Context,
    accounts: Vec<AccountInfo>,
    at: usize,
}

impl Found {
    async fn of(ctx: Context, path: Named) -> Result<Found, Response> {
        let accounts = match admin::accounts(&ctx.listed.state).await {
            Ok(accounts) => accounts,
            Err(error) => return Err(ctx.not_done(Refusal::of(&error), BACK).await),
        };
        let id = named(path).as_deref().and_then(id);
        match accounts.iter().position(|account| Some(account.id) == id) {
            Some(at) => Ok(Found { ctx, accounts, at }),
            None => Err(ctx.gone("account").await),
        }
    }

    fn account(&self) -> &AccountInfo {
        &self.accounts[self.at]
    }

    async fn done(&self, done: Result<(), ApiError>, notices: Vec<String>) -> Response {
        match done {
            Ok(()) => self.ctx.led_to(BACK, notices),
            Err(error) if is_gone(&error, "account") => self.ctx.gone("account").await,
            Err(error) => self.ctx.not_done(Refusal::of(&error), BACK).await,
        }
    }
}

/// The account asked about, as it is stored now.
async fn asking(signed: SignedIn, app: App, path: Named) -> Result<Found, Response> {
    let ctx = Context::read(signed, app).await?;
    Found::of(ctx, path).await
}

pub(super) async fn ask_disable(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    let found = match asking(s, app, path).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let account = found.account();
    let question = Question {
        title: format!("Disable the account {}?", account.name),
        lines: vec![
            format!("It is an account of the provider {}.", account.provider),
            "torii will send no requests to this account until it is enabled again.".to_string(),
        ],
        button: Some("Disable the account"),
        project: None,
        action: format!("accounts/{}/disable", account.id),
        back: BACK.to_string(),
    };
    found.ctx.ask(Current::Accounts, question, None).await
}

/// Deleting is not undone by torii, and the secret is the operator's to
/// revoke, so both are said before the account goes.
pub(super) async fn ask_delete(s: SignedIn, State(app): State<App>, path: Named) -> Response {
    let found = match asking(s, app, path).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let account = found.account();
    let question = Question {
        title: format!("Delete the account {}?", account.name),
        lines: vec![
            format!("It is an account of the provider {}.", account.provider),
            "This cannot be undone. Its usage stays in the reports.".to_string(),
            "Its key or sign-in stays valid at the provider until you revoke it there.".to_string(),
        ],
        button: Some("Delete the account"),
        project: None,
        action: format!("accounts/{}/delete", account.id),
        back: BACK.to_string(),
    };
    found.ctx.ask(Current::Accounts, question, None).await
}

/// A form that was sent, and the account it is about.
async fn sent_for(signed: SignedIn, app: App, path: Named) -> Result<Found, Response> {
    let ctx = Context::change(signed, app).await?;
    Found::of(ctx, path).await
}

pub(super) async fn disable(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    let found = match sent_for(s, app, path).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let state = &found.ctx.listed.state;
    let done = admin::disable_account(state, found.account().id, BY_UI).await;
    let said = format!("The account {} is disabled.", found.account().name);
    found.done(done, vec![said]).await
}

/// The account goes, whether or not it is enabled, and whether or not its
/// provider is still in the config.
pub(super) async fn delete(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    let found = match sent_for(s, app, path).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let state = &found.ctx.listed.state;
    let done = admin::delete_account(state, found.account().id, BY_UI).await;
    let said = format!("The account {} is deleted.", found.account().name);
    found.done(done, vec![said]).await
}

pub(super) async fn enable(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    let found = match sent_for(s, app, path).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let account = found.account();
    let state = &found.ctx.listed.state;
    let done = admin::enable_account(state, account.id, BY_UI).await;
    let said = format!(
        "The account {} is enabled. Any rest it had is over.",
        account.name
    );
    found.done(done, vec![said]).await
}

/// Changes places with the account before it, or after it, of the order as it
/// is stored now.
async fn step(signed: SignedIn, app: App, path: Named, down: bool) -> Response {
    let found = match sent_for(signed, app, path).await {
        Ok(found) => found,
        Err(refused) => return refused,
    };
    let account = found.account();
    let of_provider = found.accounts.iter();
    let of_provider = of_provider.filter(|other| other.provider == account.provider);
    let mut names: Vec<String> = Vec::new();
    let mut at = 0;
    for other in of_provider {
        if other.id == account.id {
            at = names.len();
        }
        names.push(other.name.clone());
    }
    let to = match down {
        true => Some(at + 1).filter(|to| *to < names.len()),
        false => at.checked_sub(1),
    };
    let Some(to) = to else {
        return found.ctx.led_to(BACK, vec![UNCHANGED.to_string()]);
    };
    names.swap(at, to);
    let state = &found.ctx.listed.state;
    let done = admin::order_accounts(state, &account.provider, &names, BY_UI).await;
    let way = if down { "down" } else { "up" };
    let said = format!("The account {} is moved {way}.", account.name);
    found.done(done, vec![said]).await
}

pub(super) async fn up(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    step(s, app, path, false).await
}

pub(super) async fn down(
    s: SignedIn,
    State(app): State<App>,
    path: Named,
    Form(_): Form<Sent>,
) -> Response {
    step(s, app, path, true).await
}
