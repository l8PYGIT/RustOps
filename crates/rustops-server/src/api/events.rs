use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::stream::{self, Stream};
use tokio::sync::broadcast;

use crate::auth::Actor;

use super::AppState;

pub async fn events_stream(
    _actor: Actor,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    if let Some(last_id) = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tracing::debug!(last_event_id = last_id, "SSE client reconnected");
    }

    let rx = state.events.subscribe();
    let shutdown = state.events.shutdown_token();
    let stream = stream::unfold((rx, shutdown), |(mut rx, shutdown)| async move {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return None,
                res = rx.recv() => match res {
                    Ok(ev) => {
                        let event = match Event::default()
                            .id(ev.id.to_string())
                            .event(ev.kind)
                            .retry(Duration::from_secs(3))
                            .json_data(ev.payload)
                        {
                            Ok(ev) => ev,
                            Err(err) => {
                                tracing::error!(error = %err, "failed to serialize SSE payload");
                                continue;
                            }
                        };
                        return Some((Ok::<Event, Infallible>(event), (rx, shutdown)));
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "SSE subscriber lagged behind event bus");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }
    });

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}
