use std::{error::Error as StdError, future::Future, io, time::Duration};

use crate::{ClusterId, Error, Result};

/// Retry just the failed startup read. Dropping the connection task cancels
/// both the pending request and the wait before its next attempt.
pub(super) async fn read<T, E, F>(
    id: &ClusterId,
    stage: &'static str,
    mut request: impl FnMut() -> F,
) -> Result<T>
where
    E: StdError + 'static,
    F: Future<Output = Result<T, E>>,
{
    let mut delays = [Duration::from_millis(500), Duration::from_secs(2)].into_iter();
    loop {
        let error = match request().await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let Some(delay) = delays.next().filter(|_| transient_transport(&error)) else {
            tracing::warn!(context = %id, stage, "cluster startup read failed");
            return Err(Error::connect(id, &error));
        };
        tracing::warn!(context = %id, stage, ?delay, error = %crate::error::diagnose(&error), "retrying cluster startup read");
        tokio::time::sleep(delay).await;
    }
}

fn transient_transport(error: &(dyn StdError + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if let Some(kube_error) = error.downcast_ref::<kube::Error>() {
            match kube_error {
                kube::Error::Service(_) => {}
                kube::Error::HyperError(http) => {
                    if http.is_timeout() || http.is_closed() || http.is_incomplete_message() {
                        return true;
                    }
                }
                _ => return false,
            }
        }
        if error.is::<kube::client::AuthError>() {
            return false;
        }
        if let Some(io) = error.downcast_ref::<io::Error>() {
            if matches!(
                io.kind(),
                io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::UnexpectedEof
            ) {
                return true;
            }
            // hyper-rustls wraps handshake errors in io::Error::other. Its
            // source() skips the wrapped error itself, including its OS kind.
            cause = io.get_ref().map(|inner| inner as &dyn StdError);
        } else {
            cause = error.source();
        }
    }
    false
}
