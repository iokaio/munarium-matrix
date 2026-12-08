// SPDX-License-Identifier: Apache-2.0
use munarium_matrix_client::{ClientError, MatrixClient};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

async fn serve_version(mut stream: impl AsyncRead + AsyncWrite + Unpin, redirect: Option<u16>) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await.unwrap());
    }
    let response = if let Some(port) =
        redirect.filter(|_| request.starts_with(b"GET /redirect/version HTTP/1.1\r\n"))
    {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/version\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    } else {
        assert!(request.starts_with(b"GET /version HTTP/1.1\r\n"));
        let body = r#"{"version":"1.6.0","role":"all","target_server_version":"1.5.2","contract_version":"0.1.0","lockstep_ok":true}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

async fn mxctl(url: String, bundle: Option<&Path>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mxctl"));
    command
        .arg("version")
        .env("MUNARIUM_MATRIX_URL", url)
        .env_remove("MUNARIUM_MATRIX_TOKEN")
        .env_remove("MUNARIUM_MATRIX_CA_BUNDLE_FILE");
    if let Some(path) = bundle {
        command.env("MUNARIUM_MATRIX_CA_BUNDLE_FILE", path);
    }
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn private_ca_requires_bundle_and_matching_host() {
    munarium_matrix_adapter::install_crypto_provider();
    let mut root = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let root_key = rcgen::KeyPair::generate().unwrap();
    let root = root.self_signed(&root_key).unwrap();
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    leaf.distinguished_name
        .push(rcgen::DnType::CommonName, "localhost");
    leaf.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = leaf.signed_by(&leaf_key, &root, &root_key).unwrap();
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            leaf_key.serialize_der().try_into().unwrap(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let plaintext_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let plaintext_port = plaintext_listener.local_addr().unwrap().port();
    let plaintext = tokio::spawn(async move {
        loop {
            let (socket, _) = plaintext_listener.accept().await.unwrap();
            tokio::spawn(serve_version(socket, None));
        }
    });
    let server = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(socket).await else {
                    return;
                };
                serve_version(tls, Some(plaintext_port)).await;
            });
        }
    });

    let directory = tempfile::tempdir().unwrap();
    let bundle = directory.path().join("ca.pem");
    std::fs::write(&bundle, root.pem()).unwrap();
    let url = format!("https://localhost:{port}");
    let wrong_host = format!("https://127.0.0.1:{port}");

    let untrusted = MatrixClient::new(&url, None).version().await;
    assert!(matches!(untrusted, Err(ClientError::Transport(_))));
    let trusted = MatrixClient::with_ca_bundle_file(&url, None, &bundle).unwrap();
    assert_eq!(trusted.version().await.unwrap().version, "1.6.0");
    let mismatched = MatrixClient::with_ca_bundle_file(&wrong_host, None, &bundle).unwrap();
    assert!(matches!(
        mismatched.version().await,
        Err(ClientError::Transport(_))
    ));

    let redirect =
        MatrixClient::with_ca_bundle_file(&format!("{url}/redirect"), None, &bundle).unwrap();
    assert!(matches!(
        redirect.version().await,
        Err(ClientError::Transport(_))
    ));
    let http = MatrixClient::new(&format!("http://127.0.0.1:{plaintext_port}"), None);
    assert_eq!(http.version().await.unwrap().version, "1.6.0");

    assert_eq!(mxctl(url.clone(), None).await.status.code(), Some(1));
    let trusted = mxctl(url, Some(&bundle)).await;
    assert!(
        trusted.status.success(),
        "{:?}",
        String::from_utf8_lossy(&trusted.stderr)
    );
    assert!(String::from_utf8_lossy(&trusted.stdout).contains("1.6.0"));
    assert_eq!(
        mxctl(wrong_host, Some(&bundle)).await.status.code(),
        Some(1)
    );
    server.abort();
    plaintext.abort();
}

#[tokio::test]
#[ignore = "needs a TLS Matrix, MUNARIUM_MATRIX_TEST_URL and MUNARIUM_MATRIX_CA_BUNDLE_FILE"]
async fn private_ca_against_matrix() {
    munarium_matrix_adapter::install_crypto_provider();
    let url = std::env::var("MUNARIUM_MATRIX_TEST_URL").expect("Matrix TLS endpoint");
    assert!(
        url.starts_with("https://"),
        "the live caller test needs TLS"
    );
    let bundle = std::env::var_os("MUNARIUM_MATRIX_CA_BUNDLE_FILE").expect("Matrix CA bundle");
    let bundle = Path::new(&bundle);
    let token = std::env::var("MUNARIUM_MATRIX_TEST_TOKEN").ok();
    let untrusted = MatrixClient::new(&url, token.as_deref()).version().await;
    assert!(matches!(untrusted, Err(ClientError::Transport(_))));
    let trusted = MatrixClient::with_ca_bundle_file(&url, token.as_deref(), bundle).unwrap();
    assert!(!trusted.version().await.unwrap().version.is_empty());
    trusted.list("datasources", false).await.unwrap();

    assert_eq!(mxctl(url.clone(), None).await.status.code(), Some(1));
    let trusted = mxctl(url, Some(bundle)).await;
    assert!(
        trusted.status.success(),
        "{}",
        String::from_utf8_lossy(&trusted.stderr)
    );
}
