# Anywhere account sync

Set up one machine, sign in to Forge Anywhere on the next, and your keys, skills, settings, MCP
servers and instructions follow you. It rides the existing end-to-end-encrypted Anywhere sync: no new
record kind and no service change.

Every category is a **per-device** switch under `[anywhere.account_sync]`, all off by default.

| Category | Syncs | Never syncs |
|---|---|---|
| `keys` | provider API keys, `brave`, `artificialanalysis`, the long-lived Claude token, static MCP secrets | env-var keys, `provider-oauth:*`, `mcp-oauth*`; only a "this login is in use" marker |
| `skills` | `skills/`, `commands/`, `agents/`, marketplaces and installed packs (re-installed from source) | skill-usage counts |
| `settings` | theme and palette, statusline widgets, notifications, default permission mode, permission rules, voice and telemetry prefs, `keybindings.json`, and which CLIs you use | anything with a path, command, host or endpoint: hooks, `statusline.command`, `lsp`, `terminal.shell`, `local.endpoint`, `tools.extra_roots` |
| `mcp` | `mcp.toml` servers. URL servers apply directly; stdio servers apply only where the command is on `PATH`, otherwise they show as skipped ("needs `npx`, not installed here") | servers that embed a credential inline: a connection string or token-shaped value in an env value, a secret-looking flag or argument (`--api-key`, `--token=`, `Authorization:`), a token in the URL path or query (`?api_key=`); held back and shown as skipped |
| `instructions` | the user-level `AGENTS.md` | `~/.claude/CLAUDE.md` |

## Using it

```
forge anywhere sync                 # status: items, pending, conflicts, skipped, sign-ins to redo
forge anywhere sync enable skills
forge anywhere sync enable keys     # asks first; --yes in scripts
forge anywhere sync disable mcp
forge anywhere sync now             # ask the running daemon for a cycle
```

The same switches are in `/config` (Anywhere sync group), the onboarding Anywhere step, the daemon
(`GET`/`PUT /api/anywhere/sync`, `POST /api/anywhere/sync/now`) and the apps. The statusline widget
`anywhere_sync` shows `sync ✓`, `sync 2↑` (changes waiting to upload) or `sync !` (a conflict or an
error), and hides itself when account sync is off.

## In the terminal: `/anywhere`

`/anywhere` (also in the command palette) opens the Forge Anywhere menu instead of printing a line:

- **Account and connection**: the account, connector state, this device, how many hosts are online,
  and whether `anywhere.sync` is on. When you are not signed in the first row is "Sign in to Forge
  Anywhere", which runs `forge anywhere setup` with the terminal handed over.
- **Sync across machines**: the five categories with an on/off switch, item count, pending changes,
  last sync, conflicts and skipped items with their reasons. Space or Enter toggles, `s` runs Sync now
  (it asks the running `forge serve` for a cycle), and a "Sign in again" list shows the rotating logins
  other devices use (`forge auth codex-oauth`, `forge mcp login <server>`); Enter runs the command.
- **Devices**: every enrolled device with last seen and enrolled date, this one marked. It is
  read-only: revoking needs the recovery phrase, so the menu shows `forge anywhere devices --revoke <id>`.
- **Open Recovery Center and approvals** opens the web page; it is a labelled row, not the default.

Keys: arrows or `j`/`k` move, Tab and Shift+Tab jump between sections, `r` refreshes, Esc closes.
Status refreshes every 3 seconds while the menu is open (the same builder as `forge anywhere sync`)
and the device list every 30 seconds.

Safety is the same as everywhere else. Turning `keys` on shows a confirmation that explains the second
vault key and that OAuth tokens never sync; it opens on Cancel, so Enter alone never turns it on, and
the desktop app shows the same confirmation. The switch can only be flipped at the machine itself: the bridge refuses it, and a remote or fleet channel cannot open `/anywhere` in the host terminal or type into it. Turning a category off says that
local data stays in place. No screen ever renders a secret value.

The statusline `anywhere_sync` badge now appears on its own while any category is on. `/statusline
toggle sync` hides it (`statusline.hide_sync_badge = true`) or brings it back; listing the widget
yourself works as before.

## How it works

- A reconcile pass runs in the 10-second sync loop after download and apply, only for categories
  enabled on this device. It compares each item's keyed content hash with the one recorded in
  `anywhere_account_sync_item`: a local change uploads, a local removal becomes a tombstone, an
  incoming newer record applies and its hash is recorded so it is never echoed back.
- Both sides changed: the newer edit wins (file mtime against the sender's `updated_at`; keys have no
  mtime, so the device holding them wins). The loser is recorded as a conflict, and a replaced file
  keeps a `<name>.conflict` copy.
- Items over 4 MB are skipped and reported. Values never appear in status output or logs.
- Record ids are `HMAC-SHA256(HKDF(data key, "forge-account-sync-id-v1"), "<category>/<item>")` using
  the oldest key epoch the device holds, so rotation does not rename records. Key values are sealed
  again under `HKDF(data key, "forge-vault-v1")`.

## A new device gets account items before chat history

The sync feed is one ordered list, and a device that joins replays it from cursor 0. On an account with
hundreds of thousands of history rows, the keys, skills, settings and MCP servers sit far down that
list and would arrive hours after the first message.

So while a device is far behind, an **account-first pass** runs next to the ordinary replay:

- It walks the feed's metadata (`GET /v1/sync/changes`, 500 entries per page, the service maximum) on
  its own persisted cursor. Every entry already names its `record_kind`, so only `user_setting`,
  `skill`, `command` and `agent` entries (the kinds in `Category::record_kinds`) are downloaded and
  staged. History objects are not downloaded by this pass.
- Staged records go through the same apply step and the same reconcile as always. The history cursor
  does not move; the replay still visits every entry later. A record staged twice is harmless: the
  second staging finds the revision already there (or re-stages it after pruning) and apply compares
  `(logical_clock, device)` against the materialized version, so an older revision replayed after a
  newer one is superseded and a tombstone is not undone by an older upsert.
- Each cycle splits its 20 s download budget: 10 s for this pass and 10 s for history. When the pass
  reaches the feed head the two cursors are merged in effect: it never runs again and history gets the
  whole budget. The pass only runs while at least one account-sync category is on.
- State lives in `anywhere_sync_account_pass`, a table in the base schema (no migration, `user_version`
  unchanged), so the previous release still opens the database and ignores it. Restarting at any point
  resumes at the persisted cursor.

**Uploads wait for the pass.** Until the pass has reached the head once, reconcile still applies
everything it downloads but uploads nothing and writes no tombstones. A device that has not seen the
account's records sees a local item as new and an item it never received as absent, so it could upload a
stale copy over a newer account record (clocks start at 1 for what it believes is a new record) or
tombstone something it simply has not downloaded. The held work is recomputed from the same state
afterwards, so nothing is lost. Uploads also wait while account records are staged but not yet applied.

A device that is already caught up when it upgrades (its history cursor is at the feed head) records
that on its first pass with a single one-entry request, never walks the feed and never pauses uploads. A
device in the middle of a replay starts the walk at its current history cursor, because everything before
it was replayed already.

`forge anywhere sync` prints `catching up: account items first (N checked)`
while the pass runs, and the `GET /api/anywhere/sync` document carries `catch_up: {checked, message}`
only during that time. The `/anywhere` terminal menu and the mobile and desktop apps do not show it yet.

## Safety

- Turning `keys` on needs a local action (terminal, `/config`, or a direct connection). The Anywhere
  bridge refuses both `PUT /api/anywhere/sync` for `keys` and `PUT /api/config` for
  `anywhere.account_sync.keys` with `403 direct_only`.
- Rotating logins never sync, because refresh tokens are single use. Other devices list a "Sign in to
  Codex" prompt (`forge auth codex-oauth`) instead.
- Revoking a device cannot recall ciphertext it already downloaded. Rotate synced keys at the
  provider; `forge anywhere devices --revoke` re-seals this device's keys under the new epoch and
  prints the labels to rotate.
- The Account Data Key epochs and device private keys moved from plaintext `state.json` into the
  secret store, migrated once on first sync and still read from the old layout until then. They are
  stored in the keyring and in the encrypted file, so a shell that cannot reach the keyring (SSH)
  reads the same keys. The stored copy names the device and key epoch it belongs to and is read past
  the process cache; a copy that does not match `state.json` stops the load with an error instead of
  being mixed in. If the secret store is unavailable they stay in the file with a warning.
- The vault seal on key values is a guardrail, not a boundary against enrolled devices: phones and
  controllers hold the Account Data Key the vault key derives from and download the key records
  (the app discards them unseen). See `protocol/anywhere-v1-threat-model.md`.
