//! Mirrors the server's mailboxes and email summaries into the local store.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::join_all;
use serde::Serialize;

use crate::config::{Config, data_dir};
use crate::error::{Error, Result};
use crate::provider::{Connection, Delta};
use crate::store::{EmailSummary, Store};

/// Sync state key recording that a `local_counts()` account committed email or
/// mailbox changes that have not yet been recounted.
const RECOUNT_PENDING: &str = "recount_pending";

/// What one sync run of one account changed.
#[derive(Debug, Default, Serialize)]
pub struct SyncReport {
    /// Local slug of the account this report is about.
    pub account_id: String,
    /// Mailboxes in the store afterwards.
    pub mailboxes: usize,
    /// Emails that were new to the store.
    pub emails_added: usize,
    /// Emails that were already in the store and were refreshed.
    pub emails_updated: usize,
    /// Emails the server destroyed.
    pub emails_removed: usize,
    /// True when this was a full (first or recovery) sync.
    pub initial: bool,
    /// Sending identities cached afterwards.
    pub identities: usize,
    /// Masked email addresses cached afterwards.
    pub masked_emails: usize,
    /// Ids newly added to the inbox-role mailbox by this run's delta; empty
    /// on an initial sync. They are also queued for classification.
    pub inbox_added: Vec<String>,
    /// Why this account failed; everything else in the report is then partial.
    pub error: Option<String>,
}

/// Path of the lock shared by every sync in the data directory.
pub fn lock_path() -> PathBuf {
    data_dir().join("sync.lock")
}

/// Takes an exclusive, non-blocking lock on `lock_path`; see [`try_lock`].
fn open_lock(lock_path: &Path) -> Result<fd_lock::RwLock<std::fs::File>> {
    if let Some(dir) = lock_path.parent() {
        std::fs::create_dir_all(dir)?;
    }

    Ok(fd_lock::RwLock::new(std::fs::File::create(lock_path)?))
}

/// Locks `lock`; held elsewhere is [`Error::Locked`].
fn try_lock(
    lock: &mut fd_lock::RwLock<std::fs::File>,
) -> Result<fd_lock::RwLockWriteGuard<'_, std::fs::File>> {
    lock.try_write().map_err(|e| match e.kind() {
        std::io::ErrorKind::WouldBlock => Error::Locked("sync already running".into()),
        _ => Error::Io(e),
    })
}

/// Syncs one account while holding the lock on `lock_path`.
///
/// `client` must be the connection of `account`.
///
/// # Errors
///
/// Returns [`Error::Locked`] when another process holds the lock,
/// [`Error::NotFound`] for an account that is not configured, and any
/// network, server or database error otherwise.
pub async fn sync_account(
    lock_path: &Path,
    cfg: &Config,
    account: &str,
    store: &Store,
    client: &Connection,
) -> Result<SyncReport> {
    if cfg.account(account).is_none() {
        return Err(Error::NotFound(format!("account {account}")));
    }

    let mut lock = open_lock(lock_path)?;
    let _guard = try_lock(&mut lock)?;

    sync_one(cfg, account, store, client).await
}

/// Syncs every enabled account, under `data_dir()/sync.lock`.
///
/// # Errors
///
/// See [`sync_all_with_lock`].
pub async fn sync_all(
    cfg: &Config,
    store: &Store,
    clients: &HashMap<String, Arc<Connection>>,
) -> Result<Vec<SyncReport>> {
    sync_all_with_lock(&lock_path(), cfg, store, clients).await
}

/// Syncs every enabled account in config order under one lock.
///
/// An account without a client is reported as `error = "no token"` and
/// nothing else is done for it. One account failing never fails the pass:
/// its error goes into its report and the next account runs.
///
/// # Errors
///
/// Returns [`Error::Locked`] when another process holds the lock, and
/// [`Error::Io`] when the lock file cannot be opened.
pub async fn sync_all_with_lock(
    lock_path: &Path,
    cfg: &Config,
    store: &Store,
    clients: &HashMap<String, Arc<Connection>>,
) -> Result<Vec<SyncReport>> {
    let mut lock = open_lock(lock_path)?;
    let _guard = try_lock(&mut lock)?;
    let futs = cfg.accounts_enabled().map(|account| async move {
        let failed = |error: String| SyncReport {
            account_id: account.id.clone(),
            error: Some(error),
            ..SyncReport::default()
        };
        let Some(client) = clients.get(&account.id) else {
            return failed("no token".into());
        };

        match sync_one(cfg, &account.id, store, client).await {
            Ok(report) => report,
            Err(e) => failed(e.to_string()),
        }
    });

    Ok(join_all(futs).await)
}

/// One account's sync, under a lock the caller holds.
async fn sync_one(
    cfg: &Config,
    account: &str,
    store: &Store,
    conn: &Connection,
) -> Result<SyncReport> {
    let server_id = conn.server_account_id();

    // A different server account must not inherit the previous one's cache.
    if get_state(store, account, "account_id")?.is_some_and(|a| a != server_id) {
        store.delete_account(account)?;
    }

    store.set_account_state(account, "account_id", server_id)?;
    store.set_account_state(account, "provider", conn.provider_name())?;

    let initial_cursor = get_state(store, account, "email_state")?;
    let prior_mailbox_ids: HashSet<String> = store
        .mailboxes(account)?
        .into_iter()
        .map(|m| m.id)
        .collect();

    let mut report = SyncReport::default();
    let mut mailboxes_changed = false;

    let (identities, masked) = if let Some(since) = initial_cursor {
        let (mailboxes_res, first_delta_res, identities, masked) = tokio::join!(
            conn.sync_mailboxes(store, account),
            conn.delta(account, &since),
            conn.identities(),
            conn.masked_emails(),
        );
        mailboxes_res?;
        if conn.local_counts() {
            let after_mailbox_ids: HashSet<String> = store
                .mailboxes(account)?
                .into_iter()
                .map(|m| m.id)
                .collect();
            if after_mailbox_ids != prior_mailbox_ids {
                store.set_account_state(account, RECOUNT_PENDING, "1")?;
            }
        }
        mailboxes_changed =
            apply_delta_loop(cfg, store, account, conn, first_delta_res?, &mut report).await?;
        (identities, masked)
    } else {
        let (mailboxes_res, initial_res, identities, masked) = tokio::join!(
            conn.sync_mailboxes(store, account),
            conn.initial(account, cfg.sync.initial_limit as usize),
            conn.identities(),
            conn.masked_emails(),
        );
        mailboxes_res?;
        if conn.local_counts() {
            let after_mailbox_ids: HashSet<String> = store
                .mailboxes(account)?
                .into_iter()
                .map(|m| m.id)
                .collect();
            if after_mailbox_ids != prior_mailbox_ids {
                store.set_account_state(account, RECOUNT_PENDING, "1")?;
            }
        }
        let (emails, s0) = initial_res?;
        apply_initial(
            store,
            account,
            conn.local_counts(),
            &emails,
            &s0,
            &mut report,
        )?;
        (identities, masked)
    };

    let current_mailboxes = store.mailboxes(account)?;
    if conn.local_counts() {
        let recount_pending = get_state(store, account, RECOUNT_PENDING)?.is_some();
        let current_mailbox_ids: HashSet<String> =
            current_mailboxes.iter().map(|m| m.id.clone()).collect();
        if recount_pending
            || report.initial
            || report.emails_added > 0
            || report.emails_updated > 0
            || report.emails_removed > 0
            || mailboxes_changed
            || current_mailbox_ids != prior_mailbox_ids
        {
            store.recount_mailboxes(account)?;
            store.set_account_state(account, RECOUNT_PENDING, "")?;
        }
    }

    report.account_id = account.to_string();
    report.mailboxes = current_mailboxes.len();

    match identities {
        Ok(identities) => {
            store.set_identities(account, &identities)?;
            report.identities = identities.len();
        }
        Err(e) => tracing::warn!("identity sync failed: {e}"),
    }

    match masked {
        Ok(masked) => {
            store.set_masked_emails(account, &masked)?;
            report.masked_emails = masked.len();
        }
        Err(e) => tracing::warn!("masked email sync failed: {e}"),
    }

    Ok(report)
}

/// Reads a state value, treating the empty string as unset.
pub(crate) fn get_state(store: &Store, account: &str, key: &str) -> Result<Option<String>> {
    Ok(store.account_state(account, key)?.filter(|s| !s.is_empty()))
}

/// Counts how many of `emails` the store already knows: `(added, updated)`.
fn count_known(store: &Store, emails: &[EmailSummary]) -> Result<(usize, usize)> {
    if emails.is_empty() {
        return Ok((0, 0));
    }

    let mut ids_by_account: HashMap<&str, Vec<String>> = HashMap::new();

    for e in emails {
        ids_by_account
            .entry(e.account_id.as_str())
            .or_default()
            .push(e.id.clone());
    }

    let mut known_by_account: HashMap<&str, HashMap<String, Vec<String>>> =
        HashMap::with_capacity(ids_by_account.len());

    for (account, ids) in ids_by_account {
        known_by_account.insert(account, store.email_mailbox_ids_for(account, &ids)?);
    }

    let updated = emails
        .iter()
        .filter(|e| {
            known_by_account
                .get(e.account_id.as_str())
                .is_some_and(|known| known.contains_key(&e.id))
        })
        .count();
    let added = emails.len() - updated;

    Ok((added, updated))
}

/// Ids among `emails` that are in the inbox now and were not before.
fn newly_in_inbox(store: &Store, account: &str, emails: &[EmailSummary]) -> Result<Vec<String>> {
    let Some(inbox) = store.mailbox_by_role(account, "inbox")? else {
        return Ok(Vec::new());
    };
    let candidates: Vec<&EmailSummary> = emails
        .iter()
        .filter(|e| e.mailbox_ids.iter().any(|m| m == &inbox.id))
        .collect();

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let ids: Vec<String> = candidates.iter().map(|e| e.id.clone()).collect();
    let existing = store.email_mailbox_ids_for(account, &ids)?;
    let mut added = Vec::new();

    for e in candidates {
        let was = existing
            .get(&e.id)
            .is_some_and(|mailboxes| mailboxes.iter().any(|m| m == &inbox.id));

        if !was {
            added.push(e.id.clone());
        }
    }

    Ok(added)
}

/// Applies `first` and any subsequent delta pages until the server reports no
/// more; a cursor the server cannot continue from restarts as an initial sync.
/// Returns whether any delta page reported `mailboxes_changed`.
async fn apply_delta_loop(
    cfg: &Config,
    store: &Store,
    account: &str,
    conn: &Connection,
    first: Delta,
    report: &mut SyncReport,
) -> Result<bool> {
    let mut next = Some(first);
    let mut since = String::new();
    let mut mailboxes_changed = false;

    loop {
        let delta = match next.take() {
            Some(d) => d,
            None => conn.delta(account, &since).await?,
        };
        let page = match delta {
            Delta::Page(page) => page,
            Delta::Resync => {
                tracing::debug!("email state expired; full resync");
                if conn.local_counts() {
                    store.set_account_state(account, RECOUNT_PENDING, "1")?;
                }
                store.clear_emails(account)?;
                store.set_account_state(account, "email_state", "")?;
                *report = SyncReport::default();

                sync_emails_initial(cfg, store, account, conn, report).await?;
                return Ok(mailboxes_changed);
            }
        };
        let (added, updated) = count_known(store, &page.emails)?;
        let inbox_added = newly_in_inbox(store, account, &page.emails)?;

        if conn.local_counts()
            && (!page.emails.is_empty() || !page.destroyed.is_empty() || page.mailboxes_changed)
        {
            store.set_account_state(account, RECOUNT_PENDING, "1")?;
        }

        // One transaction per page: a crash never leaves a cursor ahead of its rows.
        store.apply_delta_page(
            account,
            &page.emails,
            &page.destroyed,
            &inbox_added,
            &page.state,
        )?;

        report.emails_added += added;
        report.emails_updated += updated;
        report.emails_removed += page.destroyed.len();
        report.inbox_added.extend(inbox_added);

        if page.mailboxes_changed {
            mailboxes_changed = true;
            conn.sync_mailboxes(store, account).await?;
        }

        if !page.more {
            return Ok(mailboxes_changed);
        }

        since = page.state;
    }
}

fn apply_initial(
    store: &Store,
    account: &str,
    local_counts: bool,
    emails: &[EmailSummary],
    s0: &str,
    report: &mut SyncReport,
) -> Result<()> {
    report.initial = true;

    let (added, updated) = count_known(store, emails)?;

    if local_counts {
        store.set_account_state(account, RECOUNT_PENDING, "1")?;
    }

    store.upsert_emails(emails)?;

    report.emails_added += added;
    report.emails_updated += updated;

    store.set_account_state(account, "email_state", s0)
}

async fn sync_emails_initial(
    cfg: &Config,
    store: &Store,
    account: &str,
    conn: &Connection,
    report: &mut SyncReport,
) -> Result<()> {
    let (emails, s0) = conn
        .initial(account, cfg.sync.initial_limit as usize)
        .await?;

    apply_initial(store, account, conn.local_counts(), &emails, &s0, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Mailbox;

    fn email(account: &str, id: &str, mailboxes: &[&str]) -> EmailSummary {
        EmailSummary {
            account_id: account.into(),
            id: id.into(),
            thread_id: format!("t-{id}"),
            received_at: "2026-10-01T10:00:00Z".into(),
            from: Vec::new(),
            to: Vec::new(),
            cc: Vec::new(),
            subject: format!("Subject {id}"),
            preview: String::new(),
            size: 10,
            has_attachment: false,
            mailbox_ids: mailboxes.iter().map(|m| (*m).to_owned()).collect(),
            keywords: Vec::new(),
        }
    }

    fn mailbox(account: &str, id: &str, role: Option<&str>) -> Mailbox {
        Mailbox {
            account_id: account.into(),
            id: id.into(),
            name: id.into(),
            role: role.map(str::to_owned),
            parent_id: None,
            sort_order: 1,
            total: 0,
            unread: 0,
        }
    }

    #[test]
    fn batch_helpers_preserve_occurrences_order_and_empty_mailboxes() -> Result<()> {
        let store = Store::open_memory()?;

        // Empty slice and missing inbox mailbox.
        assert_eq!(count_known(&store, &[])?, (0, 0));
        assert!(newly_in_inbox(&store, "a", &[])?.is_empty());
        assert!(newly_in_inbox(&store, "a", &[email("a", "e0", &["mb-inbox"])])?.is_empty());

        store.upsert_mailboxes(&[
            mailbox("a", "mb-inbox", Some("inbox")),
            mailbox("a", "mb-archive", Some("archive")),
            mailbox("b", "mb-inbox", Some("inbox")),
        ])?;

        // Singleton unknown vs known.
        assert_eq!(
            count_known(&store, &[email("a", "e1", &["mb-inbox"])])?,
            (1, 0)
        );
        assert_eq!(
            newly_in_inbox(&store, "a", &[email("a", "e1", &["mb-inbox"])])?,
            ["e1"]
        );

        // Seed existing emails:
        // - e1 in archive (not in inbox)
        // - e_empty with zero mailboxes (must still count as known/updated!)
        // - e_inbox already in inbox (excluded from newly_in_inbox)
        // - shared in account a only; b_only in account b only
        store.upsert_emails(&[
            email("a", "e1", &["mb-archive"]),
            email("a", "e_empty", &[]),
            email("a", "e_inbox", &["mb-inbox"]),
            email("a", "shared", &["mb-archive"]),
            email("b", "b_only", &["mb-inbox"]),
        ])?;

        // Singleton known.
        assert_eq!(
            count_known(&store, &[email("a", "e1", &["mb-archive"])])?,
            (0, 1)
        );

        // Duplicated id in input: BOTH occurrences counted as updated and emitted in order.
        let dup_batch = [
            email("a", "e1", &["mb-inbox"]),
            email("a", "e_new", &["mb-inbox"]),
            email("a", "e1", &["mb-inbox"]),
        ];
        assert_eq!(count_known(&store, &dup_batch)?, (1, 2));
        assert_eq!(
            newly_in_inbox(&store, "a", &dup_batch)?,
            ["e1", "e_new", "e1"]
        );

        // Two accounts in one slice (including an id present in one account but not the other).
        let multi_account = [
            email("a", "shared", &["mb-inbox"]),
            email("b", "shared", &["mb-inbox"]),
            email("b", "b_only", &["mb-inbox"]),
            email("a", "a_new", &["mb-inbox"]),
        ];
        assert_eq!(count_known(&store, &multi_account)?, (2, 2));

        // Existing email with zero mailboxes: updated (not added) and newly in inbox when inbox added.
        let empty_box_incoming = [email("a", "e_empty", &["mb-inbox"])];
        assert_eq!(count_known(&store, &empty_box_incoming)?, (0, 1));
        assert_eq!(
            newly_in_inbox(&store, "a", &empty_box_incoming)?,
            ["e_empty"]
        );

        // Existing email already in inbox is excluded; non-inbox incoming is excluded.
        let mixed = [
            email("a", "e_inbox", &["mb-inbox"]),
            email("a", "e_other", &["mb-archive"]),
            email("a", "e1", &["mb-inbox"]),
        ];
        assert_eq!(count_known(&store, &mixed)?, (1, 2));
        assert_eq!(newly_in_inbox(&store, "a", &mixed)?, ["e1"]);

        Ok(())
    }
}
