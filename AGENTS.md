# Posto: notes for agents

Read `README.md` first. This file holds what the code does not say.

## Shape

- Rust workspace, edition 2024. `posto-core` is the only place for logic;
  `posto-cli` and `posto-gui` are thin views over it. A feature that needs new
  behaviour goes into the core with a test, then gets wired into both front
  ends.
- The public core API is documented in
  `.overseer/runs/2026-10-12-posto-poc/PLAN.md` (gitignored ledger of the build
  run, present on the original machine). The doc comments in
  `crates/posto-core/src/*.rs` are the live contract.
- Three back ends behind one seam: `provider::Connection` is the only type the
  rest of the core talks to; `jmap.rs` (RFC 8620/8621 + submission),
  `proton.rs` (`proton-mail-api`, pinned by git tag) and `gmail.rs` (Gmail
  REST API v1, OAuth desktop loopback flow) implement its operations and
  never leak past it. A new provider is a new arm plus a
  module; sync/actions/body/compose/classify are written once. No IMAP.
- Features are the lowest common denominator across providers. The binding
  model mapping (roles, hidden Proton system ids, keywords, folder vs label
  semantics, what is `Error::Unsupported`) is in
  `.overseer/runs/2026-10-15-proton/PLAN.md` and, for Gmail,
  `.overseer/runs/2026-10-20-gmail/PLAN.md` (gitignored ledgers), and is
  summarised in README "Providers".
- Multi-account: every store row, sync cursor and action is scoped by the local
  account slug (`account_id`, from `config.toml`; not the server's account id).
  The slug is the first parameter of every `Store` method that touches account
  data (`list_emails` and `search` take `Option<&str>`; `None` is the unified
  view), of `actions::apply`, `body::fetch_body` and `compose::send`. A message
  is identified outside the store by `MsgRef { account_id, id }`
  (`<account>/<id>` as a string): email ids repeat across accounts, so never
  key a list, selection or cache on a bare email id. Sync cursors live under
  `<account>/<key>` in `sync_state` (`Store::account_state`); only
  `schema_version` is global.
- Merged views: `store::mailbox_groups` groups mailboxes across accounts
  (key `role:<role>` for the six roles, else `name:<lower-cased name>`;
  nesting ignored) and `Store::list_emails_in` lists a set of
  `(account, mailbox)` members as one page. The GUI's `Folder::Merged { key }`
  resolves its members from `AppState.mailboxes` at query time. A group action
  targets each account's *first* member, "has the label" means any member,
  removal removes every member of that account; accounts without a member are
  reported, never auto-created (`action_toast`). A reply records
  `Draft.reply_to_account_id`; `compose::send` marks the original answered
  only in that account, and the GUI's `finish_send` does it through the
  original account's connection when the sender differs. The Unsure row is one
  view over every account. A group row has no disclosure control on purpose:
  a double click toggles its members (`AppState.expanded`), a click selects
  the merged view. Right-clicking a Trash or Spam row (group or single) offers
  "Empty …": `AppState::empty_folder` captures the ids the store lists there
  at confirmation and queues one job that runs `actions::apply` with
  `Action::Destroy` on exactly those ids per account (`actions::empty_mailbox`
  is the CLI's path; it lists at call time). `Confirm.on_accept` is an
  `Accept`, not only a key action.
- GUI shell follows the `gpui-desktop-apps` skill: one `Entity<AppState>`
  holds window state (`Shell` is the root view and observes it), search (with
  clear button, 100ms debounce, and focused-input/IME protection via
  `search_replace_rev`) and the panel toggle sit in the sidebar's 44px head,
  Settings sits in its footer and renders in the main pane (not a modal),
  `Ctrl+B` (`Action::ToggleSidebar`), `Ctrl+K` (`Action::CommandPalette`),
  and the sidebar folds below sidebar + list + 360px. `MessageListView` is a
  virtualised GPUI entity (`v_virtual_list` + `VirtualListScrollHandle`,
  deterministic single-line chip heights) cached by `(list_rev, Local date)`;
  list reloads run asynchronously off-thread (`reload_list`) with
  `ListQueryIdentity` loading ownership (clearing stale rows on folder/query/
  filter changes while retaining rows on same-query refreshes), a shared
  `list_gen` bump in `reload_list_sync`, and `user_selection_rev`-guarded
  `settle_selection`. `ReaderView` uses a bounded 64-entry LRU `RenderCache`
  keyed by `(MsgRef, body_content_rev, reader_mode, allow_remote)` (per-message
  `body_content_rev` only bumps when stored body content changes, verified with
  `html::count_cleans_on_thread`), off-thread HTML rendering in `load_body`
  guarded by `body_req_gen` (with 25ms-debounced `±1` speculative warming),
  caches `serif_font` once, resets scroll on selection change, and supports
  `ReaderBody` paging. Body prefetch is two-phase and single-flight (read-only
  `client.body`, then synchronous `commit_prefetch` checking `conn_rev`,
  `prefetch_gen`, `selected_mailbox`, `list_gen`, focus, and next row). The
  toolbar shows a GPU-animated `Spinner` refresh icon (`reduce_motion`-aware),
  and toasts carry explicit outcome-driven `StatusTone` (`Info`, `Success`,
  `Warning`, `Error`). Because the close chord is remappable, the shell draws
  every layer (composer, palette, pickers, confirmation, context menu) inside
  its own element tree from `AppState` fields instead of `Root` dialogs;
  `CommandPalette` guards delivery against stale `palette_openings`, competing
  overlays, and focus loss, and scrolls via `palette_child_index` to account
  for grouped section headers. Async core and network work runs through
  `bridge::Tokio` on a multi-thread Tokio runtime owned by `run()`. Core
  `Keymap` chords translate into GPUI key bindings scoped by contexts `Shell`,
  `Input`, `Modal` (`Confirm`, `ContextMenu`, `Picker`), `Composer`, and
  `ReaderBody`.
- Semantic theming (`theme.rs`, `views/mod.rs`): `theme::apply` maps the full
  Omarchy/OS semantic palette onto `KitTheme` with a 3-step surface hierarchy
  (`sidebar` recessed chrome < `background` canvas < `secondary` raised cards/
  headers), sets `accent` as a subtle hover surface fill (never the vivid brand
  fill, which stays `primary`), populates the `red`, `green`, `blue`, `yellow`,
  `magenta`, and `cyan` base slots on `KitTheme`, and enforces >=4.5:1 contrast
  on `link` via `ensure_contrast` / `ensure_contrast_on`. Semantic chrome,
  pills, and avatars use WCAG-verified `views::{role_color, tray_color,
  categorical_color, pill_colors, avatar_colors}` rather than raw synthetic
  hues.

- Classifier trays are config, not code: `classify::Tray` is a key of
  `[classify.trays]` or `spam`, validated with `Tray::parse_in`; Jev's
  `questions` are built per client from `jev::tray_criteria` (config
  `[classify.criteria]`, else `jev::BUILTIN_CRITERIA`). Beyond jevmail's
  questions Posto asks `action_required`: at `ACTION_AT` an uncorrected
  answer stays in the inbox and is flagged when urgent, whatever its tray.
  `set_correction` feeds sender memory (`Store::remembered_tray`, two
  corrections in a row); a remembered answer has model `sender` and costs no
  request. The integration tests pin the pre-2026-10 trays
  (`legacy_trays`) on purpose: old configs must keep working.

- Triage is a store query, not state: `Store::triage_email_ids` /
  `list_triage` (one SQL rule: inbox, not trash/junk/draft, and flagged or
  classifier-owed and not answered; answered = `$answered` or a later
  same-thread email in that account's Sent, thread id non-empty). The GUI's
  `Folder::Triage` and `AppState.triage` are recomputed wherever the
  Unsure counts are, plus after a reply without archive (`send_draft` ends
  in `settle_selection`). The list title shows the total, not the loaded
  page. The CLI's `--triage` covers enabled accounts unless `--account`
  names one.
- GUI actions are optimistic (run 2026-11-10-optimistic). Every
  `apply_one_account` action except `Destroy` goes through
  `actions::apply_local`, which validates exactly like `apply` (shared
  helpers; `apply` stays server first for the CLI and the classifier).
  It then marks the ids stale (`sync_state` `<account>/stale/<id>`, so no
  schema change) **before** it mirrors rows and badge counts, and the
  GUI queues the `Pending`. Every server write in the GUI is a job on
  one FIFO queue (`AppState.jobs`, `AppState.draining`, `AppState.in_flight`,
  `drain_jobs`, `in_turn`): pushes, the sync pass (sync, the reconcile after
  it, the classifier), send, permanent delete, Empty Trash and the classify
  picker. A push job runs `actions::push`. When no later push of that account
  is queued, it then runs `actions::reconcile`, which refetches the stale ids
  (`Connection::fetch_emails`), writes the server's rows and counts
  (JMAP: the mailbox cursor is emptied to force a full `Mailbox/get`;
  Proton and Gmail recount locally; a local `$answered` is kept on
  Proton and Gmail, which ignore it), and clears the marks. The
  server's state undoes a refusal, not a local snapshot. `pending(id)`
  is rechecked after every await (via `AppState.live`, with reconcile polls
  serialised against foreground optimistic writes by `AppState.gate`); never
  clear a mark across an await without that check. Rules:
  - code inside a job never awaits `in_turn` (it would wait for a job
    behind it);
  - the worker never waits for `AppState.busy` (the report after a push is a
    spawned task);
  - a server-first job captures its targets when it is queued (Empty
    Trash destroys the ids listed at confirmation, not the folder);
  - every job carries `conn_rev` and calls `same_rev` after each
    `get_client`;
  - `connect_with` takes the revision captured with its config snapshot;
  - `sync_pass` connects distinct accounts concurrently via the per-account
    `AppState::connecting` mutex map and runs post-sync `reconcile`
    concurrently across accounts (`join_all`);
  - `reload_list` and `reload_list_sync` both bump `AppState.list_gen`, and
    async `reload_list` keeps only the newest load (`ListQueryIdentity`).

  Not covered: a push that has not run before quit is lost; the next
  reconcile shows the server's state.
- Masked emails (Fastmail) are senders, not identities: `MaskedEmail/get`
  goes out only when the session advertises
  `https://www.fastmail.com/dev/maskedemail`, and only that call adds it to
  `using` (an unknown capability fails the whole request). They are cached
  like identities (`<account>/masked_emails` in `sync_state`, no table).
  `compose::send` sends a masked From as the account's own identity (else
  the first) with an empty display name. An address that is also an identity
  of the account is the identity, so the GUI leaves it out of the masked
  group. From resolution searches the draft's account first.
- Reply-To lives on `EmailBody.reply_to`, not on the summary. Proton list
  and event metadata never carry `ReplyTos` (only the full message does), so
  `compose::reply` reads it from the fetched body. Rule: own mail goes to the
  original To; otherwise a non-empty Reply-To wins (mine removed, but never
  replaced by From, even when every address in it is mine), else From. When
  Reply-To applied, reply-all also drops every From address from Cc, so a
  Proton Pass alias reply cannot copy the real sender. Proton Pass itself
  (alias lists, sending new mail from an alias) is out of reach: the session
  has no `pass` scope, and the Pass API answers 403 with code 9108.

- Gmail: `ARCHIVE` is Posto's own mailbox id (no Gmail label has it) and is
  never sent to Gmail. `gmail::visible` is the one membership rule: Spam or
  Trash hide Inbox/Drafts/Sent, and `ARCHIVE` is present exactly when none
  of the five folder-like built-ins is. Gmail follows the Proton folder
  rules in `actions::apply` (state `provider = gmail`), plus: changes to
  `SENT`/`DRAFT` are refused, the mirror keeps an email's `SENT`/`DRAFT`
  and then goes through `visible`, and the empty-patch guard looks at that
  result (removing a sole Inbox archives). A Gmail tray must be a role-less
  label (`ensure_mailbox`). Chats (`CHAT`) are never stored. Attachment
  `blob_id` is the index in mail-parser's `attachments()` (Gmail's own
  attachment ids change between fetches). The OAuth client is
  `<data_dir>/google-client.json`; each account keeps only a refresh token
  under `[gmail]`; `POSTO_TOKEN` never applies to Gmail.

## Rules that bit us

- The database is a cache with a schema version (`schema_version` in
  `sync_state`, now 9). `Store::open` drops and recreates every cache table,
  cursor and identity when the version is missing or older, and refuses a newer
  one. A table or column change means bumping `SCHEMA_VERSION`; never write a
  data migration for the cache. On file-backed stores, `Store` keeps a separate
  WAL read-only connection (`read_conn`) so UI reads do not block behind write
  transactions, enables `PRAGMA mmap_size=67108864` (64 MiB) on write, WAL
  read, and read-only connections, and batches multi-account UI reads into
  `Store::sidebar_snapshot` (mailboxes, unsure counts, and triage counts in one
  atomic WAL deferred read transaction) and `Store::identities_and_masked_for`;
  `emails_fts` is keyed directly by `emails.rowid` (`INDEX 0:=`),
  and `emails_account_thread` indexes `(account_id, thread_id)` for triage.
  The one exception is `sender_trays` (sender
  memory, learned from corrections): it is not in `CACHE_TABLES`, survives a
  rebuild, and so its layout must never change. Config and secrets are the only files that
  migrate (`Config::load` converts the legacy `[account]`; the first `Secrets`
  write converts the legacy `token`).
- `Secrets` setters read-modify-write the whole file (tokens and the TypeSafe
  key share it). Read tokens only through `Secrets::token_for(cfg, id)`: it
  applies `POSTO_TOKEN` to the default (first enabled) account only.
- `Store::apply_delta_page` is the only way a delta page lands: rows, deletes,
  queue rows and the `email_state` cursor in one transaction.

- The sync writes `<account>/provider` into `sync_state`; `actions::apply`
  and `classify::ensure_mailbox` read it to apply the Proton folder rules
  with or without a connection (move keeps labels, move-to-label refused,
  a folder added through a patch evicts the other folders,
  tray mailboxes must be labels). Without the state the JMAP rules apply.
- Proton tokens rotate on 401. Every `proton::Session` operation (success
  and error paths, including `create_mailbox`/`destroy` which make no
  request) ends in `persist_if_changed`; `last_blob` advances only when the
  callback returned `Ok`. Concurrent fetches (`fetch_summaries`) must drain
  already-in-flight siblings on error rather than dropping them, so a sibling
  completing a single-use `/auth/v4/refresh` exchange still persists its
  rotated credentials. `Secrets::set_proton_session` writes only while the
  stored `generation` matches the one the connection was opened with
  (`set_proton` issues a fresh one, never reused, high-water kept across
  `clear_account`), and never writes a non-object blob.
- Proton refresh tokens are single-use, so one account gets one live
  `Session`: `AppState::connecting` is a per-account mutex map
  (`HashMap<String, Arc<tokio::sync::Mutex<()>>>`), so `state::connect_with`
  strictly serializes concurrent callers for the *same* account and hands
  waiters the cached connection while connecting distinct accounts concurrently
  in `sync_pass`; keep it that way. A CLI command
  run while the GUI is open still holds its own copy, so keep such runs short.
- Error 9101 ("Access token does not have sufficient scope") on a resumed
  session came from `GET /core/v4/keys/salts`, which Proton allows only
  briefly after login. `proton-mail-api` v0.4.1 unlocks from the blob's
  stored `key_password` and skips the salts; never pin a version below it.
  `map_err` turns a remaining 9101 into `Error::Auth` (stored key password
  stale, e.g. after a password change: sign in again).
- Gmail errors carry the HTTP status number only, never Google's error text
  (`error`, `error.status`, `message` can echo request data). The request
  helper decides on the status before reading a body: a 401/404/429/5xx
  body is never read. A 401 forgets the cached token only if it is the one
  the request used, then replays once. `messages.send` is never retried on
  a transient error, and a malformed 2xx or a non-connect transport error
  there is the "may have been sent; check Sent" `Error::Other`.
- Every `Connection` future must be `Send`: the GUI spawns `sync_all` on
  tokio. Borrowing items across `buffered()` in `gmail::Session::summaries`
  broke that once; `tests/gmail_core.rs::connection_futures_are_send`
  guards it.
- The Gmail Message-ID is set by Posto (`<random hex@sender domain>`) and
  `mail-builder` is built without default features: its default puts the
  machine's hostname into every Message-ID.
- `proton::map_err` uses the crate error's `Display` only. Never append
  `server_message()` (unrestricted server text) and never `{:?}`-format the
  crate error into anything a user, a log or a test failure can see.
- Never put the bearer token in an error, log, or debug output. The client
  redacts it from server-controlled text; keep it that way and never format
  deserialisation errors that can embed response bodies.
- Mail HTML rendering is shared via the `mail-render` workspace
  (`https://github.com/photuris/mail-render`, pinned by git tag): `posto_core::html` and
  `posto_core::mail_doc` re-export `mail_doc`, `views::mail_view` adapts
  `mail_view` to `AppState`/`link_action`, `views::reader::mail_image_source`
  re-exports `mail_view::raster_image_source`, and
  `bridge::is_allowed_raster_image` re-exports
  `mail_view::is_allowed_raster_image`. Mail HTML reaches the GUI through a
  single `ammonia` pass (`html::sanitize`, reusing `OnceLock` builders with a
  `thread_local!` remote-drop flag reset on every call), is normalised with an
  iterative DOM depth bound (`MAX_DOM_DEPTH = 64`) and converted to
  anti-spoofing CommonMark/GFM Markdown (`html::render_mail` for normal mail
  view, `html::render_reader` for Reader Mode) — with CSS-inherited
  `font-size:0` hiding/restoration (so MJML containers never drop restored
  inner text), CSS horizontal-rule dividers, inline CSS typography
  (`font-weight`, `font-style`, `text-decoration`) propagated across blocks and
  table ancestry, standalone pseudo-headings, bordered 2-column key-value
  cards, and direct `markdown` 1.0 inline run validation (`catch_unwind`
  guarded) — and is rendered via `TextView::markdown` with
  `markdown_raw_html(false)`, custom `card`/`footnote` block surfaces, and
  keyboard-accessible `Button`-backed `mail-button`, `mail-image`
  (`width`/`height` sizing, shrink-to-fit linked images, and `resolve_banner_bg`
  brand banner plates), and `mail-icon-row` (horizontal social icon strips)
  custom blocks (`MailButton` key context excluded from `ReaderBody` Space
  paging). With `allow_remote == false`, `html::sanitize` drops every resource
  that is not `cid:` or `data:image/` and sets `had_remote`.
  `TextView::markdown`, `mail-image`, and `mail-icon-row` resolve images
  exclusively through `mail_view::raster_image_source`, and both it and the
  remote image client (`bridge::MailImages`, which also holds a 32 MiB bounded
  LRU cache of validated responses) pass only bytes that `image::guess_format`
  recognises as png, jpeg, gif, webp, bmp or ico: GPUI decodes anything else as
  SVG, and usvg, which also accepts gzip-compressed SVG, reads local files
  named in an SVG `<image>`. Every link, CTA button, linked hero image, and
  linked icon routes through `views::reader::link_action`.
- Tests never reach the network. A Proton test builds a `Session` against
  wiremock (`Session::for_tests`, resumed blob) and generates its own PGP
  keys; CLI tests validate `account login` inputs with an account that is
  not Proton, an empty password or an empty app version. A Gmail test never
  holds both a refresh token and a `google-client.json` in one sandbox (that
  pair reaches Google); the loopback sign-in is tested only through
  `gmail::login_with` against wiremock. One mutation run
  that inverted the provider guard sent a real login request (run
  2026-10-15-proton); do not weaken a login guard while running CLI tests.
- `std::env::set_var` only in a synchronous `main` before any runtime exists.
  Tests use the `_at` / `_with_lock` / `open_memory` entry points and
  `Command::env`, never in-process env mutation (except `config::tests`, which
  serialises behind a mutex).
- Sync state and transport: workspace `reqwest` enables `gzip`, `deflate`, and
  `http2` (with `tcp_nodelay`). `email_state` is captured before initial paging
  (so arrivals during paging are picked up by the next delta); every
  `Email/changes` page persists its own `newState`; a `cannotCalculateChanges`
  error clears the local email cache. Inside `sync_one`, `sync_mailboxes`,
  `delta`/`initial`, `identities`, and `masked_emails` run concurrently via
  non-short-circuiting `tokio::join!` (so all branches finish and persist any
  rotated Proton credentials before errors return); `jmap::fetch_summaries`
  streams 100-id chunks with `buffered(4)`, local-count providers skip no-op
  `recount_mailboxes` when a delta changed nothing, and metadata fetches use
  higher `IN_FLIGHT` limits (`gmail = 10`, `proton = 6`).
- `compose::send` matches JMAP responses by method name and call id and
  inspects the implicit `Email/set` response of the submission; a
  sent-but-not-moved-to-Sent result is `Error::Other` so callers never resend.
- The theme watcher's notify callback only sends on a channel; a worker thread
  owns the watcher and does the re-watching (calling `watch`/`unwatch` inside
  the callback deadlocks).
- Mail links go through the `TextView` link handler: `http`, `https` and
  `mailto` open with `cx.open_url` (in UI test mode, nothing opens and a toast
  shows the URL), and every other scheme is refused. Composer Markdown preview
  links do nothing.
- GPUI key predicates: `>` binds looser than `||`, so bracket child
  expressions (`(Shell || (Shell > Input))`).
- Badges come from the stored mailbox counts. A local change moves them in
  the store (`set_mailbox_ids`, `set_keywords`, `delete_emails` call
  `count_email`) until the next sync replaces them; the GUI re-reads them
  with `reload_mailboxes` and never patches `AppState.mailboxes` counts itself
  (a later reload threw such patches away, and the classifier's moves were
  never counted).
- Unsure is unsure, uncorrected and, once applied, still labelled with
  `classify.unsure_mailbox` (`Store::unsure_email_ids`): taking the label
  off, in Posto or another client, settles a message without a correction.
- A GUI test that applies an action or opens Settings needs `ui_test = true`:
  otherwise `get_client` or Settings reads the real `secrets.toml` (and
  `get_client` connects the real account behind the slug; `default` has one
  on this machine).
- Unsubscribe is read once, at body fetch: each provider hands the raw
  `List-Unsubscribe`/`-Post` values to `unsubscribe::parse` (http links
  dropped), stored as `EmailBody.unsubscribe`. `unsubscribe::one_click` is
  the only request Posto sends to a URL taken from a message: https, no
  IP literal or `localhost`, no redirects followed, form body only, and its
  errors carry the status number only (the URL holds the subscriber token).
  Tests aim `post` at wiremock; a test never unsubscribes a fixture
  (`sundaylongread.example` is one-click) outside UI test mode.
- JMAP header properties: RFC 8621 §4.1.2.2 forbids the `asText` form for
  RFC 5322 and RFC 2369 headers, and Fastmail answers `invalidArguments` to
  the whole `Email/get`. `List-Unsubscribe` is requested raw
  (`header:List-Unsubscribe`); `-Post` (RFC 8058) may stay `asText`. The
  `asText` request broke every uncached Fastmail body and silently zeroed the
  classifier's `has_unsubscribe`; jmap_fake's
  `reject_text_list_unsubscribe` answers like Fastmail.
- GPUI Kit text fields: a one-line field is an `InputState` + `Input`
  (forwarded via `views::input::observe_value`), and a multi-line field is a
  `TextareaState` + `Textarea` (subscribed and observed so IME composing text
  is kept). Never write a field from `AppState` on every notification; write
  only for a replacement (clear, open, refused commit) or an unfocused refresh
  via `ValueSync::set_value`.

## Checks before claiming done

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
POSTO_UI_TEST=1 POSTO_EXIT_AFTER_MS=4000 cargo run -p posto-gui   # exit 0, no panic
```

The GUI needs a display; on this machine use
`WAYLAND_DISPLAY=wayland-1 XDG_RUNTIME_DIR=/run/user/$(id -u)`.

## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community
structure, and cross-file relationships.

When the user types `/graphify`, use the installed graphify skill or
instructions before doing anything else.

Rules:
- For codebase questions, first run `graphify query "<question>"` when
  graphify-out/graph.json exists. Use `graphify path "<A>" "<B>"` for
  relationships and `graphify explain "<concept>"` for focused concepts. These
  return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw
  grep output.
- Dirty graphify-out/ files are expected after hooks or incremental updates;
  dirty graph files are not a reason to skip graphify. Only skip graphify if
  the task is about stale or incorrect graph output, or the user explicitly
  says not to use it.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of
  raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when
  query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current
  (AST-only, no API cost).
