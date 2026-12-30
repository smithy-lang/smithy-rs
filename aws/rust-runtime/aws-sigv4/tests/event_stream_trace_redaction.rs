/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

#![cfg(feature = "sign-eventstream")]

// This is the only test in this binary on purpose: `tracing` caches whether a callsite is enabled
// when a thread first reaches it, so tests signing on other threads of the same binary could hide
// events from the thread-local subscriber used here.

use aws_credential_types::Credentials;
use aws_sigv4::event_stream::sign_message;
use aws_sigv4::sign::v4;
use aws_smithy_eventstream::frame::write_message_to;
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// A subscriber that records the fields of every event
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<String>>);

impl Visit for Recorder {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let mut events = self.0.lock().unwrap();
        writeln!(events, "{}={:?}", field.name(), value).unwrap();
    }
}

impl Subscriber for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        event.record(&mut self.clone());
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// Returns `text` as `Debug` prints its bytes, without the brackets
fn as_debug_bytes(text: &str) -> String {
    let bytes = format!("{:?}", text.as_bytes());
    bytes[1..bytes.len() - 1].to_string()
}

#[test]
fn trace_event_redacts_message() {
    let payload = "notarealeventpayload";
    let header_value = "notarealeventheadervalue";
    let message = Message::new(payload.as_bytes().to_vec()).add_header(Header::new(
        "example-header",
        HeaderValue::String(header_value.into()),
    ));
    let mut encoded = Vec::new();
    write_message_to(&message, &mut encoded).unwrap();
    let identity = Credentials::for_tests().into();
    let params = v4::SigningParams::builder()
        .identity(&identity)
        .region("us-east-1")
        .name("testservice")
        .time(UNIX_EPOCH + Duration::from_secs(1_440_938_160))
        .settings(())
        .build()
        .unwrap();

    let recorder = Recorder::default();
    tracing::subscriber::with_default(recorder.clone(), || {
        sign_message(&message, "notarealsignature", &params).unwrap();
    });
    let events = recorder.0.lock().unwrap().clone();

    assert!(
        events.contains("message=calculated signing parameters"),
        "{events}"
    );
    assert!(
        events.lines().any(|line| line
            == format!(
                "canonical_request=** redacted (length={}) **",
                encoded.len()
            )),
        "{events}"
    );
    for value in [payload, header_value] {
        assert!(!events.contains(value), "{events}");
        assert!(!events.contains(&as_debug_bytes(value)), "{events}");
    }
}
