use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    convert::Infallible,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_stream::stream;
use axum::{
    extract::{Query, State},
    response::sse::{Event, KeepAlive, Sse},
    Json,
};
use serde::{Deserialize, Serialize};

use super::{
    build_runtime_trend_windows, runtime_incident_snapshot, runtime_surface_rollup,
    RuntimeIncidentSnapshot, RuntimeSurfaceRollup, RuntimeTrendWindow,
};
use crate::api::{ApiResponse, RpcStateLike};

#[derive(Debug, Deserialize)]
pub struct RuntimeEventsQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct RuntimeEventStreamQuery {
    pub poll_interval_ms: Option<u64>,
    pub scan_limit: Option<usize>,
    pub emit_limit: Option<usize>,
    pub heartbeat_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct RuntimeEventsData {
    pub count: usize,
    pub events: Vec<pulsedag_storage::RuntimeEvent>,
}

pub async fn get_runtime_events<S: RpcStateLike>(
    State(state): State<S>,
    Query(query): Query<RuntimeEventsQuery>,
) -> Json<ApiResponse<RuntimeEventsData>> {
    let limit = query.limit.unwrap_or(20).min(200);
    match state.storage().list_runtime_events(limit) {
        Ok(events) => Json(ApiResponse::ok(RuntimeEventsData {
            count: events.len(),
            events,
        })),
        Err(e) => Json(ApiResponse::err("RUNTIME_EVENTS_ERROR", e.to_string())),
    }
}

#[derive(Debug, Serialize)]
pub struct RuntimeEventsSummaryData {
    pub scanned_event_count: usize,
    pub by_kind: BTreeMap<String, usize>,
    pub by_level: BTreeMap<String, usize>,
    pub runtime_surface_rollup: RuntimeSurfaceRollup,
    pub incident_snapshot: RuntimeIncidentSnapshot,
    pub trend_windows: Vec<RuntimeTrendWindow>,
}

pub async fn get_runtime_events_summary<S: RpcStateLike>(
    State(state): State<S>,
    Query(query): Query<RuntimeEventsQuery>,
) -> Json<ApiResponse<RuntimeEventsSummaryData>> {
    let limit = query.limit.unwrap_or(200).min(2000);
    let runtime_handle = state.runtime();
    let runtime = runtime_handle.read().await;
    let rollup = runtime_surface_rollup(&runtime);
    match state.storage().list_runtime_events(limit) {
        Ok(events) => {
            let mut by_kind = BTreeMap::new();
            let mut by_level = BTreeMap::new();
            for event in &events {
                *by_kind.entry(event.kind.clone()).or_insert(0) += 1;
                *by_level.entry(event.level.clone()).or_insert(0) += 1;
            }
            let warn_or_error_count = by_level.get("warn").copied().unwrap_or(0)
                + by_level.get("error").copied().unwrap_or(0);
            let now_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let trend_windows = build_runtime_trend_windows(&events, &rollup, now_unix);
            let incident_snapshot =
                runtime_incident_snapshot(&rollup, warn_or_error_count, events.len());
            Json(ApiResponse::ok(RuntimeEventsSummaryData {
                scanned_event_count: events.len(),
                by_kind,
                by_level,
                runtime_surface_rollup: rollup,
                incident_snapshot,
                trend_windows,
            }))
        }
        Err(e) => Json(ApiResponse::err(
            "RUNTIME_EVENTS_SUMMARY_ERROR",
            e.to_string(),
        )),
    }
}

#[derive(Debug, Serialize)]
pub(super) struct RuntimeEventStreamEnvelope {
    pub(super) sequence: u64,
    pub(super) dropped_count: usize,
    pub(super) event: pulsedag_storage::RuntimeEvent,
}

#[derive(Debug)]
pub(super) struct StreamDeduper {
    seen: VecDeque<String>,
    seen_lookup: HashSet<String>,
    cap: usize,
}

impl StreamDeduper {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            seen: VecDeque::with_capacity(cap),
            seen_lookup: HashSet::with_capacity(cap),
            cap,
        }
    }

    pub(super) fn unseen<'a>(
        &mut self,
        events: impl IntoIterator<Item = &'a pulsedag_storage::RuntimeEvent>,
    ) -> Vec<pulsedag_storage::RuntimeEvent> {
        let mut unseen = Vec::new();
        for event in events {
            let key = format!(
                "{}|{}|{}|{}",
                event.timestamp_unix, event.level, event.kind, event.message
            );
            if self.seen_lookup.contains(&key) {
                continue;
            }
            self.remember(key);
            unseen.push(event.clone());
        }
        unseen
    }

    fn remember(&mut self, key: String) {
        self.seen_lookup.insert(key.clone());
        self.seen.push_back(key);
        if self.seen.len() > self.cap {
            if let Some(old) = self.seen.pop_front() {
                self.seen_lookup.remove(&old);
            }
        }
    }
}

pub async fn get_runtime_events_stream<S: RpcStateLike>(
    State(state): State<S>,
    Query(query): Query<RuntimeEventStreamQuery>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    let poll_interval_ms = query.poll_interval_ms.unwrap_or(500).clamp(100, 5_000);
    let scan_limit = query.scan_limit.unwrap_or(200).clamp(20, 1_000);
    let emit_limit = query.emit_limit.unwrap_or(32).clamp(1, 200);
    let heartbeat_secs = query.heartbeat_secs.unwrap_or(15).clamp(5, 60);
    let storage = state.storage();
    let event_stream =
        build_runtime_events_stream(storage, poll_interval_ms, scan_limit, emit_limit);
    Sse::new(event_stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(heartbeat_secs))
            .text("keep-alive"),
    )
}

pub(super) fn build_runtime_events_stream(
    storage: std::sync::Arc<pulsedag_storage::Storage>,
    poll_interval_ms: u64,
    scan_limit: usize,
    emit_limit: usize,
) -> impl futures_core::Stream<Item = Result<Event, Infallible>> {
    let mut ticker = tokio::time::interval(Duration::from_millis(poll_interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    stream! {
        let mut sequence = 0u64;
        let mut deduper = StreamDeduper::new(scan_limit.saturating_mul(4));
        loop {
            ticker.tick().await;
            let events = match storage.list_runtime_events(scan_limit) {
                Ok(events) => events,
                Err(err) => {
                    let payload: ApiResponse<()> = ApiResponse::err(
                        "RUNTIME_EVENTS_STREAM_ERROR",
                        format!("event stream poll failed: {err}"),
                    );
                    if let Ok(data) = serde_json::to_string(&payload) {
                        yield Ok(Event::default().event("error").data(data));
                    }
                    continue;
                }
            };
            let unseen = deduper.unseen(events.iter());
            if unseen.is_empty() {
                continue;
            }
            let dropped_count = unseen.len().saturating_sub(emit_limit);
            for event in unseen.into_iter().skip(dropped_count) {
                sequence = sequence.saturating_add(1);
                let envelope = RuntimeEventStreamEnvelope {
                    sequence,
                    dropped_count,
                    event,
                };
                if let Ok(data) = serde_json::to_string(&envelope) {
                    yield Ok(Event::default().event("runtime_event").data(data));
                }
            }
        }
    }
}
