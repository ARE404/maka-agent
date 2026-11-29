/*
 * Licensed to the Apache Software Foundation (ASF) under one
 * or more contributor license agreements.  See the NOTICE file
 * distributed with this work for additional information
 * regarding copyright ownership.  The ASF licenses this file
 * to you under the Apache License, Version 2.0 (the
 * "License"); you may not use this file except in compliance
 * with the License.  You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing,
 * software distributed under the License is distributed on an
 * "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
 * KIND, either express or implied.  See the License for the
 * specific language governing permissions and limitations
 * under the License.
 */

use super::*;
use tokio::{io::DuplexStream, task::JoinHandle, time::advance};
use tokio_tungstenite::tungstenite::protocol::Role;

struct Peer {
    socket: WebSocketStream<DuplexStream>,
    deliveries: mpsc::Receiver<Delivery>,
    task: JoinHandle<(QqGateway, Result<()>)>,
    auth: Value,
}

fn gateway() -> QqGateway {
    QqGateway::with_endpoints(
        "synthetic-app",
        Secret::new("synthetic-secret").unwrap(),
        MESSAGE_INTENTS,
        Endpoint::new("http://127.0.0.1:1/").unwrap(),
        Endpoint::new("http://127.0.0.1:1/").unwrap(),
    )
    .unwrap()
}

async fn start(mut gateway: QqGateway, heartbeat_ms: u64) -> Peer {
    let (client, server) = tokio::io::duplex(8192);
    let client = WebSocketStream::from_raw_socket(client, Role::Client, None).await;
    let mut socket = WebSocketStream::from_raw_socket(server, Role::Server, None).await;
    let (sender, deliveries) = mpsc::channel(64);
    let task = tokio::spawn(async move {
        let result = gateway
            .receive(
                client,
                Secret::new("synthetic-token").unwrap(),
                Instant::now() + Duration::from_secs(7200),
                &sender,
            )
            .await;
        (gateway, result)
    });
    write_payload(
        &mut socket,
        json!({"op":10,"d":{"heartbeat_interval":heartbeat_ms}}),
    )
    .await
    .unwrap();
    let auth = read_payload(&mut socket).await.unwrap();
    Peer {
        socket,
        deliveries,
        task,
        auth,
    }
}

async fn ready(peer: &mut Peer) {
    write_payload(
        &mut peer.socket,
        json!({"op":0,"s":1,"t":"READY","d":{"session_id":"synthetic-session"}}),
    )
    .await
    .unwrap();
}

async fn heartbeat(peer: &mut Peer, expected_sequence: u64) {
    write_payload(&mut peer.socket, json!({"op":1}))
        .await
        .unwrap();
    assert_eq!(
        read_payload(&mut peer.socket).await.unwrap(),
        json!({"op":1,"d":expected_sequence})
    );
    write_payload(&mut peer.socket, json!({"op":11}))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn admission_deadline_keeps_heartbeats_live_and_replays_before_resumed() {
    let mut peer = start(gateway(), 1000).await;
    ready(&mut peer).await;
    let event = json!({"op":0,"s":2,"t":"C2C_MESSAGE_CREATE","d":{"id":"input","author":{"user_openid":"peer"},"content":"hello"}});
    write_payload(&mut peer.socket, event.clone())
        .await
        .unwrap();
    let unacknowledged = peer.deliveries.recv().await.unwrap();
    for _ in 0..29 {
        advance(Duration::from_secs(1)).await;
        assert_eq!(
            read_payload(&mut peer.socket).await.unwrap(),
            json!({"op":1,"d":2})
        );
        write_payload(&mut peer.socket, json!({"op":11}))
            .await
            .unwrap();
        tokio::task::yield_now().await;
    }
    advance(Duration::from_secs(1)).await;
    let (gateway, result) = peer.task.await.unwrap();
    assert!(matches!(result, Err(Error::Backpressure)));
    assert!(unacknowledged.ack.send(true).is_err());
    let mut peer = start(gateway, 1000).await;
    assert_eq!(
        peer.auth,
        json!({"op":6,"d":{"token":"QQBot synthetic-token","session_id":"synthetic-session","seq":1}})
    );
    write_payload(&mut peer.socket, event).await.unwrap();
    let delivery = peer.deliveries.recv().await.unwrap();
    assert_eq!(delivery.message.id, "input");
    delivery.ack.send(true).unwrap();
    write_payload(&mut peer.socket, json!({"op":0,"s":3,"t":"RESUMED","d":""}))
        .await
        .unwrap();
    heartbeat(&mut peer, 3).await;
    write_payload(&mut peer.socket, json!({"op":7}))
        .await
        .unwrap();
    let (gateway, result) = peer.task.await.unwrap();
    result.unwrap();
    let mut peer = start(gateway, 1000).await;
    assert_eq!(peer.auth["d"]["seq"], 3);
    write_payload(&mut peer.socket, json!({"op":7}))
        .await
        .unwrap();
    peer.task.await.unwrap().1.unwrap();
}

#[tokio::test(start_paused = true)]
async fn heartbeat_requests_cannot_extend_a_missing_ack_deadline() {
    let mut peer = start(gateway(), 1000).await;
    ready(&mut peer).await;
    write_payload(&mut peer.socket, json!({"op":1}))
        .await
        .unwrap();
    assert_eq!(read_payload(&mut peer.socket).await.unwrap()["d"], 1);
    advance(Duration::from_millis(500)).await;
    write_payload(&mut peer.socket, json!({"op":1}))
        .await
        .unwrap();
    assert_eq!(read_payload(&mut peer.socket).await.unwrap()["d"], 1);
    advance(Duration::from_millis(500)).await;
    assert!(matches!(
        peer.task.await.unwrap().1,
        Err(Error::HeartbeatTimeout)
    ));
}

#[tokio::test(start_paused = true)]
async fn missing_ready_times_out_even_with_healthy_transport() {
    let mut peer = start(gateway(), 60_000).await;
    assert_eq!(peer.auth["op"], 2);
    write_payload(&mut peer.socket, json!({"op":1}))
        .await
        .unwrap();
    assert_eq!(
        read_payload(&mut peer.socket).await.unwrap(),
        json!({"op":1,"d":null})
    );
    write_payload(&mut peer.socket, json!({"op":11}))
        .await
        .unwrap();
    advance(Duration::from_secs(30)).await;
    assert!(matches!(
        peer.task.await.unwrap().1,
        Err(Error::HandshakeTimeout)
    ));
}

#[test]
fn discovery_trust_boundary_distinguishes_official_and_fixture_hosts() {
    for url in [
        "wss://api.bot.qq.com/websocket/",
        "wss://api.sgroup.qq.com/websocket",
    ] {
        assert!(gateway_url(url, false).is_ok());
        assert!(gateway_url(url, true).is_err());
    }
    for url in ["ws://127.0.0.1:1234/", "ws://[::1]:1234/"] {
        assert!(gateway_url(url, true).is_ok());
        assert!(gateway_url(url, false).is_err());
    }
    for url in [
        "wss://evil.example/",
        "wss://api.bot.qq.com.evil.example/",
        "wss://api.bot.qq.com:444/",
        "wss://user@api.bot.qq.com/",
        "wss://api.bot.qq.com/#secret",
        "ws://localhost/",
    ] {
        assert!(gateway_url(url, false).is_err());
        assert!(gateway_url(url, true).is_err());
    }
}
