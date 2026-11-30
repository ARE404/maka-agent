use super::*;
use std::path::PathBuf;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{UnixListener, UnixStream},
};

const PROVIDER: &str = "whatsapp_personal";
const OWNER: &str = "15550000001@s.whatsapp.net";
const STRANGER: &str = "15550000002@s.whatsapp.net";
const FIRST: &str = "whatsapp_personal-INBOUND-A";
const SECOND: &str = "whatsapp_personal-INBOUND-B";

struct Companion {
    listener: UnixListener,
    socket: PathBuf,
    script: PathBuf,
    connection: Option<BufReader<UnixStream>>,
}

impl Companion {
    async fn new(sandbox: &Sandbox) -> Result<Self> {
        let socket = sandbox.directory.path().join("wa.sock");
        let script = sandbox.directory.path().join("whatsapp_companion.mjs");
        tokio::fs::write(
            &script,
            include_str!("../../support/whatsapp_companion.mjs"),
        )
        .await
        .map_err(|error| error.to_string())?;
        let listener = UnixListener::bind(&socket).map_err(|error| error.to_string())?;
        Ok(Self {
            listener,
            socket,
            script,
            connection: None,
        })
    }

    async fn accept(&mut self, auth: &Value) -> Result<()> {
        assert!(
            self.connection.is_none(),
            "previous companion must reach EOF"
        );
        let (stream, _) = phase("spawned companion connects to private fixture", async {
            self.listener
                .accept()
                .await
                .map_err(|error| error.to_string())
        })
        .await?;
        self.connection = Some(BufReader::new(stream));
        assert_eq!(self.read().await?, json!({"type":"start", "auth":auth}));
        Ok(())
    }

    async fn read(&mut self) -> Result<Value> {
        phase("companion native command", async {
            let mut line = String::new();
            let length = self
                .connection
                .as_mut()
                .ok_or("companion disconnected")?
                .read_line(&mut line)
                .await
                .map_err(|error| error.to_string())?;
            if length == 0 {
                return Err("unexpected companion EOF".into());
            }
            serde_json::from_str(&line).map_err(|error| error.to_string())
        })
        .await
    }

    async fn emit(&mut self, value: Value) -> Result<()> {
        let encoded = format!("{value}\n");
        self.connection
            .as_mut()
            .ok_or("companion disconnected")?
            .get_mut()
            .write_all(encoded.as_bytes())
            .await
            .map_err(|error| error.to_string())
    }

    async fn message(&mut self, id: &str, sender: &str, text: &str) -> Result<()> {
        self.emit(
            json!({"type":"message", "id":id, "chatId":OWNER, "senderId":sender, "text":text}),
        )
        .await?;
        assert_eq!(self.read().await?, json!({"type":"ack", "id":id}));
        Ok(())
    }

    async fn pending_reply(&mut self, reply_to: &str, marker: &str) -> Result<Value> {
        let command = self.read().await?;
        assert_eq!(command["type"], "send", "{command}");
        assert_eq!(
            command["chatId"], OWNER,
            "Bot reply must target the originating chat"
        );
        assert_eq!(
            command["replyTo"], reply_to,
            "Bot reply must quote the originating message"
        );
        assert_eq!(command["text"], format!("PUBLIC:{marker}"));
        assert!(command["id"].as_str().is_some_and(|id| !id.is_empty()));
        Ok(command["id"].clone())
    }

    async fn reply(&mut self, reply_to: &str, marker: &str) -> Result<()> {
        let id = self.pending_reply(reply_to, marker).await?;
        self.emit(json!({"type":"sent", "id":id})).await
    }

    async fn eof(&mut self) -> Result<()> {
        if let Some(mut connection) = self.connection.take() {
            phase("owned companion EOF without unrelated sends", async {
                let mut unexpected = String::new();
                let bytes = connection
                    .read_line(&mut unexpected)
                    .await
                    .map_err(|error| error.to_string())?;
                if bytes != 0 {
                    return Err(format!("unexpected companion command: {unexpected}"));
                }
                Ok(())
            })
            .await?;
        }
        Ok(())
    }
}

async fn connect_personal(
    sandbox: &Sandbox,
    peer: &Companion,
    process: &mut Option<Host>,
) -> Result<Client> {
    let mut command =
        host::command_for(&crate::maka_executable(), &sandbox.home, &sandbox.workspace);
    command
        .env("MAKA_WHATSAPP_PERSONAL_TEST_COMPANION", &peer.script)
        .env("MAKA_WHATSAPP_PERSONAL_TEST_SOCKET", &peer.socket)
        .args(["host", "serve", "--root"])
        .arg(&sandbox.root);
    *process = Some(Host::spawn_service(command)?);
    let (host, _) = phase(
        "actual personal-channel Host startup",
        process.as_mut().unwrap().ready(),
    )
    .await?;
    Client::new(
        host,
        Journal::open(&sandbox.journal).await?,
        "receipts".into(),
    )
}

async fn stop(client: &mut Option<Client>, process: &mut Option<Host>) -> Result<()> {
    let mut errors = Vec::new();
    if let Some(client) = client.take() {
        if let Err(error) = phase("close personal SDK", client.close()).await {
            errors.push(error);
        }
    }
    if let Some(process) = process.as_mut() {
        if let Err(error) = phase("reap exact personal Host", process.cleanup()).await {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        *process = None;
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

async fn qr_state(client: &Client, enrollment: &Value, expected: &str) -> Result<Value> {
    phase("personal QR enrollment state", async {
        let mut poll = tokio::time::interval(Duration::from_millis(20));
        loop {
            poll.tick().await;
            let state = client
                .query(
                    "settings",
                    "channelQrStatus",
                    json!({"enrollmentId":enrollment}),
                )
                .await?;
            if state["state"] == expected {
                return Ok(state);
            }
            if matches!(
                state["state"].as_str(),
                Some(
                    "error"
                        | "unknown"
                        | "expired"
                        | "conflict"
                        | "cancelled"
                        | "companion_required"
                )
            ) {
                return Err(format!("QR enrollment failed: {state}"));
            }
        }
    })
    .await
}

async fn local_message(client: &Client, session: &Value, marker: &str) -> Result<()> {
    let sent = mutate(
        client,
        "agent",
        "send",
        json!({"sessionId":session,"message":marker,"delivery":"queue"}),
        None,
    )
    .await?;
    assert_eq!(sent["kind"], "queued", "{sent}");
    settled_outbox(client, marker).await?;
    Ok(())
}

async fn scenario(
    sandbox: &Sandbox,
    peer: &mut Companion,
    process: &mut Option<Host>,
    client_slot: &mut Option<Client>,
    calls: &Mutex<BTreeMap<String, usize>>,
) -> Result<()> {
    *client_slot = Some(connect_personal(sandbox, peer, process).await?);
    let client = client_slot.as_ref().unwrap();
    let setup = client.query("settings", "channelQuery", json!({})).await?;
    assert!(
        setup["providers"]
            .as_array()
            .ok_or("provider catalog missing")?
            .iter()
            .any(|provider| provider["id"] == PROVIDER)
    );
    let installation = serde_json::to_value(client.describe("agent").await?.provider)
        .map_err(|error| error.to_string())?;
    let opened = mutate(client, "agent", "openBot", json!({}), None).await?;
    assert_eq!(opened["kind"], "opened", "{opened}");
    let session = opened["sessionId"].clone();
    let catalog = client
        .query("settings", "connections", json!({"kind":"start"}))
        .await?;
    let target = &catalog["defaultTarget"];
    let selected = mutate(client, "agent", "selectBackend", json!({"sessionId":session,"backend":{"kind":"model","connectionId":target["connectionId"],"modelId":"gpt-4.1"}}), None).await?;
    assert_eq!(selected["kind"], "committed", "{selected}");
    local_message(client, &session, LOCAL_ONLY).await?;

    let id = Uuid::new_v4().to_string();
    let saved = mutate(
        client,
        "settings",
        "channelSave",
        json!({"id":id,"expectedRevision":0,"installationId":installation,
        "provider":PROVIDER,"enabled":false,"config":{},"credential":"keep"}),
        None,
    )
    .await?;
    assert_eq!(saved["kind"], "applied", "{saved}");
    let row = channel(client, &id).await?;
    assert_eq!(row["credentialConfigured"], false);
    let started = mutate(
        client,
        "settings",
        "channelQrStart",
        json!({"id":id,"expectedRevision":row["revision"]}),
        None,
    )
    .await?;
    assert_eq!(started["kind"], "started", "{started}");
    peer.accept(&Value::Null).await?;
    peer.emit(json!({"type":"qr","value":"synthetic-personal-qr-no-live-account"}))
        .await?;
    let waiting = qr_state(client, &started["enrollmentId"], "waiting").await?;
    assert!(
        waiting["image"]
            .as_str()
            .is_some_and(|image| image.starts_with("data:image/")),
        "{waiting}"
    );
    let cancelled = mutate(
        client,
        "settings",
        "channelQrCancel",
        json!({"enrollmentId":started["enrollmentId"]}),
        None,
    )
    .await?;
    assert_eq!(cancelled["kind"], "cancelled", "{cancelled}");
    peer.eof().await?;
    let row = channel(client, &id).await?;
    assert_eq!(row["credentialConfigured"], false);
    let started = mutate(
        client,
        "settings",
        "channelQrStart",
        json!({"id":id,"expectedRevision":row["revision"]}),
        None,
    )
    .await?;
    assert_eq!(started["kind"], "started", "{started}");
    peer.accept(&Value::Null).await?;
    let paired_auth =
        json!({"version":1,"creds":{"testSecret":"synthetic-pairing-secret"},"keys":{}});
    peer.emit(json!({"type":"auth","auth":paired_auth,"id":"pairing-auth"}))
        .await?;
    assert_eq!(
        peer.read().await?,
        json!({"type":"auth_saved","id":"pairing-auth"})
    );
    peer.emit(json!({"type":"open","accountId":OWNER})).await?;
    qr_state(client, &started["enrollmentId"], "confirmed").await?;
    peer.eof().await?;
    let row = channel(client, &id).await?;
    assert_eq!(row["credentialConfigured"], true);
    assert_eq!(row["config"]["accountId"], OWNER);
    let enabled = mutate(
        client,
        "settings",
        "channelSave",
        json!({"id":id,"expectedRevision":row["revision"],"installationId":installation,
        "provider":PROVIDER,"enabled":true,"config":row["config"],"credential":"keep"}),
        None,
    )
    .await?;
    assert_eq!(enabled["kind"], "applied", "{enabled}");
    peer.accept(&paired_auth).await?;
    peer.emit(json!({"type":"open","accountId":OWNER})).await?;
    peer.message("unpaired-owner", OWNER, "UNPAIRED-MUST-NOT-INVOKE-MODEL")
        .await?;
    let pending = pending_pair(client, &id, OWNER, OWNER).await?;
    assert_eq!(
        *calls.lock().unwrap(),
        BTreeMap::from([(LOCAL_ONLY.into(), 2)])
    );
    let approved = mutate(
        client,
        "settings",
        "channelPair",
        json!({"id":id,"expectedRevision":pending["revision"],
        "conversationId":OWNER,"senderId":OWNER,"approved":true}),
        None,
    )
    .await?;
    assert_eq!(approved["kind"], "applied", "{approved}");
    peer.eof().await?;
    peer.accept(&paired_auth).await?;
    peer.emit(json!({"type":"open","accountId":OWNER})).await?;
    let rotated_auth = json!({"version":1,"creds":{"testSecret":"synthetic-rotated-secret"},"keys":{"session":{"owner":"synthetic-session-key"}}});
    peer.emit(json!({"type":"auth","auth":rotated_auth,"id":"runtime-rotation"}))
        .await?;
    assert_eq!(
        peer.read().await?,
        json!({"type":"auth_saved","id":"runtime-rotation"})
    );
    peer.message("personal-a", OWNER, FIRST).await?;
    peer.pending_reply("personal-a", FIRST).await?;
    peer.message("personal-a", OWNER, FIRST).await?;
    assert_eq!(settled_outbox(client, FIRST).await?["sessionId"], session);
    stop(client_slot, process).await?;
    peer.eof().await?;

    *client_slot = Some(connect_personal(sandbox, peer, process).await?);
    let client = client_slot.as_ref().unwrap();
    peer.accept(&rotated_auth).await?;
    peer.emit(json!({"type":"open","accountId":OWNER})).await?;
    peer.reply("personal-a", FIRST).await?;
    local_message(client, &session, LOCAL_ACTIVE).await?;
    peer.message("personal-a", OWNER, FIRST).await?;
    peer.message("stranger", STRANGER, "STRANGER-MUST-NOT-INVOKE-MODEL")
        .await?;
    pending_pair(client, &id, OWNER, STRANGER).await?;
    peer.message("personal-b", OWNER, SECOND).await?;
    peer.reply("personal-b", SECOND).await?;
    let outbox = settled_outbox(client, SECOND).await?;
    assert_eq!(outbox["sessionId"], session);
    let messages = outbox["messages"].as_array().ok_or("Bot outbox missing")?;
    assert_eq!(
        messages
            .iter()
            .map(|message| message["messageId"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [LOCAL_ONLY, FIRST, LOCAL_ACTIVE, SECOND]
    );
    assert_ne!(messages[1]["turnId"], messages[3]["turnId"]);
    assert!(
        messages
            .iter()
            .all(|message| !message["text"].as_str().unwrap().contains(INTERNAL))
    );
    assert_eq!(
        *calls.lock().unwrap(),
        BTreeMap::from([
            (LOCAL_ONLY.into(), 2),
            (LOCAL_ACTIVE.into(), 2),
            (FIRST.into(), 2),
            (SECOND.into(), 2)
        ])
    );
    let row = channel(client, &id).await?;
    assert_eq!(row["installationId"], installation);
    assert_eq!(row["credentialConfigured"], true);
    for secret in [
        "synthetic-pairing-secret",
        "synthetic-rotated-secret",
        "synthetic-session-key",
    ] {
        assert!(
            !row.to_string().contains(secret),
            "channel query leaked companion auth"
        );
    }
    let tested = mutate(
        client,
        "settings",
        "channelTestConnection",
        json!({"id":id,"expectedRevision":row["revision"]}),
        None,
    )
    .await?;
    assert_eq!(tested["kind"], "tested", "{tested}");
    assert_eq!(
        tested["outcome"],
        json!({"kind":"unsupported","reason":"no_safe_probe"})
    );
    let removed = mutate(
        client,
        "settings",
        "channelRemove",
        json!({"id":id,"expectedRevision":row["revision"]}),
        None,
    )
    .await?;
    assert_eq!(removed["kind"], "applied", "{removed}");
    let remaining = client.query("settings", "channelQuery", json!({})).await?;
    assert!(
        !remaining["channels"]
            .as_array()
            .ok_or("channels missing")?
            .iter()
            .any(|channel| channel["id"] == id)
    );
    peer.eof().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatsapp_personal_host_pairing_persisted_reconnect_owner_dedupe_senduser() {
    let sandbox = Sandbox::new()
        .await
        .expect("isolated personal-channel Root/HOME/workspace");
    let calls = Arc::new(Mutex::new(BTreeMap::new()));
    let model = model_server(PROVIDER, &calls).await;
    let mut peer = Companion::new(&sandbox)
        .await
        .expect("private companion fixture");
    let mut process = None;
    let mut client = None;
    let outcome = AssertUnwindSafe(tokio::time::timeout(Duration::from_secs(240), async {
        bootstrap(&sandbox, &model.base_url()).await?;
        scenario(&sandbox, &mut peer, &mut process, &mut client, &calls).await
    }))
    .catch_unwind()
    .await;
    let mut cleanup = Vec::new();
    if let Err(error) = stop(&mut client, &mut process).await {
        cleanup.push(error);
    }
    if let Err(error) = peer.eof().await {
        cleanup.push(error);
    }
    cleanup.extend(model.shutdown_taking_panics().await);
    match outcome {
        Ok(Ok(Ok(()))) => assert!(cleanup.is_empty(), "{cleanup:?}"),
        Ok(Ok(Err(error))) => panic!("personal Host E2E: {error}; cleanup: {cleanup:?}"),
        Ok(Err(error)) => panic!("personal Host E2E deadline: {error}; cleanup: {cleanup:?}"),
        Err(panic) => {
            eprintln!("personal Host E2E cleanup: {cleanup:?}");
            std::panic::resume_unwind(panic);
        }
    }
}
