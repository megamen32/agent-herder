# ChatGPT foreign draft recovery

The first-send adapter captures the home composer before clearing it. A readable
foreign draft must have a successful private on-disk write and directory sync
before any clear or discard of that text. If saving fails, the send is definitely
not submitted, with reason \`chatgpt_foreign_draft_save_failed\`. The user can retry
after resolving the storage problem; the adapter does not knowingly clear the
original text. Existing separately confirmed discard of unreadable content or
attachments remains scoped to the captured snapshot.

A verified DOM readback is not a provider-side durable-save receipt. The adapter
therefore atomically renames the exact matching private recovery record to
\`foreign-restored-<key-hash>-<uuid>.json\` in the same data directory. It does not
replay archives. The warning \`chatgpt_foreign_draft_restore_unverified\` gives the
archive path. If recovery cannot safely restore the text, the active recovery
record remains and the adapter reports \`chatgpt_foreign_draft_restore_failed\`.
A new first-send cannot overwrite an unresolved earlier record.

Archives are mode 0600, bound to the original draft and browser identity, with
SHA-256 validation. Retention is intentional: until ChatGPT offers trustworthy
durable persistence evidence, a user can recover the text from the private JSON
file even if the restored editor subsequently disappears. No automatic archive
purge is introduced. An authorized owner may delete an archive after independently
confirming that its content is no longer needed. Do not copy draft text to logs.
The existing AHAP rejected/unknown and receipt-readback warning propagation gaps
are tracked in ROADMAP.md; the file remains available on disk.

Acceptance uses an isolated Chrome profile and about:blank, with no live ChatGPT
send or production service changes.
