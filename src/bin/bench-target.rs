//! A minimal HTTP server used as a load-test target.
//!
//! It is intentionally dumb: read a request, write a fixed response, repeat.
//! Because it is built on the same runtime as `strike`, it can act as a
//! "fast" target that shows the client side overhead of the benchmark tool
//! without the noise of a real application.
//!
//! ```text
//! cargo run --release --bin bench-target -- 8080 [delay_us]
//! ```

use std::io;
use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const BODY: &[u8] = b"{\"ok\":true,\"service\":\"bench-target\"}";

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().and_then(|v| v.parse().ok()).unwrap_or(8080);
    let delay_us: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(0);

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(addr).await?;
    println!("bench-target listening on http://{addr} (delay {delay_us}us)");
    println!("try: strike http://{addr} -c 50 -d 10");

    loop {
        let (socket, peer) = listener.accept().await?;
        tokio::spawn(async move {
            if let Err(error) = handle(socket, delay_us).await {
                eprintln!("connection from {peer} failed: {error}");
            }
        });
    }
}

/// Serve one connection, keeping it alive for as long as the client wants.
async fn handle(mut socket: tokio::net::TcpStream, delay_us: u64) -> io::Result<()> {
    let mut buffer = vec![0u8; 16 * 1024];

    loop {
        let read = socket.read(&mut buffer).await?;
        if read == 0 {
            // The client closed the connection.
            return Ok(());
        }

        if delay_us > 0 {
            tokio::time::sleep(std::time::Duration::from_micros(delay_us)).await;
        }

        let mut head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            BODY.len()
        )
        .into_bytes();
        head.extend_from_slice(BODY);
        socket.write_all(&head).await?;
        socket.flush().await?;
    }
}
