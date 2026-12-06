//! Deterministic structural and security-oracle regression tests for the
//! batched SQLite sidebar snapshot, single-wave concurrent `sync_one`, and
//! reusable HTML sanitizer/renderer.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use posto_core::Result;
use posto_core::config::{Account, Config};
use posto_core::html;
use posto_core::provider::Connection;
use posto_core::store::{Address, Classified, EmailSummary, Mailbox, Store};
use posto_core::sync::sync_account;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SESSION: &str = include_str!("fixtures/session.json");

fn make_mailbox(
    account: &str,
    id: &str,
    name: &str,
    role: Option<&str>,
    parent_id: Option<&str>,
    sort_order: i64,
) -> Mailbox {
    Mailbox {
        account_id: account.into(),
        id: id.into(),
        name: name.into(),
        role: role.map(String::from),
        parent_id: parent_id.map(String::from),
        sort_order,
        total: 0,
        unread: 0,
    }
}

fn make_email(
    account: &str,
    id: &str,
    thread_id: &str,
    received_at: &str,
    mailboxes: &[&str],
    keywords: &[&str],
) -> EmailSummary {
    EmailSummary {
        account_id: account.into(),
        id: id.into(),
        thread_id: thread_id.into(),
        received_at: received_at.into(),
        from: vec![Address {
            name: Some("Sender".into()),
            email: format!("sender-{id}@example.com"),
        }],
        to: vec![Address {
            name: None,
            email: format!("me-{account}@example.com"),
        }],
        cc: Vec::new(),
        subject: format!("Subject {account}/{id}"),
        preview: format!("Preview for {account}/{id}"),
        size: 1024,
        has_attachment: false,
        mailbox_ids: mailboxes.iter().map(|s| (*s).to_string()).collect(),
        keywords: keywords.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn make_classification(
    account: &str,
    email_id: &str,
    tray: &str,
    action: f64,
    unsure: bool,
    applied: bool,
    corrected_tray: Option<&str>,
) -> Classified {
    Classified {
        account_id: account.into(),
        email_id: email_id.into(),
        tray: tray.into(),
        probs: BTreeMap::new(),
        urgency: 3,
        personal: 0.4,
        action,
        unsure,
        model: "jev-test".into(),
        input_tokens: 42,
        classified_at: "2026-12-01T12:00:00Z".into(),
        corrected_tray: corrected_tray.map(String::from),
        applied,
        apply_error: None,
    }
}

#[test]
fn batched_sidebar_snapshot_matches_per_account_queries_at_scale() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(&dir.path().join("perf_snapshot.db"))?;

    assert_eq!(store.state("schema_version")?, Some("9".to_string()));

    // 3 accounts, 18 mailboxes total (7 + 6 + 5), with reversed role/sort priorities
    // and tied sort_order values whose alphabetical names run opposite to their ids.
    let mailboxes = vec![
        // Account "a" (7 mailboxes)
        make_mailbox("a", "a-in", "Inbox", Some("inbox"), None, 20),
        make_mailbox("a", "a-sent", "Sent", Some("sent"), None, 15),
        make_mailbox("a", "a-tr", "Trash", Some("trash"), None, 30),
        make_mailbox("a", "a-alpha", "Alpha", None, None, 0),
        make_mailbox("a", "a-z-beta", "Beta", None, None, 5),
        make_mailbox("a", "a-a-gamma", "Gamma", None, None, 5),
        make_mailbox("a", "a-u", "Unsure", None, None, 8),
        // Account "b" (6 mailboxes)
        make_mailbox("b", "b-in", "Inbox", Some("inbox"), None, 10),
        make_mailbox("b", "b-sent", "Sent", Some("sent"), None, 12),
        make_mailbox("b", "b-junk", "Spam", Some("junk"), None, 25),
        make_mailbox("b", "b-z-first", "First", None, None, 3),
        make_mailbox("b", "b-a-second", "Second", None, None, 3),
        make_mailbox("b", "b-u", "Unsure", None, None, 4),
        // Account "c" (5 mailboxes)
        make_mailbox("c", "c-in", "Inbox", Some("inbox"), None, 9),
        make_mailbox("c", "c-sent", "Sent", Some("sent"), None, 11),
        make_mailbox("c", "c-tr", "Trash", Some("trash"), None, 15),
        make_mailbox("c", "c-rcpt", "Receipts", None, None, 1),
        make_mailbox("c", "c-u", "Unsure", None, None, 2),
    ];
    assert_eq!(mailboxes.len(), 18);
    store.upsert_mailboxes(&mailboxes)?;

    // Seed 600 emails (200 per account) mixing unread, flagged, answered,
    // applied/unapplied/corrected unsure, action-owed, and receipts.
    let mut emails = Vec::with_capacity(600);
    let mut classifications = Vec::new();

    for (acc, inbox, sent, trash_or_junk, unsure_mb, extra_mb) in [
        ("a", "a-in", "a-sent", "a-tr", "a-u", "a-alpha"),
        ("b", "b-in", "b-sent", "b-junk", "b-u", "b-z-first"),
        ("c", "c-in", "c-sent", "c-tr", "c-u", "c-rcpt"),
    ] {
        for i in 0..200usize {
            let id = format!("{acc}-e{i:03}");
            let thread = format!("{acc}-th{i:03}");
            let day = 1 + (i % 28);
            let hour = i % 24;
            let minute = (i * 7) % 60;
            let ts = format!("2026-11-{day:02}T{hour:02}:{minute:02}:00Z");

            match i % 10 {
                0 => {
                    // Mix of unread and read flagged mail in inbox -> triage
                    let kw: &[&str] = if (i / 10).is_multiple_of(2) {
                        &["$flagged", "$seen"]
                    } else {
                        &["$flagged"]
                    };
                    emails.push(make_email(acc, &id, &thread, &ts, &[inbox], kw));
                }
                1 => {
                    // Unread needs_reply (applied, unanswered) -> triage
                    emails.push(make_email(acc, &id, &thread, &ts, &[inbox], &[]));
                    classifications.push(make_classification(
                        acc,
                        &id,
                        "needs_reply",
                        0.0,
                        false,
                        true,
                        None,
                    ));
                }
                2 => {
                    // Read + $answered needs_reply -> settled (not triage)
                    emails.push(make_email(
                        acc,
                        &id,
                        &thread,
                        &ts,
                        &[inbox],
                        &["$seen", "$answered"],
                    ));
                    classifications.push(make_classification(
                        acc,
                        &id,
                        "needs_reply",
                        0.0,
                        false,
                        true,
                        None,
                    ));
                }
                3 => {
                    // Applied unsure with Unsure mailbox (mix of read/unread) -> unsure
                    let kw: &[&str] = if (i / 10).is_multiple_of(2) {
                        &["$seen"]
                    } else {
                        &[]
                    };
                    emails.push(make_email(acc, &id, &thread, &ts, &[inbox, unsure_mb], kw));
                    classifications.push(make_classification(
                        acc, &id, "receipts", 0.0, true, true, None,
                    ));
                }
                4 => {
                    // Unapplied unsure (not yet labelled) -> unsure
                    emails.push(make_email(acc, &id, &thread, &ts, &[inbox], &[]));
                    classifications.push(make_classification(
                        acc, &id, "receipts", 0.0, true, false, None,
                    ));
                }
                5 => {
                    // Corrected unsure -> settled (not unsure)
                    emails.push(make_email(
                        acc,
                        &id,
                        &thread,
                        &ts,
                        &[inbox, unsure_mb],
                        &["$seen"],
                    ));
                    classifications.push(make_classification(
                        acc,
                        &id,
                        "receipts",
                        0.0,
                        true,
                        true,
                        Some("receipts"),
                    ));
                }
                6 => {
                    // Classified receipts (certain, not owed)
                    emails.push(make_email(acc, &id, &thread, &ts, &[extra_mb], &["$seen"]));
                    classifications.push(make_classification(
                        acc, &id, "receipts", 0.0, false, true, None,
                    ));
                }
                7 => {
                    // Classifier action-owed (action >= ACTION_AT) -> triage
                    emails.push(make_email(acc, &id, &thread, &ts, &[inbox], &[]));
                    classifications.push(make_classification(
                        acc, &id, "receipts", 0.9, false, true, None,
                    ));
                }
                8 => {
                    // Flagged in trash/junk -> excluded from triage
                    emails.push(make_email(
                        acc,
                        &id,
                        &thread,
                        &ts,
                        &[trash_or_junk],
                        &["$flagged"],
                    ));
                }
                _ => {
                    // Sent mail
                    emails.push(make_email(acc, &id, &thread, &ts, &[sent], &["$seen"]));
                }
            }
        }
    }

    assert_eq!(emails.len(), 600);
    store.upsert_emails(&emails)?;
    for cls in &classifications {
        store.put_classification(cls)?;
    }

    let accounts = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let snap = store.sidebar_snapshot(&accounts, "Unsure")?;

    let mut expected_mailboxes = Vec::with_capacity(18);
    for acc in &accounts {
        expected_mailboxes.extend(store.mailboxes(acc)?);
    }

    assert_eq!(snap.mailboxes.len(), 18);
    assert_eq!(snap.mailboxes, expected_mailboxes);

    // Explicitly check MAILBOX_ORDER on account "a": role mailboxes ahead of lower
    // sort_order role-less mailboxes, and equal sort_order ties broken by name.
    let a_order: Vec<&str> = snap
        .mailboxes
        .iter()
        .filter(|m| m.account_id == "a")
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        a_order,
        [
            "a-in",
            "a-sent",
            "a-tr",
            "a-alpha",
            "a-z-beta",
            "a-a-gamma",
            "a-u",
        ]
    );

    for acc in &accounts {
        let expected_unsure = store.unsure_email_ids(acc, "Unsure")?.len();
        let expected_triage = store.triage_email_ids(acc)?.len();
        assert!(expected_unsure > 0, "account {acc} should have unsure rows");
        assert!(expected_triage > 0, "account {acc} should have triage rows");
        assert_eq!(
            snap.unsure.get(acc).copied(),
            Some(expected_unsure),
            "unsure count mismatch for account {acc}"
        );
        assert_eq!(
            snap.triage.get(acc).copied(),
            Some(expected_triage),
            "triage count mismatch for account {acc}"
        );
    }

    Ok(())
}

/// Reads one HTTP/1.1 request `(method, path, body)` from `stream`.
async fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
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
    let content_length: usize = lines
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);

    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }

    let body = buf[header_end..header_end + content_length.min(buf.len() - header_end)].to_vec();
    Some((method, path, body))
}

async fn write_http_json(stream: &mut TcpStream, status: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[tokio::test]
async fn concurrent_sync_one_runs_single_wave_over_loopback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let lock = dir.path().join("sync.lock");

    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let overlapped = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let base_loop = base.clone();
    let barrier_s = Arc::clone(&barrier);
    let overlapped_s = Arc::clone(&overlapped);

    let server_handle = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let base = base_loop.clone();
            let barrier = Arc::clone(&barrier_s);
            let overlapped = Arc::clone(&overlapped_s);

            tokio::spawn(async move {
                let Some((method, path, body)) = read_http_request(&mut stream).await else {
                    return;
                };

                if method == "GET" && path == "/session" {
                    let body = SESSION.replace("{{base}}", &base);
                    write_http_json(&mut stream, "200 OK", &body).await;
                    return;
                }

                if method == "POST" && path == "/api" {
                    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let call = &req["methodCalls"][0];
                    let name = call[0].as_str().unwrap_or("");
                    let args = &call[1];

                    if matches!(name, "Mailbox/changes" | "Email/changes" | "Identity/get") {
                        if tokio::time::timeout(Duration::from_secs(2), barrier.wait())
                            .await
                            .is_err()
                        {
                            write_http_json(
                                &mut stream,
                                "500 Internal Server Error",
                                r#"{"error":"barrier timed out"}"#,
                            )
                            .await;
                            return;
                        }
                        overlapped.fetch_add(1, Ordering::SeqCst);
                    }

                    let reply = match name {
                        "Mailbox/changes" => json!({
                            "methodResponses": [[
                                "Mailbox/changes",
                                {
                                    "oldState": "m0",
                                    "newState": "m1",
                                    "hasMoreChanges": false,
                                    "created": [],
                                    "updated": [],
                                    "destroyed": [],
                                },
                                "0"
                            ]]
                        }),
                        "Email/changes" => json!({
                            "methodResponses": [[
                                "Email/changes",
                                {
                                    "oldState": "s0",
                                    "newState": "s1",
                                    "hasMoreChanges": false,
                                    "created": ["e1"],
                                    "updated": [],
                                    "destroyed": [],
                                },
                                "0"
                            ]]
                        }),
                        "Email/get" => {
                            let req_ids = args["ids"].as_array().map(Vec::as_slice).unwrap_or(&[]);
                            let list: Vec<Value> = req_ids
                                .iter()
                                .filter_map(|v| v.as_str())
                                .map(|id| {
                                    json!({
                                        "id": id,
                                        "threadId": format!("th-{id}"),
                                        "receivedAt": "2026-12-01T10:00:00Z",
                                        "from": [{ "name": "Alice", "email": "alice@example.com" }],
                                        "to": [{ "name": "Me", "email": "me@example.com" }],
                                        "cc": [],
                                        "subject": format!("Message {id}"),
                                        "preview": "Hello from loopback",
                                        "size": 512,
                                        "hasAttachment": false,
                                        "mailboxIds": { "mb-inbox": true },
                                        "keywords": {},
                                    })
                                })
                                .collect();
                            json!({
                                "methodResponses": [[
                                    "Email/get",
                                    { "state": "s1", "list": list },
                                    "0"
                                ]]
                            })
                        }
                        "Identity/get" => json!({
                            "methodResponses": [[
                                "Identity/get",
                                { "list": [{ "id": "id-1", "name": "Me", "email": "me@example.com" }] },
                                "0"
                            ]]
                        }),
                        _ => json!({
                            "methodResponses": [["error", { "type": "unknownMethod" }, "0"]]
                        }),
                    };

                    write_http_json(&mut stream, "200 OK", &reply.to_string()).await;
                }
            });
        }
    });

    let cfg = Config {
        accounts: vec![Account {
            id: "a".into(),
            email: "me@example.com".into(),
            ..Account::default()
        }],
        ..Config::default()
    };

    let store = Store::open_memory()?;
    store.set_account_state("a", "account_id", "acc1")?;
    store.set_account_state("a", "mailbox_state", "m0")?;
    store.set_account_state("a", "email_state", "s0")?;
    store.upsert_mailboxes(&[make_mailbox(
        "a",
        "mb-inbox",
        "Inbox",
        Some("inbox"),
        None,
        0,
    )])?;

    let conn = Connection::connect_jmap(&format!("{base}/session"), "tok").await?;
    let report = sync_account(&lock, &cfg, "a", &store, &conn).await;
    server_handle.abort();

    let report = report.expect("concurrent sync_one must clear the 3-party loopback barrier");
    assert_eq!(
        overlapped.load(Ordering::SeqCst),
        3,
        "Mailbox/changes, Email/changes, and Identity/get must overlap in a single wave"
    );
    assert_eq!(report.identities, 1);
    assert_eq!(report.emails_added, 1);
    assert_eq!(
        store.account_state("a", "mailbox_state")?.as_deref(),
        Some("m1")
    );
    assert_eq!(
        store.account_state("a", "email_state")?.as_deref(),
        Some("s1")
    );

    Ok(())
}

#[test]
fn html_render_mail_and_reader_security_and_markdown_oracle() {
    let newsletter = concat!(
        r#"<table role="presentation" width="100%"><tr><td>"#,
        r#"<table role="presentation" width="600"><tr><td>"#,
        r#"<script>evil()</script>"#,
        r#"<img src="https://tracker.example/px.gif" width="1" height="1" alt="">"#,
        r#"<div style="background:url(https://tracker.example/bg.png)">Hello</div>"#,
        r#"<p>Weekly engineering notes. <a href="https://posto.example/read">Read issue</a></p>"#,
        r#"</td></tr></table>"#,
        r#"</td></tr></table>"#,
    );
    let clean = r#"<p>Clean local note without remote assets</p>"#;

    let (results, cleans) = html::count_cleans_on_thread(|| {
        let mail_blocked_1 = html::render_mail(newsletter, false);
        let clean_after_mail_blocked = html::render_mail(clean, false);
        let reader_blocked = html::render_reader(newsletter, false);
        let clean_after_reader_blocked = html::render_reader(clean, false);
        let mail_allowed = html::render_mail(newsletter, true);
        let clean_after_mail_allowed = html::render_mail(clean, false);
        let mail_blocked_2 = html::render_mail(newsletter, false);
        let clean_after_mail_blocked_2 = html::render_reader(clean, false);

        (
            [mail_blocked_1, reader_blocked, mail_blocked_2],
            mail_allowed,
            [
                clean_after_mail_blocked,
                clean_after_reader_blocked,
                clean_after_mail_allowed,
                clean_after_mail_blocked_2,
            ],
        )
    });

    assert_eq!(
        cleans, 8,
        "count_cleans_on_thread must match the exact number of render calls performed"
    );

    let (blocked_runs, allowed_run, clean_runs) = results;

    for (idx, rendered) in blocked_runs.iter().enumerate() {
        assert!(
            rendered.had_remote,
            "blocked run {idx} must report had_remote == true"
        );
        assert!(
            rendered
                .markdown
                .contains("[Read issue](<https://posto.example/read>)"),
            "blocked run {idx} must preserve safe link in Markdown: {}",
            rendered.markdown
        );
        assert!(
            rendered.markdown.contains("Hello"),
            "blocked run {idx} must preserve visible div text: {}",
            rendered.markdown
        );
        assert!(
            !rendered.markdown.contains("evil()"),
            "blocked run {idx} must strip script body: {}",
            rendered.markdown
        );
        assert!(
            !rendered.markdown.contains("<script"),
            "blocked run {idx} must strip script tag: {}",
            rendered.markdown
        );
        assert!(
            !rendered.markdown.contains("tracker.example"),
            "blocked run {idx} must strip remote tracker URLs: {}",
            rendered.markdown
        );
    }

    assert!(
        !allowed_run.had_remote,
        "allow_remote == true must report had_remote == false"
    );
    assert!(
        allowed_run
            .markdown
            .contains("[Read issue](<https://posto.example/read>)"),
        "allowed run must preserve safe link: {}",
        allowed_run.markdown
    );
    assert!(
        allowed_run.markdown.contains("Hello"),
        "allowed run must preserve visible text: {}",
        allowed_run.markdown
    );
    assert!(
        !allowed_run.markdown.contains("evil()") && !allowed_run.markdown.contains("<script"),
        "allowed run must still strip active scripts: {}",
        allowed_run.markdown
    );

    for (idx, rendered) in clean_runs.iter().enumerate() {
        assert!(
            !rendered.had_remote,
            "clean run {idx} must not inherit had_remote from prior calls"
        );
        assert!(
            rendered
                .markdown
                .contains("Clean local note without remote assets"),
            "clean run {idx} must render clean content: {}",
            rendered.markdown
        );
        assert!(
            !rendered.markdown.contains("evil()") && !rendered.markdown.contains("tracker.example"),
            "clean run {idx} must have zero cross-call leakage: {}",
            rendered.markdown
        );
    }
}
