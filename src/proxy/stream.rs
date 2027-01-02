//! Relaying the reply body unchanged while a copy feeds the usage reader.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use http_body::{Body as HttpBody, Frame, SizeHint};
use tokio::time::Sleep;

use crate::usage::{Usage, UsageTap};

/// How a reply ended.
pub struct Finished {
    pub usage: Usage,
    /// The caller got all of it: the provider ended the body itself, or the
    /// caller left only after the last event. It was not dropped or cut for
    /// being idle.
    pub completed: bool,
}

/// The longest silence allowed between parts of a reply. The sender of the
/// request puts it in the response's extensions for `tee_body` to find.
#[derive(Clone, Copy)]
pub struct IdleTimeout(pub Duration);

#[derive(Debug, thiserror::Error)]
enum RelayError {
    #[error("the provider's reply was interrupted")]
    Upstream(#[source] reqwest::Error),
    #[error("the provider sent nothing within the idle timeout")]
    Idle,
}

type OnEnd = Box<dyn FnOnce(Finished) + Send>;

struct Tee {
    upstream: reqwest::Body,
    idle: Option<Duration>,
    /// Runs only while waiting on the provider, not on a slow caller.
    timer: Option<Pin<Box<Sleep>>>,
    /// Taken when the reply ends, so `on_end` runs exactly once.
    end: Option<(UsageTap, OnEnd)>,
}

/// The reply body to hand to the caller. `on_end` runs once, when it ends.
pub fn tee_body(
    upstream: reqwest::Response,
    tap: UsageTap,
    on_end: impl FnOnce(Finished) + Send + 'static,
) -> Body {
    let idle = upstream.extensions().get::<IdleTimeout>().map(|t| t.0);
    let mut tee = Tee {
        upstream: axum::http::Response::from(upstream).into_body(),
        idle,
        timer: None,
        end: Some((tap, Box::new(on_end))),
    };
    // An empty body may never be polled.
    if tee.upstream.is_end_stream() {
        tee.finish(true);
    }
    Body::new(tee)
}

impl Tee {
    fn finish(&mut self, completed: bool) {
        self.report(|_| completed);
    }

    /// `completed` is told whether the reply came to its last event.
    fn report(&mut self, completed: impl FnOnce(bool) -> bool) {
        if let Some((tap, on_end)) = self.end.take() {
            let (usage, whole) = tap.close();
            on_end(Finished {
                usage,
                completed: completed(whole),
            });
        }
    }

    fn received(&mut self, frame: &Frame<Bytes>) {
        self.timer = None;
        if let (Some(data), Some((tap, _))) = (frame.data_ref(), self.end.as_mut()) {
            tap.feed(data);
        }
        // With a known length the caller's side stops polling after the last
        // byte, so the end has to be noticed here.
        if self.upstream.is_end_stream() {
            self.finish(true);
        }
    }

    fn poll_idle(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        match self.idle {
            Some(idle) => self
                .timer
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(idle)))
                .as_mut()
                .poll(cx),
            None => Poll::Pending,
        }
    }
}

impl HttpBody for Tee {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let tee = self.get_mut();
        match Pin::new(&mut tee.upstream).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                tee.received(&frame);
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                tee.finish(false);
                let error = RelayError::Upstream(error.without_url());
                Poll::Ready(Some(Err(error.into())))
            }
            Poll::Ready(None) => {
                tee.finish(true);
                Poll::Ready(None)
            }
            Poll::Pending => tee.poll_idle(cx).map(|()| {
                tee.finish(false);
                Some(Err(RelayError::Idle.into()))
            }),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.upstream.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.upstream.size_hint()
    }
}

impl Drop for Tee {
    fn drop(&mut self) {
        // The caller left, or torii stops. A tool may leave once it has it all.
        self.report(|whole| whole);
    }
}

#[cfg(test)]
mod tests;
