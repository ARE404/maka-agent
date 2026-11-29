use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

struct Memory {
    auth: Mutex<Option<String>>,
    fail: AtomicBool,
}

impl SessionStore for Memory {
    fn load(&self) -> BoxFuture<'_, Result<Secret>> {
        Box::pin(async {
            Secret::new(
                self.auth
                    .lock()
                    .unwrap()
                    .clone()
                    .ok_or(Error::AuthenticationExpired)?,
            )
        })
    }
    fn save(&self, auth: Secret) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            if self.fail.load(Ordering::Relaxed) {
                return Err(Error::SessionPersistence);
            }
            *self.auth.lock().unwrap() = Some(auth.expose().into());
            Ok(())
        })
    }
    fn clear(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            *self.auth.lock().unwrap() = None;
            Ok(())
        })
    }
}

fn memory() -> Arc<Memory> {
    Arc::new(Memory {
        auth: Mutex::new(Some(
            json!({"version":1,"creds":{"key":"initial"},"keys":{}}).to_string(),
        )),
        fail: AtomicBool::new(false),
    })
}

async fn child(script: &str, auth: &Secret) -> Companion {
    let mut command = Command::new("node");
    command.arg("--input-type=module").arg("-e").arg(script);
    Companion::spawn(command, Some(auth)).await.unwrap()
}

#[tokio::test]
async fn stdio_delivery_ack_send_correlation_and_auth_rotation() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let store = memory();
        let companion = child(r#"
            import {createInterface} from 'node:readline';
            const write = event => process.stdout.write(JSON.stringify(event)+'\n');
            let sends = [];
            createInterface({input:process.stdin}).on('line', line => {
                const command = JSON.parse(line);
                if (command.type === 'start') {
                    if (command.auth.creds.key !== 'initial') process.exit(5);
                    write({type:'open',accountId:'self@s.whatsapp.net'});
                    write({type:'message',id:'incoming',chatId:'group@g.us',senderId:'peer@s.whatsapp.net',text:'question'});
                } else if (command.type === 'ack' && command.id === 'incoming') {
                    write({type:'message',id:'ack-proof',chatId:'group@g.us',senderId:'peer@s.whatsapp.net',text:'admitted'});
                } else if (command.type === 'send') {
                    if (command.chatId !== 'group@g.us' || command.replyTo !== 'incoming') process.exit(6);
                    sends.push(command);
                    if (sends.length === 2) {
                        write({type:'sent',id:'unrelated'});
                        write({type:'auth',id:'rotate',auth:{version:1,creds:{key:'rotated'},keys:{signal:{peer:'new'}}}});
                    }
                } else if (command.type === 'auth_saved' && command.id === 'rotate') {
                    write({type:'sent',id:sends[1].id});
                    write({type:'sent',id:sends[0].id});
                }
            });
        "#, &store.load().await.unwrap()).await;
        let adapter = Arc::new(WhatsAppPersonal::new("self@s.whatsapp.net".into(), store.clone()));
        let (deliveries, mut inbox) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let task = tokio::spawn({ let adapter = adapter.clone(); let cancel = cancel.clone(); async move { adapter.run_companion(companion, deliveries, &cancel).await } });
        let delivery = inbox.recv().await.unwrap();
        assert_eq!(delivery.message.sender_id, "peer@s.whatsapp.net");
        assert_eq!(delivery.message.conversation_id, "group@g.us");
        let target = delivery.message.reply_target;
        delivery.ack.send(true).unwrap();
        let proof = inbox.recv().await.unwrap();
        assert_eq!(proof.message.id, "ack-proof");
        proof.ack.send(true).unwrap();
        let (first, second) = tokio::join!(adapter.send_text(&target, "first"), adapter.send_text(&target, "second"));
        assert_ne!(first.unwrap().id, second.unwrap().id);
        assert!(store.load().await.unwrap().expose().contains("rotated"));
        cancel.cancel();
        task.await.unwrap().unwrap();
        assert!(adapter.sender.lock().unwrap().is_none());
    }).await.unwrap();
}

#[tokio::test]
async fn logout_clears_auth_and_failed_persistence_fails_closed() {
    for fail in [false, true] {
        let store = memory();
        store.fail.store(fail, Ordering::Relaxed);
        let script = if fail {
            "process.stdin.once('data',()=>process.stdout.write(JSON.stringify({type:'auth',id:'write',auth:{version:1,creds:{},keys:{}}})+'\\n'));"
        } else {
            "process.stdin.once('data',()=>process.stdout.write(JSON.stringify({type:'closed',reason:'logged_out'})+'\\n'));"
        };
        let companion = child(script, &store.load().await.unwrap()).await;
        let adapter = WhatsAppPersonal::new("self@s.whatsapp.net".into(), store.clone());
        let (deliveries, _inbox) = mpsc::channel(1);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            adapter.run_companion(companion, deliveries, &CancellationToken::new()),
        )
        .await
        .unwrap();
        if fail {
            assert!(matches!(result, Err(Error::SessionPersistence)));
            assert!(store.load().await.unwrap().expose().contains("initial"));
        } else {
            assert!(matches!(result, Err(Error::AuthenticationExpired)));
            assert!(store.auth.lock().unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn cancellation_reaps_child_and_protocol_frames_are_bounded() {
    let store = memory();
    let mut companion = child("process.stdin.resume();", &store.load().await.unwrap()).await;
    companion.close().await.unwrap();
    assert!(companion.child.id().is_none());
    let script = format!(
        "process.stdin.once('data',()=>process.stdout.write('x'.repeat({})));",
        MAX_FRAME_BYTES + 1
    );
    let mut companion = child(&script, &store.load().await.unwrap()).await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), companion.next())
            .await
            .unwrap(),
        Err(Error::Protocol(_))
    ));
    companion.close().await.unwrap();
}

#[test]
fn personal_registry_and_auth_do_not_require_cloud_credentials() {
    assert!(
        crate::providers()
            .as_array()
            .unwrap()
            .iter()
            .any(|provider| provider["id"] == "whatsapp_personal")
    );
    assert!(
        crate::Worker::open_personal(&json!({"accountId":"self@s.whatsapp.net"}), memory()).is_ok()
    );
    assert!(crate::Worker::open_personal(&json!({}), memory()).is_err());
    assert!(crate::validate_config("whatsapp_personal", &json!({"accessToken":"secret"})).is_err());
    assert!(crate::validate_config("whatsapp_personal", &json!({})).is_ok());
    assert!(crate::validate_config("whatsapp", &json!({})).is_err());
    assert!(
        crate::validate_credentials(
            "whatsapp_personal",
            &Secret::new(json!({"version":1,"creds":{},"keys":{}}).to_string()).unwrap()
        )
        .is_ok()
    );
    assert!(validate_auth(&json!({"token":"not-a-linked-session"})).is_err());
    assert!(validate_auth(&json!({"version":2,"creds":{},"keys":{}})).is_err());
}

#[tokio::test]
async fn runtime_rejects_wrong_account_and_messages_before_open() {
    for event in [
        json!({"type":"open","accountId":"other@s.whatsapp.net"}),
        json!({"type":"message","id":"incoming","chatId":"chat","senderId":"sender","text":"before open"}),
    ] {
        let store = memory();
        let script = format!(
            "process.stdin.once('data',()=>process.stdout.write({:?}+'\\n'));",
            event.to_string()
        );
        let companion = child(&script, &store.load().await.unwrap()).await;
        let adapter = WhatsAppPersonal::new("self@s.whatsapp.net".into(), store.clone());
        let (deliveries, mut inbox) = mpsc::channel(1);
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            adapter.run_companion(companion, deliveries, &CancellationToken::new()),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(Error::AuthenticationExpired | Error::Protocol(_))
        ));
        assert!(inbox.recv().await.is_none());
        assert!(store.load().await.unwrap().expose().contains("initial"));
    }
}
