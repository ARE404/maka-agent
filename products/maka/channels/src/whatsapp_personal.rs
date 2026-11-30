use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
};
use tokio_util::codec::{FramedRead, LinesCodec};

use crate::{
    CancellationToken, Delivery, Error, IncomingMessage, Platform, ReplyTarget, Result, Secret,
    SentMessage,
};

pub const MAX_AUTH_BYTES: usize = 8 * 1024 * 1024;
const MAX_FRAME_BYTES: usize = MAX_AUTH_BYTES + 65536;
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

pub fn validate_auth(value: &Value) -> Result<()> {
    if value.get("version").and_then(Value::as_u64) != Some(1)
        || !value.get("creds").is_some_and(Value::is_object)
        || !value.get("keys").is_some_and(Value::is_object)
        || serde_json::to_vec(value)?.len() > MAX_AUTH_BYTES
    {
        return Err(Error::Invalid(
            "invalid WhatsApp linked-device authentication state",
        ));
    }
    Ok(())
}

pub trait SessionStore: Send + Sync {
    fn load(&self) -> BoxFuture<'_, Result<Secret>>;
    fn save(&self, auth: Secret) -> BoxFuture<'_, Result<()>>;
    fn clear(&self) -> BoxFuture<'_, Result<()>>;
    fn connected(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Qr {
        value: String,
    },
    Auth {
        auth: Value,
        id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Open {
        account_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Message {
        id: String,
        chat_id: String,
        sender_id: String,
        text: String,
    },
    Sent {
        id: String,
    },
    Closed {
        reason: String,
    },
}

pub struct Companion {
    child: Child,
    input: ChildStdin,
    output: FramedRead<ChildStdout, LinesCodec>,
}

impl Companion {
    pub async fn launch(auth: Option<&Secret>) -> Result<Self> {
        Self::spawn(command()?, auth).await
    }

    async fn spawn(mut command: Command, auth: Option<&Secret>) -> Result<Self> {
        let auth: Value = auth
            .map(|secret| serde_json::from_str(secret.expose()))
            .transpose()?
            .unwrap_or(Value::Null);
        if !auth.is_null() {
            validate_auth(&auth)?;
        }
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error::CompanionUnavailable)?;
        let input = child
            .stdin
            .take()
            .ok_or(Error::Protocol("companion stdin unavailable"))?;
        let output = child
            .stdout
            .take()
            .ok_or(Error::Protocol("companion stdout unavailable"))?;
        let mut companion = Self {
            child,
            input,
            output: FramedRead::new(output, LinesCodec::new_with_max_length(MAX_FRAME_BYTES)),
        };
        if let Err(error) = companion.write(json!({"type":"start", "auth":auth})).await {
            companion.close().await?;
            return Err(error);
        }
        Ok(companion)
    }

    pub async fn next(&mut self) -> Result<Event> {
        let line = self
            .output
            .next()
            .await
            .ok_or(Error::Protocol("companion exited"))?
            .map_err(|_| Error::Protocol("invalid or oversized companion frame"))?;
        serde_json::from_str(&line).map_err(|_| Error::Protocol("invalid companion event"))
    }

    pub async fn write(&mut self, value: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&value)?;
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(Error::ResponseTooLarge);
        }
        bytes.push(b'\n');
        tokio::time::timeout(SEND_TIMEOUT, self.input.write_all(&bytes))
            .await
            .map_err(|_| Error::HandshakeTimeout)??;
        Ok(())
    }

    pub async fn saved(&mut self, id: Option<String>) -> Result<()> {
        if let Some(id) = id {
            self.write(json!({"type":"auth_saved", "id":id})).await?;
        }
        Ok(())
    }

    pub async fn close(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill().await?;
        }
        self.child.wait().await?;
        Ok(())
    }
}

fn command() -> Result<Command> {
    let mut command = Command::new("node");
    #[cfg(feature = "test-support")]
    if let Some(path) = std::env::var_os("MAKA_WHATSAPP_PERSONAL_TEST_COMPANION") {
        if !std::path::Path::new(&path).is_absolute() {
            return Err(Error::Invalid("test companion path must be absolute"));
        }
        command.arg(path);
        return Ok(command);
    }
    let executable = std::env::current_exe()?;
    let directory = executable.parent().ok_or(Error::CompanionUnavailable)?;
    let resources = if cfg!(target_os = "macos") && directory.ends_with("Contents/MacOS") {
        directory
            .parent()
            .ok_or(Error::CompanionUnavailable)?
            .join("Resources")
    } else {
        directory.to_path_buf()
    };
    let launcher = resources.join("whatsapp-device/main.mjs");
    if !launcher.is_file() {
        return Err(Error::CompanionUnavailable);
    }
    command.arg(launcher);
    Ok(command)
}

struct SendRequest {
    target: ReplyTarget,
    text: String,
    result: oneshot::Sender<Result<SentMessage>>,
}

pub struct WhatsAppPersonal {
    store: Arc<dyn SessionStore>,
    account_id: String,
    sender: Mutex<Option<mpsc::Sender<SendRequest>>>,
}

impl WhatsAppPersonal {
    pub fn new(account_id: String, store: Arc<dyn SessionStore>) -> Self {
        Self {
            store,
            account_id,
            sender: Mutex::new(None),
        }
    }

    pub async fn send_text(&self, target: &ReplyTarget, text: &str) -> Result<SentMessage> {
        if !matches!(target, ReplyTarget::WhatsAppPersonal { chat_id, message_id } if valid_id(chat_id) && valid_id(message_id))
            || text.is_empty()
            || text.len() > 65536
        {
            return Err(Error::Invalid("invalid WhatsApp personal reply"));
        }
        let sender = self
            .sender
            .lock()
            .map_err(|_| Error::Cancelled)?
            .clone()
            .ok_or(Error::Cancelled)?;
        let (result, reply) = oneshot::channel();
        sender
            .try_send(SendRequest {
                target: target.clone(),
                text: text.to_owned(),
                result,
            })
            .map_err(|_| Error::Backpressure)?;
        tokio::time::timeout(SEND_TIMEOUT, reply)
            .await
            .map_err(|_| Error::HandshakeTimeout)?
            .map_err(|_| Error::Cancelled)?
    }

    pub async fn run(
        &self,
        deliveries: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let auth = self.store.load().await?;
        let companion = Companion::launch(Some(&auth)).await?;
        self.run_companion(companion, deliveries, cancel).await
    }

    async fn run_companion(
        &self,
        mut companion: Companion,
        deliveries: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let (sender, receiver) = mpsc::channel(32);
        let result = self
            .events(&mut companion, sender, receiver, deliveries, cancel)
            .await;
        self.sender.lock().map_err(|_| Error::Cancelled)?.take();
        let cleanup = companion.close().await;
        cleanup?;
        result
    }

    async fn events(
        &self,
        companion: &mut Companion,
        sender: mpsc::Sender<SendRequest>,
        mut requests: mpsc::Receiver<SendRequest>,
        deliveries: mpsc::Sender<Delivery>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut pending = HashMap::<String, oneshot::Sender<Result<SentMessage>>>::new();
        let mut acknowledgements = FuturesUnordered::<BoxFuture<'static, (String, bool)>>::new();
        let mut maintenance = tokio::time::interval(Duration::from_secs(1));
        let handshake_deadline = tokio::time::Instant::now() + SEND_TIMEOUT;
        let mut opened = false;
        loop {
            if cancel.is_cancelled() {
                return Ok(());
            }
            tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                _ = tokio::time::sleep_until(handshake_deadline), if !opened => return Err(Error::HandshakeTimeout),
                _ = maintenance.tick() => { pending.retain(|_, reply| !reply.is_closed()); }
                Some((id, admitted)) = acknowledgements.next(), if !acknowledgements.is_empty() => {
                    if !admitted { return Err(Error::Backpressure); }
                    companion.write(json!({"type":"ack", "id":id})).await?;
                }
                Some(request) = requests.recv() => {
                    if request.result.is_closed() { continue; }
                    if pending.len() >= 32 { let _ = request.result.send(Err(Error::Backpressure)); continue; }
                    let ReplyTarget::WhatsAppPersonal { chat_id, message_id } = request.target else { return Err(Error::Invalid("wrong reply target")); };
                    let id = uuid::Uuid::new_v4().to_string();
                    pending.insert(id.clone(), request.result);
                    companion.write(json!({"type":"send", "id":id, "chatId":chat_id, "replyTo":message_id, "text":request.text})).await?;
                }
                event = companion.next() => match event? {
                    Event::Auth { auth, id } => {
                        validate_auth(&auth)?;
                        self.store.save(Secret::new(auth.to_string())?).await?;
                        companion.saved(id).await?;
                    }
                    Event::Open { account_id } => {
                        if account_id != self.account_id { return Err(Error::AuthenticationExpired); }
                        self.store.connected().await?;
                        opened = true;
                        *self.sender.lock().map_err(|_| Error::Cancelled)? = Some(sender.clone());
                    }
                    Event::Message { id, chat_id, sender_id, text } => {
                        if !opened || !valid_id(&id) || !valid_id(&chat_id) || !valid_id(&sender_id) || text.len() > 65536 {
                            return Err(Error::Protocol("invalid WhatsApp message"));
                        }
                        if acknowledgements.len() >= 32 { return Err(Error::Backpressure); }
                        let (ack, admitted) = oneshot::channel();
                        deliveries.try_send(Delivery { message: IncomingMessage {
                            platform: Platform::WhatsAppPersonal, conversation_id: chat_id.clone(), id: id.clone(), sender_id, text, has_attachments: false,
                            reply_target: ReplyTarget::WhatsAppPersonal { chat_id, message_id: id.clone() },
                        }, ack }).map_err(|_| Error::Backpressure)?;
                        acknowledgements.push(Box::pin(async move { (id, admitted.await.unwrap_or(false)) }));
                    }
                    Event::Sent { id } => {
                        if let Some(reply) = pending.remove(&id) { let _ = reply.send(Ok(SentMessage { id })); }
                    }
                    Event::Qr { .. } => { self.store.clear().await?; return Err(Error::AuthenticationExpired); }
                    Event::Closed { reason } => {
                        if reason == "logged_out" { self.store.clear().await?; return Err(Error::AuthenticationExpired); }
                        if reason == "dependency_missing" { return Err(Error::CompanionUnavailable); }
                        return Err(Error::Protocol("WhatsApp companion disconnected"));
                    }
                }
            }
        }
    }
}

pub fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
