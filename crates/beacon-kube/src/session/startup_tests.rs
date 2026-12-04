use super::{ClusterId, ClusterSession};
use crate::connection::{ConnectionOptions, Proxy};
use kube::config::Kubeconfig;
use std::{net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

async fn connect(address: SocketAddr, scheme: &str) -> crate::Result<ClusterSession> {
    let config = Kubeconfig::from_yaml(&format!(
        "clusters:\n- name: test\n  cluster:\n    server: {scheme}://{address}\ncontexts:\n- name: test\n  context:\n    cluster: test\n"
    )).unwrap();
    ClusterSession::connect_config(
        ClusterId::new("test"),
        "test".into(),
        config,
        ConnectionOptions {
            proxy: Proxy::Direct,
            ..Default::default()
        },
    )
    .await
}

#[tokio::test]
async fn startup_recovers_from_resets_without_repeating_successful_reads() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let groups =
        r#"{"apiVersion":"apidiscovery.k8s.io/v2","kind":"APIGroupDiscoveryList","items":[]}"#;
    let server = tokio::spawn(async move {
        for (path, body) in [
            ("/version", None),
            ("/version", Some(r#"{"gitVersion":"v1.34.0-test"}"#)),
            ("/apis", None), // Aggregated discovery
            ("/apis", None), // Legacy fallback
            ("/apis", Some(groups)),
            ("/api", Some(groups)),
        ] {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.split_whitespace().nth(1), Some(path));
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            let mut socket = reader.into_inner();
            match body {
                None => socket.set_zero_linger().unwrap(),
                Some(body) => {
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        }
    });
    let session = tokio::time::timeout(Duration::from_secs(10), connect(address, "http"))
        .await
        .unwrap()
        .unwrap();
    server.await.unwrap();
    assert_eq!(session.version(), "v1.34.0-test");
}

#[tokio::test]
async fn repeated_tls_connection_resets_stop_after_three_attempts() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut attempts = 0;
    let server = async {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.read_u8().await.unwrap(); // Reset during the TLS handshake.
            socket.set_zero_linger().unwrap();
            attempts += 1;
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! {
            () = server => unreachable!(),
            result = connect(address, "https") => result,
        }
    })
    .await
    .unwrap();
    let error = result.err().expect("TLS peer kept resetting");
    assert!(
        matches!(&error, crate::Error::Connect { context, diagnosis } if context == "test" && !diagnosis.is_empty())
    );
    assert_eq!(attempts, 3, "{error}");
}

#[tokio::test]
async fn authentication_and_certificate_errors_fail_on_the_first_attempt() {
    use std::{future::ready, io};
    for error in [
        kube::Error::Auth(kube::client::AuthError::AuthExecStart(
            io::ErrorKind::TimedOut.into(),
        )),
        kube::Error::Service(
            io::Error::new(io::ErrorKind::InvalidData, "invalid certificate").into(),
        ),
        kube::Error::Api(Box::new(
            kube::core::Status::failure("access denied", "Forbidden").with_code(403),
        )),
    ] {
        let mut errors = [error].into_iter();
        let result = super::startup::read(&ClusterId::new("test"), "version", || {
            ready(Err::<(), _>(
                errors.next().expect("permanent error was retried"),
            ))
        })
        .await;
        assert!(result.is_err());
    }
}
