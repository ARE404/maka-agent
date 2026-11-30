use std::{collections::HashSet, sync::LazyLock};

use super::*;

static SOCKETS: LazyLock<Mutex<HashSet<(String, String)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub(super) struct SocketLease((String, String));

impl SocketLease {
    pub(super) fn acquire(bot_id: &str, endpoint: &str) -> Result<Self> {
        let key = (bot_id.to_owned(), endpoint.to_owned());
        if !SOCKETS
            .lock()
            .map_err(|_| Error::Protocol("WeCom socket registry poisoned"))?
            .insert(key.clone())
        {
            return Err(Error::ConnectionBusy);
        }
        Ok(Self(key))
    }
}

impl Drop for SocketLease {
    fn drop(&mut self) {
        SOCKETS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.0);
    }
}

impl WeCom {
    pub async fn verify_credentials(&self) -> Result<()> {
        let _lease = SocketLease::acquire(&self.bot_id, &self.endpoint)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(2 * 1024 * 1024))
            .max_frame_size(Some(2 * 1024 * 1024));
        let (mut socket, _) = timeout(
            IO_TIMEOUT,
            connect_async_with_config(&self.endpoint, Some(config), false),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        self.authenticate(&mut socket).await?;
        timeout(IO_TIMEOUT, socket.close(None))
            .await
            .map_err(|_| Error::HandshakeTimeout)??;
        Ok(())
    }

    pub(super) async fn authenticate<Transport>(
        &self,
        socket: &mut WebSocketStream<Transport>,
    ) -> Result<()>
    where
        Transport: AsyncRead + AsyncWrite + Unpin + Send,
    {
        let auth_id = request_id("aibot_subscribe");
        timeout(
            IO_TIMEOUT,
            socket.send(Message::Text(
                json!({
                    "cmd": "aibot_subscribe", "headers": {"req_id": auth_id},
                    "body": {"bot_id": self.bot_id, "secret": self.secret.expose()},
                })
                .to_string()
                .into(),
            )),
        )
        .await
        .map_err(|_| Error::HandshakeTimeout)??;
        timeout(IO_TIMEOUT, async {
            loop {
                match socket.next().await.ok_or(Error::GatewayClosed(1006))?? {
                    Message::Text(text) => {
                        let frame: Frame = serde_json::from_str(&text)?;
                        if !frame.cmd.is_empty() || frame.headers.req_id != auth_id {
                            return Err(Error::Protocol(
                                "unexpected WeCom frame before authentication",
                            ));
                        }
                        return match frame.errcode {
                            Some(0) => Ok(()),
                            Some(code) => Err(Error::Api { code }),
                            None => Err(Error::Protocol("WeCom authentication lacks status")),
                        };
                    }
                    Message::Ping(_) => socket.flush().await?,
                    Message::Close(close) => {
                        return Err(Error::GatewayClosed(
                            close.map_or(1000, |close| close.code.into()),
                        ));
                    }
                    _ => {}
                }
            }
        })
        .await
        .map_err(|_| Error::HandshakeTimeout)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test(start_paused = true)]
    async fn a_socket_without_an_authentication_ack_is_not_proof() {
        let (transport, _server) = tokio::io::duplex(4096);
        let mut socket = WebSocketStream::from_raw_socket(transport, Role::Client, None).await;
        let adapter =
            WeCom::new("fixture-bot".into(), Secret::new("fixture-secret").unwrap()).unwrap();
        assert!(matches!(
            adapter.authenticate(&mut socket).await,
            Err(Error::HandshakeTimeout)
        ));
    }

    #[tokio::test]
    async fn socket_lease_prevents_both_probe_and_receiver_and_releases_on_drop() {
        let adapter = WeCom::new(
            "lease-fixture-bot".into(),
            Secret::new("fixture-secret").unwrap(),
        )
        .unwrap();
        let lease = SocketLease::acquire(&adapter.bot_id, &adapter.endpoint).unwrap();
        assert!(matches!(
            adapter.verify_credentials().await,
            Err(Error::ConnectionBusy)
        ));
        let (sender, _receiver) = mpsc::channel(1);
        assert!(matches!(
            adapter.receive(sender, &CancellationToken::new()).await,
            Err(Error::ConnectionBusy)
        ));
        drop(lease);
        let _released = SocketLease::acquire(&adapter.bot_id, &adapter.endpoint).unwrap();
    }
}
