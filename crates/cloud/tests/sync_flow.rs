//! The sync service end to end against an in-memory sync server: sign-in,
//! the DEK handshake between devices, pull/push, deletes, conflicts,
//! password changes and revoked tokens.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Device, FakeServer, PASSWORD};

async fn settle() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn first_device_mints_a_key_and_pushes_its_records() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.save_host("alpha.example.com");
    a.sign_in().await;
    settle().await;
    let status = a.sync.sync_now().await;

    assert_eq!(status["linked"], true);
    assert_eq!(status["lastError"], Value::Null);
    let crypto = server.crypto().expect("wrapped key uploaded");
    assert_eq!(crypto["kdf"], "scrypt");
    assert_eq!(crypto["kdf_params"], json!({ "N": 131072, "r": 8, "p": 1 }));
    let hosts = server.live_records("host");
    assert_eq!(hosts.len(), 1);
    // The server only ever sees ciphertext.
    assert!(!hosts[0].to_string().contains("alpha.example.com"));
}

#[tokio::test(flavor = "multi_thread")]
async fn second_device_with_another_vault_asks_for_the_sync_password() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.save_host("alpha.example.com");
    a.sign_in().await;
    settle().await;
    a.sync.sync_now().await;

    let b = Device::new(&server, "another master password");
    b.sign_in().await;
    assert_eq!(b.sync.status()["needsPassword"], true);
    assert_eq!(
        b.sync
            .complete_crypto_with_password("wrong password".into())
            .await,
        Err("Incorrect sync password".into())
    );
    b.sync
        .complete_crypto_with_password(PASSWORD.into())
        .await
        .unwrap();
    settle().await;
    b.sync.sync_now().await;

    assert_eq!(b.host_names(), ["alpha.example.com"]);
    assert!(
        b.events()
            .iter()
            .any(|(channel, _)| channel == "hosts:changed")
    );
    assert!(
        b.events()
            .iter()
            .any(|(channel, payload)| channel == "sync:applied"
                && payload["types"] == json!(["host"]))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deletes_propagate_and_local_edits_win_conflicts() {
    let server = FakeServer::new();
    server.set_page_size(1);
    let (a, b) = support::linked_pair(&server).await;
    a.save_host("one.example.com");
    a.save_host("two.example.com");
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(b.host_names().len(), 2);

    let one = a.host_id("one.example.com");
    a.delete_host(&one);
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(b.host_names(), ["two.example.com"]);

    // Both edit "two"; B has not pulled A's edit yet, so B's edit wins.
    let two = a.host_id("two.example.com");
    a.rename_host(&two, "from-a");
    a.sync.sync_now().await;
    b.rename_host(&two, "from-b");
    b.sync.sync_now().await;
    a.sync.sync_now().await;
    assert_eq!(a.host_labels(), ["from-b"]);
    assert_eq!(b.host_labels(), ["from-b"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn known_hosts_and_snippets_sync_but_history_does_not() {
    let server = FakeServer::new();
    let (a, b) = support::linked_pair(&server).await;
    a.trust("example.com", 22, "SHA256:abc");
    a.save_snippet("uptime");
    a.save_history();
    a.sync.sync_now().await;
    b.sync.sync_now().await;
    assert_eq!(b.known_host_count(), 1);
    assert_eq!(b.snippet_count(), 1);
    assert_eq!(b.history_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn changing_the_password_rewraps_the_key_for_new_devices() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.save_host("alpha.example.com");
    a.sign_in().await;
    settle().await;
    a.sync.sync_now().await;
    let before = server.crypto().unwrap();

    a.sync
        .change_master_password(PASSWORD.into(), "a brand new password".into())
        .await
        .unwrap();
    let after = server.crypto().unwrap();
    assert_ne!(before["kdf_salt"], after["kdf_salt"]);
    assert_eq!(after["replace"], true);

    let c = Device::new(&server, "a third password");
    c.sign_in().await;
    c.sync
        .complete_crypto_with_password("a brand new password".into())
        .await
        .unwrap();
    settle().await;
    c.sync.sync_now().await;
    assert_eq!(c.host_names(), ["alpha.example.com"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_rewrap_leaves_the_password_unchanged() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.sign_in().await;
    settle().await;
    server.fail_next_put_crypto();
    let err = a
        .sync
        .change_master_password(PASSWORD.into(), "a brand new password".into())
        .await
        .unwrap_err();
    assert_eq!(err, "Sync server error (500)");
    a.relock_with(PASSWORD).expect("old password still works");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_token_unlinks_the_device() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.sign_in().await;
    settle().await;
    server.revoke_tokens();
    let status = a.sync.sync_now().await;
    assert_eq!(status["linked"], false);
    assert_eq!(status["lastError"], "This device was signed out");
}

#[tokio::test(flavor = "multi_thread")]
async fn stale_or_foreign_sign_in_links_are_refused() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.sync.start_sign_in().unwrap();
    a.sync
        .handle_deep_link("sshclient://signed-in?code=c&state=not-ours")
        .await;
    let status = a.sync.status();
    assert_eq!(status["linked"], false);
    assert_eq!(
        status["lastError"],
        "Sign-in link was stale or did not match — try again"
    );
    // Other hosts and schemes are ignored outright.
    a.sync.handle_deep_link("sshclient://join?s=x").await;
    a.sync
        .handle_deep_link("https://signed-in?code=c&state=s")
        .await;
    assert_eq!(server.requests_to("/v1/auth/device/complete"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sign_in_page_gets_a_pkce_challenge() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.sync.start_sign_in().unwrap();
    let opened = a.opened_urls();
    let url = url::Url::parse(&opened[0]).unwrap();
    assert_eq!(url.path(), "/connect");
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(query["challenge"].len(), 43);
    assert_eq!(query["state"].len(), 22);
    assert_eq!(query["device"], "demo device");
    assert_eq!(a.sync.status()["signingIn"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn oversized_records_are_skipped_with_a_warning() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.sign_in().await;
    settle().await;
    a.save_big_snippet(130 * 1024);
    let status = a.sync.sync_now().await;
    assert_eq!(
        status["lastError"],
        "1 record(s) too large to sync (over 128 KiB) and were skipped"
    );
    assert!(server.live_records("snippet").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_out_forgets_the_account() {
    let server = FakeServer::new();
    let a = Device::new(&server, PASSWORD);
    a.sign_in().await;
    settle().await;
    a.sync.sign_out().await.unwrap();
    assert_eq!(a.sync.status()["linked"], false);
    assert_eq!(server.requests_to("/v1/auth/device/signout"), 1);
}
