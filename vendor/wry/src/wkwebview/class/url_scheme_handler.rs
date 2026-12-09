// Copyright 2020-2024 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

use std::{
  borrow::Cow,
  ffi::{CStr, CString, c_char},
  panic::AssertUnwindSafe,
  ptr::NonNull,
};

use http::{
  Request, Response as HttpResponse, StatusCode, Version,
  header::{CONTENT_LENGTH, CONTENT_TYPE},
};
use objc2::{
  AllocAnyThread, ClassType, Message,
  rc::Retained,
  runtime::{AnyClass, AnyObject, ClassBuilder, ProtocolObject},
};
use objc2_foundation::{
  NSData, NSHTTPURLResponse, NSMutableDictionary, NSObject, NSObjectProtocol, NSString, NSURL,
  NSUUID,
};
use objc2_web_kit::{WKURLSchemeHandler, WKURLSchemeTask};

use crate::{RequestAsyncResponder, WryWebView, wkwebview::WEBVIEW_STATE};

pub fn create(name: &str) -> &AnyClass {
  unsafe {
    // Include the address of WEBVIEW_STATE in the class name so that each dylib in the process
    // gets its own ObjC class with method pointers into its own code and data segments.
    let unique_id = std::ptr::addr_of!(WEBVIEW_STATE) as usize;
    let scheme_name = format!("{name}URLSchemeHandler_{unique_id:x}\0");
    let scheme_name = CStr::from_bytes_with_nul(scheme_name.as_bytes()).unwrap();
    let cls = ClassBuilder::new(scheme_name, NSObject::class());
    match cls {
      Some(mut cls) => {
        cls.add_ivar::<*mut c_char>(c"webview_id");
        cls.add_ivar::<usize>(c"protocol_index");
        cls.add_method(
          objc2::sel!(webView:startURLSchemeTask:),
          start_task as extern "C" fn(_, _, _, _),
        );
        cls.add_method(
          objc2::sel!(webView:stopURLSchemeTask:),
          stop_task as extern "C" fn(_, _, _, _),
        );
        cls.add_method(objc2::sel!(dealloc), dealloc as extern "C" fn(_, _));
        cls.register()
      }
      None => AnyClass::get(scheme_name).expect("Failed to get the class definition"),
    }
  }
}

// Task handler for custom protocol
extern "C" fn start_task(
  this: &AnyObject,
  _sel: objc2::runtime::Sel,
  webview: &WryWebView,
  task: &ProtocolObject<dyn WKURLSchemeTask>,
) {
  #[cfg(feature = "tracing")]
  let span =
    tracing::info_span!(parent: None, "wry::custom_protocol::handle", uri = tracing::field::Empty)
      .entered();

  let task_key = task.hash(); // hash by task object address
  let task_uuid = webview.add_custom_task_key(task_key);
  // Dropped on every exit path, including a responder that is never called.
  let task_guard = TaskKeyGuard {
    webview: webview.retain(),
    task_key,
    task_uuid: task_uuid.clone(),
  };

  let ivar = this.class().instance_variable(c"webview_id").unwrap();
  // Owned copy: the handler frees the ivar's string on dealloc, and the responder below may
  // outlive this call.
  let webview_id = unsafe {
    let webview_id_ptr: *mut c_char = *ivar.load(this);
    CStr::from_ptr(webview_id_ptr)
      .to_str()
      .ok()
      .unwrap_or_default()
      .to_owned()
  };

  let ivar = this.class().instance_variable(c"protocol_index").unwrap();
  let protocol_index: usize = unsafe { *ivar.load(this) };

  let function = WEBVIEW_STATE
    .read()
    .unwrap()
    .get(&webview_id)
    .and_then(|v| v.protocol_ptrs.get(protocol_index))
    .cloned();

  if let Some(function) = function {
    // Get url request
    let request = unsafe { task.request() };
    let url = request.URL().unwrap();

    let uri_and_method = url.absoluteString().and_then(|value| {
      let uri = crate::protocol_body::apple_uri(&value)?;
      let method = request.HTTPMethod()?;
      let method =
        crate::protocol_body::apple_string(&method, crate::protocol_body::method_limit())?;
      Some((uri, method))
    });
    let mut invalid_metadata = uri_and_method.is_none();
    let mut http_request = Request::builder();
    if let Some((uri, method)) = uri_and_method {
      #[cfg(feature = "tracing")]
      span.record("uri", &uri);

      http_request = http_request.uri(uri).method(method.as_str());
      let mut metadata = crate::protocol_body::Metadata::default();
      if let Some(all_headers) = request.allHTTPHeaderFields() {
        if crate::protocol_body::bounded_ipc() && all_headers.count() > 64 {
          invalid_metadata = true;
        } else {
          for key in all_headers.allKeys().iter() {
            let Some(value) = all_headers.objectForKey(&key) else {
              continue;
            };
            if metadata.header(key.length(), value.length()).is_err() {
              invalid_metadata = true;
              break;
            }
            http_request = http_request.header(key.to_string(), value.to_string());
          }
        }
      }
    }

    let respond_with_404 = || {
      let urlresponse = NSHTTPURLResponse::alloc();
      let response = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
        urlresponse,
        &url,
        StatusCode::NOT_FOUND.as_u16().try_into().unwrap(),
        Some(&NSString::from_str(
          format!("{:#?}", Version::HTTP_11).as_str(),
        )),
        None,
      )
      .unwrap();
      unsafe {
        task.didReceiveResponse(&response);
        // Finish
        task.didFinish();
      }
    };

    fn check_webview_id_valid(webview_id: &str) -> crate::Result<()> {
      if !WEBVIEW_STATE.read().unwrap().contains_key(webview_id) {
        return Err(crate::Error::CustomProtocolTaskInvalid);
      }
      Ok(())
    }

    /// Task may not live longer than async custom protocol handler.
    ///
    /// There are roughly 2 ways to cause segfault:
    /// 1. Task has stopped. pointer of the task not valid anymore.
    /// 2. Task had stopped, but the pointer of the task has allocated to a new task.
    ///    Outdated custom handler may call to the new task instance and cause segfault.
    fn check_task_is_valid(
      webview: &WryWebView,
      task_key: usize,
      current_uuid: Retained<NSUUID>,
    ) -> crate::Result<()> {
      let latest_task_uuid = webview.get_custom_task_uuid(task_key);
      let Some(latest_uuid) = latest_task_uuid else {
        return Err(crate::Error::CustomProtocolTaskInvalid);
      };
      if latest_uuid != current_uuid {
        return Err(crate::Error::CustomProtocolTaskInvalid);
      }
      Ok(())
    }

    let body = if invalid_metadata {
      Err(std::io::Error::other("Request metadata refused"))
    } else if let Some(data) = request.HTTPBody() {
      let len = data.length();
      // HTTPBody is owned by the platform. Keep it alive for the whole read.
      let mut offset = 0;
      crate::protocol_body::read(&http_request, Some(len), |buf| {
        let count = buf.len().min(len - offset);
        if count != 0 {
          let range = objc2_foundation::NSRange::new(offset, count);
          unsafe {
            data.getBytes_range(NonNull::new(buf.as_mut_ptr().cast()).unwrap(), range);
          }
          offset += count;
        }
        Ok(count)
      })
    } else if let Some(stream) = request.HTTPBodyStream() {
      stream.open();
      let result = crate::protocol_body::read(&http_request, None, |buf| {
        let count =
          unsafe { stream.read_maxLength(NonNull::new(buf.as_mut_ptr()).unwrap(), buf.len()) };
        usize::try_from(count).map_err(|_| std::io::Error::other("Request body read failed"))
      });
      stream.close();
      result
    } else {
      crate::protocol_body::empty(&http_request)
    };
    let refused = body.is_err();
    let (sent_form_body, receipt) = body.unwrap_or_default();

    // send response
    match http_request.body(sent_form_body) {
      Ok(final_request) => {
        let task = task.retain();
        let responder_webview_id = webview_id.clone();
        let responder: Box<dyn FnOnce(HttpResponse<Cow<'static, [u8]>>)> =
          Box::new(move |sent_response| {
            let webview_id = responder_webview_id.as_str();
            let webview = &*task_guard.webview;
            // Consolidate checks before calling into `did*` methods.
            let validate = || -> crate::Result<()> {
              check_webview_id_valid(webview_id)?;
              check_task_is_valid(webview, task_key, task_uuid.clone())?;
              Ok(())
            };

            // Perform an upfront validation
            if let Err(_e) = validate() {
              #[cfg(feature = "tracing")]
              tracing::warn!("Task invalid before sending response: {:?}", _e);
              return; // If invalid, return early without calling task methods.
            }

            fn response(
              // FIXME: though we give it a static lifetime, it's not guaranteed to be valid.
              task: Retained<ProtocolObject<dyn WKURLSchemeTask>>,
              webview: &WryWebView,
              task_key: usize,
              task_uuid: Retained<NSUUID>,
              webview_id: &str,
              url: Retained<NSURL>,
              sent_response: HttpResponse<Cow<'_, [u8]>>,
            ) -> crate::Result<()> {
              // Validate
              check_webview_id_valid(webview_id)?;
              check_task_is_valid(webview, task_key, task_uuid.clone())?;

              let content_len = sent_response.body().len();
              // default: application/octet-stream, but should be provided by the client
              let wanted_mime = sent_response.headers().get(CONTENT_TYPE);
              // default to 200
              let wanted_status_code = sent_response.status().as_u16() as i32;
              // default to HTTP/1.1
              let wanted_version = format!("{:#?}", sent_response.version());

              let headers = NSMutableDictionary::new();
              if let Some(mime) = wanted_mime {
                headers.insert(
                  &*NSString::from_str(CONTENT_TYPE.as_str()),
                  &*NSString::from_str(mime.to_str().unwrap()),
                );
              }
              headers.insert(
                &*NSString::from_str(CONTENT_LENGTH.as_str()),
                &*NSString::from_str(&content_len.to_string()),
              );

              // add headers
              for (name, value) in sent_response.headers().iter() {
                if let Ok(value) = value.to_str() {
                  headers.insert(
                    &*NSString::from_str(name.as_str()),
                    &*NSString::from_str(value),
                  );
                }
              }

              let urlresponse = NSHTTPURLResponse::alloc();
              let response = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                urlresponse,
                &url,
                wanted_status_code.try_into().unwrap(),
                Some(&NSString::from_str(&wanted_version)),
                Some(&headers),
              )
              .unwrap();

              // Re-validate before calling didReceiveResponse
              check_webview_id_valid(webview_id)?;
              check_task_is_valid(webview, task_key, task_uuid.clone())?;

              // Use map_err to convert Option<Retained<Exception>> to crate::Error
              objc2::exception::catch(AssertUnwindSafe(|| unsafe {
                task.didReceiveResponse(&response);
              }))
              .map_err(|_e| crate::Error::CustomProtocolTaskInvalid)?;

              let data = match sent_response.into_body() {
                Cow::Owned(content) => NSData::from_vec(content),
                Cow::Borrowed(content) => NSData::with_bytes(content),
              };

              // Check validity again
              check_webview_id_valid(webview_id)?;
              check_task_is_valid(webview, task_key, task_uuid.clone())?;

              objc2::exception::catch(AssertUnwindSafe(|| unsafe {
                task.didReceiveData(&data);
              }))
              .map_err(|_e| crate::Error::CustomProtocolTaskInvalid)?;

              check_webview_id_valid(webview_id)?;
              check_task_is_valid(webview, task_key, task_uuid)?;

              objc2::exception::catch(AssertUnwindSafe(|| unsafe {
                task.didFinish();
              }))
              .map_err(|_e| crate::Error::CustomProtocolTaskInvalid)?;

              // The task key is removed by `TaskKeyGuard`.
              check_webview_id_valid(webview_id)
            }

            #[cfg(feature = "tracing")]
            let _span = tracing::info_span!("wry::custom_protocol::call_handler").entered();

            if let Err(_e) = response(
              task,
              webview,
              task_key,
              task_uuid,
              webview_id,
              url,
              sent_response,
            ) {
              #[cfg(feature = "tracing")]
              tracing::error!("Error responding to task: {:?}", _e);
            }
          });

        #[cfg(feature = "tracing")]
        let _span = tracing::info_span!("wry::custom_protocol::call_handler").entered();

        if refused {
          responder(crate::protocol_body::refused());
          return;
        }
        crate::protocol_body::dispatch(final_request, receipt, responder, |request, responder| {
          function(&webview_id, request, RequestAsyncResponder { responder })
        });
      }
      Err(_) => respond_with_404(),
    };
  } else {
    #[cfg(feature = "tracing")]
    tracing::warn!(
      "Either WebView or WebContext instance is dropped! This handler shouldn't be called."
    );
  };
}

/// Removes the task key registered by `start_task` once the task is done with, unless the key
/// already belongs to a newer task that reused the same address.
struct TaskKeyGuard {
  webview: Retained<WryWebView>,
  task_key: usize,
  task_uuid: Retained<NSUUID>,
}

impl Drop for TaskKeyGuard {
  fn drop(&mut self) {
    self
      .webview
      .remove_custom_task_key_if_current(self.task_key, &self.task_uuid);
  }
}

extern "C" fn stop_task(
  _this: &ProtocolObject<dyn WKURLSchemeHandler>,
  _sel: objc2::runtime::Sel,
  webview: &WryWebView,
  task: &ProtocolObject<dyn WKURLSchemeTask>,
) {
  webview.remove_custom_task_key(task.hash());
}

extern "C" fn dealloc(this: &AnyObject, _sel: objc2::runtime::Sel) {
  unsafe {
    // Zero-initialized by `new`, so it may be null before `new_ns_view` sets it.
    let ivar = this.class().instance_variable(c"webview_id").unwrap();
    let webview_id: *mut c_char = *ivar.load(this);
    if !webview_id.is_null() {
      drop(CString::from_raw(webview_id));
    }

    let _: () = objc2::msg_send![super(this, NSObject::class()), dealloc];
  }
}
