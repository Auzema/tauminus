// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use prost::Message as _;
use prost::bytes::Bytes;
use std::{fs, io, net::Ipv4Addr, sync::Arc};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};

const PIXEL: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

// Two synthetic, self-signed P-256 localhost identities. Neither key is used outside this test.
const CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBNTCB3aADAgECAgEBMAoGCCqGSM49BAMCMBQxEjAQBgNVBAMMCWxvY2FsaG9z
dDAgFw0yMDAxMDEwMDAwMDBaGA8yMDk5MDEwMTAwMDAwMFowFDESMBAGA1UEAwwJ
bG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEXTbynol0bYnF3o4G
I19ooqhswv9pcvtyhOib++/OvcNPXP4PD3oqYvRNHvp8IpuQ958KeMNP0bECWQXc
vsIjFqMeMBwwGgYDVR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMAoGCCqGSM49BAMC
A0cAMEQCID66oPUbTZ2JMgi2MDaqs2HT/lnpMEk/b04MbJSXR32QAiBIjouLDCwe
DhBvp+cc5W+0V7+UJkLticqcdr3Ht5BGaA==
-----END CERTIFICATE-----
";
const KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgda1wpenxdsNqHtVl
B8+lax8dzNvhG0E29irsR1XMy6ShRANCAARdNvKeiXRticXejgYjX2iiqGzC/2ly
+3KE6Jv77869w09c/g8Peipi9E0e+nwim5D3nwp4w0/RsQJZBdy+wiMW
-----END PRIVATE KEY-----
";
const OTHER_CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBNjCB3aADAgECAgECMAoGCCqGSM49BAMCMBQxEjAQBgNVBAMMCWxvY2FsaG9z
dDAgFw0yMDAxMDEwMDAwMDBaGA8yMDk5MDEwMTAwMDAwMFowFDESMBAGA1UEAwwJ
bG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEPvfU9llUlLdOeFiI
3VPsVWaReAbQdtFAkUzZWl+2rACkyim4U2czGxPrFqEoxYIpN9nEnP62qRzWdsIC
by4gd6MeMBwwGgYDVR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMAoGCCqGSM49BAMC
A0gAMEUCIQCGBqGI31HutiDLEsy98Zv6ulztN6qbZkWhwvwqL6M4cgIgaI1oqzlQ
d5+zEwF4X3A1M+HSi+7SZSv0EZ1DrPsmMGA=
-----END CERTIFICATE-----
";
const OTHER_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQghfr/eDaG/pkcRj7P
VIn1TcjEwdLMZAPo/kqBWbjHDyihRANCAAQ+99T2WVSUt054WIjdU+xVZpF4BtB2
0UCRTNlaX7asAKTKKbhTZzMbE+sWoSjFgik32cSc/rapHNZ2wgJvLiB3
-----END PRIVATE KEY-----
";

fn tls_server(cert: &str, key: &str) -> TlsAcceptor {
    let mut config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(cert.as_bytes()).unwrap()],
        PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
    )
    .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec()];
    TlsAcceptor::from(Arc::new(config))
}

async fn accept_tls(
    listener: &TcpListener,
    acceptor: &TlsAcceptor,
) -> io::Result<tokio_rustls::server::TlsStream<TcpStream>> {
    let (socket, _) = listener.accept().await.unwrap();
    let mut first = [0];
    assert_eq!(socket.peek(&mut first).await.unwrap(), 1);
    assert_eq!(
        first,
        [0x16],
        "expected a TLS handshake on the verified socket"
    );
    acceptor.accept(socket).await
}

async fn serve_rpc(listener: &TcpListener, acceptor: &TlsAcceptor, method: &str) {
    let socket = accept_tls(listener, acceptor).await.unwrap();
    assert_eq!(socket.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
    let mut connection = h2::server::handshake(socket).await.unwrap();
    let (request, mut response) = connection.accept().await.unwrap().unwrap();
    assert_eq!(request.uri().path(), method);
    assert_eq!(
        request.headers()["authorization"],
        "Bearer fixture-local-tls"
    );
    let mut frame = vec![0; 5];
    if method == control::SCREEN {
        let message = control::Image {
            image: Bytes::from(STANDARD.decode(PIXEL).unwrap()),
        };
        frame[1..5].copy_from_slice(&u32::try_from(message.encoded_len()).unwrap().to_be_bytes());
        message.encode(&mut frame).unwrap();
    }
    let headers = tauri::http::Response::builder()
        .header("content-type", "application/grpc")
        .header("grpc-status", "0")
        .body(())
        .unwrap();
    response
        .send_response(headers, false)
        .unwrap()
        .send_data(Bytes::from(frame), true)
        .unwrap();
    // Poll the connection until the client has received the reply and closed it.
    if let Some(Ok(_)) = connection.accept().await {
        panic!("unexpected second RPC");
    }
}

struct Fixture(PathBuf);

// Run an actual receiver from a directory different from the desktop's cwd.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[ignore = "child process for the relative certificate fixture"]
async fn relative_certificate_emulator() {
    let Some(fixture) = std::env::var_os("TAUMINUS_TEST_RELATIVE_TLS_DIR") else {
        return;
    };
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        cwd.canonicalize().unwrap(),
        PathBuf::from(fixture).canonicalize().unwrap()
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tls_server(CERT, KEY);
    let record = cwd.join(format!("pid_{}.ini", std::process::id()));
    fs::write(cwd.join("ready.tmp"), format!("port.serial=5554\ngrpc.port={port}\ngrpc.token=fixture-local-tls\ngrpc.server_cert=emulator.pem\n")).unwrap();
    fs::rename(cwd.join("ready.tmp"), record).unwrap();
    serve_rpc(&listener, &acceptor, control::STATUS).await;
    serve_rpc(&listener, &acceptor, control::SCREEN).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn relative_tls_certificate_uses_the_emulator_working_directory() {
    let fixture = Fixture(std::env::temp_dir().join(format!(
        "tauminus-avd-relative-tls-{:032x}",
        rand::random::<u128>()
    )));
    fs::create_dir(&fixture.0).unwrap();
    fs::write(fixture.0.join("emulator.pem"), CERT).unwrap();
    assert_ne!(
        std::env::current_dir().unwrap().canonicalize().unwrap(),
        fixture.0.canonicalize().unwrap()
    );
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "device_view::android::tls_receiver_tests::relative_certificate_emulator",
        ])
        .current_dir(&fixture.0)
        .env("TAUMINUS_TEST_RELATIVE_TLS_DIR", &fixture.0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let record = fixture.0.join(format!("pid_{}.ini", child.id().unwrap()));
    tokio::time::timeout(Duration::from_secs(30), async {
        while !record.exists() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "receiver exited before publishing"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let dirs = std::slice::from_ref(&fixture.0);
        let listing = super::super::tests::ANDROID.as_bytes();
        let selected = list(listing, dirs).await.unwrap();
        assert_eq!(selected.len(), 1);
        let bytes = capture_listed(listing, &selected[0].id, dirs)
            .await
            .unwrap();
        assert_eq!(STANDARD.encode(bytes), PIXEL);
        assert!(child.wait().await.unwrap().success());
    })
    .await
    .expect("relative certificate receiver did not finish");
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn advertised_tls_leaf_delivers_screenshot_and_rejects_a_different_peer() {
    let dir = Fixture(
        std::env::temp_dir().join(format!("tauminus-avd-tls-{:032x}", rand::random::<u128>())),
    );
    fs::create_dir(&dir.0).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cert_path = dir.0.join("emulator.pem");
    fs::write(&cert_path, CERT).unwrap();
    fs::write(
        dir.0.join(format!("pid_{}.ini", std::process::id())),
        format!("port.serial=5554\ngrpc.port={port}\ngrpc.token=fixture-local-tls\ngrpc.server_cert={}\n", cert_path.display()),
    ).unwrap();
    let dirs = [dir.0.clone()];
    let listing = super::super::tests::ANDROID.as_bytes();
    let trusted = tls_server(CERT, KEY);
    tokio::time::timeout(Duration::from_secs(30), async {
        let (targets, ()) = tokio::join!(list(listing, &dirs), serve_rpc(&listener, &trusted, control::STATUS));
        let targets = targets.unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].name, "emulator-5554");
        let id = &targets[0].id;
        let (image, ()) = tokio::join!(capture_listed(listing, id, &dirs), serve_rpc(&listener, &trusted, control::SCREEN));
        let image = image.unwrap();
        assert!(png(&image));
        assert_eq!(STANDARD.encode(image), PIXEL);

        // Keep the PID, registration, listener and selected target. Only the peer identity changes.
        let other = tls_server(OTHER_CERT, OTHER_KEY);
        let (finished, client_done) = tokio::sync::oneshot::channel();
        let capture = async {
            assert!(capture_listed(listing, id, &dirs).await.is_err());
            finished.send(()).unwrap();
        };
        let receiver = async {
            assert!(accept_tls(&listener, &other).await.is_err(), "unadvertised certificate was accepted");
            tokio::select! {
                biased;
                _ = listener.accept() => panic!("client reconnected after the certificate mismatch"),
                _ = client_done => {}
            }
        };
        tokio::join!(capture, receiver);
    }).await.expect("TLS receiver or client failed to finish");
}
