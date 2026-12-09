// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One authenticated operator account per service. Bind on loopback behind the operator's TLS proxy.
use crate::{ENDPOINT, Fault, Request, Service, provider::Provider};
use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{
    Method, Response, StatusCode, body::Incoming, header, server::conn::http1, service::service_fn,
};
use hyper_util::rt::TokioIo;
use sha2::{Digest as _, Sha256};
use std::{
    convert::Infallible,
    io,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq as _;
use tokio::{
    net::TcpListener,
    sync::{Mutex, Semaphore},
    task::JoinSet,
    time::timeout,
};

fn response(code: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body.into()));
    *response.status_mut() = code;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}
async fn receive<P: Provider>(
    req: hyper::Request<Incoming>,
    service: Rc<Mutex<Service<P>>>,
    token: &[u8],
    clock: fn() -> u64,
) -> Response<Full<Bytes>> {
    if req.method() != Method::POST || req.uri().path() != ENDPOINT || req.uri().query().is_some() {
        return response(StatusCode::NOT_FOUND, "");
    }
    let headers = req.headers();
    let valid = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .is_some_and(|s| bool::from(Sha256::digest(s.as_bytes()).as_slice().ct_eq(token)));
    if !valid {
        return response(StatusCode::UNAUTHORIZED, "");
    }
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/json")
    {
        return response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "");
    }
    let Ok(Ok(body)) = timeout(
        Duration::from_secs(5),
        Limited::new(req.into_body(), 4096).collect(),
    )
    .await
    else {
        return response(StatusCode::BAD_REQUEST, "");
    };
    let Ok(request) = serde_json::from_slice::<Request>(&body.to_bytes()) else {
        return response(StatusCode::BAD_REQUEST, "");
    };
    let mut service = service.lock().await;
    match service.handle(request, clock()).await {
        Ok(crate::Reply::Connection { expires_at, .. }) if expires_at <= clock() => {
            response(StatusCode::CONFLICT, "")
        }
        Ok(reply) => match serde_json::to_vec(&reply) {
            Ok(data) => response(StatusCode::OK, data),
            Err(_) => response(StatusCode::INTERNAL_SERVER_ERROR, ""),
        },
        Err(reason) => response(
            match reason {
                Fault::Invalid => StatusCode::BAD_REQUEST,
                Fault::Conflict => StatusCode::CONFLICT,
                Fault::NotFound => StatusCode::NOT_FOUND,
                Fault::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            },
            "",
        ),
    }
}

pub fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Serve on a Tokio `LocalSet`. Dropping this future also drops all managed connections.
pub async fn serve<P: Provider + 'static>(
    listener: TcpListener,
    service: Service<P>,
    token: &str,
    clock: fn() -> u64,
) -> io::Result<()> {
    if !listener.local_addr()?.ip().is_loopback() || token.len() < 32 {
        return Err(io::Error::other(
            "A loopback listener and a configured account token are required",
        ));
    }
    let token = Sha256::digest(token.as_bytes());
    let service = Rc::new(Mutex::new(service));
    let slots = std::sync::Arc::new(Semaphore::new(16));
    let mut tasks = JoinSet::new();
    let worker = Rc::clone(&service);
    tasks.spawn_local(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let mut service = worker.lock().await;
            if let Err(e) = service.reap(clock()).await {
                use std::io::Write as _;
                let _ = writeln!(
                    io::stderr().lock(),
                    "Managed VM cleanup remains pending: {e}"
                );
            }
        }
    });
    loop {
        tokio::select! {
            _=tasks.join_next(), if !tasks.is_empty()=>{},
            socket=listener.accept()=>{
                let (socket,_)=socket?;
                let Ok(permit)=std::sync::Arc::clone(&slots).try_acquire_owned() else {continue};
                let state=Rc::clone(&service);
                tasks.spawn_local(async move {
                    let _permit=permit;
                    let api=service_fn(move |req| {let state=Rc::clone(&state);async move{Ok::<_,Infallible>(receive(req,state,&token,clock).await)}});
                    let _=timeout(Duration::from_secs(300),http1::Builder::new().keep_alive(false).serve_connection(TokioIo::new(socket),api)).await;
                });
            }
        }
    }
}
