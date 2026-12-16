# signal — a folder of Android backups, one commit each

Signal Android's local backup writes a new snapshot every day into one
folder: `signal-backup-YYYY-MM-DD-HH-MM-SS/`, each holding `metadata`,
`main` (the encrypted frame stream) and `files` (the list of
attachments it needs), beside one shared `files/XX/<name>` tree of
encrypted attachments. How to get a backup, what is left out, and the
store's tables are on the source's page,
[`docs/user/sources/signal.md`](../../../../../docs/user/sources/signal.md)
(`datalib-step help signal`); this file is how the download works.

Each sync reads every snapshot the store does not hold, oldest first,
and commits each on its own, dated when Signal took it (the
`backupTimeMs` in the snapshot's `BackupInfo`). A snapshot is the
whole of the account, so each one read whole replaces what the store
held: a message it no longer has is deleted in its commit, and one it
says something else about is modified. Any two commits therefore diff
like two days' backups, which is the point — a message lost or edited
between two backups shows up as a `removed` or `modified` row.

The rules, in `src/ingest/backups.rs` and `src/ingest/keys.rs` (pure)
and `src/ingest/mod.rs`:

- **A row is keyed by who it is about, not by the backup's numbers.**
  A backup numbers its recipients and chats itself, and a phone restored
  or transferred from another numbers them anew. So a recipient is keyed
  by their ACI, else their PNI, else their number (`aci:<hex>`,
  `pni:<hex>`, `e164:+<n>`), a group by a hash of its master key
  (`group:<hash>`), and the account by `self`. A chat takes the key of
  the recipient it is with, and a message is `<chat>#<author>#<date_sent>`.
  A phone switch then adds and removes nothing. Rows whose payload holds
  the backup's own numbers read as modified. The fallback keys are on
  the page.

- **A snapshot is known by its bytes.** The table `ingested_backups`
  is keyed by the blake3 of each of the snapshot's three files, read through
  the host's fingerprint cache, so an unchanged folder costs a `stat`
  per file and decrypts nothing. A folder renamed or copied is the
  snapshot already held.
- **Whether the account read a message is a read mark, not part of the
  message.** An incoming message's `IncomingMessageDetails.read` goes
  into `read_marks` (`datalib_etl::read_marks`), one `Read` row per
  incoming message keyed like the message, and the stored frame leaves
  it out (the generated type never serializes it:
  `tools/prost_toolchain`). A read on the phone is then one small row,
  not a rewrite of the message, and the diff between two backups names
  only the messages that changed. A snapshot read whole deletes the
  marks of the messages it no longer holds. Left in their frames, since
  they are not what the account has read: a chat's `markedUnread` (a
  flag set on the chat by hand), a call's `read`,
  and an outgoing message's send statuses (the recipients' receipts).
- **A row's sidecar is stamped the first time a snapshot holds it**
  (`bulk_upsert_first_seen_in_tx`), so a day's commit holds what that
  day changed and not a re-stamp of every row.
- **HEAD always ends on the newest snapshot.** The `ingested_backups` row
  written last names the snapshot HEAD holds. When a run reads an older
  snapshot that turned up late, the newest is read again on top, dated
  now; when HEAD already holds it, nothing more is read.
- **A symbolic link below the folder is not followed**, since a backup
  folder can be made by anyone (`etl/files/README.md` § "An export can
  be made by anyone"). A snapshot with a link for its `metadata`,
  `main` or `files` is skipped as one that will not open.

What happens to the newest snapshot going missing, a snapshot that will
not open, a frame that will not decode, the kinds left out, and a stop
is on the page.

Attachments are decrypted into the blob CAS once: one an earlier
snapshot already stored is not decrypted again. A snapshot holds an
attachment without its bytes after a phone switch, since the new phone
has not downloaded what the old one had, and when an old snapshot's
file is gone from the shared tree; the bytes an earlier one stored are
kept, and nothing is reported missing. The bytes are named by the
attachment's edge row, never by the message's payload.
