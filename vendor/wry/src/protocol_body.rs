// Copyright 2026 Tauminus contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Read custom-protocol bodies before Wry allocates a request. A host opting
//! into bounded IPC also supplies the JavaScript transport and wake receiver.

use std::{
  io::{self, Read},
  sync::{Arc, OnceLock},
};

/// The parser owns the HTTP request parts. An async command may retain its decoded body.
pub type Guard = Arc<dyn std::any::Any + Send + Sync>;
#[derive(Debug)]
pub struct Receipt {
  pub parsing: Guard,
  pub payload: Guard,
}
pub type ReadBody = (Vec<u8>, Option<Receipt>);
pub type BodyReader =
  fn(&http::request::Builder, &mut dyn Read, Option<usize>) -> io::Result<ReadBody>;
pub type Wake = fn(&str, &http::Uri);
static POLICY: OnceLock<(BodyReader, Wake)> = OnceLock::new();

/// Install once before constructing any webviews. All windows in the process
/// share the same limits, including child webviews with no application grants.
pub fn set_reader(reader: BodyReader, wake: Wake) {
  let _ = POLICY.set((reader, wake));
}

pub(crate) fn bounded_ipc() -> bool {
  POLICY.get().is_some()
}

// http::Uri accepts at most this many UTF-8 bytes. Enforce the same ceiling
// on platform storage before its contents become a Rust allocation.
pub(crate) const MAX_URI_BYTES: usize = (u16::MAX - 1) as usize;

// HTTP extension methods are ASCII tokens. Keep room for them while bounding
// the native string before a host with an IPC policy copies it into Rust.
const MAX_METHOD_BYTES: usize = 64;

pub(crate) fn method_limit() -> Option<usize> {
  bounded_ipc().then_some(MAX_METHOD_BYTES)
}

#[cfg(target_os = "windows")]
// The Windows workaround replaces each `protocol://` with
// `https://protocol.`. Even a one-letter protocol grows from 4 to 10 bytes.
pub(crate) const MAX_MAPPED_URI_BYTES: usize = MAX_URI_BYTES * 3;

/// The caller supplies a readable, NUL-terminated native string. Read one
/// unit at a time so even a short allocation is never borrowed past its end.
#[cfg(any(gtk, target_os = "windows", test, feature = "protocol-tests"))]
unsafe fn terminated_len<T: Copy + Default + PartialEq>(
  ptr: *const T,
  limit: usize,
) -> Option<usize> {
  (0..=limit).find(|&i| unsafe { *ptr.add(i) == T::default() })
}

#[cfg(gtk)]
pub(crate) unsafe fn gtk_uri(ptr: *const std::ffi::c_char) -> Option<http::Uri> {
  unsafe {
    gtk_field(ptr, bounded_ipc().then_some(MAX_URI_BYTES), |b| {
      http::Uri::try_from(b).ok()
    })
  }
}

#[cfg(gtk)]
pub(crate) unsafe fn gtk_method(
  ptr: *const std::ffi::c_char,
  limit: Option<usize>,
) -> Option<http::Method> {
  if ptr.is_null() {
    return Some(http::Method::GET);
  }
  unsafe { gtk_field(ptr, limit, |b| http::Method::from_bytes(b).ok()) }
}

// WebKit owns the NUL-terminated field for the lifetime of the request.
#[cfg(gtk)]
unsafe fn gtk_field<T>(
  ptr: *const std::ffi::c_char,
  limit: Option<usize>,
  parse: impl FnOnce(&[u8]) -> Option<T>,
) -> Option<T> {
  if ptr.is_null() {
    return None;
  }
  let bytes = if let Some(limit) = limit {
    let len = unsafe { terminated_len(ptr, limit) }?;
    unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }
  } else {
    unsafe { std::ffi::CStr::from_ptr(ptr) }.to_bytes()
  };
  parse(bytes)
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_uri(
  native: webview2_com::CoTaskMemPWSTR<'_>,
  limit: usize,
) -> Option<String> {
  windows_string(native, bounded_ipc().then_some(limit))
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_string(
  native: webview2_com::CoTaskMemPWSTR<'_>,
  limit: Option<usize>,
) -> Option<String> {
  let Some(limit) = limit else {
    return Some(native.to_string());
  };
  let ptr = native.as_ref().as_pcwstr().as_ptr();
  if ptr.is_null() {
    return Some(String::new());
  }
  // WebView2 transfers a NUL-terminated UTF-16 allocation. The owner frees
  // it on every return path, including a refusal before conversion.
  unsafe { bounded_utf16_string(ptr, limit) }
}

#[cfg(any(target_os = "windows", test, feature = "protocol-tests"))]
unsafe fn bounded_utf16_string(ptr: *const u16, limit: usize) -> Option<String> {
  let len = unsafe { terminated_len(ptr, limit) }?;
  let units = unsafe { std::slice::from_raw_parts(ptr, len) };
  let utf8_len = char::decode_utf16(units.iter().copied())
    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER).len_utf8())
    .sum::<usize>();
  (utf8_len <= limit).then(|| String::from_utf16_lossy(units))
}

#[cfg(target_vendor = "apple")]
pub(crate) fn apple_uri(native: &objc2_foundation::NSString) -> Option<String> {
  apple_string(native, bounded_ipc().then_some(MAX_URI_BYTES))
}

#[cfg(target_vendor = "apple")]
pub(crate) fn apple_string(
  native: &objc2_foundation::NSString,
  limit: Option<usize>,
) -> Option<String> {
  // length() counts UTF-16 units without converting. Only measure UTF-8
  // after bounding that work, and ask for the owned string last.
  if limit.is_some_and(|max| native.length() > max || native.len() > max) {
    return None;
  }
  Some(native.to_string())
}

pub(crate) fn wake(label: &str, uri: &http::Uri) {
  if let Some((_, wake)) = POLICY.get() {
    wake(label, uri);
  }
}

pub(crate) fn refused() -> http::Response<std::borrow::Cow<'static, [u8]>> {
  http::Response::builder()
    .status(http::StatusCode::PAYLOAD_TOO_LARGE)
    .header("Access-Control-Allow-Origin", "*")
    .header("Access-Control-Expose-Headers", "Tauri-Response")
    .header("Tauri-Response", "error")
    .header("Content-Type", "application/json")
    .body(std::borrow::Cow::Borrowed(
      br#"{"code":"invalid_argument","message":"Invalid or oversized IPC request"}"#.as_slice(),
    ))
    .unwrap()
}

// Check platform-owned header spans before converting them to Rust strings.
// Width is actual bytes on GTK and UTF-16 units on Windows and WKWebView.
#[derive(Default)]
pub(crate) struct Metadata {
  count: usize,
  units: usize,
}

impl Metadata {
  pub(crate) fn header(&mut self, key: usize, value: usize) -> io::Result<()> {
    if bounded_ipc() {
      self.count += 1;
      self.units = self.units.saturating_add(key).saturating_add(value);
      if self.count > 64 || self.units > 48 * 1024 {
        return Err(io::Error::new(
          io::ErrorKind::InvalidData,
          "request metadata exceeds its bound",
        ));
      }
    }
    Ok(())
  }
}

/// Adapt GInputStream, NSInputStream and IStream to the same fallible reader.
pub(crate) fn read(
  request: &http::request::Builder,
  known_size: Option<usize>,
  next: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<ReadBody> {
  struct Stream<F>(F);
  impl<F: FnMut(&mut [u8]) -> io::Result<usize>> Read for Stream<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
      (self.0)(buf)
    }
  }

  let mut stream = Stream(next);
  if let Some((reader, _)) = POLICY.get() {
    return reader(request, &mut stream, known_size);
  }
  let mut body = Vec::new();
  stream.read_to_end(&mut body)?;
  Ok((body, None))
}

pub(crate) fn empty(request: &http::request::Builder) -> io::Result<ReadBody> {
  match POLICY.get() {
    Some((reader, _)) => reader(request, &mut io::empty(), Some(0)),
    None => Ok((Vec::new(), None)),
  }
}

// Tauri's direct protocol parses the owned Request synchronously. Its HTTP extensions
// drop on both parse failure and conversion to InvokeRequest, before running the command.
pub(crate) fn dispatch<T: 'static>(
  mut request: http::Request<Vec<u8>>,
  receipt: Option<Receipt>,
  respond: Box<dyn FnOnce(T)>,
  handler: impl FnOnce(http::Request<Vec<u8>>, Box<dyn FnOnce(T)>),
) {
  if let Some(Receipt { parsing, payload }) = receipt {
    request.extensions_mut().insert(parsing);
    let asynchronous = Arc::clone(&payload);
    handler(request, Box::new(move |response| {
      let _payload = asynchronous;
      respond(response);
    }));
    // An inline response may run while the handler still has access to the payload.
    drop(payload);
  } else {
    handler(request, respond);
  }
}

#[cfg(any(test, feature = "protocol-tests"))]
#[doc(hidden)]
pub mod tests {
  use super::*;

  #[cfg_attr(test, test)]
  pub fn request_parts_release_admission_before_async_response() {
    use std::sync::Arc;
    for inline in [true, false] {
      let parsing = Arc::new(());
      let payload = Arc::new(());
      let mut pending = None;
      let receipt = Receipt { parsing: parsing.clone(), payload: payload.clone() };
      dispatch(http::Request::new(vec![]), Some(receipt), Box::new(|()| {}), |request, respond| {
        let (parts, _body) = request.into_parts();
        assert_eq!(Arc::strong_count(&parsing), 2);
        drop(parts);
        assert_eq!(Arc::strong_count(&parsing), 1);
        if inline {
          respond(());
          assert!(Arc::strong_count(&payload) > 1);
        } else {
          pending = Some(respond);
        }
      });
      assert_eq!(Arc::strong_count(&payload), if inline { 1 } else { 2 });
      drop(pending);
      assert_eq!(Arc::strong_count(&payload), 1);
    }
  }

  #[cfg(any(gtk, target_vendor = "apple", target_os = "windows"))]
  #[cfg_attr(test, test)]
  pub fn native_method_limit_preserves_extension_methods_and_the_unbounded_default() {
    set_reader(|_, _, _| Err(io::ErrorKind::Unsupported.into()), |_, _| {});
    #[cfg(gtk)]
    let read = |method: &str, limit| {
      let native = std::ffi::CString::new(method).unwrap();
      unsafe { gtk_method(native.as_ptr(), limit) }.map(|m| m.as_str().to_owned())
    };
    #[cfg(target_vendor = "apple")]
    let read =
      |method: &str, limit| apple_string(&objc2_foundation::NSString::from_str(method), limit);
    #[cfg(target_os = "windows")]
    let read =
      |method: &str, limit| windows_string(webview2_com::CoTaskMemPWSTR::from(method), limit);

    let mut extension = "X".repeat(MAX_METHOD_BYTES);
    for method in ["POST", "VERSION-CONTROL", extension.as_str()] {
      assert_eq!(read(method, method_limit()).as_deref(), Some(method));
    }
    extension.push('Y');
    assert!(read(&extension, method_limit()).is_none());
    assert_eq!(read(&extension, None).as_deref(), Some(extension.as_str()));
    #[cfg(gtk)]
    assert_eq!(
      unsafe { gtk_method(std::ptr::null(), method_limit()) },
      Some(http::Method::GET)
    );
  }

  #[cfg(any(gtk, target_vendor = "apple", target_os = "windows"))]
  #[cfg_attr(test, test)]
  pub fn native_uri_adapter_preserves_the_last_accepted_url_and_refuses_one_more_byte() {
    set_reader(|_, _, _| Err(io::ErrorKind::Unsupported.into()), |_, _| {});
    #[cfg(gtk)]
    let read = |url: &str| {
      let native = std::ffi::CString::new(url).unwrap();
      unsafe { gtk_uri(native.as_ptr()) }.map(|uri| uri.to_string())
    };
    #[cfg(target_vendor = "apple")]
    let read = |url: &str| apple_uri(&objc2_foundation::NSString::from_str(url));
    #[cfg(target_os = "windows")]
    let read = |url: &str| windows_uri(webview2_com::CoTaskMemPWSTR::from(url), MAX_URI_BYTES);

    let mut url = String::from("ipc://localhost/");
    url.push_str(&"a".repeat(MAX_URI_BYTES - url.len()));
    assert_eq!(read(&url).as_deref(), Some(url.as_str()));
    url.push('b');
    assert!(read(&url).is_none());
  }

  #[cfg_attr(test, test)]
  pub fn native_uri_limit_matches_http_and_stops_at_the_terminator() {
    let mut uri = b"ipc://localhost/".to_vec();
    uri.resize(MAX_URI_BYTES, b'a');
    assert!(http::Uri::try_from(&uri[..]).is_ok());
    uri.push(0);
    assert_eq!(
      unsafe { terminated_len(uri.as_ptr(), MAX_URI_BYTES) },
      Some(MAX_URI_BYTES)
    );
    assert_eq!(
      unsafe { terminated_len(uri.as_ptr(), MAX_URI_BYTES - 1) },
      None
    );
    uri[MAX_URI_BYTES] = b'b';
    assert!(http::Uri::try_from(&uri[..]).is_err());
    assert_eq!(
      unsafe { terminated_len([0u8].as_ptr(), MAX_URI_BYTES) },
      Some(0)
    );
  }

  #[cfg_attr(test, test)]
  pub fn native_utf16_uri_checks_utf8_size_before_conversion() {
    let uri = "https://example.test/🦀";
    let native: Vec<u16> = uri.encode_utf16().chain([0]).collect();
    assert_eq!(
      unsafe { bounded_utf16_string(native.as_ptr(), uri.len()) }.as_deref(),
      Some(uri)
    );
    assert_eq!(
      unsafe { bounded_utf16_string(native.as_ptr(), uri.len() - 1) },
      None
    );
    assert_eq!(unsafe { bounded_utf16_string(native.as_ptr(), 4) }, None);
  }

  #[cfg(target_os = "windows")]
  #[cfg_attr(test, test)]
  pub fn mapped_uri_limit_preserves_maximum_valid_canonical_paths() {
    let mut uri = String::from("a://localhost/");
    while uri.len() + "a://".len() <= MAX_URI_BYTES {
      uri.push_str("a://");
    }
    uri.push_str(&"x".repeat(MAX_URI_BYTES - uri.len()));
    assert!(uri.parse::<http::Uri>().is_ok());
    let mapped = crate::custom_protocol_workaround::apply_uri_work_around(&uri, "https", "a");
    let native: Vec<u16> = mapped.encode_utf16().chain([0]).collect();
    assert_eq!(
      unsafe { bounded_utf16_string(native.as_ptr(), MAX_MAPPED_URI_BYTES) }.as_deref(),
      Some(mapped.as_str())
    );
    assert_eq!(
      crate::custom_protocol_workaround::revert_uri_work_around(&mapped, "https", "a"),
      uri
    );
  }
}
