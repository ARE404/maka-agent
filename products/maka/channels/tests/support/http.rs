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

#![allow(dead_code)]

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use maka_channels::Endpoint;
use serde_json::Value;
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};

pub enum Reply {
    Json(Value),
    Status(u16, Value),
    Raw(u16, &'static str),
    Redirect,
    Hang,
}

pub struct Request {
    pub method: Method,
    pub uri: Uri,
    pub headers: HeaderMap,
    pub body: Value,
}

type ServerState = (Arc<Mutex<VecDeque<Reply>>>, mpsc::Sender<Request>);

pub struct Server {
    pub endpoint: Endpoint,
    requests: mpsc::Receiver<Request>,
    replies: Arc<Mutex<VecDeque<Reply>>>,
    task: JoinHandle<()>,
}

impl Server {
    pub fn push(&self, reply: Reply) {
        self.replies.lock().unwrap().push_back(reply);
    }
    pub async fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Endpoint::localhost(listener.local_addr().unwrap()).unwrap();
        let (sender, requests) = mpsc::channel(64);
        let replies = Arc::new(Mutex::new(replies.into()));
        let state = (replies.clone(), sender);
        let router = Router::new().fallback(handle).with_state(state);
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            endpoint,
            requests,
            replies,
            task,
        }
    }

    pub async fn request(&mut self) -> Request {
        tokio::time::timeout(Duration::from_secs(5), self.requests.recv())
            .await
            .unwrap()
            .unwrap()
    }

    pub fn done(&self) {
        assert!(
            self.replies.lock().unwrap().is_empty(),
            "unconsumed fixture responses"
        );
        assert!(self.requests.is_empty(), "unasserted HTTP requests");
        assert!(
            !self.task.is_finished(),
            "fixture server exited unexpectedly"
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn handle(
    State((replies, requests)): State<ServerState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    requests
        .try_send(Request {
            method,
            uri,
            headers,
            body,
        })
        .unwrap();
    let reply = replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected HTTP request");
    match reply {
        Reply::Json(body) => axum::Json(body).into_response(),
        Reply::Status(status, body) => {
            (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
        }
        Reply::Raw(status, body) => (StatusCode::from_u16(status).unwrap(), body).into_response(),
        Reply::Redirect => (StatusCode::FOUND, [("location", "/must-not-follow")]).into_response(),
        Reply::Hang => std::future::pending().await,
    }
}

pub fn secret(value: &str) -> maka_channels::Secret {
    maka_channels::Secret::new(value).unwrap()
}
