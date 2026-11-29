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

use prost::Message;
use serde_json::{Value, json};

#[derive(Clone, PartialEq, Message)]
pub struct Header {
    #[prost(string, required, tag = "1")]
    pub key: String,
    #[prost(string, required, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct Frame {
    #[prost(uint64, required, tag = "1")]
    pub seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    pub log_id: u64,
    #[prost(int32, required, tag = "3")]
    pub service: i32,
    #[prost(int32, required, tag = "4")]
    pub method: i32,
    #[prost(message, repeated, tag = "5")]
    pub headers: Vec<Header>,
    #[prost(string, optional, tag = "6")]
    pub payload_encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub payload_type: Option<String>,
    #[prost(bytes = "vec", optional, tag = "8")]
    pub payload: Option<Vec<u8>>,
    #[prost(string, optional, tag = "9")]
    pub log_id_new: Option<String>,
}

impl Frame {
    pub fn event(message: u64, sequence: u64, sender: &str, text: &str) -> Self {
        let event = json!({"header":{"event_type":"im.message.receive_v1","event_id":message.to_string()},"event":{
            "sender":{"sender_type":"user","sender_id":{"open_id":sender}},
            "message":{"chat_id":"feishu-chat","message_id":message.to_string(),"message_type":"text","content":json!({"text":text}).to_string()}
        }});
        Self {
            seq_id: sequence,
            log_id: sequence,
            service: 1,
            method: 1,
            headers: vec![Header {
                key: "type".into(),
                value: "event".into(),
            }],
            payload: Some(event.to_string().into_bytes()),
            ..Self::default()
        }
    }

    pub fn respond(mut self) -> Option<Self> {
        if self.method == 0 {
            assert_eq!(self.service, 1);
            assert_eq!(
                self.headers
                    .iter()
                    .find(|header| header.key == "type")
                    .map(|header| header.value.as_str()),
                Some("ping")
            );
            self.headers = vec![Header {
                key: "type".into(),
                value: "pong".into(),
            }];
            self.payload = None;
            Some(self)
        } else {
            assert_eq!(self.method, 1);
            let response: Value =
                serde_json::from_slice(self.payload.as_deref().expect("Feishu ACK payload"))
                    .expect("Feishu JSON ACK");
            assert_eq!(response["code"], 200, "Feishu durable admission failed");
            None
        }
    }
}
