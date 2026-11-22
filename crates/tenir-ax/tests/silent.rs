// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A server that never answers ends in an error, within the limits, not a
//! call that waits for ever.

use std::time::Duration;

use tenir_ax::{Ax, AxApi};

/// A TCP server that accepts and never says a word.
async fn silent() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            if let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
        }
    });
    format!("http://{address}")
}

/// The keeper's own limits are short enough for a tick.
#[test]
fn the_limits_are_set() {
    assert!(tenir_ax::CONNECT_LIMIT <= Duration::from_secs(10));
    assert!(tenir_ax::CALL_LIMIT <= Duration::from_secs(60));
}

#[tokio::test]
async fn a_silent_ax_ends_in_an_error() {
    let endpoint = silent().await;
    let call = async {
        let ax =
            Ax::connect_within(&endpoint, Duration::from_secs(2), Duration::from_secs(3)).await?;
        ax.list_tasks("growth").await
    };
    let ended = tokio::time::timeout(Duration::from_secs(20), call).await;
    assert!(
        matches!(ended, Ok(Err(_))),
        "the call ends in an error before 20s: {:?}",
        ended.map(|r| r.map(drop))
    );
}
