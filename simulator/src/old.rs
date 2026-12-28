use std::sync::Arc;

use kasa_core::crypto::xor;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinSet;

use crate::device::Device;

pub async fn serve(listener: TcpListener, device: Arc<Device>) {
    let mut connections = JoinSet::new();
    while let Ok((stream, _)) = listener.accept().await {
        while connections.try_join_next().is_some() {}
        connections.spawn(converse(stream, device.clone()));
    }
}

pub async fn announce(socket: UdpSocket, device: Arc<Device>) {
    let mut buffer = [0; 2048];
    while let Ok((size, from)) = socket.recv_from(&mut buffer).await {
        if let Ok(request) = serde_json::from_str::<Value>(&xor::decrypt(&buffer[..size])) {
            device.count_query();
            let answer = device.lock_face().answer(&request).to_string();
            let _ = socket.send_to(&xor::encrypt_udp(&answer), from).await;
        }
    }
}

async fn converse(mut stream: TcpStream, device: Arc<Device>) -> Option<()> {
    loop {
        let length = stream.read_u32().await.ok()?;
        let mut request = vec![0; length as usize];
        stream.read_exact(&mut request).await.ok()?;
        let request = serde_json::from_str(&xor::decrypt(&request)).ok()?;
        let answer = device.handle(&request)?;
        stream.write_all(&xor::encrypt(&answer.to_string())).await.ok()?;
    }
}
