//! `posto_core::gmail` against a wiremock fake of Google's OAuth and Gmail API
//! endpoints, plus the loopback sign-in with a scripted "browser".

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use posto_core::Error;
use posto_core::compose::Draft;
use posto_core::gmail::{Endpoints, GoogleClient, Login, Session, connect_with, login_with};
use posto_core::provider::{Change, Delta, Identity, Updated};
use posto_core::store::{Address, Attachment, EmailSummary, Mailbox, Store};
use posto_core::unsubscribe::Unsubscribe;
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// The API root path on the fake server.
const API: &str = "/gmail/v1/users/me";

/// Endpoints pointing at `server`, with a 1 ms back-off.
fn endpoints(server: &MockServer) -> Endpoints {
    let uri = server.uri();

    Endpoints {
        auth: format!("{uri}/auth"),
        token: format!("{uri}/token"),
        api: format!("{uri}{API}"),
        retry_base: Duration::from_millis(1),
    }
}

/// The made-up OAuth client every test uses.
fn client() -> GoogleClient {
    GoogleClient {
        client_id: "cid".into(),
        client_secret: "csecret".into(),
    }
}

/// A JSON response with `status`.
fn reply(status: u16, body: Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(body)
}

/// Mounts `GET <API><p>` answering `status` with `body`, at default priority.
async fn mount_get(server: &MockServer, p: &str, status: u16, body: Value) {
    Mock::given(method("GET"))
        .and(path(format!("{API}{p}")))
        .respond_with(reply(status, body))
        .mount(server)
        .await;
}

/// Mounts the token endpoint answering `access` once.
async fn mount_token_once(server: &MockServer, access: &str) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(
            200,
            json!({"access_token": access, "expires_in": 3599}),
        ))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

/// Mounts the token endpoint answering `at-1` once and a profile with
/// `history_id`, and connects.
async fn connected(server: &MockServer, history_id: &str) -> Session {
    mount_token_once(server, "at-1").await;
    mount_get(
        server,
        "/profile",
        200,
        json!({"emailAddress": "me@gmail.com", "historyId": history_id}),
    )
    .await;

    connect_with(endpoints(server), client(), "rt-1")
        .await
        .unwrap()
}

/// Connects while the profile says `1`, then makes it say `history_id`, so a
/// cursor read at connect time is told apart from a fresh one.
async fn connected_at(server: &MockServer, history_id: &str) -> Session {
    let session = connected(server, "1").await;

    Mock::given(method("GET"))
        .and(path(format!("{API}/profile")))
        .respond_with(reply(
            200,
            json!({"emailAddress": "me@gmail.com", "historyId": history_id}),
        ))
        .with_priority(1)
        .mount(server)
        .await;

    session
}

/// The requests the server saw for `p` (a path below the API root, or a
/// plain path such as `/token`), in order.
async fn requests(server: &MockServer, p: &str) -> Vec<Request> {
    let full = if p == "/token" {
        p.to_owned()
    } else {
        format!("{API}{p}")
    };

    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == full)
        .collect()
}

/// The query pairs of a request.
fn query(r: &Request) -> Vec<(String, String)> {
    r.url.query_pairs().into_owned().collect()
}

/// The values of query parameter `name` of a request.
fn query_all(r: &Request, name: &str) -> Vec<String> {
    query(r)
        .into_iter()
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v)
        .collect()
}

/// A request's form body as a map.
fn form(r: &Request) -> HashMap<String, String> {
    Url::parse(&format!("http://x/?{}", String::from_utf8_lossy(&r.body)))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

/// The ids of a message list, in order.
fn email_ids(delta: Delta) -> (Vec<String>, Vec<String>, String) {
    let Delta::Page(page) = delta else {
        panic!("expected a page");
    };

    assert!(!page.more);
    assert!(!page.mailboxes_changed);

    (
        page.emails.into_iter().map(|e| e.id).collect(),
        page.destroyed,
        page.state,
    )
}

/// A `format=metadata` reply.
fn metadata(id: &str, labels: Value) -> Value {
    json!({
        "id": id,
        "threadId": format!("t-{id}"),
        "labelIds": labels,
        "snippet": "hi",
        "internalDate": "1700000000000",
        "sizeEstimate": 10,
        "payload": {"headers": [
            {"name": "From", "value": "Ann <ann@example.org>"},
            {"name": "Subject", "value": "S"},
        ]},
    })
}

/// Mounts the metadata of message `id`.
async fn mount_message(server: &MockServer, id: &str, labels: Value) {
    mount_get(
        server,
        &format!("/messages/{id}"),
        200,
        metadata(id, labels),
    )
    .await;
}

// ── connect, tokens and requests ────────────────────────────────────────────

#[tokio::test]
async fn connect_refreshes_then_reads_the_profile() {
    let server = MockServer::start().await;
    let session = connected(&server, "100").await;
    let token = requests(&server, "/token").await;
    let profile = requests(&server, "/profile").await;

    assert_eq!(token.len(), 1);
    assert_eq!(
        form(&token[0]),
        HashMap::from([
            ("grant_type".to_owned(), "refresh_token".to_owned()),
            ("refresh_token".to_owned(), "rt-1".to_owned()),
            ("client_id".to_owned(), "cid".to_owned()),
            ("client_secret".to_owned(), "csecret".to_owned()),
        ])
    );
    assert_eq!(profile.len(), 1);
    assert_eq!(
        profile[0].headers.get("authorization").unwrap(),
        "Bearer at-1"
    );
    assert_eq!(session.server_account_id(), "me@gmail.com");
    assert_eq!(session.provider_name(), "gmail");
    assert!(session.local_counts());
    assert_eq!(format!("{session:?}"), "gmail::Session");

    let rejected = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(400, json!({"error": "invalid_grant"})))
        .mount(&rejected)
        .await;

    let result = connect_with(endpoints(&rejected), client(), "rt-1").await;

    assert!(matches!(result, Err(Error::Auth)));

    let broken = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(
            500,
            json!({"error": "server_error", "error_description": "secret-text"}),
        ))
        .mount(&broken)
        .await;

    let Err(Error::Http(text)) = connect_with(endpoints(&broken), client(), "rt-1").await else {
        panic!("expected an http error");
    };

    assert!(text.contains("500"));
    assert!(!text.contains("secret-text"));
}

#[tokio::test]
async fn expired_access_token_is_refreshed_once() {
    let server = MockServer::start().await;
    let session = connected(&server, "100").await;

    mount_token_once(&server, "at-2").await;
    Mock::given(method("GET"))
        .and(path(format!("{API}/labels")))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_get(&server, "/labels", 200, json!({"labels": []})).await;

    let store = Store::open_memory().unwrap();

    session.sync_mailboxes(&store, "a").await.unwrap();

    let labels = requests(&server, "/labels").await;

    assert_eq!(requests(&server, "/token").await.len(), 2);
    assert_eq!(labels.len(), 2);
    assert_eq!(
        labels[0].headers.get("authorization").unwrap(),
        "Bearer at-1"
    );
    assert_eq!(
        labels[1].headers.get("authorization").unwrap(),
        "Bearer at-2"
    );

    let rejected = MockServer::start().await;
    let session = connected(&rejected, "100").await;

    mount_token_once(&rejected, "at-2").await;
    mount_get(&rejected, "/labels", 401, json!({})).await;

    let result = session.sync_mailboxes(&store, "a").await;

    assert!(matches!(result, Err(Error::Auth)));
    assert_eq!(requests(&rejected, "/labels").await.len(), 2);
}

#[tokio::test]
async fn rate_limits_and_server_errors_are_retried() {
    const SEND_AS: &str = "/settings/sendAs";

    /// Mounts `status` with `body` for the first `times` requests of sendAs.
    async fn first(server: &MockServer, times: u64, status: u16, body: Value) {
        Mock::given(method("GET"))
            .and(path(format!("{API}{SEND_AS}")))
            .respond_with(reply(status, body))
            .up_to_n_times(times)
            .with_priority(1)
            .mount(server)
            .await;
    }

    let server = MockServer::start().await;
    let session = connected(&server, "100").await;

    first(&server, 2, 429, json!({})).await;
    mount_get(&server, SEND_AS, 200, json!({"sendAs": []})).await;

    assert_eq!(session.identities().await.unwrap(), vec![]);
    assert_eq!(requests(&server, SEND_AS).await.len(), 3);

    let down = MockServer::start().await;
    let session = connected(&down, "100").await;

    mount_get(&down, SEND_AS, 503, json!({})).await;

    assert!(matches!(session.identities().await, Err(Error::Http(_))));
    assert_eq!(requests(&down, SEND_AS).await.len(), 4);

    let limited = MockServer::start().await;
    let session = connected(&limited, "100").await;

    first(
        &limited,
        1,
        403,
        json!({"error": {"errors": [{"reason": "rateLimitExceeded"}]}}),
    )
    .await;
    mount_get(&limited, SEND_AS, 200, json!({"sendAs": []})).await;

    assert!(session.identities().await.is_ok());
    assert_eq!(requests(&limited, SEND_AS).await.len(), 2);

    let denied = MockServer::start().await;
    let session = connected(&denied, "100").await;

    mount_get(
        &denied,
        SEND_AS,
        403,
        json!({"error": {"errors": [{"reason": "insufficientPermissions"}], "message": "SECRETTEXT"}}),
    )
    .await;

    assert!(matches!(session.identities().await, Err(Error::Auth)));
    assert_eq!(requests(&denied, SEND_AS).await.len(), 1);

    let bad = MockServer::start().await;
    let session = connected(&bad, "100").await;

    mount_get(
        &bad,
        SEND_AS,
        400,
        json!({"error": {"status": "SECRETTEXT", "message": "SECRETTEXT"}}),
    )
    .await;

    let err = session.identities().await.unwrap_err();

    assert!(matches!(err, Error::Http(_)));
    assert!(err.to_string().contains("400"));
    assert!(!err.to_string().contains("SECRETTEXT"));
    assert!(!format!("{err:?}").contains("SECRETTEXT"));

    // A refresh in the middle of a call that fails at the token endpoint.
    let stale = MockServer::start().await;
    let session = connected(&stale, "100").await;

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(400, json!({"error": "csecret"})))
        .mount(&stale)
        .await;
    mount_get(&stale, SEND_AS, 401, json!({})).await;

    let err = session.identities().await.unwrap_err();

    assert!(matches!(err, Error::Http(_)));
    assert!(!err.to_string().contains("csecret"));
    assert!(!format!("{err:?}").contains("csecret"));
}

// ── identities and labels ───────────────────────────────────────────────────

#[tokio::test]
async fn identities_are_primary_or_accepted_send_as() {
    let identity = |email: &str, name: &str| Identity {
        id: email.into(),
        name: name.into(),
        email: email.into(),
    };

    for (body, want) in [
        (json!({"sendAs": []}), vec![]),
        (json!({}), vec![]),
        (
            json!({"sendAs": [{
                "sendAsEmail": "me@gmail.com",
                "displayName": "Me",
                "isPrimary": true,
                "verificationStatus": "accepted",
            }]}),
            vec![identity("me@gmail.com", "Me")],
        ),
        (
            json!({"sendAs": [
                {"sendAsEmail": "me@gmail.com", "displayName": "Me", "isPrimary": true},
                {"sendAsEmail": "alias@example.org", "verificationStatus": "accepted"},
                {"sendAsEmail": "pending@example.org", "displayName": "P", "verificationStatus": "pending"},
            ]}),
            vec![
                identity("me@gmail.com", "Me"),
                identity("alias@example.org", ""),
            ],
        ),
    ] {
        let server = MockServer::start().await;
        let session = connected(&server, "100").await;

        mount_get(&server, "/settings/sendAs", 200, body).await;

        assert_eq!(session.identities().await.unwrap(), want);
    }
}

/// A mailbox row of `account`.
fn mailbox(account: &str, id: &str, total: i64, unread: i64) -> Mailbox {
    Mailbox {
        account_id: account.into(),
        id: id.into(),
        name: id.into(),
        role: None,
        parent_id: None,
        sort_order: 50,
        total,
        unread,
    }
}

#[tokio::test]
async fn labels_become_mailboxes() {
    let system = |id: &str| json!({"id": id, "name": id, "type": "system"});
    let server = MockServer::start().await;
    let session = connected(&server, "100").await;

    mount_get(
        &server,
        "/labels",
        200,
        json!({"labels": [
            system("INBOX"), system("SENT"), system("DRAFT"), system("SPAM"), system("TRASH"),
            system("UNREAD"), system("STARRED"), system("IMPORTANT"), system("CHAT"),
            system("CATEGORY_SOCIAL"),
            {"id": "Label_1", "name": "Receipts", "type": "user"},
            {"id": "Label_2", "name": "Jev/Alerts", "type": "user"},
        ]}),
    )
    .await;

    let store = Store::open_memory().unwrap();
    let other = mailbox("b", "keep", 3, 1);

    store
        .upsert_mailboxes(&[
            mailbox("a", "old", 1, 1),
            other.clone(),
            mailbox("a", "INBOX", 7, 2),
        ])
        .unwrap();
    session.sync_mailboxes(&store, "a").await.unwrap();

    let rows = store.mailboxes("a").unwrap();
    let got: Vec<(&str, Option<&str>, &str, i64)> = rows
        .iter()
        .map(|m| {
            (
                m.id.as_str(),
                m.role.as_deref(),
                m.name.as_str(),
                m.sort_order,
            )
        })
        .collect();

    assert_eq!(
        got,
        vec![
            ("INBOX", Some("inbox"), "Inbox", 0),
            ("DRAFT", Some("drafts"), "Drafts", 1),
            ("SENT", Some("sent"), "Sent", 2),
            ("ARCHIVE", Some("archive"), "Archive", 3),
            ("SPAM", Some("junk"), "Spam", 4),
            ("TRASH", Some("trash"), "Trash", 5),
            ("Label_1", None, "Receipts", 100),
            ("Label_2", None, "Jev/Alerts", 101),
        ]
    );
    assert!(
        rows.iter()
            .all(|m| m.parent_id.is_none() && m.account_id == "a")
    );

    let inbox = &rows[0];

    assert_eq!((inbox.total, inbox.unread), (7, 2));
    assert_eq!(store.mailboxes("b").unwrap(), vec![other]);

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(store.mailboxes("a").unwrap().len(), 8);

    let empty = MockServer::start().await;
    let session = connected(&empty, "100").await;

    mount_get(&empty, "/labels", 200, json!({"labels": []})).await;

    let store = Store::open_memory().unwrap();

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(store.mailboxes("a").unwrap().len(), 6);

    let odd = MockServer::start().await;
    let session = connected(&odd, "100").await;
    let user = |id: &str, name: &str| json!({"id": id, "name": name, "type": "user"});

    mount_get(
        &odd,
        "/labels",
        200,
        json!({"labels": [
            user("INBOX", "Mine"), user("ARCHIVE", "Mine"), user("", "Mine"),
            user("Label_1", "One"), user("Label_1", "Again"), user("Lbl-opaque", "Other"),
        ]}),
    )
    .await;

    let store = Store::open_memory().unwrap();

    session.sync_mailboxes(&store, "a").await.unwrap();

    let rows = store.mailboxes("a").unwrap();
    let built_in: Vec<(&str, Option<&str>, &str)> = rows
        .iter()
        .take(6)
        .map(|m| (m.id.as_str(), m.role.as_deref(), m.name.as_str()))
        .collect();
    let users: Vec<(&str, &str, i64)> = rows
        .iter()
        .skip(6)
        .map(|m| (m.id.as_str(), m.name.as_str(), m.sort_order))
        .collect();

    assert_eq!(
        built_in,
        vec![
            ("INBOX", Some("inbox"), "Inbox"),
            ("DRAFT", Some("drafts"), "Drafts"),
            ("SENT", Some("sent"), "Sent"),
            ("ARCHIVE", Some("archive"), "Archive"),
            ("SPAM", Some("junk"), "Spam"),
            ("TRASH", Some("trash"), "Trash"),
        ]
    );
    assert_eq!(
        users,
        vec![("Label_1", "One", 100), ("Lbl-opaque", "Other", 101)]
    );
}

#[tokio::test]
async fn create_mailbox_makes_a_visible_label() {
    let server = MockServer::start().await;
    let session = connected(&server, "100").await;

    Mock::given(method("POST"))
        .and(path(format!("{API}/labels")))
        .respond_with(reply(
            200,
            json!({"id": "Label_9", "name": "Alerts", "type": "user"}),
        ))
        .mount(&server)
        .await;

    let created = session.create_mailbox("Alerts").await.unwrap();
    let posted = requests(&server, "/labels").await;
    let body: Value = serde_json::from_slice(&posted[0].body).unwrap();

    assert_eq!(
        body,
        json!({"name": "Alerts", "labelListVisibility": "labelShow", "messageListVisibility": "show"})
    );
    assert_eq!(created.id, "Label_9");
    assert_eq!(created.name, "Alerts");
    assert_eq!(created.role, None);
    assert_eq!(created.account_id, "");
}

// ── sync ────────────────────────────────────────────────────────────────────

/// Mounts the message list: `first` for a request without `pageToken`.
async fn mount_list(server: &MockServer, first: Value, second: Option<Value>) {
    mount_get(server, "/messages", 200, first).await;

    if let Some(second) = second {
        Mock::given(method("GET"))
            .and(path(format!("{API}/messages")))
            .and(query_param("pageToken", "p2"))
            .respond_with(reply(200, second))
            .with_priority(1)
            .mount(server)
            .await;
    }
}

#[tokio::test]
async fn initial_captures_history_before_listing() {
    let server = MockServer::start().await;
    let session = connected_at(&server, "500").await;

    mount_list(
        &server,
        json!({"messages": [{"id": "m1", "threadId": "t1"}, {"id": "m2"}, {"id": "m3"}], "nextPageToken": "p2"}),
        Some(json!({"messages": [{"id": "m4"}]})),
    )
    .await;

    for id in ["m1", "m2", "m4"] {
        mount_message(&server, id, json!(["INBOX", "UNREAD"])).await;
    }

    mount_get(&server, "/messages/m3", 404, json!({})).await;

    let (emails, cursor) = session.initial("a", 1000).await.unwrap();
    let got: Vec<&str> = emails.iter().map(|e| e.id.as_str()).collect();

    assert_eq!(got, ["m1", "m2", "m4"]);
    assert_eq!(cursor, "500");
    assert_eq!(emails[0].account_id, "a");
    assert_eq!(emails[0].mailbox_ids, ["INBOX"]);

    let all = server.received_requests().await.unwrap();
    let last_profile = all
        .iter()
        .rposition(|r| r.url.path() == format!("{API}/profile"))
        .unwrap();
    let first_list = all
        .iter()
        .position(|r| r.url.path() == format!("{API}/messages"))
        .unwrap();

    assert!(last_profile < first_list);
    assert_eq!(requests(&server, "/profile").await.len(), 2);

    let lists = requests(&server, "/messages").await;

    assert_eq!(lists.len(), 2);

    for list in &lists {
        let q = query(list);

        for pair in [
            ("includeSpamTrash", "true"),
            ("q", "-in:chats"),
            ("maxResults", "500"),
        ] {
            assert!(
                q.contains(&(pair.0.to_owned(), pair.1.to_owned())),
                "{pair:?}"
            );
        }
    }

    assert_eq!(query_all(&lists[1], "pageToken"), ["p2"]);

    for id in ["m1", "m2", "m3", "m4"] {
        let fetches = requests(&server, &format!("/messages/{id}")).await;

        assert_eq!(fetches.len(), 1, "{id}");
        assert_eq!(query_all(&fetches[0], "format"), ["metadata"]);
        assert_eq!(
            query_all(&fetches[0], "metadataHeaders"),
            ["From", "To", "Cc", "Subject", "Content-Type"]
        );
    }

    let capped = MockServer::start().await;
    let session = connected_at(&capped, "500").await;

    mount_list(
        &capped,
        json!({"messages": [{"id": "m1"}, {"id": "m2"}, {"id": "m3"}]}),
        None,
    )
    .await;

    for id in ["m1", "m2", "m3"] {
        mount_message(&capped, id, json!(["INBOX"])).await;
    }

    let (emails, _) = session.initial("a", 2).await.unwrap();

    assert_eq!(emails.len(), 2);
    assert_eq!(
        query_all(&requests(&capped, "/messages").await[0], "maxResults"),
        ["2"]
    );
    assert_eq!(
        requests(&capped, "/messages/m1").await.len()
            + requests(&capped, "/messages/m2").await.len()
            + requests(&capped, "/messages/m3").await.len(),
        2
    );

    let none = MockServer::start().await;
    let session = connected_at(&none, "500").await;
    let (emails, cursor) = session.initial("a", 0).await.unwrap();

    assert!(emails.is_empty());
    assert_eq!(cursor, "500");
    assert!(requests(&none, "/messages").await.is_empty());

    let chats = MockServer::start().await;
    let session = connected_at(&chats, "500").await;

    mount_list(
        &chats,
        json!({"messages": [{"id": "m1"}, {"id": "m2"}]}),
        None,
    )
    .await;
    mount_message(&chats, "m1", json!(["INBOX"])).await;
    mount_message(&chats, "m2", json!(["CHAT"])).await;

    let (emails, _) = session.initial("a", 10).await.unwrap();
    let got: Vec<&str> = emails.iter().map(|e| e.id.as_str()).collect();

    assert_eq!(got, ["m1"]);
}

/// Mounts the two history pages of the main delta scenario.
async fn mount_history(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path(format!("{API}/history")))
        .and(query_param("pageToken", "h2"))
        .respond_with(reply(
            200,
            json!({"history": [
                {"id": "103", "messagesDeleted": [{"message": {"id": "m3"}}]},
                {"id": "104", "messagesAdded": [{"message": {"id": "m4"}}]},
                {"id": "105", "messagesDeleted": [{"message": {"id": "m4"}}]},
            ], "historyId": "106"}),
        ))
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{API}/history")))
        .and(query_param("startHistoryId", "100"))
        .respond_with(reply(
            200,
            json!({"history": [
                {"id": "101", "messagesAdded": [{"message": {"id": "m1"}}]},
                {"id": "102", "labelsAdded": [{"message": {"id": "m2"}, "labelIds": ["STARRED"]}]},
            ], "nextPageToken": "h2", "historyId": "105"}),
        ))
        .mount(server)
        .await;
}

#[tokio::test]
async fn delta_collects_changes_and_deletions() {
    let server = MockServer::start().await;
    let session = connected(&server, "100").await;

    mount_history(&server).await;
    mount_message(&server, "m1", json!(["INBOX"])).await;
    mount_get(&server, "/messages/m2", 404, json!({})).await;
    Mock::given(method("GET"))
        .and(path(format!("{API}/messages/m4")))
        .respond_with(reply(200, metadata("m4", json!(["INBOX"]))))
        .expect(0)
        .mount(&server)
        .await;

    let (emails, destroyed, state) = email_ids(session.delta("a", "100").await.unwrap());

    assert_eq!(emails, ["m1"]);
    assert_eq!(destroyed, ["m3", "m4", "m2"]);
    assert_eq!(state, "106");

    let pages = requests(&server, "/history").await;

    assert_eq!(pages.len(), 2);
    assert_eq!(query_all(&pages[0], "maxResults"), ["500"]);
    assert_eq!(query_all(&pages[1], "pageToken"), ["h2"]);

    let gone = MockServer::start().await;
    let session = connected(&gone, "100").await;

    mount_get(&gone, "/history", 404, json!({})).await;

    assert_eq!(session.delta("a", "100").await.unwrap(), Delta::Resync);

    let broken = MockServer::start().await;
    let session = connected(&broken, "100").await;

    mount_get(&broken, "/history", 500, json!({})).await;

    assert!(matches!(
        session.delta("a", "100").await,
        Err(Error::Http(_))
    ));

    let quiet = MockServer::start().await;
    let session = connected(&quiet, "100").await;

    mount_get(&quiet, "/history", 200, json!({"historyId": "100"})).await;

    let (emails, destroyed, state) = email_ids(session.delta("a", "100").await.unwrap());

    assert!(emails.is_empty() && destroyed.is_empty());
    assert_eq!(state, "100");

    let late = MockServer::start().await;
    let session = connected(&late, "100").await;

    Mock::given(method("GET"))
        .and(path(format!("{API}/history")))
        .and(query_param("pageToken", "h2"))
        .respond_with(ResponseTemplate::new(404))
        .with_priority(1)
        .mount(&late)
        .await;
    mount_get(
        &late,
        "/history",
        200,
        json!({"history": [{"id": "101", "messagesAdded": [{"message": {"id": "m1"}}]}], "nextPageToken": "h2", "historyId": "105"}),
    )
    .await;
    mount_message(&late, "m1", json!(["INBOX"])).await;

    assert_eq!(session.delta("a", "100").await.unwrap(), Delta::Resync);

    let churn = MockServer::start().await;
    let session = connected(&churn, "100").await;

    mount_get(
        &churn,
        "/history",
        200,
        json!({"history": [
            {"id": "1", "messagesAdded": [{"message": {"id": "A"}}]},
            {"id": "2", "messagesDeleted": [{"message": {"id": "B"}}]},
            {"id": "3", "messagesDeleted": [{"message": {"id": "A"}}]},
        ], "historyId": "3"}),
    )
    .await;
    Mock::given(method("GET"))
        .respond_with(reply(200, metadata("A", json!(["INBOX"]))))
        .expect(0)
        .with_priority(9)
        .mount(&churn)
        .await;

    let (emails, destroyed, _) = email_ids(session.delta("a", "100").await.unwrap());

    assert!(emails.is_empty());
    assert_eq!(destroyed, ["A", "B"]);

    let chat = MockServer::start().await;
    let session = connected(&chat, "100").await;

    mount_get(
        &chat,
        "/history",
        200,
        json!({"history": [
            {"id": "1", "messagesAdded": [{"message": {"id": "c1"}}]},
            {"id": "2", "messagesAdded": [{"message": {"id": "z1"}}]},
        ], "historyId": "2"}),
    )
    .await;
    mount_message(&chat, "c1", json!(["CHAT"])).await;
    mount_message(&chat, "z1", json!([])).await;

    let Delta::Page(page) = session.delta("a", "100").await.unwrap() else {
        panic!("expected a page");
    };

    assert_eq!(page.emails.len(), 1);
    assert_eq!(page.emails[0].id, "z1");
    assert_eq!(page.emails[0].mailbox_ids, ["ARCHIVE"]);
    assert_eq!(page.destroyed, ["c1"]);
}

// ── sign-in ─────────────────────────────────────────────────────────────────

/// Mounts the token endpoint of a sign-in answering `body`.
async fn mount_exchange(server: &MockServer, body: Value) {
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(200, body))
        .mount(server)
        .await;
}

/// The reply of a successful code exchange.
fn exchange_ok() -> Value {
    json!({"access_token": "at-1", "refresh_token": "rt-new", "expires_in": 3599})
}

/// What a scripted browser did.
struct Browser {
    /// The sign-in address `open` received.
    url: Arc<Mutex<Option<Url>>>,
    /// The task that sent the callbacks.
    task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

/// Runs `login_with` against `server` with a browser that, once opened, sends
/// each `(target, expected status)` of `steps` to the loopback address in
/// order; `{state}` in a target is replaced with the real state.
async fn sign_in(
    server: &MockServer,
    email: &str,
    timeout: Duration,
    steps: &[(&str, u16)],
) -> (Result<Login, Error>, Browser) {
    let url = Arc::new(Mutex::new(None));
    let task = Arc::new(Mutex::new(None));
    let steps: Vec<(String, u16)> = steps.iter().map(|(t, s)| ((*t).to_owned(), *s)).collect();
    let (url_slot, task_slot) = (url.clone(), task.clone());
    let want_hint = !email.is_empty();
    let email_owned = email.to_owned();
    let result = login_with(
        &endpoints(server),
        &client(),
        email,
        timeout,
        move |address| {
            let parsed = Url::parse(address).unwrap();
            let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

            assert_eq!(params["client_id"], "cid");
            assert_eq!(params["response_type"], "code");
            assert_eq!(params["scope"], "https://mail.google.com/");
            assert_eq!(params["access_type"], "offline");
            assert_eq!(params["prompt"], "consent");
            assert_eq!(params["code_challenge_method"], "S256");
            assert!(!params["code_challenge"].is_empty());
            assert!(!params["state"].is_empty());
            assert_eq!(params.get("login_hint"), want_hint.then_some(&email_owned));

            let redirect = params["redirect_uri"].clone();
            let state = params["state"].clone();

            assert!(redirect.starts_with("http://127.0.0.1:"));
            assert!(!redirect.ends_with('/'));

            *url_slot.lock().unwrap() = Some(parsed);
            *task_slot.lock().unwrap() = Some(tokio::spawn(async move {
                let http = reqwest::Client::builder().no_proxy().build().unwrap();

                for (target, expected) in steps {
                    let target = target.replace("{state}", &state);
                    let status = http
                        .get(format!("{redirect}{target}"))
                        .send()
                        .await
                        .unwrap()
                        .status();

                    assert_eq!(status.as_u16(), expected, "{target}");
                }
            }));
        },
    )
    .await;

    (result, Browser { url, task })
}

/// Waits for the scripted browser so a failed assertion in it fails the test.
async fn finish(browser: &Browser) {
    let task = browser.task.lock().unwrap().take();

    if let Some(task) = task {
        task.await.unwrap();
    }
}

const SHORT: Duration = Duration::from_millis(300);
const LONG: Duration = Duration::from_secs(10);
const GOOD: &[(&str, u16)] = &[
    ("/favicon.ico", 404),
    ("/?state=wrong&code=x", 404),
    ("/?state={state}&code=c-1", 200),
];

#[tokio::test]
async fn login_with_completes_the_loopback_flow() {
    let server = MockServer::start().await;

    mount_exchange(&server, exchange_ok()).await;
    mount_get(
        &server,
        "/profile",
        200,
        json!({"emailAddress": "Me@Gmail.com", "historyId": "1"}),
    )
    .await;

    let (result, browser) = sign_in(&server, "me@gmail.com", LONG, GOOD).await;

    finish(&browser).await;

    let login = result.unwrap();

    assert_eq!(login.refresh_token, "rt-new");
    assert_eq!(login.email, "Me@Gmail.com");
    assert!(!format!("{login:?}").contains("rt-new"));

    let exchange = form(&requests(&server, "/token").await[0]);
    let url = browser.url.lock().unwrap().clone().unwrap();
    let challenge = url
        .query_pairs()
        .find(|(k, _)| k == "code_challenge")
        .unwrap()
        .1
        .into_owned();

    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["code"], "c-1");
    assert_eq!(exchange["client_id"], "cid");
    assert_eq!(exchange["client_secret"], "csecret");
    assert!(exchange["redirect_uri"].starts_with("http://127.0.0.1:"));
    assert!(!exchange["code_verifier"].is_empty());
    assert_eq!(
        B64.encode(Sha256::digest(exchange["code_verifier"].as_bytes())),
        challenge
    );

    let profile = requests(&server, "/profile").await;

    assert_eq!(
        profile[0].headers.get("authorization").unwrap(),
        "Bearer at-1"
    );
    assert!(requests(&server, "/settings/sendAs").await.is_empty());

    // Another Google account that cannot send as the configured address.
    let stranger = MockServer::start().await;

    mount_exchange(&stranger, exchange_ok()).await;
    mount_get(
        &stranger,
        "/profile",
        200,
        json!({"emailAddress": "other@gmail.com", "historyId": "1"}),
    )
    .await;
    mount_get(
        &stranger,
        "/settings/sendAs",
        200,
        json!({"sendAs": [{"sendAsEmail": "other@gmail.com", "isPrimary": true}]}),
    )
    .await;

    let (result, browser) = sign_in(&stranger, "me@gmail.com", LONG, GOOD).await;

    finish(&browser).await;

    assert!(matches!(result, Err(Error::Config(_))));

    // Another Google account that has the configured address as an alias.
    let owner = MockServer::start().await;

    mount_exchange(&owner, exchange_ok()).await;
    mount_get(
        &owner,
        "/profile",
        200,
        json!({"emailAddress": "other@gmail.com", "historyId": "1"}),
    )
    .await;
    mount_get(
        &owner,
        "/settings/sendAs",
        200,
        json!({"sendAs": [
            {"sendAsEmail": "other@gmail.com", "isPrimary": true},
            {"sendAsEmail": "me@gmail.com", "verificationStatus": "accepted"},
        ]}),
    )
    .await;

    let (result, browser) = sign_in(&owner, "me@gmail.com", LONG, GOOD).await;

    finish(&browser).await;

    assert_eq!(result.unwrap().email, "other@gmail.com");

    // An empty configured address: no hint, any account.
    let anyone = MockServer::start().await;

    mount_exchange(&anyone, exchange_ok()).await;
    mount_get(
        &anyone,
        "/profile",
        200,
        json!({"emailAddress": "other@gmail.com", "historyId": "1"}),
    )
    .await;

    let (result, browser) = sign_in(&anyone, "", LONG, GOOD).await;

    finish(&browser).await;

    assert_eq!(result.unwrap().email, "other@gmail.com");
    assert!(
        !browser
            .url
            .lock()
            .unwrap()
            .clone()
            .unwrap()
            .query_pairs()
            .any(|(k, _)| k == "login_hint")
    );

    login_failures().await;
}

/// The sign-in failures: wrong path, timeouts, refusal and a reply without a
/// refresh token.
async fn login_failures() {
    // A valid state on another path is not the redirect.
    let server = MockServer::start().await;
    let (result, browser) =
        sign_in(&server, "", SHORT, &[("/cb?state={state}&code=c-1", 404)]).await;

    finish(&browser).await;

    assert!(matches!(&result, Err(Error::Other(s)) if s.contains("timed out")));
    assert!(requests(&server, "/token").await.is_empty());

    // A token endpoint slower than the whole sign-in.
    let slow = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(200, exchange_ok()).set_delay(Duration::from_secs(2)))
        .mount(&slow)
        .await;

    let (result, browser) = sign_in(&slow, "", SHORT, &[("/?state={state}&code=c-1", 200)]).await;

    finish(&browser).await;

    assert!(matches!(&result, Err(Error::Other(s)) if s.contains("timed out")));

    // The user said no: no exchange.
    let refused = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(reply(200, exchange_ok()))
        .expect(0)
        .mount(&refused)
        .await;

    let (result, browser) = sign_in(
        &refused,
        "",
        LONG,
        &[("/?state={state}&error=access_denied", 200)],
    )
    .await;

    finish(&browser).await;

    assert!(matches!(result, Err(Error::Other(_))));

    // Nobody opens the address.
    let idle = MockServer::start().await;
    let result = login_with(
        &endpoints(&idle),
        &client(),
        "",
        Duration::from_millis(200),
        |_| {},
    )
    .await;

    assert!(matches!(&result, Err(Error::Other(s)) if s.contains("timed out")));

    // Google issued no refresh token.
    let bare = MockServer::start().await;

    mount_exchange(&bare, json!({"access_token": "at-1", "expires_in": 3599})).await;

    let (result, browser) = sign_in(&bare, "", LONG, &[("/?state={state}&code=c-1", 200)]).await;

    finish(&browser).await;

    assert!(matches!(result, Err(Error::Other(_))));
}

// ── unreadable error bodies ─────────────────────────────────────────────────

/// A response whose body stops after one of the 100 bytes it announced.
fn truncated(status: &str) -> String {
    format!("HTTP/1.1 {status}\r\nContent-Length: 100\r\nConnection: close\r\n\r\nx")
}

/// A complete JSON response.
fn complete(body: &Value) -> String {
    let body = body.to_string();

    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A loopback API stub for what wiremock cannot do. `/profile` always answers
/// the profile; every other request takes the next of `script` (the last
/// repeats). Returns the API root and the `Authorization` header of each
/// non-profile request.
async fn stub_api(script: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();

    tokio::spawn(async move {
        let mut next = 0;

        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];

            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                }
            }

            let head = String::from_utf8_lossy(&head).into_owned();
            let answer = if head.starts_with("GET /profile") {
                complete(&json!({"emailAddress": "me@gmail.com", "historyId": "100"}))
            } else {
                let auth = head
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                    .unwrap_or_default();

                log.lock().unwrap().push(auth.to_owned());

                let answer = script[next.min(script.len() - 1)].clone();

                next += 1;

                answer
            };

            let _ = stream.write_all(answer.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    (root, seen)
}

/// Endpoints whose API is the stub at `root` and whose token endpoint is
/// `server`.
fn stubbed(server: &MockServer, root: &str) -> Endpoints {
    Endpoints {
        api: root.to_owned(),
        ..endpoints(server)
    }
}

#[tokio::test]
async fn unreadable_error_bodies_do_not_change_the_status_handling() {
    // A 401 whose body breaks off still forgets the token and replays.
    let server = MockServer::start().await;

    mount_token_once(&server, "at-1").await;
    mount_token_once(&server, "at-2").await;

    let (root, seen) = stub_api(vec![
        truncated("401 Unauthorized"),
        complete(&json!({"labels": []})),
    ])
    .await;
    let session = connect_with(stubbed(&server, &root), client(), "rt-1")
        .await
        .unwrap();
    let store = Store::open_memory().unwrap();

    session.sync_mailboxes(&store, "a").await.unwrap();

    assert_eq!(requests(&server, "/token").await.len(), 2);
    assert_eq!(
        *seen.lock().unwrap(),
        ["authorization: Bearer at-1", "authorization: Bearer at-2"]
    );

    // A 404 whose body breaks off is still a history that cannot be read.
    let server = MockServer::start().await;

    mount_token_once(&server, "at-1").await;

    let (root, _) = stub_api(vec![truncated("404 Not Found")]).await;
    let session = connect_with(stubbed(&server, &root), client(), "rt-1")
        .await
        .unwrap();

    assert_eq!(session.delta("a", "100").await.unwrap(), Delta::Resync);

    // A 503 whose body breaks off is still retried.
    let server = MockServer::start().await;

    mount_token_once(&server, "at-1").await;

    let (root, seen) = stub_api(vec![
        truncated("503 Service Unavailable"),
        truncated("503 Service Unavailable"),
        complete(&json!({"sendAs": []})),
    ])
    .await;
    let session = connect_with(stubbed(&server, &root), client(), "rt-1")
        .await
        .unwrap();

    assert_eq!(session.identities().await.unwrap(), vec![]);
    assert_eq!(seen.lock().unwrap().len(), 3);
}

// ── bodies, updates, destroy, unsubscribe, send ─────────────────────────────

/// A fixture message from `tests/fixtures/gmail/`.
fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/gmail/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// Mounts `format=raw` for message `id`: the fixture, base64url without
/// padding unless `padded`.
async fn mount_raw(server: &MockServer, id: &str, name: &str, padded: bool) {
    let bytes = fixture(name);
    let raw = if padded {
        base64::engine::general_purpose::URL_SAFE.encode(bytes)
    } else {
        B64.encode(bytes)
    };

    mount_get(
        server,
        &format!("/messages/{id}"),
        200,
        json!({"id": id, "raw": raw}),
    )
    .await;
}

/// Mounts `POST <API><p>` answering `status` with `body`.
async fn mount_post(server: &MockServer, p: &str, status: u16, body: Value) {
    Mock::given(method("POST"))
        .and(path(format!("{API}{p}")))
        .respond_with(reply(status, body))
        .mount(server)
        .await;
}

/// A request's JSON body.
fn json_body(r: &Request) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

/// `n` message ids, `m0`, `m1`, ...
fn many_ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("m{i}")).collect()
}

/// An address with a name.
fn person(name: &str, email: &str) -> Address {
    Address {
        name: Some(name.into()),
        email: email.into(),
    }
}

#[tokio::test]
async fn body_parses_raw_mime() {
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_raw(&server, "m1", "mixed.eml", false).await;

    let body = session.body("m1").await.unwrap().unwrap();

    assert_eq!(body.email_id, "m1");
    assert_eq!(body.text.as_deref().map(str::trim), Some("Hello"));
    assert!(body.html.as_deref().unwrap().contains("<p>Hello</p>"));
    assert_eq!(
        body.attachments,
        [Attachment {
            blob_id: "0".into(),
            name: "a.txt".into(),
            mime: "text/plain".into(),
            size: 5,
        }]
    );
    assert_eq!(body.message_id, ["m1@x"]);
    assert_eq!(body.in_reply_to, ["p@x"]);
    assert_eq!(body.references, ["r1@x", "p@x"]);
    assert_eq!(body.reply_to, [person("List", "list@example.org")]);
    assert_eq!(
        body.unsubscribe,
        Some(Unsubscribe {
            https: Some("https://example.org/u?t=1".into()),
            mailto: Some("mailto:u@example.org".into()),
            one_click: true,
        })
    );
    assert_eq!(
        query_all(&requests(&server, "/messages/m1").await[0], "format"),
        ["raw"]
    );

    mount_raw(&server, "padded", "mixed.eml", true).await;

    assert_eq!(
        session.body("padded").await.unwrap().unwrap().text,
        body.text
    );

    mount_raw(&server, "plain", "plain.eml", false).await;

    let plain = session.body("plain").await.unwrap().unwrap();

    assert_eq!(plain.html, None);
    assert_eq!(plain.text.as_deref().map(str::trim), Some("Only text"));

    mount_raw(&server, "html", "html.eml", false).await;

    let html = session.body("html").await.unwrap().unwrap();

    assert_eq!(html.text, None);
    assert!(html.html.unwrap().contains("Only html"));

    mount_get(&server, "/messages/gone", 404, json!({})).await;

    assert_eq!(session.body("gone").await.unwrap(), None);
}

#[tokio::test]
async fn download_returns_the_attachment_bytes() {
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_raw(&server, "m1", "mixed.eml", false).await;
    mount_get(&server, "/messages/gone", 404, json!({})).await;

    let att = |blob_id: &str| Attachment {
        blob_id: blob_id.into(),
        name: "a.txt".into(),
        mime: "text/plain".into(),
        size: 5,
    };

    assert_eq!(session.download("m1", &att("0")).await.unwrap(), b"hello");
    assert!(matches!(
        session.download("m1", &att("1")).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        session.download("m1", &att("x")).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        session.download("gone", &att("0")).await,
        Err(Error::NotFound(_))
    ));
}

#[tokio::test]
async fn update_sends_batch_modify() {
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_post(&server, "/messages/batchModify", 200, json!({})).await;

    let pair = ["m1".to_owned(), "m2".to_owned()];
    let sent = || requests(&server, "/messages/batchModify");

    assert_eq!(
        session
            .update(&pair, &Change::Mailbox("ARCHIVE".into()))
            .await
            .unwrap(),
        Updated::default()
    );
    assert_eq!(
        json_body(&sent().await[0]),
        json!({
            "ids": ["m1", "m2"],
            "addLabelIds": [],
            "removeLabelIds": ["INBOX", "SPAM", "TRASH"],
        })
    );

    session
        .update(&pair, &Change::Keyword("$seen", true))
        .await
        .unwrap();

    let all = sent().await;

    assert_eq!(all.len(), 2);
    assert_eq!(json_body(&all[1])["removeLabelIds"], json!(["UNREAD"]));
    assert_eq!(json_body(&all[1])["addLabelIds"], json!([]));

    assert_eq!(
        session
            .update(&pair, &Change::Keyword("$answered", true))
            .await
            .unwrap(),
        Updated::default()
    );
    assert_eq!(
        session
            .update(&[], &Change::Keyword("$seen", true))
            .await
            .unwrap(),
        Updated::default()
    );
    assert_eq!(sent().await.len(), 2);

    for target in ["SENT", "DRAFT"] {
        for ids in [&pair[..], &[]] {
            let result = session.update(ids, &Change::Mailbox(target.into())).await;

            assert!(matches!(result, Err(Error::Unsupported(_))), "{target}");
        }
    }

    assert_eq!(sent().await.len(), 2);

    session
        .update(&many_ids(1001), &Change::Keyword("$flagged", true))
        .await
        .unwrap();

    let all = sent().await;
    let ids = many_ids(1001);

    assert_eq!(all.len(), 4);
    assert_eq!(json_body(&all[2])["ids"], json!(&ids[..1000]));
    assert_eq!(json_body(&all[3])["ids"], json!(["m1000"]));
    assert_eq!(json_body(&all[3])["addLabelIds"], json!(["STARRED"]));
}

#[tokio::test]
async fn destroy_uses_batch_delete() {
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_post(&server, "/messages/batchDelete", 200, json!({})).await;

    let pair = ["m1".to_owned(), "m2".to_owned()];

    assert_eq!(session.destroy(&pair).await.unwrap(), pair);

    let sent = requests(&server, "/messages/batchDelete").await;

    assert_eq!(sent.len(), 1);
    assert_eq!(json_body(&sent[0]), json!({"ids": ["m1", "m2"]}));

    assert_eq!(session.destroy(&[]).await.unwrap(), Vec::<String>::new());
    assert_eq!(requests(&server, "/messages/batchDelete").await.len(), 1);

    let ids = many_ids(1001);

    assert_eq!(session.destroy(&ids).await.unwrap(), ids);

    let sent = requests(&server, "/messages/batchDelete").await;

    assert_eq!(sent.len(), 3);
    assert_eq!(json_body(&sent[1]), json!({"ids": &ids[..1000]}));
    assert_eq!(json_body(&sent[2]), json!({"ids": ["m1000"]}));
}

#[tokio::test]
async fn has_unsubscribe_reads_the_header() {
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;
    let with = |name: &str, value: &str| json!({"id": "x", "payload": {"headers": [{"name": name, "value": value}]}});

    mount_get(
        &server,
        "/messages/yes",
        200,
        with("List-Unsubscribe", "<mailto:u@example.org>"),
    )
    .await;
    mount_get(
        &server,
        "/messages/lower",
        200,
        with("list-unsubscribe", "<mailto:u@example.org>"),
    )
    .await;
    mount_get(
        &server,
        "/messages/no",
        200,
        json!({"id": "x", "payload": {"headers": []}}),
    )
    .await;
    mount_get(
        &server,
        "/messages/blank",
        200,
        with("List-Unsubscribe", "  "),
    )
    .await;
    mount_get(&server, "/messages/gone", 404, json!({})).await;

    assert!(session.has_unsubscribe("yes").await);
    assert!(session.has_unsubscribe("lower").await);
    assert!(!session.has_unsubscribe("no").await);
    assert!(!session.has_unsubscribe("blank").await);
    assert!(!session.has_unsubscribe("gone").await);

    let asked = &requests(&server, "/messages/yes").await[0];

    assert_eq!(query_all(asked, "metadataHeaders"), ["List-Unsubscribe"]);
    assert_eq!(query_all(asked, "format"), ["metadata"]);
}

/// A stored email of account `a` in thread `t-9`.
fn original() -> EmailSummary {
    EmailSummary {
        account_id: "a".into(),
        id: "orig".into(),
        thread_id: "t-9".into(),
        received_at: "2023-11-14T22:13:20Z".into(),
        from: vec![person("Bob", "bob@example.net")],
        to: vec![],
        cc: vec![],
        subject: "Café".into(),
        preview: String::new(),
        size: 1,
        has_attachment: false,
        mailbox_ids: vec!["INBOX".into()],
        keywords: vec![],
    }
}

/// The draft of the send tests: a reply to `orig`.
fn reply_draft() -> Draft {
    Draft {
        account_id: "a".into(),
        to: vec![person("Bob", "bob@example.net")],
        cc: vec![Address {
            name: None,
            email: "carol@example.net".into(),
        }],
        bcc: vec![Address {
            name: Some(String::new()),
            email: "dave@example.net".into(),
        }],
        subject: "Re: Café".into(),
        in_reply_to: Some("p@x".into()),
        references: vec!["r1@x".into(), "p@x".into()],
        reply_to_email_id: Some("orig".into()),
        ..Draft::default()
    }
}

/// The identity every send test uses.
fn me() -> Identity {
    Identity {
        id: "me@gmail.com".into(),
        name: "Me".into(),
        email: "me@gmail.com".into(),
    }
}

#[tokio::test]
async fn send_posts_raw_mime_in_the_thread() {
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;
    let store = Store::open_memory().unwrap();

    store.upsert_emails(&[original()]).unwrap();
    mount_post(
        &server,
        "/messages/send",
        200,
        json!({"id": "sent-1", "threadId": "t-9", "labelIds": ["SENT"]}),
    )
    .await;

    let send = |draft: Draft| {
        let (session, store) = (&session, &store);

        async move {
            session
                .send(
                    store,
                    "a",
                    &me(),
                    &draft,
                    "plain words",
                    "<p>html words</p>",
                )
                .await
        }
    };

    assert_eq!(send(reply_draft()).await.unwrap(), "sent-1");

    let sent = requests(&server, "/messages/send").await;
    let body = json_body(&sent[0]);
    let raw = body["raw"].as_str().unwrap();

    assert_eq!(body["threadId"], "t-9");
    assert!(!raw.contains('='));

    let bytes = B64.decode(raw).unwrap();
    let message = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    let only = |a: Option<&mail_parser::Address>| {
        let first = a.unwrap().first().unwrap();

        (
            first.name.as_deref().map(str::to_owned),
            first.address.as_deref().unwrap().to_owned(),
        )
    };

    assert_eq!(
        only(message.from()),
        (Some("Me".into()), "me@gmail.com".into())
    );
    assert_eq!(
        only(message.to()),
        (Some("Bob".into()), "bob@example.net".into())
    );
    assert_eq!(only(message.cc()), (None, "carol@example.net".into()));
    assert_eq!(only(message.bcc()), (None, "dave@example.net".into()));
    assert_eq!(message.subject(), Some("Re: Café"));
    assert_eq!(message.in_reply_to().as_text(), Some("p@x"));
    assert_eq!(
        message.references().as_text_list().unwrap(),
        ["r1@x", "p@x"]
    );
    assert!(message.body_text(0).unwrap().contains("plain words"));
    assert!(message.body_html(0).unwrap().contains("<p>html words</p>"));

    let mut no_reply = reply_draft();

    no_reply.reply_to_email_id = None;
    no_reply.in_reply_to = None;
    no_reply.references.clear();
    send(no_reply).await.unwrap();

    let mut other_account = reply_draft();

    other_account.reply_to_account_id = Some("b".into());
    send(other_account).await.unwrap();

    let mut own_account = reply_draft();

    own_account.reply_to_account_id = Some("a".into());
    send(own_account).await.unwrap();

    let sent = requests(&server, "/messages/send").await;

    assert_eq!(sent.len(), 4);
    assert!(json_body(&sent[1]).get("threadId").is_none());
    assert!(json_body(&sent[2]).get("threadId").is_none());
    assert_eq!(json_body(&sent[3])["threadId"], "t-9");

    let mut unknown = reply_draft();

    unknown.reply_to_email_id = Some("nope".into());
    send(unknown).await.unwrap();

    assert!(
        json_body(&requests(&server, "/messages/send").await[4])
            .get("threadId")
            .is_none()
    );

    let mut nobody = reply_draft();

    nobody.to.clear();
    nobody.cc.clear();
    nobody.bcc.clear();

    assert!(matches!(send(nobody).await, Err(Error::Config(_))));
    assert_eq!(requests(&server, "/messages/send").await.len(), 5);

    send_outcomes().await;
}

/// The send outcomes that must never be retried or hidden; run at the end of
/// `send_posts_raw_mime_in_the_thread`.
async fn send_outcomes() {
    let store = Store::open_memory().unwrap();
    let send = |session: Session| {
        let store = &store;

        async move {
            session
                .send(store, "a", &me(), &reply_draft(), "t", "<p>h</p>")
                .await
        }
    };

    // 503: no retry, plain transport error.
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_post(&server, "/messages/send", 503, json!({})).await;

    assert!(matches!(send(session).await, Err(Error::Http(_))));
    assert_eq!(requests(&server, "/messages/send").await.len(), 1);

    // 200 that is not JSON: may have been sent.
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    Mock::given(method("POST"))
        .and(path(format!("{API}/messages/send")))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;

    let Err(Error::Other(text)) = send(session).await else {
        panic!("expected Error::Other");
    };

    assert!(text.contains("resend"), "{text}");
    assert_eq!(requests(&server, "/messages/send").await.len(), 1);

    // 200 without a usable id.
    for body in [json!({}), json!({"id": ""})] {
        let server = MockServer::start().await;
        let session = connected(&server, "1").await;

        mount_post(&server, "/messages/send", 200, body).await;

        assert!(matches!(send(session).await, Err(Error::Other(_))));
        assert_eq!(requests(&server, "/messages/send").await.len(), 1);
    }

    // 401 once: refreshed and replayed.
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_token_once(&server, "at-2").await;
    Mock::given(method("POST"))
        .and(path(format!("{API}/messages/send")))
        .respond_with(ResponseTemplate::new(401))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_post(&server, "/messages/send", 200, json!({"id": "sent-2"})).await;

    assert_eq!(send(session).await.unwrap(), "sent-2");
    assert_eq!(requests(&server, "/messages/send").await.len(), 2);
    assert_eq!(requests(&server, "/token").await.len(), 2);

    // 401 twice: auth error.
    let server = MockServer::start().await;
    let session = connected(&server, "1").await;

    mount_token_once(&server, "at-2").await;
    mount_post(&server, "/messages/send", 401, json!({})).await;

    assert!(matches!(send(session).await, Err(Error::Auth)));
    assert_eq!(requests(&server, "/messages/send").await.len(), 2);
}

#[tokio::test]
async fn noop_delta_skips_recount_when_unchanged() {
    use posto_core::config::{Account, Config, Provider};
    use posto_core::provider::Connection;
    use posto_core::sync::sync_account;

    let server = MockServer::start().await;
    let session = connected(&server, "100").await;
    let conn = Connection::Gmail(session);
    let store = Store::open_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let lock = dir.path().join("sync.lock");
    let mut acc = Account::new("a", "me@gmail.com");
    acc.provider = Provider::Gmail;
    let cfg = Config {
        accounts: vec![acc],
        ..Config::default()
    };

    // Seed stored state and all 6 Gmail built-in mailboxes, with sentinel counts on INBOX.
    store
        .set_account_state("a", "account_id", "me@gmail.com")
        .unwrap();
    store.set_account_state("a", "provider", "gmail").unwrap();
    store.set_account_state("a", "email_state", "100").unwrap();
    store
        .upsert_mailboxes(&[
            Mailbox {
                account_id: "a".into(),
                id: "INBOX".into(),
                name: "Inbox".into(),
                role: Some("inbox".into()),
                parent_id: None,
                sort_order: 0,
                total: 99,
                unread: 77,
            },
            Mailbox {
                account_id: "a".into(),
                id: "DRAFT".into(),
                name: "Drafts".into(),
                role: Some("drafts".into()),
                parent_id: None,
                sort_order: 1,
                total: 0,
                unread: 0,
            },
            Mailbox {
                account_id: "a".into(),
                id: "SENT".into(),
                name: "Sent".into(),
                role: Some("sent".into()),
                parent_id: None,
                sort_order: 2,
                total: 0,
                unread: 0,
            },
            Mailbox {
                account_id: "a".into(),
                id: "ARCHIVE".into(),
                name: "Archive".into(),
                role: Some("archive".into()),
                parent_id: None,
                sort_order: 3,
                total: 0,
                unread: 0,
            },
            Mailbox {
                account_id: "a".into(),
                id: "SPAM".into(),
                name: "Spam".into(),
                role: Some("junk".into()),
                parent_id: None,
                sort_order: 4,
                total: 0,
                unread: 0,
            },
            Mailbox {
                account_id: "a".into(),
                id: "TRASH".into(),
                name: "Trash".into(),
                role: Some("trash".into()),
                parent_id: None,
                sort_order: 5,
                total: 0,
                unread: 0,
            },
        ])
        .unwrap();

    mount_get(&server, "/labels", 200, json!({"labels": []})).await;
    mount_get(&server, "/settings/sendAs", 200, json!({"sendAs": []})).await;

    // 1. No-op delta (unchanged labels, 0 emails added/updated/removed): sentinel (99, 77) preserved.
    Mock::given(method("GET"))
        .and(path(format!("{API}/history")))
        .and(query_param("startHistoryId", "100"))
        .respond_with(reply(200, json!({"historyId": "101"})))
        .mount(&server)
        .await;

    let report = sync_account(&lock, &cfg, "a", &store, &conn).await.unwrap();
    assert!(!report.initial);
    assert_eq!(report.emails_added, 0);
    assert_eq!(report.emails_updated, 0);
    assert_eq!(report.emails_removed, 0);

    let inbox = store.mailbox_by_role("a", "inbox").unwrap().unwrap();
    assert_eq!(
        (inbox.total, inbox.unread),
        (99, 77),
        "no-op delta must skip recount_mailboxes and preserve sentinel counts"
    );

    // 2. Delta adding 1 unread inbox message: recount_mailboxes runs and updates counts to (1, 1).
    Mock::given(method("GET"))
        .and(path(format!("{API}/history")))
        .and(query_param("startHistoryId", "101"))
        .respond_with(reply(
            200,
            json!({
                "historyId": "102",
                "history": [{"messagesAdded": [{"message": {"id": "m1"}}]}],
            }),
        ))
        .mount(&server)
        .await;
    mount_message(&server, "m1", json!(["INBOX", "UNREAD"])).await;

    let report = sync_account(&lock, &cfg, "a", &store, &conn).await.unwrap();
    assert_eq!(report.emails_added, 1);

    let inbox = store.mailbox_by_role("a", "inbox").unwrap().unwrap();
    assert_eq!(
        (inbox.total, inbox.unread),
        (1, 1),
        "non-empty delta must run recount_mailboxes"
    );
}
