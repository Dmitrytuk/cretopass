# 0028 — Node id uniqueness: prevent on import, heal on load

A node's `id` is how the Tree addresses it (`find`, `find_mut`, cut/paste,
selection, the expanded set) and the key a future cross-client merge would match
on. Two nodes sharing one id make every such operation ambiguous: `find` returns
the first depth-first match, so "edit node X" can hit the wrong twin. The PWA
client (`cretopass-pwa`) treats duplicate ids as a hard unlock error; while
building its interop fixtures we found a local TUI test vault containing three
duplicate UUIDs (issue #7).

**Decision:** a vault never contains two nodes with the same id. The invariant
is enforced at the only two boundaries where ids enter a vault — **import** and
**load** — and asserted continuously in debug builds. This client **heals**
duplicate ids (repair and notify) rather than reject the file. The PWA still
rejects them; a tracked cross-repo change makes it heal the same way (see
Consequences).

## The two boundaries

Every in-app mutation already keeps ids unique: Add mints a fresh `Uuid::new_v4`,
cut/paste is move-style (`cut_buffer.take()`), and edit/rename/undo/redo never
touch `id`. No `Node::clone()` re-inserts into the live tree (clones go to disk
for autosave/export/share), and there is no copy-node or vault-merge feature.
That leaves exactly two entry points:

| Boundary | How ids arrive | Treatment |
|---|---|---|
| **Import** (JSON/XML/CSV interchange) | JSON carried the source tree's own ids verbatim; XML/CSV already remint | **Prevent:** remint *all* ids of the imported subtree (`Node::remint_all_ids`). Re-importing an export of the same vault — the path that produced the artifact — no longer carries the source ids into the vault. |
| **Load** (opening a vault or a share bundle, both via `decrypt_to_node`) | the file's ids are read verbatim | **Heal:** remint *only* the duplicates, keeping the first occurrence of each id (`Node::remint_duplicate_ids`), and notify. |

The treatments differ on purpose. Import brings an external tree into an existing
vault, so reminting everything is simplest, matches XML/CSV, and avoids carrying
the source ids into the vault. Load opens the vault's *own* tree, so the heal is surgical: a node that was
not duplicated keeps its identity (its addressing and future-merge key); only a
true duplicate is reminted. "First occurrence" is depth-first pre-order — the
same order `find` addresses nodes — so it is well defined.

## Where the heal lives

The I/O gateway (`decrypt_to_node`, [ADR 0001](../../src/file_handling/docs/adr/0001-io-gateway.md))
stays pure: it loads ids verbatim and does not repair. The heal is a property of
the Tree state machine, so the constructor enforces it: `TreeState::open` repairs
a loaded root and sets `modified` from the repair count, before the visible list,
the expanded set or any id lookup is derived from the ids. A caller cannot build
tree state from a loaded root and skip either half. `open_tree` — the single
funnel every Tree entry passes through (open file, open recent, open share
bundle, create, re-key) — adds only what the constructor cannot know (whether a
write target exists) and the sentence shown to the user. This still respects the
intent contract ([ADR 0021](../../src/vault/docs/adr/0021-home-intent-contract.md)):
the orchestrator performs the work, the modals stay pure.

The repair is a normal committed change: `modified` makes the existing autosave
([ADR 0010](0010-async-tree-autosave.md)) persist it even if the user makes no
edit of their own, and a single on-entry Alert explains it. A read-only open (no
path) heals in memory only, and its notice does not promise a save. The notice
speaks of "conflicting identities", never UUIDs — ids stay internal:

> Repaired {n} {entries} with conflicting identities. Your data is unchanged;
> saving is automatic.

## Asserted invariant

`Node::ids_are_unique()` is the shared pure check. A `debug_assert!` in
`save_tree_cancellable` — the one function every save of an existing tree goes
through, whether autosave, import or re-key — catches a duplicate from *any*
mutation path in debug/test builds, before anything is encrypted or written, so
a future in-app bug fails loudly instead of writing an ambiguous vault.
`create_secret_file` mints a single fresh root and writes through its own
no-clobber path, where a duplicate cannot exist. In release builds there is no
runtime check: the invariant rests on the two boundaries and on every mutation
keeping ids unique, and a slip would reach disk and be healed on the next open.

## Consequences

- `import_tree`'s contract is now "the returned tree always has fresh ids",
  whatever the format. The facade round-trip tests already ignored ids; JSON now
  matches the intent their comments stated.
- **Cross-repo:** a tracked `cretopass-pwa` change moves the PWA from rejecting
  duplicates (`DuplicateId`) to healing + notifying, and its
  `docs/interop-contract.md` must describe the shared heal behaviour. Once it
  lands, a file repaired and saved by either client is clean for the other and the
  invariant holds at rest; until then the PWA still rejects such a file.
- A force-quit discards the repair along with any other uncommitted change
  (consistent with "discard my changes"); a normal exit persists it.
- The repair counts as a change even when the file cannot be written (a read-only
  mount, a permissions error): exit then attempts the save, and on failure shows
  the existing retry/discard overlay. No data is lost either way — the file on
  disk is untouched and the next open heals it again.
- Import checks the fresh ids against each other but not against the ids already
  in the target vault; a cross-tree collision is left to v4 probability and, in
  debug builds, to the write-seam assertion. Passing the vault's ids into the
  remint would close that last probabilistic gap, and nothing currently needs it.

## Rejected alternatives

- *Reject duplicate ids on load (mirror the PWA's old behaviour).* Strict and
  consistent, but locks a user out of a legacy file with no recovery path in
  either client. Healing recovers the data and still guarantees the invariant.
- *Remint all ids on load.* Simpler, but destroys the identity of every node when
  opening a duplicate file, including nodes that were never duplicated.
- *Heal in the gateway `decrypt_to_node`.* Guarantees coverage for any
  decrypt, but mixes repair policy into the I/O layer and changes the gateway's
  contract and tests.
- *Heal in `open_tree` as a private helper only.* One call site enforces it today,
  but the invariant would stay a convention that a second `TreeState`
  constructor could miss, and the `modified` flag would sit with the caller
  rather than the repair.
- *Preserve import ids and reject on collision.* Keeps id identity through
  import, but turns a common, harmless action (re-importing your own export) into
  an error.