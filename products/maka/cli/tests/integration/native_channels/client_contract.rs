use super::*;

async fn rejected(
    client: &Client,
    endpoint: &str,
    method: &str,
    input: Value,
    resources: Attachments,
    expected: &str,
) -> Result<()> {
    let id = Uuid::new_v4();
    let result = client
        .settings_mutation(id, endpoint, method, input, resources)
        .await;
    match result {
        Err(error) => assert_eq!(error, expected, "{endpoint}.{method}"),
        Ok(_) => panic!("{endpoint}.{method} unexpectedly admitted invalid settings attempt"),
    }
    assert!(
        client.operation(id).await.is_err(),
        "rejected attempt was reserved"
    );
    assert!(client.pending_settings().await?.is_empty());
    Ok(())
}

fn secrets(entries: &[(&str, Vec<u8>)]) -> Attachments {
    entries
        .iter()
        .map(|(name, bytes)| {
            let resource: Arc<dyn ReadResource> = Arc::new(Credential(bytes.clone()));
            ((*name).into(), resource)
        })
        .collect()
}

async fn reject_invalid_attempts(client: &Client) -> Result<()> {
    for endpoint in [
        "agent",
        "web",
        "skills",
        "setup",
        "management",
        "authentication",
    ] {
        for method in [
            "channelSave",
            "channelRemove",
            "channelPair",
            "channelQrStart",
            "channelQrCancel",
            "channelTestConnection",
        ] {
            rejected(
                client,
                endpoint,
                method,
                json!({"credential":"keep"}),
                Attachments::new(),
                "unsupported settings mutation method",
            )
            .await?;
        }
    }
    for method in ["channelQuery", "channelQrStatus"] {
        rejected(
            client,
            "settings",
            method,
            json!({}),
            Attachments::new(),
            "unsupported settings mutation method",
        )
        .await?;
    }
    for resources in [
        Attachments::new(),
        secrets(&[("secret", vec![])]),
        secrets(&[("secret", vec![0xff])]),
        secrets(&[("secret", vec![b'x'; 65537])]),
        secrets(&[("credential", b"synthetic".to_vec())]),
        secrets(&[
            ("secret", b"synthetic".to_vec()),
            ("extra", b"synthetic".to_vec()),
        ]),
    ] {
        rejected(
            client,
            "settings",
            "channelSave",
            json!({"credential":"replace"}),
            resources,
            "settings credential requires one nonempty UTF-8 secret resource",
        )
        .await?;
    }
    for action in ["keep", "delete"] {
        rejected(
            client,
            "settings",
            "channelSave",
            json!({"credential":action}),
            secrets(&[("secret", b"synthetic".to_vec())]),
            "settings mutation does not accept resources",
        )
        .await?;
    }
    for input in [json!({}), json!({"credential":"invalid"})] {
        rejected(
            client,
            "settings",
            "channelSave",
            input,
            Attachments::new(),
            "settings credential action is invalid",
        )
        .await?;
    }
    assert_eq!(
        client.query("settings", "channelQuery", json!({})).await?["channels"],
        json!([])
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_client_rejects_cross_endpoint_reads_and_bad_channel_save_resources() {
    let sandbox = Sandbox::new().await.expect("isolated client contract Root");
    let calls = Arc::new(Mutex::new(BTreeMap::new()));
    let model = model_server("client-contract", &calls).await;
    let peer = ProtocolPeer::open(Provider::Telegram)
        .await
        .expect("loopback provider");
    let mut process = None;
    let mut client = None;
    let outcome = AssertUnwindSafe(phase("settings client contract", async {
        bootstrap(&sandbox, &model.base_url()).await?;
        client = Some(connect(&sandbox, &peer, &mut process).await?);
        reject_invalid_attempts(client.as_ref().unwrap()).await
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
        if let Err(error) = phase("owned Host cleanup", process.cleanup()).await {
            cleanup.push(error);
        }
    }
    if let Err(error) = phase("loopback provider cleanup", peer.shutdown()).await {
        cleanup.push(error);
    }
    cleanup.extend(model.shutdown_taking_panics().await);
    match outcome {
        Ok(Ok(())) => assert!(cleanup.is_empty(), "{cleanup:?}"),
        Ok(Err(error)) => panic!("client contract: {error}; cleanup: {cleanup:?}"),
        Err(panic) => {
            eprintln!("client contract cleanup: {cleanup:?}");
            std::panic::resume_unwind(panic);
        }
    }
}
