// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use wry::protocol_body::tests;

#[test]
fn response_receipt() {
    tests::request_parts_release_admission_before_async_response();
}

#[test]
fn native_method() {
    tests::native_method_limit_preserves_extension_methods_and_the_unbounded_default();
}

#[test]
fn native_uri() {
    tests::native_uri_adapter_preserves_the_last_accepted_url_and_refuses_one_more_byte();
}

#[test]
fn uri_terminator() {
    tests::native_uri_limit_matches_http_and_stops_at_the_terminator();
}

#[test]
fn utf16_uri() {
    tests::native_utf16_uri_checks_utf8_size_before_conversion();
}

#[cfg(target_os = "windows")]
#[test]
fn mapped_uri() {
    tests::mapped_uri_limit_preserves_maximum_valid_canonical_paths();
}
