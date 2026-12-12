// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! HTTPS routes for enrolled team members.

use crate::{
    member_auth::{self, DeviceProof, Error},
    receiver, team_logs,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE},
    http::uri::PathAndQuery,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use std::{io, net::SocketAddr, sync::Arc, time::Duration};
use tauminus_team::{DeviceId, Hash, ItemHeader, SealedItem, SealedTeamLog, VaultId};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::TlsAcceptor;

mod identity;
const LIMIT: Duration = Duration::from_secs(8);
const CONNECTION_LIMIT: Duration = Duration::from_secs(45);
const REQUEST_LIMIT: usize = 8192;
const PUT_LIMIT: usize = REQUEST_LIMIT + crate::MAX_ENTRY.div_ceil(3) * 4;
// A disconnected caller cannot orphan unbounded blocking database reads.
static WORK: Semaphore = Semaphore::const_new(4);
type Reply = Response<Full<Bytes>>;
type Transfer = std::sync::OnceLock<Arc<tokio::sync::SemaphorePermit<'static>>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionRequest {
    vault: String,
    device: String,
    binding: String,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutRequest {
    vault: String,
    device: String,
    binding: String,
    envelope: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessRequest {
    vault: String,
    device: String,
    binding: String,
    target_device: String,
    grant: team_logs::Grant,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditRequest {
    vault: String,
    device: String,
    binding: String,
    target_device: Option<String>,
    #[serde(default)]
    after: u64,
}

#[derive(Clone, Copy)]
enum Route {
    PutItem,
    PutTeamLog,
    AddNote,
    ReadNote,
    DeleteRecording,
    UseItem,
    Release(team_logs::Action),
    SetAccess,
    AuditAccess,
}

fn device_proof(vault: &str, device: &str, binding: &str) -> Result<DeviceProof, Error> {
    Ok(DeviceProof {
        vault: VaultId(crate::parse_hex(vault).ok_or(Error::Invalid)?),
        device: DeviceId(crate::parse_hex(device).ok_or(Error::Invalid)?),
        binding: crate::parse_hex(binding).ok_or(Error::Invalid)?,
    })
}

fn version_request(bytes: &[u8]) -> Result<(DeviceProof, Hash), Error> {
    let request: VersionRequest = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    let proof = device_proof(&request.vault, &request.device, &request.binding)?;
    let version = crate::parse_hash(&request.version).map_err(|_| Error::Invalid)?;
    Ok((proof, version))
}

fn put_request(bytes: &[u8]) -> Result<(DeviceProof, Vec<u8>), Error> {
    let request: PutRequest = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    let proof = device_proof(&request.vault, &request.device, &request.binding)?;
    let wire = STANDARD
        .decode(request.envelope)
        .map_err(|_| Error::Invalid)?;
    if wire.len() > crate::MAX_ENTRY {
        return Err(Error::Invalid);
    }
    Ok((proof, wire))
}

fn check_writer(
    header: &ItemHeader,
    member: &member_auth::VerifiedMember<'_>,
) -> Result<(), &'static str> {
    if header.writer != member.device() || header.vault != member.vault() {
        return Err("envelope does not match the enrolled writer and vault");
    }
    Ok(())
}

fn put_item(caller: &member_auth::SignedIn, bytes: &[u8]) -> Result<Reply, Error> {
    let (proof, wire) = put_request(bytes)?;
    let item = SealedItem::from_bytes(&wire).map_err(|_| Error::Invalid)?;
    let digest = item.digest();
    member_auth::with_verified_member(
        caller,
        &proof,
        |_, _, _| Ok(()),
        |tx, log, member| {
            check_writer(&item.header, member)?;
            item.verify_new_write(log)?;
            receiver::insert_item(tx, &item, digest, &wire)
        },
    )?;
    Ok(reply(StatusCode::NO_CONTENT, Vec::new()))
}

fn put_team_log(caller: &member_auth::SignedIn, bytes: &[u8]) -> Result<Reply, Error> {
    let (proof, wire) = put_request(bytes)?;
    let record = SealedTeamLog::from_bytes(&wire).map_err(|_| Error::Invalid)?;
    let digest = record.digest();
    member_auth::with_verified_member(
        caller,
        &proof,
        |_, _, _| Ok(()),
        |tx, log, member| {
            check_writer(&record.header, member)?;
            record.verify_new_write(log)?;
            team_logs::insert_version(tx, &record, digest, &wire)
        },
    )?;
    Ok(reply(StatusCode::NO_CONTENT, Vec::new()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteRequest {
    vault: String,
    device: String,
    binding: String,
    version: String,
    envelope: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadNoteRequest {
    vault: String,
    device: String,
    binding: String,
    version: String,
    ordinal: u64,
}

fn add_note(caller: &member_auth::SignedIn, bytes: &[u8]) -> Result<Reply, Error> {
    let request: NoteRequest = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    let proof = device_proof(&request.vault, &request.device, &request.binding)?;
    let version = crate::parse_hash(&request.version).map_err(|_| Error::Invalid)?;
    let wire = STANDARD
        .decode(request.envelope)
        .map_err(|_| Error::Invalid)?;
    if wire.len() > 65536 {
        return Err(Error::Invalid);
    }
    let note = SealedTeamLog::from_bytes(&wire).map_err(|_| Error::Invalid)?;
    member_auth::with_verified_member(
        caller,
        &proof,
        |_, _, _| Ok(()),
        |tx, log, member| team_logs::notes::add(tx, log, member, version, &note, &wire),
    )?;
    Ok(reply(StatusCode::NO_CONTENT, Vec::new()))
}

fn read_note(caller: &member_auth::SignedIn, bytes: &[u8]) -> Result<Reply, Error> {
    let request: ReadNoteRequest = serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
    let proof = device_proof(&request.vault, &request.device, &request.binding)?;
    let version = crate::parse_hash(&request.version).map_err(|_| Error::Invalid)?;
    let ordinal = i64::try_from(request.ordinal).map_err(|_| Error::Invalid)?;
    if ordinal <= 0 {
        return Err(Error::Invalid);
    }
    let wire = member_auth::with_verified_member(
        caller,
        &proof,
        |db, vault, device| {
            team_logs::check_available(db, vault, device, version, team_logs::Action::View)
        },
        |tx, log, member| team_logs::notes::next(tx, log, member, version, ordinal),
    )?;
    Ok(reply(StatusCode::OK, wire))
}

fn execute(route: Route, caller: &member_auth::SignedIn, bytes: &[u8]) -> Result<Reply, Error> {
    match route {
        Route::PutItem => put_item(caller, bytes),
        Route::PutTeamLog => put_team_log(caller, bytes),
        Route::AddNote => add_note(caller, bytes),
        Route::ReadNote => read_note(caller, bytes),
        Route::DeleteRecording => {
            let (proof, version) = version_request(bytes)?;
            member_auth::with_verified_member(
                caller,
                &proof,
                |_, _, _| Ok(()),
                |tx, log, member| team_logs::notes::delete(tx, log, member.role(), version),
            )?;
            Ok(reply(StatusCode::NO_CONTENT, Vec::new()))
        }
        Route::UseItem => {
            let (proof, version) = version_request(bytes)?;
            let sealed = member_auth::with_verified_member(
                caller,
                &proof,
                |_, _, _| Ok(()),
                |tx, log, member| receiver::release_item(tx, log, member.device(), version),
            )?;
            Ok(reply(StatusCode::OK, sealed))
        }
        Route::Release(action) => {
            let (proof, version) = version_request(bytes)?;
            let sealed = member_auth::with_verified_member(
                caller,
                &proof,
                |db, vault, device| team_logs::check_available(db, vault, device, version, action),
                |tx, log, member| {
                    team_logs::release_version(tx, log, member.device(), version, action)
                },
            )?;
            Ok(reply(StatusCode::OK, sealed))
        }
        Route::SetAccess => {
            let request: AccessRequest =
                serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
            let proof = device_proof(&request.vault, &request.device, &request.binding)?;
            let target = DeviceId(crate::parse_hex(&request.target_device).ok_or(Error::Invalid)?);
            member_auth::with_verified_member(
                caller,
                &proof,
                |_, _, _| Ok(()),
                |tx, log, member| {
                    team_logs::write_access(
                        tx,
                        log,
                        member.role(),
                        member.device(),
                        target,
                        request.grant,
                    )
                },
            )?;
            Ok(reply(StatusCode::NO_CONTENT, Vec::new()))
        }
        Route::AuditAccess => {
            let request: AuditRequest =
                serde_json::from_slice(bytes).map_err(|_| Error::Invalid)?;
            let proof = device_proof(&request.vault, &request.device, &request.binding)?;
            let after = i64::try_from(request.after).map_err(|_| Error::Invalid)?;
            let target = request
                .target_device
                .as_deref()
                .map(|s| crate::parse_hex(s).map(DeviceId).ok_or(Error::Invalid))
                .transpose()?;
            let events = member_auth::with_verified_member(
                caller,
                &proof,
                |_, _, _| Ok(()),
                |tx, log, member| team_logs::audit::page(tx, log, member.role(), after, target),
            )?;
            let mut response = reply(
                StatusCode::OK,
                serde_json::to_vec(&events).map_err(|_| Error::Unavailable)?,
            );
            response.headers_mut().insert(
                CONTENT_TYPE,
                hyper::header::HeaderValue::from_static("application/json"),
            );
            Ok(response)
        }
    }
}

fn reply(code: StatusCode, data: Vec<u8>) -> Reply {
    Response::builder()
        .status(code)
        .header(CACHE_CONTROL, "no-store")
        .header(CONTENT_TYPE, "application/octet-stream")
        .body(Full::new(Bytes::from(data)))
        .expect("static HTTP headers")
}

async fn receive(
    req: Request<Incoming>,
    leaf: Vec<u8>,
    auth: Arc<identity::Authority>,
    transfer: &Transfer,
) -> Result<Reply, Error> {
    let (scope, route) = match (
        req.method(),
        req.uri().path_and_query().map(PathAndQuery::as_str),
    ) {
        (&Method::POST, Some("/v1/items/put")) => ("tauminus.items.write", Route::PutItem),
        (&Method::POST, Some("/v1/items/use")) => ("tauminus.items.use", Route::UseItem),
        (&Method::POST, Some("/v1/team-logs/note")) => ("tauminus.logs.manage", Route::AddNote),
        (&Method::POST, Some("/v1/team-logs/read-note")) => ("tauminus.logs.view", Route::ReadNote),
        (&Method::POST, Some("/v1/team-logs/delete")) => {
            ("tauminus.logs.manage", Route::DeleteRecording)
        }
        (&Method::POST, Some("/v1/team-logs/put")) => ("tauminus.logs.write", Route::PutTeamLog),
        (&Method::POST, Some("/v1/team-logs/view")) => (
            "tauminus.logs.view",
            Route::Release(team_logs::Action::View),
        ),
        (&Method::POST, Some("/v1/team-logs/export")) => (
            "tauminus.logs.export",
            Route::Release(team_logs::Action::Export),
        ),
        (&Method::POST, Some("/v1/team-logs/access")) => ("tauminus.logs.manage", Route::SetAccess),
        (&Method::POST, Some("/v1/team-logs/access-audit")) => {
            ("tauminus.logs.manage", Route::AuditAccess)
        }
        _ => return Ok(reply(StatusCode::NOT_FOUND, Vec::new())),
    };
    let mut headers = req.headers().get_all(AUTHORIZATION).iter();
    let token = headers
        .next()
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split_once(' '))
        .and_then(|(scheme, value)| {
            scheme
                .eq_ignore_ascii_case("Bearer")
                .then(|| value.trim_start_matches(' '))
        })
        .filter(|s| !s.is_empty() && s.len() <= 8192 && !s.bytes().any(|b| b.is_ascii_whitespace()))
        .ok_or(Error::Unauthenticated)?;
    if headers.next().is_some() {
        return Err(Error::Unauthenticated);
    }
    let permit = Arc::new(WORK.try_acquire().map_err(|_| Error::Capacity)?);
    transfer
        .set(Arc::clone(&permit))
        .map_err(|_| Error::Unavailable)?;
    let caller = auth.resolve(token, leaf, scope).await?;
    let limit = match route {
        Route::PutItem | Route::PutTeamLog => PUT_LIMIT,
        Route::AddNote => REQUEST_LIMIT + 65_536_usize.div_ceil(3) * 4,
        _ => REQUEST_LIMIT,
    };
    let bytes = timeout(LIMIT, Limited::new(req.into_body(), limit).collect())
        .await
        .map_err(|_| Error::Invalid)?
        .map_err(|_| Error::Invalid)?
        .to_bytes();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        execute(route, &caller, &bytes)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(super) fn serve(address: &str) -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = address.parse()?;
    let tls = identity::tls()?;
    let auth = Arc::new(identity::Authority::load()?);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(listen(address, tls, auth))
}
async fn listen(
    address: SocketAddr,
    tls: TlsAcceptor,
    auth: Arc<identity::Authority>,
) -> Result<(), Box<dyn std::error::Error>> {
    use io::Write as _;
    let listener = TcpListener::bind(address).await?;
    writeln!(io::stdout().lock(), "{}", listener.local_addr()?)?;
    io::stdout().flush()?;
    let capacity = Arc::new(Semaphore::new(16));
    loop {
        let permit = Arc::clone(&capacity).acquire_owned().await?;
        let (socket, _) = listener.accept().await?;
        let tls = tls.clone();
        let auth = Arc::clone(&auth);
        tokio::spawn(async move {
            let _permit = permit;
            let Ok(Ok(stream)) = timeout(LIMIT, tls.accept(socket)).await else {
                return;
            };
            let Some(leaf) = stream
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|c| c.first())
                .filter(|c| !c.is_empty() && c.len() <= 16384)
                .map(|c| c.as_ref().to_vec())
            else {
                return;
            };
            // Keep a release slot until the response is fully written or timed out,
            // and until any uncancellable database worker also finishes.
            let transfer = Arc::new(Transfer::new());
            let request_transfer = Arc::clone(&transfer);
            let connection = http1::Builder::new()
                .keep_alive(false)
                .timer(TokioTimer::new())
                .header_read_timeout(LIMIT)
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |req| {
                        let leaf = leaf.clone();
                        let auth = Arc::clone(&auth);
                        let transfer = Arc::clone(&request_transfer);
                        async move {
                            Ok::<_, std::convert::Infallible>(
                                receive(req, leaf, auth, &transfer)
                                    .await
                                    .unwrap_or_else(|e| {
                                        reply(
                                            match e {
                                                Error::Invalid => StatusCode::BAD_REQUEST,
                                                Error::Unauthenticated => StatusCode::UNAUTHORIZED,
                                                Error::Denied => StatusCode::FORBIDDEN,
                                                Error::Capacity => StatusCode::TOO_MANY_REQUESTS,
                                                Error::Unavailable => {
                                                    StatusCode::SERVICE_UNAVAILABLE
                                                }
                                            },
                                            Vec::new(),
                                        )
                                    }),
                            )
                        }
                    }),
                );
            let _ = timeout(CONNECTION_LIMIT, connection).await;
            drop(transfer);
        });
    }
}
