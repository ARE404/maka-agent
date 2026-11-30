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

#[path = "../support/channel_cases.rs"]
mod channel_cases;
#[path = "../support/channel_protocols.rs"]
mod channel_protocols;
#[path = "../support/channel_protocols_extra.rs"]
mod channel_protocols_extra;
#[path = "../support/channel_servers.rs"]
mod channel_servers;
mod client_contract;
mod whatsapp_personal;

use crate::host_support::{self as host, Host, Result, Sandbox};
use channel_cases::{ProtocolPeer, Provider};
use futures_util::FutureExt;
use maka_app_client::{Client, Journal};
use maka_capabilities::call::{Attachments, ReadResource, ResourceEncoding};
use maka_mock_ai::{
    ControlPlaneConfig, FinishReason, MockAiBuilder, ModelEntry, NormalizedRequest, Protocol,
    TurnContext, TurnPlan, Usage,
};
use maka_plugin_core::{
    contract::ResourceType,
    operation::{OperationCleanup, OperationOutcome, OperationResult, Receipt},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    ops::Range,
    panic::AssertUnwindSafe,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const INTERNAL: &str = "INTERNAL-MODEL-TEXT-MUST-NEVER-REACH-THE-PROVIDER";
const LOCAL_ONLY: &str = "UNRELATED-LOCAL-SENDUSER";
const LOCAL_ACTIVE: &str = "UNRELATED-LIVE-LOCAL-SENDUSER";

struct Credential(Vec<u8>);

impl ReadResource for Credential {
    fn encoding(&self) -> ResourceEncoding {
        ResourceEncoding::Utf8
    }
    fn resource_type(&self) -> ResourceType {
        ResourceType {
            name: "maka.text.utf8".into(),
            version: 1,
        }
    }
    fn bytes(&self) -> usize {
        self.0.len()
    }
    fn metadata(&self) -> Value {
        json!({})
    }
    fn read(&self, range: Range<usize>) -> Result<Vec<u8>> {
        self.0
            .get(range)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "invalid synthetic credential range".into())
    }
}

async fn phase<T>(label: &str, work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(45), work)
        .await
        .map_err(|_| format!("deadline: {label}"))?
        .map_err(|error| format!("{label}: {error}"))
}

async fn mutate(
    client: &Client,
    endpoint: &str,
    method: &str,
    input: Value,
    secret: Option<&Value>,
) -> Result<Value> {
    let mut resources = Attachments::new();
    if let Some(secret) = secret {
        let secret: Arc<dyn ReadResource> = Arc::new(Credential(secret.to_string().into_bytes()));
        resources.insert("secret".into(), secret);
    }
    phase(&format!("{endpoint}.{method}"), async {
        let id = Uuid::new_v4();
        let call = if endpoint == "settings" {
            client
                .settings_mutation(id, endpoint, method, input, resources)
                .await?
        } else {
            client
                .mutation(
                    id,
                    endpoint,
                    method,
                    input,
                    resources,
                    None,
                    json!({"kind":"native-channel-e2e"}),
                )
                .await?
        };
        call.prepare().await?;
        let mut result = call.confirm().await?;
        if endpoint == "settings" {
            client.operation_for_settings(id).await?;
            let mut poll = tokio::time::interval(Duration::from_millis(20));
            while matches!(
                &result.receipt,
                Receipt::NotRecorded
                    | Receipt::Unavailable { .. }
                    | Receipt::Recorded {
                        cleanup: OperationCleanup::Unconfirmed,
                        ..
                    }
            ) {
                poll.tick().await;
                result = client.recover(id).await?;
            }
            assert!(client.pending_settings().await?.is_empty());
        }
        match result.receipt {
            Receipt::Recorded {
                outcome:
                    OperationOutcome::Returned {
                        result: OperationResult::Success { value },
                    },
                cleanup: OperationCleanup::Confirmed,
                ..
            } => Ok(value),
            other => Err(format!(
                "recorded success and confirmed cleanup required: {other:?}"
            )),
        }
    })
    .await
}

async fn bootstrap(sandbox: &Sandbox, base: &str) -> Result<()> {
    let mut command =
        host::command_for(&crate::maka_executable(), &sandbox.home, &sandbox.workspace);
    let mut child = command
        .args(["host", "init", "--settings-stdin", "--root"])
        .arg(&sandbox.root)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| error.to_string())?;
    let result = phase("initialize isolated Host settings", async {
        let input = json!({
            "connections":[{"slug":"channel-e2e","provider":"openai-compatible","configuration":{"baseUrl":base},
                "apiKey":"synthetic-model-key","enabled":true,"enabledModelIds":["gpt-4.1"],
                "modelOverrides":{"gpt-4.1":{"codeMode":false,"apiProtocol":"openai-chat-completions"}}}],
            "defaultTarget":{"slug":"channel-e2e","modelId":"gpt-4.1"},
            "projectDirectoryRoots":[{"label":"Channel E2E","path":sandbox.workspace}]
        });
        let mut input_pipe = child.stdin.take().ok_or("initial settings stdin missing")?;
        input_pipe.write_all(input.to_string().as_bytes()).await.map_err(|error| error.to_string())?;
        input_pipe.shutdown().await.map_err(|error| error.to_string())?;
        drop(input_pipe);
        let status = child.wait().await.map_err(|error| error.to_string())?;
        if !status.success() { return Err(format!("Host initialization exited {status}")); }
        Ok(())
    }).await;
    if result.is_err()
        && child
            .try_wait()
            .map_err(|error| error.to_string())?
            .is_none()
    {
        child.start_kill().map_err(|error| error.to_string())?;
        child.wait().await.map_err(|error| error.to_string())?;
    }
    result
}

async fn channel(client: &Client, id: &str) -> Result<Value> {
    let query = client.query("settings", "channelQuery", json!({})).await?;
    query["channels"]
        .as_array()
        .ok_or("channelQuery.channels missing")?
        .iter()
        .find(|row| row["id"] == id)
        .cloned()
        .ok_or_else(|| "configured channel missing".into())
}

async fn pending_pair(
    client: &Client,
    id: &str,
    conversation: &str,
    sender: &str,
) -> Result<Value> {
    phase("durable pending source pairing", async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            let row = channel(client, id).await?;
            if row["pairings"]
                .as_array()
                .ok_or("pairings missing")?
                .iter()
                .any(|pairing| {
                    pairing["conversationId"] == conversation
                        && pairing["senderId"] == sender
                        && pairing["approved"] == false
                })
            {
                return Ok(row);
            }
        }
    })
    .await
}

async fn settled_outbox(client: &Client, message_id: &str) -> Result<Value> {
    phase("SendUser outbox and terminal original Turn", async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            let outbox = client.query("agent", "botOutbox", json!({})).await?;
            let Some(message) = outbox["messages"].as_array().and_then(|messages| {
                messages
                    .iter()
                    .find(|message| message["messageId"] == message_id)
            }) else {
                continue;
            };
            let observation = client
                .query("agent", "observe", json!({"sessionId":outbox["sessionId"]}))
                .await?;
            if observation["lastCompletedTurnId"] == message["turnId"]
                && message["turnId"].is_string()
            {
                return Ok(outbox);
            }
        }
    })
    .await
}

struct Enrollment {
    id: String,
    installation: Value,
    session: Value,
}

async fn enroll(
    client: &Client,
    peer: &mut ProtocolPeer,
    model_calls: &Mutex<BTreeMap<String, usize>>,
) -> Result<Enrollment> {
    let provider = peer.provider();
    let setup = client.query("settings", "channelQuery", json!({})).await?;
    let mut supported = setup["providers"]
        .as_array()
        .ok_or("provider catalog missing")?
        .iter()
        .map(|provider| {
            provider["id"]
                .as_str()
                .ok_or_else(|| "provider id missing".to_string())
        })
        .collect::<Result<Vec<_>>>()?;
    supported.sort_unstable();
    let mut covered = Provider::ALL.map(Provider::name).to_vec();
    covered.push("whatsapp_personal");
    covered.sort_unstable();
    assert_eq!(
        supported, covered,
        "every native channel needs a Host protocol case"
    );
    let selected = serde_json::to_value(client.describe("agent").await?.provider)
        .map_err(|error| error.to_string())?;
    let installation =
        setup["installations"]
            .as_array()
            .and_then(|installations| {
                installations
                    .iter()
                    .find(|installation| installation["id"] == selected)
            })
            .ok_or(
                "Host catalog did not expose the selected Agent as a bot-capable installation",
            )?["id"]
            .clone();
    assert!(installation.as_array().is_some_and(|id| !id.is_empty()));
    let opened = mutate(client, "agent", "openBot", json!({}), None).await?;
    assert_eq!(opened["kind"], "opened");
    let session = opened["sessionId"].clone();
    let catalog = client
        .query("settings", "connections", json!({"kind":"start"}))
        .await?;
    assert_eq!(catalog["kind"], "ready", "{catalog}");
    let target = &catalog["defaultTarget"];
    assert_eq!(
        target["modelId"], "gpt-4.1",
        "synthetic model must be initialized"
    );
    let selected = mutate(client, "agent", "selectBackend", json!({
        "sessionId":session,"backend":{"kind":"model","connectionId":target["connectionId"],"modelId":target["modelId"]}
    }), None).await?;
    assert_eq!(selected["kind"], "committed", "{selected}");
    let sent = mutate(
        client,
        "agent",
        "send",
        json!({"sessionId":session,"message":LOCAL_ONLY,"delivery":"queue"}),
        None,
    )
    .await?;
    assert_eq!(sent["kind"], "queued", "{sent}");
    settled_outbox(client, LOCAL_ONLY).await?;

    let id = Uuid::new_v4().to_string();
    let mut save = json!({"id":id,"expectedRevision":0,"installationId":[Uuid::new_v4()],
        "provider":provider.name(),"enabled":true,"config":peer.config(),"credential":"replace"});
    let rejected = mutate(
        client,
        "settings",
        "channelSave",
        save.clone(),
        Some(peer.credentials()),
    )
    .await?;
    assert_eq!(
        rejected["kind"], "rejected",
        "unknown installation must not fall back to the default Agent"
    );
    save["installationId"] = installation.clone();
    let saved = mutate(
        client,
        "settings",
        "channelSave",
        save,
        Some(peer.credentials()),
    )
    .await?;
    assert_eq!(saved["kind"], "applied", "{saved}");
    phase("synthetic provider handshake", peer.ready()).await?;
    peer.emit(40, provider.sender(), "UNPAIRED-MUST-NOT-INVOKE-MODEL")
        .await?;
    let pending = pending_pair(client, &id, provider.conversation(), provider.sender()).await?;
    assert_eq!(
        model_calls
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        [LOCAL_ONLY]
    );
    peer.assert_no_extra_replies();

    let paired = mutate(
        client,
        "settings",
        "channelPair",
        json!({"id":id,"expectedRevision":pending["revision"],
        "conversationId":provider.conversation(),"senderId":provider.sender(),"approved":true}),
        None,
    )
    .await?;
    assert_eq!(paired["kind"], "applied", "{paired}");
    phase("provider handshake after pairing revision", peer.ready()).await?;
    Ok(Enrollment {
        id,
        installation,
        session,
    })
}

async fn deliver(
    client: &Client,
    peer: &mut ProtocolPeer,
    model_calls: &Mutex<BTreeMap<String, usize>>,
    enrollment: Enrollment,
) -> Result<()> {
    let provider = peer.provider();
    let Enrollment {
        id,
        installation,
        session,
    } = enrollment;
    phase("provider handshake after Host restart", peer.ready()).await?;
    let sent = mutate(
        client,
        "agent",
        "send",
        json!({"sessionId":session,"message":LOCAL_ACTIVE,"delivery":"queue"}),
        None,
    )
    .await?;
    assert_eq!(sent["kind"], "queued", "{sent}");
    settled_outbox(client, LOCAL_ACTIVE).await?;

    let first = format!("{}-INBOUND-A", provider.name());
    peer.emit(41, provider.sender(), &first).await?;
    phase(
        "first wire SendUser delivery",
        peer.next_reply(41, &format!("PUBLIC:{first}")),
    )
    .await?;
    let first_outbox = settled_outbox(client, &first).await?;
    assert_eq!(first_outbox["sessionId"], session);
    phase("Host query records current source delivery proof", async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            let row = channel(client, &id).await?;
            if row["pairings"]
                .as_array()
                .ok_or("pairings missing")?
                .iter()
                .any(|pairing| {
                    pairing["conversationId"] == provider.conversation_for(provider.sender())
                        && pairing["senderId"] == provider.sender()
                        && pairing["approved"] == true
                        && pairing["replyDelivered"] == true
                })
            {
                return Ok(());
            }
        }
    })
    .await?;

    peer.emit(41, provider.sender(), &first).await?;
    let stranger = provider.stranger();
    peer.emit(42, stranger, "UNPAIRED-STRANGER-MUST-NOT-INVOKE-MODEL")
        .await?;
    pending_pair(client, &id, &provider.conversation_for(stranger), stranger).await?;
    let second = format!("{}-INBOUND-B", provider.name());
    peer.emit(43, provider.sender(), &second).await?;
    phase(
        "second wire SendUser delivery",
        peer.next_reply(43, &format!("PUBLIC:{second}")),
    )
    .await?;
    let outbox = settled_outbox(client, &second).await?;
    let messages = outbox["messages"]
        .as_array()
        .ok_or("Bot outbox messages missing")?;
    assert_eq!(
        messages.len(),
        4,
        "two local and two channel SendUser messages only"
    );
    assert_eq!(messages[0]["messageId"], LOCAL_ONLY);
    assert_eq!(messages[1]["messageId"], LOCAL_ACTIVE);
    assert_eq!(messages[2]["messageId"], first);
    assert_eq!(messages[3]["messageId"], second);
    assert_ne!(messages[2]["turnId"], messages[3]["turnId"]);
    assert!(
        messages
            .iter()
            .all(|message| !message["text"].as_str().unwrap().contains(INTERNAL))
    );
    assert_eq!(
        *model_calls.lock().unwrap(),
        BTreeMap::from([
            (LOCAL_ONLY.into(), 2),
            (LOCAL_ACTIVE.into(), 2),
            (first, 2),
            (second, 2)
        ])
    );
    let row = channel(client, &id).await?;
    assert_eq!(row["installationId"], installation);
    assert_eq!(row["credentialConfigured"], true);
    let stranger_pair = row["pairings"]
        .as_array()
        .ok_or("pairings missing")?
        .iter()
        .find(|pairing| pairing["senderId"] == stranger)
        .ok_or("stranger pairing missing")?;
    assert_eq!(stranger_pair["replyDelivered"], false);
    for secret in peer.credentials().as_object().unwrap().values() {
        assert!(
            !row.to_string().contains(secret.as_str().unwrap()),
            "channel query leaked credential"
        );
    }
    peer.assert_no_extra_replies();
    Ok(())
}

async fn connect(
    sandbox: &Sandbox,
    peer: &ProtocolPeer,
    process: &mut Option<Host>,
) -> Result<Client> {
    let mut command =
        host::command_for(&crate::maka_executable(), &sandbox.home, &sandbox.workspace);
    command
        .env(
            "MAKA_CHANNEL_TEST_ENDPOINTS",
            json!({(peer.provider().name()):peer.endpoint()}).to_string(),
        )
        .args(["host", "serve", "--root"])
        .arg(&sandbox.root);
    *process = Some(Host::spawn_service(command)?);
    let (host, _) = phase("actual Host startup", process.as_mut().unwrap().ready()).await?;
    let journal = Journal::open(&sandbox.journal).await?;
    Client::new(host, journal, "receipts".into())
}

async fn model_server(
    provider: &'static str,
    model_calls: &Arc<Mutex<BTreeMap<String, usize>>>,
) -> maka_mock_ai::MockAiServer {
    let calls = model_calls.clone();
    MockAiBuilder::new().control(ControlPlaneConfig { models: vec![ModelEntry::simple("gpt-4.1")], ..Default::default() })
        .handler_fn(move |request: &NormalizedRequest, _: &TurnContext| {
            assert_eq!(request.protocol, Protocol::OpenaiChatCompletions);
            let messages = request.raw_body["messages"].as_array().expect("model messages");
            let user = messages.iter().rev().find(|message| message["role"] == "user").expect("channel user input")["content"].to_string();
            assert!(!user.contains("context-"), "iLink reply context leaked into model input");
            let marker = [LOCAL_ONLY.to_owned(), LOCAL_ACTIVE.to_owned(), format!("{provider}-INBOUND-A"), format!("{provider}-INBOUND-B")]
                .into_iter().find(|marker| user.contains(marker)).unwrap_or_else(|| panic!("unexpected admitted model input: {user}"));
            let mut calls = calls.lock().unwrap();
            let count = calls.entry(marker.clone()).or_default();
            *count += 1;
            match *count {
                1 => {
                    assert!(request.raw_body["tools"].as_array().expect("model tools").iter().any(|tool| tool["function"]["name"] == "SendUser"));
                    TurnPlan::new().with_response_id(format!("send-{marker}")).push_text(INTERNAL)
                        .push_tool_call(format!("call-{marker}"), "SendUser", json!({"messageId":marker,"messages":[{"text":format!("PUBLIC:{marker}")}]}))
                        .with_usage(Usage::new(100, 10)).finish(FinishReason::ToolCalls)
                },
                2 => TurnPlan::new().with_response_id(format!("final-{marker}")).push_text(INTERNAL).with_usage(Usage::new(100, 10)).finish(FinishReason::Stop),
                _ => panic!("duplicate ingress executed another model Turn for {marker}"),
            }
        }).start().await.expect("synthetic model server")
}

async fn acceptance(provider: Provider) {
    let sandbox = Sandbox::new()
        .await
        .expect("isolated temporary Root/HOME/workspace");
    let model_calls = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
    let model = model_server(provider.name(), &model_calls).await;
    let mut peer = ProtocolPeer::open(provider)
        .await
        .expect("local synthetic provider");
    let mut process = None;
    let mut client = None;
    let outcome = AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(180), async {
        bootstrap(&sandbox, &model.base_url()).await?;
        client = Some(connect(&sandbox, &peer, &mut process).await?);
        let enrollment = enroll(client.as_ref().unwrap(), &mut peer, &model_calls).await?;
        phase(
            "close SDK before Host restart",
            client.take().unwrap().close(),
        )
        .await?;
        phase(
            "reap exact Host before restart",
            process.as_mut().unwrap().cleanup(),
        )
        .await?;
        process = None;
        client = Some(connect(&sandbox, &peer, &mut process).await?);
        deliver(
            client.as_ref().unwrap(),
            &mut peer,
            &model_calls,
            enrollment,
        )
        .await
    }))
    .catch_unwind()
    .await;
    let mut cleanup = Vec::new();
    if let Some(client) = client {
        if let Err(error) = phase("SDK close", client.close()).await {
            cleanup.push(error);
        }
    }
    if let Some(mut process) = process {
        if let Err(error) = phase("owned Host kill/wait/EOF", process.cleanup()).await {
            cleanup.push(error);
        }
    }
    if std::panic::catch_unwind(AssertUnwindSafe(|| peer.assert_no_extra_replies())).is_err() {
        cleanup.push("unexpected provider send observed after Host stopped".into());
    }
    if let Err(error) = phase("protocol-server task cleanup", peer.shutdown()).await {
        cleanup.push(error);
    }
    cleanup.extend(model.shutdown_taking_panics().await);
    match outcome {
        Ok(Ok(Ok(()))) => assert!(cleanup.is_empty(), "{cleanup:?}"),
        Ok(Ok(Err(error))) => panic!(
            "{} channel acceptance: {error}; cleanup: {cleanup:?}",
            provider.name()
        ),
        Ok(Err(error)) => panic!(
            "{} channel acceptance deadline: {error}; cleanup: {cleanup:?}",
            provider.name()
        ),
        Err(panic) => {
            eprintln!("channel cleanup: {cleanup:?}");
            std::panic::resume_unwind(panic);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn telegram_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Telegram).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wechat_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Wechat).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn discord_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Discord).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn qq_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Qq).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatsapp_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Whatsapp).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wecom_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Wecom).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dingtalk_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Dingtalk).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn feishu_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Feishu).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slack_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::Slack).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wechat_bridge_host_ingress_selected_installation_senduser_outbox() {
    acceptance(Provider::WechatBridge).await;
}
