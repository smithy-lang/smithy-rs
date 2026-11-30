/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Batch dispatch: [`BodyProtocolRouter::split`] through the routing service to the dispatch's
//! [`BatchAssembler`].

use super::test_helpers::*;
use super::*;
use crate::body::{Body, BoxBody};
use crate::response::Response;
use crate::routing::SyncRoute;
use crate::schema::{OperationSchema, SelectedOperation};
use bytes::Bytes;
use http::{HeaderValue, Request, StatusCode, Version};
use http_body_util::BodyExt;
use std::convert::Infallible;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

/// What the handlers observe: how many run at once, the most that ever did, and the order in
/// which batch items completed.
#[derive(Debug, Default)]
struct Probe {
    live: AtomicUsize,
    high_water: AtomicUsize,
    completed: Mutex<Vec<usize>>,
}

impl Probe {
    fn completed(&self) -> Vec<usize> {
        self.completed.lock().unwrap().clone()
    }
}

fn text(body: String) -> Response<BoxBody> {
    Response::new(crate::body::from_bytes(body.into()))
}

/// A streamed response body: the chunks, then the error if any.
fn streamed(chunks: Vec<Result<Bytes, crate::error::BoxError>>) -> BoxBody {
    crate::body::wrap_stream(futures_util::stream::iter(chunks))
}

/// A handler scripted by its payload. Every path checks the routed selection first, then reports
/// to the probe when it finishes.
///
/// - `sleep:<ms>` finishes after a (paused-clock) delay, then echoes.
/// - `fail:<status>` answers with that status and the body `failed`.
/// - `record:<text>` appends to the batch-shared log; `observe` echoes the log.
/// - `chunked` streams `ab` and `cd` as two frames; `body-error` streams `partial`, then fails.
/// - anything else echoes `<index> <operation> <payload>`, `-` for a single dispatch.
fn handler(
    operation: &'static OperationSchema<'static>,
    probe: Arc<Probe>,
) -> (&'static OperationSchema<'static>, SyncRoute<Body>) {
    (
        operation,
        SyncRoute::new(tower::service_fn(move |request: Request<Body>| {
            let probe = probe.clone();
            async move {
                let selected = SelectedOperation::get_from_request(&request).expect("selection before handler");
                assert!(std::ptr::eq(selected.operation(), operation));
                let live = probe.live.fetch_add(1, Ordering::SeqCst) + 1;
                probe.high_water.fetch_max(live, Ordering::SeqCst);
                let index = request.extensions().get::<BatchIndex>().map(|index| index.0);
                let shared = request.extensions().get::<BatchShared>().cloned();
                let payload = request.into_body().collect().await.unwrap().to_bytes();
                let payload = String::from_utf8(payload.to_vec()).unwrap();
                let echo = |payload: &str| {
                    text(format!(
                        "{} {} {payload}",
                        index.map_or("-".to_owned(), |index| index.to_string()),
                        operation.shape_id().shape_name(),
                    ))
                };
                let response = match payload.split_once(':') {
                    Some(("sleep", millis)) => {
                        tokio::time::sleep(Duration::from_millis(millis.parse().unwrap())).await;
                        echo(&payload)
                    }
                    Some(("fail", status)) => Response::builder()
                        .status(status.parse::<u16>().unwrap())
                        .body(crate::body::from_bytes(Bytes::from_static(b"failed")))
                        .unwrap(),
                    Some(("record", entry)) => {
                        shared
                            .expect("batch items share state")
                            .0
                            .lock()
                            .unwrap()
                            .push(entry.to_owned());
                        echo(&format!("recorded {entry}"))
                    }
                    _ if payload == "observe" => {
                        let log = shared.expect("batch items share state").0.lock().unwrap().join(",");
                        echo(&log)
                    }
                    _ if payload == "chunked" => Response::new(streamed(vec![
                        Ok(Bytes::from_static(b"ab")),
                        Ok(Bytes::from_static(b"cd")),
                    ])),
                    _ if payload == "body-error" => Response::new(streamed(vec![
                        Ok(Bytes::from_static(b"partial")),
                        Err("item body failed".into()),
                    ])),
                    _ => echo(&payload),
                };
                probe.live.fetch_sub(1, Ordering::SeqCst);
                if let Some(index) = index {
                    probe.completed.lock().unwrap().push(index);
                }
                Ok::<_, Infallible>(response)
            }
        })),
    )
}

fn builder(probe: &Arc<Probe>) -> MultiProtocolRoutingServiceBuilder {
    MultiProtocolRoutingServiceBuilder::from_operation_handler_bindings(
        &SERVICE,
        [registry()],
        [handler(&FIRST, probe.clone()), handler(&SECOND, probe.clone())],
    )
}

fn app(probe: &Arc<Probe>) -> MultiProtocolRoutingService {
    builder(probe).build().unwrap()
}

fn post() -> http::request::Builder {
    Request::builder().method("POST").uri("/batch")
}

async fn send(app: &MultiProtocolRoutingService, request: http::request::Builder, body: String) -> Response<BoxBody> {
    app.clone()
        .oneshot(request.body(Body::from_bytes(body.into())).unwrap())
        .await
        .unwrap()
}

/// The two ways a body router's claim settles before `split`: `Claimed` from the head (collect,
/// then split) and `NeedsBodyToClaim` (collect, `claim_with_body` answers `Claimed`, then split).
fn claim_paths() -> [http::request::Builder; 2] {
    [post().header("x-body-claim", "envelope"), post()]
}

#[tokio::test(start_paused = true)]
async fn items_assemble_in_index_order_whatever_their_completion_order() {
    for request in claim_paths() {
        let probe = Arc::new(Probe::default());
        let app = app(&probe);
        // Item 0 outlives item 1 under the paused clock, so item 1 completes first.
        let body = batch_body(&[("first", "sleep:50"), ("second", "sleep:10")]);
        let response = send(&app, request, body).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-batch-len"], "2");
        assert_eq!(
            body_text(response).await,
            "batch\n200 0 first sleep:50\n--\n200 1 second sleep:10"
        );
        assert_eq!(probe.completed(), [1, 0], "item 1 finished first");
        assert_eq!(probe.high_water.load(Ordering::SeqCst), 2, "both items ran at once");
    }
}

#[tokio::test(start_paused = true)]
async fn live_handlers_never_exceed_the_bound_and_every_item_answers() {
    const ITEMS: usize = 200;
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let items: Vec<(&str, &str)> = (0..ITEMS)
        .map(|index| (if index % 2 == 0 { "first" } else { "second" }, "sleep:1"))
        .collect();
    let response = send(&app, post().header("x-batch-max-in-flight", "3"), batch_body(&items)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = body_text(response).await;
    let blocks: Vec<&str> = text.strip_prefix(BATCH_PREFIX).unwrap().split(ITEM_SEPARATOR).collect();
    assert_eq!(blocks.len(), ITEMS);
    for (index, block) in blocks.iter().enumerate() {
        let operation = if index % 2 == 0 { "first" } else { "second" };
        assert_eq!(*block, format!("200 {index} {operation} sleep:1"));
    }
    assert_eq!(
        probe.high_water.load(Ordering::SeqCst),
        3,
        "the bound is reached, never exceeded"
    );
    let mut completed = probe.completed();
    assert_eq!(completed.len(), ITEMS);
    completed.sort_unstable();
    assert!(completed.into_iter().eq(0..ITEMS), "every item completed exactly once");
}

#[tokio::test]
async fn items_start_in_index_order_when_run_serially() {
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let items: Vec<(&str, &str)> = (0..20).map(|_| ("first", "ok")).collect();
    let response = send(&app, post().header("x-batch-max-in-flight", "1"), batch_body(&items)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(probe.high_water.load(Ordering::SeqCst), 1);
    assert!(
        probe.completed().into_iter().eq(0..20),
        "serial dispatch completes in index order"
    );
}

/// The protocol stores one `Arc` in every item's extensions; cloning the parent's extensions
/// per item shares the allocation, so a sibling sees what an earlier item recorded.
#[tokio::test]
async fn items_share_the_protocol_extension_and_carry_their_index() {
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let body = batch_body(&[
        ("first", "record:zero"),
        ("second", "observe"),
        ("first", "record:two"),
        ("second", "observe"),
    ]);
    let response = send(&app, post().header("x-batch-max-in-flight", "1"), body).await;
    assert_eq!(
        body_text(response).await,
        "batch\n200 0 first recorded zero\n--\n200 1 second zero\n--\n200 2 first recorded two\n--\n200 3 second zero,two"
    );
}

#[tokio::test]
async fn a_failed_item_cancels_nothing_and_assembly_receives_every_response() {
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let body = batch_body(&[
        ("first", "fail:503"),
        ("second", "ok"),
        ("first", "fail:400"),
        ("second", "ok"),
    ]);
    let response = send(&app, post().header("x-batch-max-in-flight", "1"), body).await;
    // The protocol decides the batch status; this one always answers 200 and frames each item.
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-batch-len"], "4");
    assert_eq!(
        body_text(response).await,
        "batch\n503 failed\n--\n200 1 second ok\n--\n400 failed\n--\n200 3 second ok"
    );
    assert_eq!(probe.completed(), [0, 1, 2, 3], "siblings of a failed item still ran");
}

/// Item bodies are unread streams when assembly starts: assembly reads a two-frame body
/// completely, and frames a body that fails mid-stream as that item's error.
#[tokio::test]
async fn assembly_reads_item_bodies_and_frames_a_body_error() {
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let body = batch_body(&[("first", "chunked"), ("second", "body-error"), ("first", "ok")]);
    let response = send(&app, post(), body).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        body_text(response).await,
        "batch\n200 abcd\n--\nerror item body failed\n--\n200 2 first ok"
    );
}

#[tokio::test]
async fn a_single_item_batch_takes_the_batch_path() {
    for request in claim_paths() {
        let probe = Arc::new(Probe::default());
        let app = app(&probe);
        let response = send(&app, request, batch_body(&[("second", "only")])).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-batch-len"], "1");
        assert_eq!(body_text(response).await, "batch\n200 0 second only");
        assert_eq!(probe.completed(), [0]);
    }
}

#[tokio::test]
async fn an_empty_dispatch_assembles_without_running_a_handler() {
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let response = send(&app, post().header("x-batch-empty-ok", "1"), "batch\n".to_owned()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-batch-len"], "0");
    assert_eq!(body_text(response).await, "batch\n");
    assert!(probe.completed().is_empty());
}

/// A `split` error is terminal and framed by the splitting protocol, like a `route_with_body`
/// error: here `MalformedRequest` is the stub's plain-text `400` (its `EmptyBatch` source is for
/// logs), `UnknownOperation` the inner protocol's `404` — never the protocol-neutral unclaimed
/// response.
#[tokio::test]
async fn split_errors_are_framed_by_the_protocol() {
    for request in claim_paths() {
        let probe = Arc::new(Probe::default());
        let app = app(&probe);
        let response = send(&app, request, "batch\n".to_owned()).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(
            !response.headers().contains_key("x-amzn-errortype"),
            "the stub's own framing, not the inner protocol's"
        );
        assert_eq!(body_text(response).await, "malformed request");
        assert!(probe.completed().is_empty());
    }
    let probe = Arc::new(Probe::default());
    let app = app(&probe);
    let response = send(&app, post(), batch_body(&[("first", "ok"), ("unknown", "x")])).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        response.headers().contains_key("x-amzn-errortype"),
        "protocol-framed, not the unclaimed fallback"
    );
    assert!(
        probe.completed().is_empty(),
        "no item is dispatched when the split fails"
    );
}

/// Dispatching through `handle` runs the handler layers once per item, with the item's
/// selection already recorded.
#[tokio::test]
async fn handler_layers_run_once_per_item_with_the_item_selection() {
    let probe = Arc::new(Probe::default());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let layer = {
        let seen = seen.clone();
        tower::layer::layer_fn(move |inner: SyncRoute<Body>| {
            let seen = seen.clone();
            tower::service_fn(move |mut request: Request<Body>| {
                let selected = SelectedOperation::get_from_request(&request).expect("selection before layers");
                let index = request.extensions().get::<BatchIndex>().expect("item index").0;
                seen.lock()
                    .unwrap()
                    .push((index, selected.operation().shape_id().shape_name().to_owned()));
                request.headers_mut().insert("x-layer", HeaderValue::from_static("ran"));
                inner.clone().oneshot(request)
            })
        })
    };
    let app = builder(&probe).layer(layer).build().unwrap();
    let body = batch_body(&[("second", "ok"), ("first", "ok"), ("second", "ok")]);
    let response = send(&app, post().header("x-batch-max-in-flight", "1"), body).await;
    assert_eq!(response.status(), StatusCode::OK);
    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        [
            (0, "second".to_owned()),
            (1, "first".to_owned()),
            (2, "second".to_owned())
        ]
    );
}

/// The whole batch body is collected under the routing limits, like any other body claim.
#[tokio::test]
async fn the_batch_body_is_collected_under_the_routing_limit() {
    let mut options = ProtocolOptions::default();
    options.service_config.request_body.global = config(32, 1000);
    let body = batch_body(&[("first", "ok"), ("second", "ok"), ("first", "ok"), ("second", "ok")]);
    assert!(body.len() > 32);
    let response = service(options).oneshot(request(body)).await.unwrap();
    assert!(rejection_message(response)
        .await
        .contains("exceeded the configured maximum"));
}

/// `item_request` copies the parent's head: method, URI, version, headers (repeated values
/// included) and extensions, the latter by `Clone`, so an `Arc` extension is shared, not copied.
/// The body is the item's own, and so is the framing: `Content-Length` is the item body's length
/// and the envelope's `Transfer-Encoding` is gone.
#[test]
fn item_request_copies_the_head_and_derives_the_items_framing() {
    #[derive(Clone)]
    struct Shared(Arc<AtomicUsize>);
    let shared = Shared(Arc::new(AtomicUsize::new(7)));
    let parent = Request::builder()
        .method("PUT")
        .uri("/parent?item=all")
        .version(Version::HTTP_2)
        .header("x-parent", "yes")
        .header("x-parent", "twice")
        .header("content-length", "1234")
        .header("transfer-encoding", "chunked")
        .header("content-type", "application/x-example")
        .extension(shared.clone())
        .body(CollectedBody {
            bytes: Bytes::from_static(b"whole body"),
        })
        .unwrap();

    let item = item_request(&parent, Bytes::from_static(b"item body"));
    assert_eq!(item.method(), http::Method::PUT);
    assert_eq!(item.uri(), "/parent?item=all");
    assert_eq!(item.version(), Version::HTTP_2);
    assert_eq!(
        item.headers().get_all("x-parent").iter().collect::<Vec<_>>(),
        ["yes", "twice"]
    );
    assert_eq!(
        item.headers().get(http::header::CONTENT_TYPE),
        Some(&HeaderValue::from_static("application/x-example"))
    );
    assert_eq!(
        item.headers().get(http::header::CONTENT_LENGTH),
        Some(&HeaderValue::from_static("9"))
    );
    assert!(item.headers().get(http::header::TRANSFER_ENCODING).is_none());
    assert!(Arc::ptr_eq(&item.extensions().get::<Shared>().unwrap().0, &shared.0));
    assert_eq!(item.body(), "item body");
    // The parent is untouched, framing included.
    assert_eq!(parent.body().bytes(), "whole body");
    assert_eq!(
        parent.headers().get(http::header::CONTENT_LENGTH),
        Some(&HeaderValue::from_static("1234"))
    );
}

#[tokio::test]
async fn batch_dispatch_debug_lists_items_and_bound_but_not_the_assembler() {
    let parent = Request::new(CollectedBody { bytes: Bytes::new() });
    let targets = [OperationTarget::new(0, &FIRST)];
    let dispatch = BatchDispatch::new(
        vec![BatchItem::new(
            targets[0],
            item_request(&parent, Bytes::from_static(b"x")),
        )],
        |responses| {
            Box::pin(async move {
                Response::builder()
                    .header("x-assembled", responses.len().to_string())
                    .body(crate::body::empty())
                    .unwrap()
            })
        },
        NonZeroUsize::new(4).unwrap(),
    );
    let debug = format!("{dispatch:?}");
    assert!(debug.contains("max_in_flight: 4"), "{debug}");
    assert!(!debug.contains("assemble"), "{debug}");
    let assembled = (dispatch.assemble)(Vec::new()).await;
    assert_eq!(assembled.headers()["x-assembled"], "0");
}

// --- The defaults ------------------------------------------------------------------------------

/// A body router that keeps the default `split` never batches, and its default `route_with_body`
/// knows no operation.
#[test]
fn the_default_split_dispatches_singly() {
    #[derive(Debug)]
    struct DefaultRouter;
    impl BodyProtocolRouter for DefaultRouter {
        fn claim(&self, _: &Request<()>) -> BodyRouteClaim {
            BodyRouteClaim::Claimed
        }
    }
    let claimed = Request::new(CollectedBody {
        bytes: Bytes::from_static(b"batch\nfirst\nx"),
    });
    assert!(
        DefaultRouter.split(&claimed).unwrap().is_none(),
        "the default never splits"
    );
    let error = DefaultRouter.route_with_body(&claimed).unwrap_err();
    assert_eq!(error.kind(), RoutingErrorKind::UnknownOperation);
}
