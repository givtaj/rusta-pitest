use std::{io, net::Ipv4Addr};

use reqwest::{Method, Url};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

use crate::{bench, cli};

pub async fn run(expect_status: u16) -> Result<bench::Report, bench::BenchError> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let url = Url::parse(&format!("http://{}/health", listener.local_addr()?))
        .expect("an IPv4 socket address makes a valid HTTP URL");
    let options = cli::Options {
        url,
        run: cli::RunOptions {
            requests: 1,
            concurrency: Some(1),
            rate: None,
            duration_secs: None,
            timeout_ms: 5000,
            expect_status: Some(expect_status),
        },
        headers: Default::default(),
    };
    let check = bench::run(Method::GET, options, None, Default::default());
    tokio::pin!(check);
    // Keep the fixture in this scope. Client completion (including its timeout)
    // drops any pending accept or read, with no background task to shut down.
    tokio::select! {
        result = &mut check => result,
        served = serve_once(listener) => {
            if let Err(error) = served {
                eprintln!("Demo server failed: {error}");
            }
            check.await
        }
    }
}

async fn serve_once(listener: TcpListener) -> io::Result<()> {
    let (mut stream, _) = listener.accept().await?;
    drop(listener);
    let mut headers = [0; 4096];
    let mut len = 0;
    while !headers[..len].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        let count = stream.read(&mut headers[len..]).await?;
        if count == 0 {
            return Err(io::Error::other("expected complete HTTP request headers"));
        }
        len += count;
    }
    if !headers[..len].starts_with(b"GET /health HTTP/1.1\r\n") {
        return Err(io::Error::other("expected GET /health"));
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .await
}
