//! Why the pool gave no connection. The pool goes on trying a server that does
//! not take one and then says only that it waited, so one attempt of our own
//! asks the server.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use sqlx::ConnectOptions;
use sqlx::postgres::PgPool;
use tokio::sync::watch;
use tokio::time::timeout;

use super::pool::{Retired, usable};
use crate::store::{Cause, StoreError};

type Answer = watch::Receiver<Option<Arc<sqlx::Error>>>;

/// The last attempt. Only one runs at a time, shared by those who ask while it
/// does, so that a server short of connections is not pressed further.
#[derive(Clone, Default)]
pub(super) struct Why {
    last: Arc<Mutex<Option<Answer>>>,
    /// The pool's, told when the server takes no writes.
    retired: Retired,
}

impl Why {
    pub(super) fn new(retired: Retired) -> Why {
        Why {
            retired,
            ..Why::default()
        }
    }

    pub(super) async fn ask(&self, pool: &PgPool, within: Duration) -> StoreError {
        match self.attempt(pool, within).wait_for(Option::is_some).await {
            Ok(found) => match found.clone() {
                Some(error) => error.into(),
                None => StoreError::Unavailable(Cause::Other),
            },
            // The attempt ended without an answer.
            Err(_) => StoreError::Unavailable(Cause::Other),
        }
    }

    /// Whether the last attempt has ended with an answer.
    #[cfg(test)]
    pub(super) fn answered(&self) -> bool {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.as_ref()
            .is_some_and(|answer| answer.borrow().is_some())
    }

    /// The attempt that is running, or a new one. It runs in a task of its
    /// own, so that it ends however long its callers stay.
    fn attempt(&self, pool: &PgPool, within: Duration) -> Answer {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        let running = last
            .as_ref()
            .filter(|answer| answer.borrow().is_none() && answer.has_changed().is_ok());
        if let Some(answer) = running {
            return answer.clone();
        }
        let (tell, answer) = watch::channel(None);
        let options = pool.connect_options();
        let retired = self.retired.clone();
        tokio::spawn(async move {
            // What the pool does with a new connection.
            let taken = async { usable(&mut options.connect().await?, &retired).await };
            let error = match timeout(within, taken).await {
                // It takes one now, so the pool was only full. It is dropped.
                Ok(Ok(())) => sqlx::Error::PoolTimedOut,
                Ok(Err(error)) => error,
                Err(late) => sqlx::Error::Io(late.into()),
            };
            // Fails only when every caller has left and a new attempt is kept.
            let _ = tell.send(Some(Arc::new(error)));
        });
        *last = Some(answer.clone());
        answer
    }
}
