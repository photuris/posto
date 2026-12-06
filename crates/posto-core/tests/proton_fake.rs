//! `posto_core::proton` against a wiremock fake Proton API, with generated PGP
//! keys where decryption matters.

use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use pgp::composed::{
    ArmorOptions, EncryptionCaps, KeyType, MessageBuilder, SecretKeyParamsBuilder, SignedPublicKey,
    SignedSecretKey, SubkeyParamsBuilder,
};
use pgp::crypto::ecc_curve::ECCCurve;
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::types::{CompressionAlgorithm, Password};
use posto_core::compose::Draft;
use posto_core::proton::{Persist, Session, connect_with};
use posto_core::provider::{Change, Delta, Identity};
use posto_core::store::{Address, Attachment, Mailbox, Store};
use posto_core::{Error, Result};
use proton_mail_api::keys::UnlockedKeys;
use proton_mail_api::session::{Client, PersistedSession, Session as PmSession};
use rand::thread_rng;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MAILBOX: &str = "correct horse mailbox";
const LABELS_1: &str = include_str!("fixtures/proton/labels_1.json");
const LABELS_4: &str = include_str!("fixtures/proton/labels_4.json");
const LABELS_FOLDERS: &str = include_str!("fixtures/proton/labels_folders.json");
const LABELS_SYSTEM_FULL: &str = include_str!("fixtures/proton/labels_system_full.json");
const ADDRESSES: &str = include_str!("fixtures/proton/addresses.json");

// `TestKey` and `unlock` are adapted from proton-mail-api's tests/messages.rs (MIT).

/// A generated key, kept with the password that locks it.
struct TestKey {
    secret: SignedSecretKey,
    public: SignedPublicKey,
}

impl TestKey {
    /// Ed25519 primary plus a Curve25519 ECDH encryption subkey, both locked
    /// with `MAILBOX`.
    fn new() -> Self {
        let mut subkey = SubkeyParamsBuilder::default();

        subkey
            .key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy))
            .can_sign(false)
            .can_encrypt(EncryptionCaps::All)
            .can_authenticate(false)
            .passphrase(Some(MAILBOX.to_owned()));

        let mut params = SecretKeyParamsBuilder::default();

        params
            .key_type(KeyType::Ed25519Legacy)
            .can_certify(true)
            .can_sign(true)
            .can_encrypt(EncryptionCaps::None)
            .primary_user_id("Test <test@example.com>".into())
            .passphrase(Some(MAILBOX.to_owned()))
            .subkeys(vec![subkey.build().expect("subkey params")]);

        let secret = params
            .build()
            .expect("key params")
            .generate(thread_rng())
            .expect("key generates");

        Self {
            public: secret.to_public_key(),
            secret,
        }
    }

    fn armored(&self) -> String {
        self.secret
            .to_armored_string(ArmorOptions::default())
            .expect("key armors")
    }

    /// Encrypts `plain` to the encryption subkey the way Proton stores a
    /// body: compressed, signed, armored.
    fn encrypt_body(&self, plain: &[u8]) -> String {
        let mut builder = MessageBuilder::from_bytes("", plain.to_vec())
            .seipd_v1(thread_rng(), SymmetricKeyAlgorithm::AES256);

        builder
            .compression(CompressionAlgorithm::ZLIB)
            .sign(
                &self.secret.primary_key,
                Password::from(MAILBOX),
                HashAlgorithm::Sha256,
            )
            .encrypt_to_key(thread_rng(), &self.public.public_subkeys[0])
            .expect("encrypts to subkey");
        builder
            .to_armored_string(thread_rng(), ArmorOptions::default())
            .expect("message armors")
    }

    /// Encrypts `plain` to the encryption subkey and splits the result the way
    /// Proton serves an attachment: the key packet, then the data packet.
    fn encrypt_attachment(&self, plain: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut builder = MessageBuilder::from_bytes("", plain.to_vec())
            .seipd_v1(thread_rng(), SymmetricKeyAlgorithm::AES256);

        builder
            .encrypt_to_key(thread_rng(), &self.public.public_subkeys[0])
            .expect("encrypts to subkey");

        let bytes = builder.to_vec(thread_rng()).expect("message serialises");

        // A new-format public-key encrypted session key packet (tag 1) with a
        // one-octet length comes first.
        assert!(bytes[0] == 0xC1 && bytes[1] < 192, "key packet header");

        let split = 2 + usize::from(bytes[1]);

        (bytes[..split].to_vec(), bytes[split..].to_vec())
    }
}

/// A fixed session blob; `access` is the access token.
fn blob_json(access: &str) -> Value {
    json!({
        "uid": "uid-1",
        "access_token": access,
        "refresh_token": "refresh-1",
        "password_mode": "Single",
        "scope": "full",
        "key_password": null,
    })
}

/// A crate client pointed at `server`, without retries.
fn client(server: &MockServer) -> Client {
    Client::builder()
        .app_version("posto-test@0")
        .base_url(server.uri())
        .max_retries(0)
        .build()
        .expect("valid config")
}

/// A resumed crate session pointed at `server`.
fn inner(server: &MockServer) -> PmSession {
    let blob: PersistedSession = serde_json::from_value(blob_json("access-1")).expect("blob");

    client(server).resume(blob).expect("resumes")
}

/// Keys that decrypt nothing, for operations that never decrypt.
fn empty_keys() -> UnlockedKeys {
    UnlockedKeys {
        user_keys: vec![],
        address_keys: vec![],
        key_password: String::new().into(),
    }
}

/// A provider session without keys.
fn plain(server: &MockServer, persist: Option<Persist>) -> Session {
    Session::for_tests(inner(server), empty_keys(), "user-1", persist)
}

/// The three key replies that let `unlock_keys` succeed for `address_key`.
fn key_replies(address_key: &TestKey) -> [(&'static str, Value); 3] {
    let user_key = TestKey::new();

    [
        (
            "/core/v4/users",
            json!({"Code": 1000, "User": {
                "ID": "user-1", "Name": "test", "Email": "test@example.com",
                "Keys": [{
                    "ID": "k1", "PrivateKey": user_key.armored(),
                    "Primary": 1, "Active": 1, "Flags": 3,
                }],
            }}),
        ),
        // No salt: the key password is the mailbox password itself.
        ("/core/v4/keys/salts", json!({"Code": 1000, "KeySalts": []})),
        (
            "/core/v4/addresses",
            json!({"Code": 1000, "Addresses": [{
                "ID": "a1", "Email": "a@example.com", "Send": 1, "Receive": 1,
                "Status": 1, "Type": 1, "Order": 1, "DisplayName": "Test",
                "Keys": [{
                    "ID": "ak1", "PrivateKey": address_key.armored(),
                    "Primary": 1, "Active": 1, "Flags": 3,
                }],
            }]}),
        ),
    ]
}

/// Mounts a 200 JSON reply for `GET p`.
async fn mount_get(server: &MockServer, p: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// Serves one user key and one address key for `address_key`, then unlocks
/// them through the session.
async fn unlock(server: &MockServer, session: &PmSession, address_key: &TestKey) -> UnlockedKeys {
    for (p, body) in key_replies(address_key) {
        mount_get(server, p, body).await;
    }

    let result = session.unlock_keys(MAILBOX).await;

    assert!(result.is_ok(), "unlock_keys must succeed");

    result.unwrap_or_else(|_| unreachable!())
}

/// Serves `GET /core/v4/labels` for each `Type` with its fixture.
async fn mount_labels(server: &MockServer, one: &str, folders: &str, system: &str) {
    for (kind, body) in [("1", one), ("3", folders), ("4", system)] {
        Mock::given(method("GET"))
            .and(path("/core/v4/labels"))
            .and(query_param("Type", kind))
            .respond_with(ResponseTemplate::new(200).set_body_string(body.to_owned()))
            .mount(server)
            .await;
    }
}

/// A `{Code: 1000, Labels: []}` body.
fn no_labels() -> String {
    json!({"Code": 1000, "Labels": []}).to_string()
}

/// A minimal message as the API lists it.
fn message_json(id: &str) -> Value {
    json!({
        "ID": id, "AddressID": "a1", "ConversationID": "c1", "LabelIDs": ["0", "5"],
        "Subject": "Hello", "Sender": {"Name": "Ann", "Address": "ann@example.com"},
        "Flags": 1, "Time": 1_700_000_000, "Size": 10, "Unread": 1,
    })
}

/// Serves `GET /mail/v4/messages/<id>` with `fields` merged over a minimal
/// message.
async fn mount_message(server: &MockServer, id: &str, fields: Value) {
    let mut message = message_json(id);

    for (k, v) in fields.as_object().expect("fields are an object") {
        message[k] = v.clone();
    }

    mount_get(
        server,
        &format!("/mail/v4/messages/{id}"),
        json!({"Code": 1000, "Message": message}),
    )
    .await;
}

/// The `METHOD path` of every request the server saw, in order.
async fn lines(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("recording is on")
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect()
}

/// How many requests the server has seen.
async fn count(server: &MockServer) -> usize {
    lines(server).await.len()
}

/// A page of `n` listed messages.
fn page_body(n: usize, stale: bool) -> Value {
    let messages: Vec<Value> = (0..n).map(|i| message_json(&format!("m{i}"))).collect();

    json!({"Code": 1000, "Total": n, "Messages": messages, "Stale": u8::from(stale)})
}

/// Mounts the list endpoint for `page`, with the parameters the provider must send.
fn list_mock(page: u32, body: Value) -> Mock {
    Mock::given(method("GET"))
        .and(path("/mail/v4/messages"))
        .and(query_param("LabelID", "5"))
        .and(query_param("PageSize", "150"))
        .and(query_param("Desc", "1"))
        .and(query_param("Page", page.to_string()))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
}

/// A mailbox row with the given counts.
fn mailbox(account: &str, id: &str, total: i64, unread: i64) -> Mailbox {
    Mailbox {
        account_id: account.into(),
        id: id.into(),
        name: format!("name-{id}"),
        role: None,
        parent_id: None,
        sort_order: 9,
        total,
        unread,
    }
}

#[tokio::test]
async fn labels_become_mailboxes() {
    let server = MockServer::start().await;

    mount_labels(&server, LABELS_1, LABELS_FOLDERS, LABELS_4).await;

    let store = Store::open_memory().unwrap();

    store
        .upsert_mailboxes(&[
            mailbox("a", "old", 1, 1),
            mailbox("b", "b1", 3, 3),
            mailbox("a", "0", 7, 2),
        ])
        .unwrap();

    let session = plain(&server, None);

    session.sync_mailboxes(&store, "a").await.unwrap();

    let rows = store.mailboxes("a").unwrap();
    let find = |id: &str| rows.iter().find(|m| m.id == id);

    for (i, role) in ["inbox", "drafts", "sent", "archive", "junk", "trash"]
        .into_iter()
        .enumerate()
    {
        let m = rows
            .iter()
            .find(|m| m.role.as_deref() == Some(role))
            .unwrap();

        assert_eq!(m.sort_order, i as i64, "sort order of {role}");
    }

    assert_eq!(find("3").unwrap().name, "Trash");
    assert_eq!(find("8").unwrap().name, "Drafts");

    for hidden in ["1", "2", "5", "10", "15"] {
        assert!(find(hidden).is_none(), "{hidden} must not be stored");
    }

    assert_eq!(find("f1").unwrap().role.as_deref(), Some("folder"));
    assert_eq!(find("f2").unwrap().parent_id.as_deref(), Some("f1"));

    for id in ["id-11", "id-12", "id-13"] {
        let label = find(id).unwrap();

        assert!(label.role.is_none() && label.parent_id.is_none());
    }

    assert!(find("old").is_none());
    assert_eq!(store.mailboxes("b").unwrap().len(), 1);

    let inbox = find("0").unwrap();

    assert_eq!((inbox.total, inbox.unread), (7, 2));

    let before = rows.len();

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(store.mailboxes("a").unwrap().len(), before);

    // Names the server supplies win over the defaults.
    let server = MockServer::start().await;
    let nothing = no_labels();

    mount_labels(&server, &nothing, &nothing, LABELS_SYSTEM_FULL).await;

    let store = Store::open_memory().unwrap();

    plain(&server, None)
        .sync_mailboxes(&store, "a")
        .await
        .unwrap();

    let rows = store.mailboxes("a").unwrap();
    let name = |role: &str| {
        rows.iter()
            .find(|m| m.role.as_deref() == Some(role))
            .unwrap()
            .name
            .clone()
    };

    assert_eq!(rows.len(), 6);
    assert_eq!(name("junk"), "Spam");
    assert_eq!(name("inbox"), "Inbox");
    assert!(
        rows.iter()
            .all(|m| !["1", "2", "5", "10"].contains(&m.id.as_str()))
    );
}

#[tokio::test]
async fn initial_captures_the_event_before_paging_and_retries_stale() {
    let server = MockServer::start().await;

    mount_get(
        &server,
        "/core/v4/events/latest",
        json!({"Code": 1000, "EventID": "ev0"}),
    )
    .await;
    list_mock(0, page_body(150, false)).mount(&server).await;
    list_mock(1, page_body(3, false)).mount(&server).await;

    let (emails, cursor) = plain(&server, None).initial("a", 1000).await.unwrap();

    assert_eq!((emails.len(), cursor.as_str()), (153, "ev0"));

    let seen = lines(&server).await;
    let latest = seen
        .iter()
        .position(|l| l.ends_with("/events/latest"))
        .unwrap();
    let first_page = seen
        .iter()
        .position(|l| l.ends_with("/mail/v4/messages"))
        .unwrap();

    assert!(latest < first_page, "the cursor is captured before paging");

    // A small limit stops after one page.
    let server = MockServer::start().await;

    mount_get(
        &server,
        "/core/v4/events/latest",
        json!({"Code": 1000, "EventID": "ev0"}),
    )
    .await;
    list_mock(0, page_body(150, false))
        .expect(1)
        .mount(&server)
        .await;

    let (emails, _) = plain(&server, None).initial("a", 100).await.unwrap();

    assert_eq!(emails.len(), 100);

    // Two stale answers, then a full page.
    let server = MockServer::start().await;

    mount_get(
        &server,
        "/core/v4/events/latest",
        json!({"Code": 1000, "EventID": "ev0"}),
    )
    .await;
    list_mock(0, page_body(0, true))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    list_mock(0, page_body(150, false)).mount(&server).await;

    let (emails, _) = plain(&server, None).initial("a", 150).await.unwrap();
    let page_zero = lines(&server)
        .await
        .iter()
        .filter(|l| l.ends_with("/mail/v4/messages"))
        .count();

    assert_eq!((emails.len(), page_zero), (150, 3));

    // Always stale: one request and three retries, then an error.
    let server = MockServer::start().await;

    mount_get(
        &server,
        "/core/v4/events/latest",
        json!({"Code": 1000, "EventID": "ev0"}),
    )
    .await;
    list_mock(0, page_body(0, true)).mount(&server).await;

    let result = plain(&server, None).initial("a", 150).await;
    let page_zero = lines(&server)
        .await
        .iter()
        .filter(|l| l.ends_with("/mail/v4/messages"))
        .count();

    assert!(matches!(result, Err(Error::Proton(_))));
    assert_eq!(page_zero, 4);
}

/// Serves the event `ev0` as `event`, and messages `m1` and `m3`; `m4` must
/// never be fetched.
async fn delta_server(event: Value) -> MockServer {
    let server = MockServer::start().await;

    mount_get(&server, "/core/v4/events/ev0", event).await;
    mount_message(&server, "m1", json!({})).await;
    mount_message(&server, "m3", json!({"Unread": 0, "Subject": "Full m3"})).await;

    Mock::given(method("GET"))
        .and(path("/mail/v4/messages/m4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Code": 1000, "Message": message_json("m4"),
        })))
        .expect(0)
        .mount(&server)
        .await;

    server
}

/// The event of the first delta case, with `labels` and `refresh` filled in.
fn event_body(labels: Value, refresh: u8) -> Value {
    json!({
        "Code": 1000, "EventID": "ev1", "More": 0, "Refresh": refresh,
        "Messages": [
            {"ID": "m1", "Action": 1},
            {"ID": "m2", "Action": 0},
            {"ID": "m3", "Action": 3, "Message": {"ID": "m3", "Unread": 0}},
            {"ID": "m4", "Action": 1},
            {"ID": "m4", "Action": 0},
        ],
        "Labels": labels,
    })
}

#[tokio::test]
async fn delta_fetches_changed_and_drops_deleted() {
    let server = delta_server(event_body(json!([]), 0)).await;
    let Delta::Page(page) = plain(&server, None).delta("a", "ev0").await.unwrap() else {
        panic!("expected a page");
    };
    let ids: Vec<&str> = page.emails.iter().map(|e| e.id.as_str()).collect();

    assert_eq!(ids, ["m1", "m3"]);
    assert_eq!(page.destroyed, ["m2", "m4"]);
    assert_eq!(page.state, "ev1");
    assert!(!page.more && !page.mailboxes_changed);
    assert!(!page.emails[1].keywords.is_empty(), "m3 is read");
    // The inline payload of the event has no subject or conversation: these
    // come only from fetching the whole message.
    assert_eq!(page.emails[1].subject, "Full m3");
    assert_eq!(page.emails[1].thread_id, "c1");

    let labels = json!([{"ID": "l1", "Action": 2, "Label": {"ID": "l1", "Name": "x", "Type": 1}}]);
    let server = delta_server(event_body(labels, 0)).await;
    let Delta::Page(page) = plain(&server, None).delta("a", "ev0").await.unwrap() else {
        panic!("expected a page");
    };

    assert!(page.mailboxes_changed);

    let server = delta_server(event_body(json!([]), 1)).await;

    assert_eq!(
        plain(&server, None).delta("a", "ev0").await.unwrap(),
        Delta::Resync
    );

    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/core/v4/events/gone"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"Code": 2501, "Error": "x"})))
        .mount(&server)
        .await;

    assert_eq!(
        plain(&server, None).delta("a", "gone").await.unwrap(),
        Delta::Resync
    );

    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/core/v4/events/ev0"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"Code": 2011, "Error": "x"})))
        .mount(&server)
        .await;

    let result = plain(&server, None).delta("a", "ev0").await;

    assert!(matches!(result, Err(Error::Proton(_))));

    let server = MockServer::start().await;

    mount_get(&server, "/core/v4/events/ev0", event_body(json!([]), 0)).await;
    mount_message(&server, "m3", json!({})).await;
    Mock::given(method("GET"))
        .and(path("/mail/v4/messages/m1"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"Code": 2501, "Error": "x"})))
        .mount(&server)
        .await;

    let Delta::Page(page) = plain(&server, None).delta("a", "ev0").await.unwrap() else {
        panic!("expected a page");
    };

    assert!(page.destroyed.contains(&"m1".to_owned()));
    assert!(page.emails.iter().all(|e| e.id != "m1"));

    // A delete followed by a create or an update leaves the id changed only.
    let server = MockServer::start().await;

    mount_get(
        &server,
        "/core/v4/events/ev0",
        json!({
            "Code": 1000, "EventID": "ev1", "More": 0, "Refresh": 0, "Labels": [],
            "Messages": [
                {"ID": "m5", "Action": 0},
                {"ID": "m5", "Action": 1},
                {"ID": "m6", "Action": 0},
                {"ID": "m6", "Action": 2},
            ],
        }),
    )
    .await;
    mount_message(&server, "m5", json!({})).await;
    mount_message(&server, "m6", json!({})).await;

    let Delta::Page(page) = plain(&server, None).delta("a", "ev0").await.unwrap() else {
        panic!("expected a page");
    };
    let ids: Vec<&str> = page.emails.iter().map(|e| e.id.as_str()).collect();

    assert_eq!(ids, ["m5", "m6"]);
    assert!(page.destroyed.is_empty());
}

/// [`run_update_with`] where unlabelling succeeds.
async fn run_update(
    ids: &[&str],
    change: Change,
    label_reply: Value,
) -> (Result<Vec<String>>, Vec<(String, Value)>) {
    run_update_with(ids, change, label_reply, json!({"Code": 1000})).await
}

/// Runs `change` on messages `m1`, `m2` against a server that accepts every
/// triage call (`label_reply` and `unlabel_reply` answer those requests) and
/// returns the outcome and the `PUT`s it received as `(path, body)`.
async fn run_update_with(
    ids: &[&str],
    change: Change,
    label_reply: Value,
    unlabel_reply: Value,
) -> (Result<Vec<String>>, Vec<(String, Value)>) {
    let server = MockServer::start().await;

    for p in ["read", "unread"] {
        Mock::given(method("PUT"))
            .and(path(format!("/mail/v4/messages/{p}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"Code": 1000})))
            .mount(&server)
            .await;
    }

    Mock::given(method("PUT"))
        .and(path("/mail/v4/messages/unlabel"))
        .respond_with(ResponseTemplate::new(200).set_body_json(unlabel_reply))
        .mount(&server)
        .await;

    Mock::given(method("PUT"))
        .and(path("/mail/v4/messages/label"))
        .respond_with(ResponseTemplate::new(200).set_body_json(label_reply))
        .mount(&server)
        .await;

    let ids: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
    let result = plain(&server, None)
        .update(&ids, &change)
        .await
        .map(|u| u.refused);
    let puts = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "PUT")
        .map(|r| {
            (
                r.url.path().to_owned(),
                serde_json::from_slice(&r.body).unwrap(),
            )
        })
        .collect();

    (result, puts)
}

#[tokio::test]
async fn update_maps_every_change() {
    let ok = json!({"Code": 1000});
    let ids = ["m1", "m2"];
    let want_ids = json!(["m1", "m2"]);

    let (result, puts) = run_update(&ids, Change::Keyword("$seen", true), ok.clone()).await;

    assert!(result.unwrap().is_empty());
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].0, "/mail/v4/messages/read");
    assert_eq!(puts[0].1["IDs"], want_ids);

    let (_, puts) = run_update(&ids, Change::Keyword("$seen", false), ok.clone()).await;

    assert_eq!(puts[0].0, "/mail/v4/messages/unread");

    let (_, puts) = run_update(&ids, Change::Keyword("$flagged", true), ok.clone()).await;

    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].0, "/mail/v4/messages/label");
    assert_eq!(puts[0].1["LabelID"], "10");

    let (_, puts) = run_update(&ids, Change::Keyword("$flagged", false), ok.clone()).await;

    assert_eq!(puts[0].0, "/mail/v4/messages/unlabel");
    assert_eq!(puts[0].1["LabelID"], "10");

    let (result, puts) = run_update(&ids, Change::Keyword("$answered", true), ok.clone()).await;

    assert!(result.unwrap().is_empty() && puts.is_empty());

    let (_, puts) = run_update(&ids, Change::Mailbox("6".into()), ok.clone()).await;

    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].0, "/mail/v4/messages/label");
    assert_eq!(puts[0].1["LabelID"], "6");

    let patch = Change::Patch {
        add: vec!["l1".into()],
        remove: vec!["0".into()],
    };
    let (_, puts) = run_update(&ids, patch, ok.clone()).await;

    assert_eq!(puts.len(), 2);
    assert_eq!(puts[0].0, "/mail/v4/messages/unlabel");
    assert_eq!(puts[0].1["LabelID"], "0");
    assert_eq!(puts[1].0, "/mail/v4/messages/label");
    assert_eq!(puts[1].1["LabelID"], "l1");

    let refusal = json!({"Code": 1001, "Responses": [{"ID": "m2", "Response": {"Code": 2000}}]});
    let (result, _) = run_update(&ids, Change::Mailbox("6".into()), refusal.clone()).await;

    assert_eq!(result.unwrap(), ["m2"]);

    // A refusal while unlabelling is kept and the additions still run.
    let patch = Change::Patch {
        add: vec!["l1".into()],
        remove: vec!["0".into()],
    };
    let (result, puts) = run_update_with(&ids, patch, ok.clone(), refusal).await;

    assert_eq!(result.unwrap(), ["m2"]);
    assert_eq!(puts.len(), 2);
    assert_eq!(puts[1].0, "/mail/v4/messages/label");
    assert_eq!(puts[1].1["LabelID"], "l1");

    let (result, puts) = run_update(&[], Change::Keyword("$seen", true), ok).await;

    assert!(result.unwrap().is_empty() && puts.is_empty());
}

#[tokio::test]
async fn unsupported_operations() {
    let server = MockServer::start().await;
    let session = plain(&server, None);

    assert!(matches!(
        session.create_mailbox("Tray").await,
        Err(Error::Unsupported(_))
    ));
    assert_eq!(count(&server).await, 0);
}

#[tokio::test]
async fn destroy_deletes_and_skips_refused_ids() {
    let server = MockServer::start().await;
    let refusal = json!({"Code": 1001, "Responses": [{"ID": "m2", "Response": {"Code": 2000}}]});

    Mock::given(method("PUT"))
        .and(path("/mail/v4/messages/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_json(refusal))
        .mount(&server)
        .await;

    let gone = plain(&server, None)
        .destroy(&["m1".to_owned(), "m2".to_owned()])
        .await
        .unwrap();

    assert_eq!(gone, ["m1"]);

    let puts: Vec<_> = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() == "PUT")
        .collect();

    assert_eq!(puts.len(), 1);
    assert_eq!(
        serde_json::from_slice::<Value>(&puts[0].body).unwrap()["IDs"],
        json!(["m1", "m2"])
    );
}

#[tokio::test]
async fn identities_are_active_sending_addresses() {
    let server = MockServer::start().await;
    let mut body: Value = serde_json::from_str(ADDRESSES).unwrap();
    let extra = |id: &str, send: u8, status: u8| {
        json!({
            "ID": id, "Email": format!("{id}@example.invalid"), "Send": send,
            "Receive": 1, "Status": status, "Order": 9, "DisplayName": "Extra", "Keys": [],
        })
    };

    body["Addresses"]
        .as_array_mut()
        .unwrap()
        .extend([extra("x-nosend", 0, 1), extra("x-disabled", 1, 2)]);
    mount_get(&server, "/core/v4/addresses", body).await;

    let identities = plain(&server, None).identities().await.unwrap();
    let ids: Vec<&str> = identities.iter().map(|i| i.id.as_str()).collect();

    assert_eq!(ids, ["id-4", "id-7"]);
    assert_eq!(identities[0].email, "user1@example.invalid");
    assert_eq!(identities[0].name, "<scrubbed>");
}

#[tokio::test]
async fn body_download_and_unsubscribe_with_real_keys() {
    let server = MockServer::start().await;
    let address_key = TestKey::new();
    let pm = inner(&server);
    let keys = unlock(&server, &pm, &address_key).await;
    let session = Session::for_tests(pm, keys, "user-1", None);
    let (key_packets, data_packet) = address_key.encrypt_attachment(b"hello");

    mount_message(
        &server,
        "m1",
        json!({
            "MIMEType": "text/html",
            "Body": address_key.encrypt_body(b"<p>Hi</p>"),
            "Header": "Message-ID: <m1@x>\r\nIn-Reply-To: <p@x>\r\nReferences: <r1@x>\r\n <p@x>\r\nList-Unsubscribe: <mailto:u@x>\r\n",
            "Attachments": [{
                "ID": "att1", "Name": "a.txt", "Size": 5, "MIMEType": "text/plain",
                "KeyPackets": B64.encode(&key_packets), "Disposition": "attachment",
            }],
        }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/mail/v4/attachments/att1"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(data_packet))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/mail/v4/messages/m404"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"Code": 2501, "Error": "x"})))
        .mount(&server)
        .await;

    let body = session.body("m1").await.unwrap().unwrap();

    assert_eq!(body.email_id, "m1");
    assert!(
        body.html.as_deref() == Some("<p>Hi</p>"),
        "html body matches"
    );
    assert!(body.text.is_none());
    assert_eq!(body.message_id, ["m1@x"]);
    assert_eq!(body.in_reply_to, ["p@x"]);
    assert_eq!(body.references, ["r1@x", "p@x"]);
    assert_eq!(body.attachments.len(), 1);
    assert_eq!(body.attachments[0].blob_id, "att1");
    assert_eq!(
        body.unsubscribe.and_then(|u| u.mailto).as_deref(),
        Some("mailto:u@x")
    );
    assert!(session.has_unsubscribe("m1").await);
    assert!(!session.has_unsubscribe("m404").await);

    let bytes = session.download("m1", &body.attachments[0]).await.unwrap();

    assert!(bytes == b"hello", "the attachment decrypts");

    let nope = Attachment {
        blob_id: "nope".into(),
        name: String::new(),
        mime: String::new(),
        size: 0,
    };

    assert!(matches!(
        session.download("m1", &nope).await,
        Err(Error::NotFound(_))
    ));
    assert!(session.body("m404").await.unwrap().is_none());
}

/// A persist callback that records every blob it is given.
fn collector() -> (Arc<Mutex<Vec<String>>>, Persist) {
    let blobs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&blobs);
    let persist: Persist = Box::new(move |blob| {
        sink.lock().unwrap().push(blob.to_owned());

        Ok(true)
    });

    (blobs, persist)
}

/// Mounts a 401 for the first `GET p`; mount it before the real handler.
async fn mount_401_once(server: &MockServer, p: &str) {
    Mock::given(method("GET"))
        .and(path(p))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"Code": 401, "Error": "x"})))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

/// Mounts a 401 for the first `GET /core/v4/users` and the refresh that
/// follows it.
async fn mount_rotation(server: &MockServer) {
    mount_401_once(server, "/core/v4/users").await;
    mount_refresh(server).await;
}

/// Mounts the token refresh, answering with the rotated tokens.
async fn mount_refresh(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/auth/v4/refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Code": 1000, "UID": "uid-1",
            "AccessToken": "access-new", "RefreshToken": "refresh-new",
        })))
        .mount(server)
        .await;
}

/// True when `blob` holds the rotated access token.
fn is_rotated(blob: &str) -> bool {
    serde_json::from_str::<Value>(blob).is_ok_and(|v| v["access_token"] == "access-new")
}

#[tokio::test]
async fn connect_with_unlocks_and_persists_rotated_tokens() {
    let server = MockServer::start().await;
    let address_key = TestKey::new();

    mount_rotation(&server).await;

    for (p, body) in key_replies(&address_key) {
        mount_get(&server, p, body).await;
    }

    let (blobs, persist) = collector();
    let session = connect_with(
        client(&server),
        &blob_json("access-old").to_string(),
        MAILBOX,
        Some(persist),
    )
    .await
    .unwrap();

    assert_eq!(session.server_account_id(), "user-1");

    let saved = blobs.lock().unwrap().clone();

    assert_eq!(saved.len(), 1);
    assert!(is_rotated(&saved[0]));

    // A failure after the refresh still stores the rotated blob.
    let server = MockServer::start().await;

    mount_rotation(&server).await;

    for (p, body) in key_replies(&address_key).into_iter().take(2) {
        mount_get(&server, p, body).await;
    }

    Mock::given(method("GET"))
        .and(path("/core/v4/addresses"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"Code": 0, "Error": "x"})))
        .mount(&server)
        .await;

    let (blobs, persist) = collector();
    let result = connect_with(
        client(&server),
        &blob_json("access-old").to_string(),
        MAILBOX,
        Some(persist),
    )
    .await;

    assert!(result.is_err());

    let saved = blobs.lock().unwrap().clone();

    assert!(saved.len() == 1 && is_rotated(&saved[0]));

    // An unreadable blob fails before any request.
    let server = MockServer::start().await;
    let result = connect_with(client(&server), "not json", MAILBOX, None).await;

    assert!(matches!(result, Err(Error::NotConfigured(_))));
    assert_eq!(count(&server).await, 0);
}

#[tokio::test]
async fn send_creates_a_draft_and_returns_the_sent_id() {
    let server = MockServer::start().await;
    let address_key = TestKey::new();
    let pm = inner(&server);
    let keys = unlock(&server, &pm, &address_key).await;
    let session = Session::for_tests(pm, keys, "user-1", None);
    let store = Store::open_memory().unwrap();
    let identity = Identity {
        id: "a1".into(),
        name: "Test".into(),
        email: "a@example.com".into(),
    };

    mount_get(
        &server,
        "/core/v4/keys",
        json!({"Code": 1000, "Keys": [], "RecipientType": 2}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/mail/v4/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Code": 1000,
            "Message": {"ID": "d1", "AddressID": "a1", "Flags": 0},
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mail/v4/messages/d1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Code": 1000,
            "Sent": {"ID": "sent-1", "AddressID": "a1", "Flags": 2},
        })))
        .mount(&server)
        .await;

    let mut draft = Draft {
        to: vec![Address {
            name: Some("Bob".into()),
            email: "bob@example.net".into(),
        }],
        subject: "Hello Bob".into(),
        ..Draft::default()
    };
    let id = session
        .send(&store, "a", &identity, &draft, "text", "<p>x</p>")
        .await
        .unwrap();

    assert_eq!(id, "sent-1");

    let requests = server.received_requests().await.unwrap();
    let draft_request = requests
        .iter()
        .find(|r| r.method.as_str() == "POST" && r.url.path() == "/mail/v4/messages")
        .unwrap();
    let body: Value = serde_json::from_slice(&draft_request.body).unwrap();

    assert_eq!(body["Message"]["Subject"], "Hello Bob");
    assert_eq!(body["Message"]["MIMEType"], "text/html");

    draft.to.clear();

    let before = count(&server).await;
    let result = session
        .send(&store, "a", &identity, &draft, "text", "<p>x</p>")
        .await;

    assert!(matches!(result, Err(Error::Proton(_))));
    assert_eq!(count(&server).await, before);
}

#[tokio::test]
async fn persist_retries_after_a_failed_write() {
    let server = MockServer::start().await;
    let nothing = no_labels();

    Mock::given(method("GET"))
        .and(path("/core/v4/labels"))
        .and(query_param("Type", "1"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({"Code": 401, "Error": "x"})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/v4/refresh"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "Code": 1000, "UID": "uid-1",
            "AccessToken": "access-new", "RefreshToken": "refresh-new",
        })))
        .mount(&server)
        .await;
    mount_labels(&server, &nothing, &nothing, &nothing).await;

    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&calls);
    let persist: Persist = Box::new(move |blob| {
        let mut calls = sink.lock().unwrap();

        calls.push(blob.to_owned());

        if calls.len() == 1 {
            return Err(Error::Other("disk full".into()));
        }

        Ok(true)
    });
    let session = plain(&server, Some(persist));
    let store = Store::open_memory().unwrap();
    let seen = || calls.lock().unwrap().clone();

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(seen().len(), 1);
    assert!(is_rotated(&seen()[0]));

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(seen().len(), 2);
    assert!(seen()[0] == seen()[1], "the retry carries the same blob");

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(seen().len(), 2);
}

/// A persist callback that records every blob and answers `outcome(n)` to its
/// `n`th call (counting from 1).
fn scripted_collector(outcome: fn(usize) -> Result<bool>) -> (Arc<Mutex<Vec<String>>>, Persist) {
    let blobs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&blobs);
    let persist: Persist = Box::new(move |blob| {
        let mut blobs = sink.lock().unwrap();

        blobs.push(blob.to_owned());

        outcome(blobs.len())
    });

    (blobs, persist)
}

/// A server whose first labels request is rotated by a refresh, and a session
/// whose first persist write fails; returns them after the first
/// `sync_mailboxes` has left the rotated blob unsaved.
async fn rotated_with_unsaved_blob() -> (Session, Arc<Mutex<Vec<String>>>) {
    let server = MockServer::start().await;
    let nothing = no_labels();

    mount_401_once(&server, "/core/v4/labels").await;
    mount_refresh(&server).await;
    mount_labels(&server, &nothing, &nothing, &nothing).await;

    let (calls, persist) = scripted_collector(|n| match n {
        1 => Err(Error::Other("disk full".into())),
        _ => Ok(true),
    });
    let session = plain(&server, Some(persist));
    let store = Store::open_memory().unwrap();

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(calls.lock().unwrap().len(), 1);

    (session, calls)
}

#[tokio::test]
async fn operations_without_a_request_still_persist() {
    let (session, calls) = rotated_with_unsaved_blob().await;
    let result = session.create_mailbox("x").await;

    assert!(matches!(result, Err(Error::Unsupported(_))));
    assert_eq!(
        calls.lock().unwrap().len(),
        2,
        "create_mailbox retries the write"
    );

    // Destroying nothing sends nothing, so it too only retries the write.
    let (session, calls) = rotated_with_unsaved_blob().await;
    let result = session.destroy(&[]).await;

    assert!(result.unwrap().is_empty());
    assert_eq!(calls.lock().unwrap().len(), 2, "destroy retries the write");
}

#[tokio::test]
async fn persist_ok_false_is_not_retried() {
    let server = MockServer::start().await;
    let nothing = no_labels();

    mount_401_once(&server, "/core/v4/labels").await;
    mount_refresh(&server).await;
    mount_labels(&server, &nothing, &nothing, &nothing).await;

    let (calls, persist) = scripted_collector(|_| Ok(false));
    let session = plain(&server, Some(persist));
    let store = Store::open_memory().unwrap();

    session.sync_mailboxes(&store, "a").await.unwrap();
    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(
        calls.lock().unwrap().len(),
        1,
        "a superseded write is final"
    );
}

#[tokio::test]
async fn persist_survives_operation_errors() {
    // A refresh followed by a failing call still stores the rotated blob.
    let server = MockServer::start().await;

    mount_401_once(&server, "/core/v4/addresses").await;
    mount_refresh(&server).await;
    Mock::given(method("GET"))
        .and(path("/core/v4/addresses"))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"Code": 0, "Error": "x"})))
        .mount(&server)
        .await;

    let (calls, persist) = collector();
    let result = plain(&server, Some(persist)).identities().await;

    assert!(result.is_err());
    assert!(calls.lock().unwrap().len() == 1 && is_rotated(&calls.lock().unwrap()[0]));

    // `has_unsubscribe` swallows the failure but still stores the blob.
    let server = MockServer::start().await;

    mount_401_once(&server, "/mail/v4/messages/m1").await;
    mount_refresh(&server).await;
    Mock::given(method("GET"))
        .and(path("/mail/v4/messages/m1"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"Code": 2501, "Error": "x"})))
        .mount(&server)
        .await;

    let (calls, persist) = collector();

    assert!(!plain(&server, Some(persist)).has_unsubscribe("m1").await);
    assert!(calls.lock().unwrap().len() == 1 && is_rotated(&calls.lock().unwrap()[0]));
}

/// An already unlocked session blob as the crate serialises it.
fn unlocked_blob() -> Value {
    let mut blob = blob_json("access-old");

    blob["key_password"] = json!(MAILBOX);

    blob
}

#[tokio::test]
async fn connect_baseline_is_the_supplied_blob_and_the_user_lookup_persists() {
    let address_key = TestKey::new();

    // The supplied text differs from the crate's serialisation and nothing
    // rotates: the first comparison writes the normalised blob once.
    let server = MockServer::start().await;

    for (p, body) in key_replies(&address_key) {
        mount_get(&server, p, body).await;
    }

    let (blobs, persist) = collector();
    let supplied = serde_json::to_string_pretty(&unlocked_blob()).unwrap();

    connect_with(client(&server), &supplied, MAILBOX, Some(persist))
        .await
        .unwrap();

    let saved = blobs.lock().unwrap().clone();

    assert!(saved.len() == 1 && !is_rotated(&saved[0]));

    // The supplied text equals the crate's serialisation: only a rotation
    // during the user lookup (the second `GET /core/v4/users`) is written,
    // on success and on failure.
    let supplied = serde_json::to_string(
        &serde_json::from_value::<PersistedSession>(unlocked_blob()).unwrap(),
    )
    .unwrap();

    for lookup_works in [true, false] {
        let server = MockServer::start().await;
        let replies = key_replies(&address_key);

        Mock::given(method("GET"))
            .and(path("/core/v4/users"))
            .respond_with(ResponseTemplate::new(200).set_body_json(replies[0].1.clone()))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        mount_rotation(&server).await;

        if lookup_works {
            mount_get(&server, replies[0].0, replies[0].1.clone()).await;
        } else {
            Mock::given(method("GET"))
                .and(path("/core/v4/users"))
                .respond_with(
                    ResponseTemplate::new(500).set_body_json(json!({"Code": 0, "Error": "x"})),
                )
                .mount(&server)
                .await;
        }

        for (p, body) in replies.into_iter().skip(1) {
            mount_get(&server, p, body).await;
        }

        let (blobs, persist) = collector();
        let result = connect_with(client(&server), &supplied, MAILBOX, Some(persist)).await;
        let saved = blobs.lock().unwrap().clone();

        assert_eq!(result.is_ok(), lookup_works);
        assert!(
            saved.len() == 1 && is_rotated(&saved[0]),
            "lookup_works={lookup_works}"
        );
    }
}

/// Reads an HTTP/1.1 request line and headers (returning method, path, and
/// Authorization header value if present).
async fn read_proton_request(
    stream: &mut tokio::net::TcpStream,
) -> Option<(String, String, Option<String>)> {
    use tokio::io::AsyncReadExt;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.lines();
    let mut req_line = lines.next()?.split_whitespace();
    let method = req_line.next()?.to_owned();
    let path = req_line.next()?.to_owned();
    let mut content_length = 0usize;
    let mut auth = None;

    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            } else if name.trim().eq_ignore_ascii_case("authorization") {
                auth = Some(value.trim().to_owned());
            }
        }
    }

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }

    Some((method, path, auth))
}

async fn write_proton_json(stream: &mut tokio::net::TcpStream, status: &str, body: &Value) {
    use tokio::io::AsyncWriteExt;

    let payload = body.to_string();
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn proton_session_at(base_url: &str, persist: Option<Persist>) -> Session {
    let pm_client = Client::builder()
        .app_version("posto-test@0")
        .base_url(base_url)
        .max_retries(0)
        .build()
        .expect("valid config");
    let blob: PersistedSession = serde_json::from_value(blob_json("access-1")).expect("blob");
    let pm = pm_client.resume(blob).expect("resumes");

    Session::for_tests(pm, empty_keys(), "user-1", persist)
}

#[tokio::test]
async fn proton_fetch_emails_and_delta_bound_concurrency_and_preserve_order() {
    use posto_core::provider::Connection;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let fail_after_rotate = Arc::new(AtomicBool::new(false));
    let m2_done = Arc::new(tokio::sync::Notify::new());
    let d2_done = Arc::new(tokio::sync::Notify::new());
    let err_fetch_second_done = Arc::new(tokio::sync::Notify::new());
    let err_delta_second_done = Arc::new(tokio::sync::Notify::new());
    let event_reply = Arc::new(Mutex::new(json!({
        "Code": 1000,
        "EventID": "ev1",
        "More": 0,
        "Refresh": 0,
        "Labels": [],
        "Messages": [
            {"ID": "d1", "Action": 1},
            {"ID": "d2", "Action": 1},
            {"ID": "d3", "Action": 1},
            {"ID": "d_gone", "Action": 1},
            {"ID": "d4", "Action": 1},
            {"ID": "d5", "Action": 1},
            {"ID": "d6", "Action": 1},
            {"ID": "d7", "Action": 1},
        ],
    })));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());

    let active_s = Arc::clone(&active);
    let max_active_s = Arc::clone(&max_active);
    let fail_mode_s = Arc::clone(&fail_after_rotate);
    let m2_done_s = Arc::clone(&m2_done);
    let d2_done_s = Arc::clone(&d2_done);
    let err_fetch_done_s = Arc::clone(&err_fetch_second_done);
    let err_delta_done_s = Arc::clone(&err_delta_second_done);
    let event_s = Arc::clone(&event_reply);

    let server_handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let active = Arc::clone(&active_s);
            let max_active = Arc::clone(&max_active_s);
            let fail_mode = Arc::clone(&fail_mode_s);
            let m2_done = Arc::clone(&m2_done_s);
            let d2_done = Arc::clone(&d2_done_s);
            let err_fetch_done = Arc::clone(&err_fetch_done_s);
            let err_delta_done = Arc::clone(&err_delta_done_s);
            let event_reply = Arc::clone(&event_s);

            tokio::spawn(async move {
                let Some((method, path, auth)) = read_proton_request(&mut stream).await else {
                    return;
                };

                if method == "POST" && path == "/auth/v4/refresh" {
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({
                            "Code": 1000,
                            "UID": "uid-1",
                            "AccessToken": "access-new",
                            "RefreshToken": "refresh-new",
                        }),
                    )
                    .await;
                    return;
                }

                if method == "GET" && path == "/core/v4/events/ev0" {
                    let body = event_reply.lock().unwrap().clone();
                    write_proton_json(&mut stream, "200 OK", &body).await;
                    return;
                }

                if method == "GET"
                    && let Some(id) = path.strip_prefix("/mail/v4/messages/")
                {
                    if fail_mode.load(Ordering::SeqCst) {
                        let is_rotated_req =
                            auth.as_deref().is_some_and(|h| h.contains("access-new"));
                        if !is_rotated_req {
                            write_proton_json(
                                &mut stream,
                                "401 Unauthorized",
                                &json!({"Code": 401, "Error": "expired"}),
                            )
                            .await;
                        } else {
                            write_proton_json(
                                &mut stream,
                                "500 Internal Server Error",
                                &json!({"Code": 0, "Error": "boom"}),
                            )
                            .await;
                        }
                        return;
                    }

                    // Distinct concurrent errors: second id fails immediately
                    // with 500; first id waits for second to finish, then fails
                    // with 403/9101 (Error::Auth). Input-order propagation must
                    // return Error::Auth.
                    if id == "ef_second" || id == "ed_second" {
                        write_proton_json(
                            &mut stream,
                            "500 Internal Server Error",
                            &json!({"Code": 0, "Error": "later-id-failed-first"}),
                        )
                        .await;
                        if id == "ef_second" {
                            err_fetch_done.notify_one();
                        } else {
                            err_delta_done.notify_one();
                        }
                        return;
                    }
                    if id == "ef_first" || id == "ed_first" {
                        let gate = if id == "ef_first" {
                            &err_fetch_done
                        } else {
                            &err_delta_done
                        };
                        let _ =
                            tokio::time::timeout(Duration::from_millis(250), gate.notified()).await;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        write_proton_json(
                            &mut stream,
                            "403 Forbidden",
                            &json!({"Code": 9101, "Error": "insufficient-scope"}),
                        )
                        .await;
                        return;
                    }

                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now, Ordering::SeqCst);
                    // Force the first id in each phase (`m1`, `d1`) to complete
                    // *after* the second id (`m2`, `d2`) has written its reply,
                    // so an unordered implementation reliably fails order checks.
                    if id == "m1" {
                        let _ =
                            tokio::time::timeout(Duration::from_millis(250), m2_done.notified())
                                .await;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    } else if id == "d1" {
                        let _ =
                            tokio::time::timeout(Duration::from_millis(250), d2_done.notified())
                                .await;
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    active.fetch_sub(1, Ordering::SeqCst);

                    if id == "m4" || id == "d_gone" {
                        write_proton_json(
                            &mut stream,
                            "404 Not Found",
                            &json!({"Code": 2501, "Error": "not found"}),
                        )
                        .await;
                    } else {
                        write_proton_json(
                            &mut stream,
                            "200 OK",
                            &json!({"Code": 1000, "Message": message_json(id)}),
                        )
                        .await;
                        if id == "m2" {
                            m2_done.notify_one();
                        } else if id == "d2" {
                            d2_done.notify_one();
                        }
                    }
                    return;
                }

                write_proton_json(
                    &mut stream,
                    "404 Not Found",
                    &json!({"Code": 404, "Error": "unhandled"}),
                )
                .await;
            });
        }
    });

    // Phase 1: Connection::fetch_emails with duplicates, one 404 gone, and m2 finishing before m1.
    let conn = Connection::Proton(proton_session_at(&base_url, None));
    let req_ids: Vec<String> = ["m1", "m2", "m1", "m3", "m4", "m5", "m6", "m7", "m8"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let fetched = conn.fetch_emails("a", &req_ids).await.unwrap();
    let phase1_max = max_active.load(Ordering::SeqCst);
    let email_ids: Vec<&str> = fetched.emails.iter().map(|e| e.id.as_str()).collect();

    assert!(
        (2..=6).contains(&phase1_max),
        "fetch_emails max_active={phase1_max} must be in 2..=6"
    );
    assert_eq!(email_ids, ["m1", "m2", "m3", "m5", "m6", "m7", "m8"]);
    assert_eq!(fetched.gone, ["m4"]);

    // Phase 2: delta returning 7 changed ids + 1 gone id, with d2 finishing before d1.
    active.store(0, Ordering::SeqCst);
    max_active.store(0, Ordering::SeqCst);

    let Delta::Page(page) = conn.delta("a", "ev0").await.unwrap() else {
        panic!("expected Delta::Page");
    };
    let phase2_max = max_active.load(Ordering::SeqCst);
    let delta_ids: Vec<&str> = page.emails.iter().map(|e| e.id.as_str()).collect();

    assert!(
        (2..=6).contains(&phase2_max),
        "delta max_active={phase2_max} must be in 2..=6"
    );
    assert_eq!(delta_ids, ["d1", "d2", "d3", "d4", "d5", "d6", "d7"]);
    assert_eq!(page.destroyed, ["d_gone"]);

    // Phase 2b: distinct concurrent errors return the earliest error in input order
    // (second id fails with 500 before first id fails with 403/9101 -> Error::Auth).
    let fetch_err = conn
        .fetch_emails("a", &["ef_first".to_owned(), "ef_second".to_owned()])
        .await
        .expect_err("fetch_emails must fail");
    assert!(
        matches!(fetch_err, Error::Auth),
        "fetch_emails must return first input-order error (Error::Auth), got {fetch_err:?}"
    );

    *event_reply.lock().unwrap() = json!({
        "Code": 1000,
        "EventID": "ev_err",
        "More": 0,
        "Refresh": 0,
        "Labels": [],
        "Messages": [
            {"ID": "ed_first", "Action": 1},
            {"ID": "ed_second", "Action": 1},
        ],
    });
    let delta_err = conn.delta("a", "ev0").await.expect_err("delta must fail");
    assert!(
        matches!(delta_err, Error::Auth),
        "delta must return first input-order error (Error::Auth), got {delta_err:?}"
    );

    // Phase 3a: fetch_emails failure after 401 -> refresh -> 500 still persists rotated blob.
    fail_after_rotate.store(true, Ordering::SeqCst);
    let (blobs, persist) = collector();
    let conn = Connection::Proton(proton_session_at(&base_url, Some(persist)));
    let err = conn
        .fetch_emails("a", &["f1".to_owned(), "f2".to_owned()])
        .await;
    assert!(err.is_err(), "fetch_emails must return Err on 500");
    let saved = blobs.lock().unwrap().clone();
    assert_eq!(saved.len(), 1, "rotated blob must be persisted once");
    assert!(is_rotated(&saved[0]), "persisted blob must be rotated");

    // Phase 3b: delta failure after 401 -> refresh -> 500 still persists rotated blob.
    *event_reply.lock().unwrap() = json!({
        "Code": 1000,
        "EventID": "ev2",
        "More": 0,
        "Refresh": 0,
        "Labels": [],
        "Messages": [
            {"ID": "f1", "Action": 1},
            {"ID": "f2", "Action": 1},
        ],
    });
    let (blobs, persist) = collector();
    let conn = Connection::Proton(proton_session_at(&base_url, Some(persist)));
    let err = conn.delta("a", "ev0").await;
    assert!(err.is_err(), "delta must return Err on 500");
    let saved = blobs.lock().unwrap().clone();
    assert_eq!(saved.len(), 1, "rotated blob must be persisted once");
    assert!(is_rotated(&saved[0]), "persisted blob must be rotated");

    server_handle.abort();
}

/// Shared rendezvous regression helper: `bad` waits until sibling `rotate`
/// receives 401 and starts `POST /auth/v4/refresh`; the refresh handler records
/// token consumption and delays its reply so `bad` returns 500 mid-refresh.
/// `fetch_summaries` must drain the already-in-flight `rotate` (so `tracked`
/// persists the rotated session) while not launching `unstarted` (the 7th id).
async fn assert_sibling_failure_preserves_consumed_refresh(use_delta: bool) {
    use posto_core::provider::Connection;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let refresh_started = Arc::new(tokio::sync::Notify::new());
    let refreshes = Arc::new(AtomicUsize::new(0));
    let unstarted_hits = Arc::new(AtomicUsize::new(0));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());

    let started_s = Arc::clone(&refresh_started);
    let refreshes_s = Arc::clone(&refreshes);
    let unstarted_s = Arc::clone(&unstarted_hits);

    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let started = Arc::clone(&started_s);
            let refreshes = Arc::clone(&refreshes_s);
            let unstarted = Arc::clone(&unstarted_s);

            tokio::spawn(async move {
                let Some((method, path, auth)) = read_proton_request(&mut stream).await else {
                    return;
                };

                if method == "GET" && path == "/core/v4/events/ev0" {
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({
                            "Code": 1000,
                            "EventID": "ev1",
                            "More": 0,
                            "Refresh": 0,
                            "Labels": [],
                            "Messages": [
                                {"ID": "bad", "Action": 1},
                                {"ID": "rotate", "Action": 1},
                                {"ID": "m3", "Action": 1},
                                {"ID": "m4", "Action": 1},
                                {"ID": "m5", "Action": 1},
                                {"ID": "m6", "Action": 1},
                                {"ID": "unstarted", "Action": 1},
                            ],
                        }),
                    )
                    .await;
                } else if method == "POST" && path == "/auth/v4/refresh" {
                    refreshes.fetch_add(1, Ordering::SeqCst);
                    // Server has accepted and consumed the old refresh token.
                    started.notify_one();
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({
                            "Code": 1000,
                            "UID": "uid-1",
                            "AccessToken": "access-new",
                            "RefreshToken": "refresh-new",
                        }),
                    )
                    .await;
                } else if method == "GET" && path == "/mail/v4/messages/bad" {
                    let _ = tokio::time::timeout(Duration::from_secs(2), started.notified()).await;
                    write_proton_json(
                        &mut stream,
                        "500 Internal Server Error",
                        &json!({"Code": 0, "Error": "boom"}),
                    )
                    .await;
                } else if method == "GET" && path == "/mail/v4/messages/rotate" {
                    let is_rotated_req = auth.as_deref().is_some_and(|h| h.contains("access-new"));
                    if is_rotated_req {
                        write_proton_json(
                            &mut stream,
                            "200 OK",
                            &json!({"Code": 1000, "Message": message_json("rotate")}),
                        )
                        .await;
                    } else {
                        write_proton_json(
                            &mut stream,
                            "401 Unauthorized",
                            &json!({"Code": 401, "Error": "expired"}),
                        )
                        .await;
                    }
                } else if method == "GET" && path == "/mail/v4/messages/unstarted" {
                    unstarted.fetch_add(1, Ordering::SeqCst);
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({"Code": 1000, "Message": message_json("unstarted")}),
                    )
                    .await;
                } else if method == "GET"
                    && let Some(id) = path.strip_prefix("/mail/v4/messages/")
                {
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({"Code": 1000, "Message": message_json(id)}),
                    )
                    .await;
                } else {
                    write_proton_json(
                        &mut stream,
                        "404 Not Found",
                        &json!({"Code": 404, "Error": "unhandled"}),
                    )
                    .await;
                }
            });
        }
    });

    let (blobs, persist) = collector();
    let conn = Connection::Proton(proton_session_at(&base_url, Some(persist)));
    let result = if use_delta {
        conn.delta("a", "ev0").await.map(|_| ())
    } else {
        let ids: Vec<String> = ["bad", "rotate", "m3", "m4", "m5", "m6", "unstarted"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        conn.fetch_emails("a", &ids).await.map(|_| ())
    };

    assert!(result.is_err(), "expected error from `bad` sibling");
    let consumed = refreshes.load(Ordering::SeqCst);
    let saved = blobs.lock().unwrap().clone();
    let unstarted = unstarted_hits.load(Ordering::SeqCst);
    server.abort();

    assert_eq!(consumed, 1, "expected exactly one refresh token exchange");
    assert!(
        saved.iter().any(|blob| is_rotated(blob)),
        "server consumed {consumed} refresh token(s), but rotated session was not persisted ({} callbacks)",
        saved.len()
    );
    assert_eq!(
        unstarted, 0,
        "must not start new unqueued requests after the first error"
    );
}

#[tokio::test]
async fn proton_fetch_emails_sibling_failure_preserves_consumed_refresh() {
    assert_sibling_failure_preserves_consumed_refresh(false).await;
}

#[tokio::test]
async fn proton_delta_sibling_failure_preserves_consumed_refresh() {
    assert_sibling_failure_preserves_consumed_refresh(true).await;
}

#[tokio::test]
async fn failed_sync_then_noop_repairs_counts() {
    use posto_core::config::{Account, Config, Provider};
    use posto_core::provider::Connection;
    use posto_core::sync::sync_account;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let server = MockServer::start().await;
    let nothing = no_labels();
    mount_labels(&server, &nothing, &nothing, &nothing).await;

    let label_calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&label_calls);
    Mock::given(method("GET"))
        .and(path("/core/v4/labels"))
        .and(query_param("Type", "1"))
        .respond_with(move |_: &wiremock::Request| {
            if counter.fetch_add(1, Ordering::SeqCst) == 1 {
                ResponseTemplate::new(500).set_body_json(json!({"Code": 2000, "Error": "failure"}))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"Code": 1000, "Labels": []}))
            }
        })
        .with_priority(1)
        .mount(&server)
        .await;

    mount_get(
        &server,
        "/core/v4/addresses",
        json!({"Code": 1000, "Addresses": []}),
    )
    .await;
    mount_get(
        &server,
        "/core/v4/events/ev0",
        json!({
            "Code": 1000,
            "EventID": "ev1",
            "More": 0,
            "Refresh": 0,
            "Messages": [{"ID": "m1", "Action": 1}],
            "Labels": [{"ID": "l1", "Action": 2, "Label": {"ID": "l1", "Name": "x", "Type": 1}}]
        }),
    )
    .await;
    mount_get(
        &server,
        "/core/v4/events/ev1",
        json!({
            "Code": 1000,
            "EventID": "ev1",
            "More": 0,
            "Refresh": 0,
            "Messages": [],
            "Labels": []
        }),
    )
    .await;
    mount_message(&server, "m1", json!({})).await;

    let store = Store::open_memory().unwrap();
    store
        .set_account_state("a", "account_id", "user-1")
        .unwrap();
    store.set_account_state("a", "email_state", "ev0").unwrap();
    let conn = Connection::Proton(plain(&server, None));
    let mut account = Account::new("a", "me@proton.me");
    account.provider = Provider::Proton;
    let cfg = Config {
        accounts: vec![account],
        ..Config::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("sync.lock");

    let failed = sync_account(&lock, &cfg, "a", &store, &conn).await;
    assert!(failed.is_err(), "post-delta mailbox refresh must fail");
    assert!(
        store.email("a", "m1").unwrap().is_some(),
        "page committed before failure"
    );
    assert_eq!(
        store.account_state("a", "email_state").unwrap().as_deref(),
        Some("ev1")
    );

    let report = sync_account(&lock, &cfg, "a", &store, &conn).await.unwrap();
    assert_eq!(
        (
            report.emails_added,
            report.emails_updated,
            report.emails_removed
        ),
        (0, 0, 0)
    );

    let mut inbox = store.mailbox_by_role("a", "inbox").unwrap().unwrap();
    assert_eq!(
        (inbox.total, inbox.unread),
        (1, 1),
        "successful retry must repair counts after committed page"
    );

    // Once repaired, the pending flag is cleared so a subsequent no-op delta
    // skips recount_mailboxes again.
    inbox.total = 55;
    inbox.unread = 44;
    store.upsert_mailboxes(&[inbox]).unwrap();

    let noop = sync_account(&lock, &cfg, "a", &store, &conn).await.unwrap();
    assert_eq!(
        (noop.emails_added, noop.emails_updated, noop.emails_removed),
        (0, 0, 0)
    );
    let inbox = store.mailbox_by_role("a", "inbox").unwrap().unwrap();
    assert_eq!(
        (inbox.total, inbox.unread),
        (55, 44),
        "subsequent clean no-op delta must preserve sentinel counts after recount_pending clears"
    );
}

#[tokio::test]
async fn interrupted_sync_after_new_mailbox_repairs_counts_on_noop_retry() {
    use posto_core::config::{Account, Config, Provider};
    use posto_core::provider::Connection;
    use posto_core::store::EmailSummary;
    use posto_core::sync::sync_account;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    let addr_calls = Arc::new(AtomicUsize::new(0));
    let addr_entered = Arc::new(tokio::sync::Notify::new());
    let release_addr = Arc::new(tokio::sync::Notify::new());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());

    let addr_calls_s = Arc::clone(&addr_calls);
    let addr_entered_s = Arc::clone(&addr_entered);
    let release_addr_s = Arc::clone(&release_addr);

    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let addr_calls = Arc::clone(&addr_calls_s);
            let addr_entered = Arc::clone(&addr_entered_s);
            let release_addr = Arc::clone(&release_addr_s);

            tokio::spawn(async move {
                let Some((method, path, _auth)) = read_proton_request(&mut stream).await else {
                    return;
                };

                if method == "GET" && path == "/core/v4/labels?Type=1" {
                    let body: Value = serde_json::from_str(LABELS_1).unwrap();
                    write_proton_json(&mut stream, "200 OK", &body).await;
                } else if method == "GET" && path.starts_with("/core/v4/labels?") {
                    write_proton_json(&mut stream, "200 OK", &json!({"Code": 1000, "Labels": []}))
                        .await;
                } else if method == "GET" && path == "/core/v4/events/ev0" {
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({
                            "Code": 1000,
                            "EventID": "ev0",
                            "More": 0,
                            "Refresh": 0,
                            "Messages": [],
                            "Labels": [],
                        }),
                    )
                    .await;
                } else if method == "GET" && path == "/core/v4/addresses" {
                    if addr_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        addr_entered.notify_one();
                        let _ =
                            tokio::time::timeout(Duration::from_secs(5), release_addr.notified())
                                .await;
                    }
                    write_proton_json(
                        &mut stream,
                        "200 OK",
                        &json!({"Code": 1000, "Addresses": []}),
                    )
                    .await;
                } else {
                    write_proton_json(
                        &mut stream,
                        "404 Not Found",
                        &json!({"Code": 404, "Error": "unhandled"}),
                    )
                    .await;
                }
            });
        }
    });

    let store = Arc::new(Store::open_memory().unwrap());
    store
        .set_account_state("a", "account_id", "user-1")
        .unwrap();
    store.set_account_state("a", "email_state", "ev0").unwrap();

    // Seed built-in mailboxes (omitting label "id-11") plus an unread email referencing "id-11".
    let built_ins = [
        ("0", "inbox", "Inbox", 0),
        ("8", "drafts", "Drafts", 1),
        ("7", "sent", "Sent", 2),
        ("6", "archive", "Archive", 3),
        ("4", "junk", "Spam", 4),
        ("3", "trash", "Trash", 5),
    ];
    store
        .upsert_mailboxes(
            &built_ins
                .iter()
                .map(|(id, role, name, sort_order)| Mailbox {
                    account_id: "a".into(),
                    id: (*id).into(),
                    name: (*name).into(),
                    role: Some((*role).into()),
                    parent_id: None,
                    sort_order: *sort_order,
                    total: if *id == "0" { 1 } else { 0 },
                    unread: if *id == "0" { 1 } else { 0 },
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
    store
        .upsert_emails(&[EmailSummary {
            account_id: "a".into(),
            id: "m1".into(),
            thread_id: "t1".into(),
            received_at: "2026-10-01T10:00:00Z".into(),
            from: vec![],
            to: vec![],
            cc: vec![],
            subject: "Labeled".into(),
            preview: String::new(),
            size: 10,
            has_attachment: false,
            mailbox_ids: vec!["0".into(), "id-11".into()],
            keywords: vec![],
        }])
        .unwrap();

    let conn = Arc::new(Connection::Proton(proton_session_at(&base_url, None)));
    let mut account = Account::new("a", "me@proton.me");
    account.provider = Provider::Proton;
    let cfg = Config {
        accounts: vec![account],
        ..Config::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("sync.lock");

    // 1. Start sync; wait until /core/v4/addresses is held AND sync_mailboxes committed "id-11".
    let store_t = Arc::clone(&store);
    let conn_t = Arc::clone(&conn);
    let cfg_t = cfg.clone();
    let lock_t = lock.clone();
    let first_sync =
        tokio::spawn(async move { sync_account(&lock_t, &cfg_t, "a", &store_t, &conn_t).await });

    tokio::time::timeout(Duration::from_secs(2), addr_entered.notified())
        .await
        .expect("addresses request should start during joined sync");

    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if store
                .mailboxes("a")
                .unwrap()
                .iter()
                .any(|m| m.id == "id-11")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("sync_mailboxes should commit id-11 before addresses completes");

    // Cancel the in-flight sync before tokio::join! finishes.
    first_sync.abort();
    let _ = first_sync.await;

    let label_before = store
        .mailboxes("a")
        .unwrap()
        .into_iter()
        .find(|m| m.id == "id-11")
        .expect("id-11 committed before cancellation");
    assert_eq!((label_before.total, label_before.unread), (0, 0));

    // 2. Retry with immediate /core/v4/addresses and empty delta: counts must be repaired to (1, 1).
    let report = sync_account(&lock, &cfg, "a", &store, &conn).await.unwrap();
    assert_eq!(
        (
            report.emails_added,
            report.emails_updated,
            report.emails_removed
        ),
        (0, 0, 0)
    );
    let mut label_after = store
        .mailboxes("a")
        .unwrap()
        .into_iter()
        .find(|m| m.id == "id-11")
        .expect("id-11 present after retry");
    assert_eq!(
        (label_after.total, label_after.unread),
        (1, 1),
        "interrupted sync after committing new mailbox must repair counts on no-op retry"
    );

    // 3. Subsequent clean no-op sync skips recount once recount_pending is cleared.
    label_after.total = 55;
    label_after.unread = 44;
    store.upsert_mailboxes(&[label_after]).unwrap();

    let noop = sync_account(&lock, &cfg, "a", &store, &conn).await.unwrap();
    assert_eq!(
        (noop.emails_added, noop.emails_updated, noop.emails_removed),
        (0, 0, 0)
    );
    let label_noop = store
        .mailboxes("a")
        .unwrap()
        .into_iter()
        .find(|m| m.id == "id-11")
        .unwrap();
    assert_eq!(
        (label_noop.total, label_noop.unread),
        (55, 44),
        "clean no-op sync after repair must preserve sentinel counts"
    );

    release_addr.notify_one();
    server.abort();
}
