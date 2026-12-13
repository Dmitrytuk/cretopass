use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use super::FileHandlingError;
use super::atomic;
use super::cancel::CancelToken;
use super::error::SerdeContext;
use super::passphrase::Passphrase;
use crate::crypt;
use crate::theming::texts;
use crate::tree::node::Node;

/// The maximum size (in bytes) of a vault or import the gateway will read.
pub(crate) const MAX_FILE_SIZE: u64 = 50 * 1024 * 1024;
/// The maximum size (in bytes) of a plain file [`read_file`] will read.
///
/// The only such file is `config.pwd`, which the app itself writes as a few
/// hundred bytes; the cap is a generous backstop so a corrupt or hostile file
/// cannot pull the whole thing into memory.
pub(crate) const MAX_CONFIG_SIZE: u64 = 1024 * 1024;
/// The age file-format magic header every encrypted vault begins with.
const AGE_MAGIC: &[u8; 11] = b"age-encrypt";
/// Mode (Unix) directories the gateway creates are given: owner only.
#[cfg(unix)]
const SECRET_DIR_MODE: u32 = 0o700;

/// A single entry in a directory listing.
#[derive(Debug, Clone)]
pub struct FileEntry {
    /// The entry's file name (lossy for a non-UTF-8 name).
    pub name: String,
    /// The entry's full path.
    pub path: PathBuf,
    /// Whether the entry is a directory.
    pub is_dir: bool,
    /// Whether the entry's name ends with `.age` (case-insensitive).
    ///
    /// A display-only hint (see [`looks_like_vault`]): listing never opens the
    /// file, so browsing a directory of cloud-sync placeholders triggers no
    /// hydration. See [ADR 0024](../../docs/adr/0024-browsing-never-reads-file-contents.md).
    pub looks_like_vault: bool,
}

// ── JSON helpers ──

/// Serialises `node` to pretty-printed JSON.
///
/// The result holds every secret in the tree in the clear. It is returned in a
/// [`Zeroizing`] so the plaintext is wiped when the caller drops it, rather than
/// trusting every call site to remember.
///
/// # Errors
///
/// Returns a [`serde_json::Error`] when `node` cannot be serialised.
pub fn node_to_json(node: &Node) -> Result<Zeroizing<String>, serde_json::Error> {
    serde_json::to_string_pretty(node).map(Zeroizing::new)
}

/// Parses `json` into a [`Node`], migrating a legacy top-level `description`.
///
/// # Errors
///
/// Returns a [`serde_json::Error`] when `json` is not a valid node.
pub fn json_to_node(json: &str) -> Result<Node, serde_json::Error> {
    serde_json::from_str(json)
}

// ── Raw I/O ──

/// Reads `path` into memory, bounded by a one-mebibyte cap, refusing to follow
/// a symlink.
///
/// The only file this reads is `config.pwd`, which the app writes itself, so the
/// cap is a backstop rather than a working limit: a config larger than it is
/// rejected and the caller falls back to defaults.
///
/// # Errors
///
/// Returns [`FileHandlingError::FileTooLarge`] when the file exceeds the cap,
/// and [`FileHandlingError::Io`] when `path` cannot be read, is a symlink
/// (Unix), or is not a regular file.
pub fn read_file(path: impl AsRef<Path>) -> Result<Vec<u8>, FileHandlingError> {
    read_capped(path.as_ref(), MAX_CONFIG_SIZE)
}

/// Reads at most `max` bytes of `path`, failing when the file is larger.
///
/// The metadata length is checked first so an obviously oversized file is
/// rejected before it is touched, but the real bound is the `take(max + 1)`
/// read: a file can grow (or be swapped for a stream) between the two, and the
/// recheck catches that. Returns [`FileHandlingError::FileTooLarge`] either way
/// and [`FileHandlingError::Io`] when `path` cannot be opened or read.
pub(crate) fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, FileHandlingError> {
    let file = atomic::open_for_read(path).map_err(FileHandlingError::Io)?;
    let meta = file.metadata().map_err(FileHandlingError::Io)?;
    if meta.len() > max {
        return Err(FileHandlingError::FileTooLarge {
            size: meta.len(),
            max,
        });
    }

    let mut data = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut data)
        .map_err(FileHandlingError::Io)?;

    if data.len() as u64 > max {
        return Err(FileHandlingError::FileTooLarge {
            size: data.len() as u64,
            max,
        });
    }

    Ok(data)
}

/// Writes `data` to `path` atomically.
///
/// Every write goes through the same exclusive temp file + `fsync` + rename
/// path as a vault save, so a crash mid-write can never leave a truncated file.
/// When `path` already exists as a regular file its mode is preserved; a file
/// this creates is owner-only on Unix.
///
/// # Errors
///
/// Returns [`FileHandlingError::PathNotWritable`] when the temp file cannot be
/// created beside `path`, and [`FileHandlingError::Io`] when it cannot be
/// written, `fsync`ed or renamed.
pub fn write_file(path: impl AsRef<Path>, data: &[u8]) -> Result<(), FileHandlingError> {
    atomic::write_atomic(path.as_ref(), data).map_err(FileHandlingError::from)
}

// ── Encrypted file operations ──

/// Validates and reads an age-encrypted file.  Returns the full bytes.
///
/// # Errors
///
/// Returns [`FileHandlingError::FileTooLarge`] when the file exceeds the shared
/// size cap, [`FileHandlingError::FileTooSmall`] when it is shorter than the
/// magic header, [`FileHandlingError::NotAnAgeFile`] when the header does not
/// match, and [`FileHandlingError::Io`] when the file cannot be opened or read.
pub fn validate_encrypted_file(path: impl AsRef<Path>) -> Result<Vec<u8>, FileHandlingError> {
    let data = read_capped(path.as_ref(), MAX_FILE_SIZE)?;

    if data.len() < AGE_MAGIC.len() {
        return Err(FileHandlingError::FileTooSmall);
    }

    if !data.starts_with(AGE_MAGIC) {
        return Err(FileHandlingError::NotAnAgeFile);
    }

    Ok(data)
}

/// Decrypts age-encrypted bytes with a passphrase and deserialises into a Node.
///
/// # Errors
///
/// Returns [`FileHandlingError::InvalidPassphraseEncoding`] when `passphrase`
/// is not UTF-8, [`FileHandlingError::Crypt`] when decryption fails and
/// [`FileHandlingError::Serde`] when the plaintext is not a Node.
pub fn decrypt_to_node<'a>(
    data: &[u8],
    passphrase: impl Into<Passphrase<'a>>,
) -> Result<Node, FileHandlingError> {
    // Keep the decrypted plaintext zeroized when it is dropped.
    let json = Zeroizing::new(crypt::decrypt(data, passphrase.into().as_utf8()?)?);
    json_to_node(&json).map_err(|source| FileHandlingError::Serde {
        context: SerdeContext::Load,
        source,
    })
}

/// Serialises `node` to JSON (zeroizing the plaintext buffer afterwards) and
/// encrypts it with `passphrase`.
fn encrypt_node(node: &Node, passphrase: &str) -> Result<Vec<u8>, FileHandlingError> {
    let json = node_to_json(node).map_err(|source| FileHandlingError::Serde {
        context: SerdeContext::Save,
        source,
    })?;
    Ok(crypt::encrypt(&json, passphrase)?)
}

/// Saves a Node tree to an age-encrypted file with an atomic write.
///
/// The new ciphertext is written to a temporary file in the same directory,
/// flushed and `sync`ed, then atomically renamed over the target path, and the
/// containing directory is `sync`ed, so a crash mid-write never leaves a
/// truncated or corrupt vault. The temp file is created exclusively (never
/// following a planted symlink) at mode `0o600`; when the target already
/// exists its previous mode is preserved.
///
/// # Errors
///
/// Returns [`FileHandlingError::InvalidPassphraseEncoding`] when `passphrase`
/// is not UTF-8, [`FileHandlingError::Serde`] when `root` cannot be
/// serialised, [`FileHandlingError::Crypt`] when encryption fails, and
/// [`FileHandlingError::Io`] when the temp file cannot be written or renamed.
pub fn save_tree<'a>(
    root: &Node,
    path: impl AsRef<Path>,
    passphrase: impl Into<Passphrase<'a>>,
) -> Result<(), FileHandlingError> {
    save_tree_cancellable(root, path.as_ref(), passphrase.into(), None)
}

/// [`save_tree`], giving up before the commit when `cancel` is set.
///
/// Used by the autosave worker: a force-quit signals `cancel` while a save is
/// stalled, and the write must then leave whatever is at `path` alone rather
/// than replace a newer file.
///
/// # Errors
///
/// As [`save_tree`], plus [`FileHandlingError::WriteAbandoned`] when `cancel`
/// was set by the time the rename would have happened.
pub(crate) fn save_tree_guarded<'a>(
    root: &Node,
    path: impl AsRef<Path>,
    passphrase: impl Into<Passphrase<'a>>,
    cancel: &CancelToken,
) -> Result<(), FileHandlingError> {
    save_tree_cancellable(root, path.as_ref(), passphrase.into(), Some(cancel))
}

fn save_tree_cancellable(
    root: &Node,
    path: &Path,
    passphrase: Passphrase<'_>,
    cancel: Option<&CancelToken>,
) -> Result<(), FileHandlingError> {
    // The vault-wide invariant (ADR 0028): no two nodes share an id. Every save of
    // an existing tree — autosave, import, re-key — funnels through this function,
    // so one debug-only assertion covers them all and fails before anything is
    // encrypted or written. `create_secret_file` writes a single fresh root, which
    // cannot hold a duplicate. Release builds pay nothing; a duplicate that slips
    // through would self-heal on the next open.
    debug_assert!(
        root.ids_are_unique(),
        "a committed tree must have unique node ids (ADR 0028)"
    );

    let encrypted = encrypt_node(root, passphrase.as_utf8()?)?;

    atomic::write_atomic_cancellable(path, &encrypted, cancel).map_err(FileHandlingError::from)
}

/// Creates a new encrypted secret file at `path` with a "Secrets" root node.
///
/// The file is created by a single no-clobber rename, so an existing file (or a
/// symlink) is never overwritten, no pre-existing vault can be destroyed, and a
/// crash at any point leaves either the previous file or nothing — never a
/// zero-byte placeholder.
///
/// # Errors
///
/// Returns [`FileHandlingError::PathNotWritable`] when `path` cannot be
/// created (for example a missing parent directory),
/// [`FileHandlingError::AlreadyExists`] when it already exists, and
/// [`FileHandlingError::InvalidPassphraseEncoding`] when `passphrase` is not
/// UTF-8. Encryption and serialisation failures surface as
/// [`FileHandlingError::Crypt`] / [`FileHandlingError::Serde`].
pub fn create_secret_file<'a>(
    path: impl AsRef<Path>,
    passphrase: impl Into<Passphrase<'a>>,
) -> Result<Node, FileHandlingError> {
    let path = path.as_ref();
    let node = Node::new(texts::DEFAULT_ROOT_NAME);
    let data = encrypt_node(&node, passphrase.into().as_utf8()?)?;

    // `write_atomic_new` has already classified its failure (encryption has
    // succeeded): an occupied target is `AlreadyExists`; a temp file that could
    // not be created beside it — a missing parent, no permission, a read-only
    // or full filesystem — is `NotWritable`; anything else (the rename itself
    // failing) stays `Io`. Each composes into the facade error unchanged.
    atomic::write_atomic_new(path, &data).map_err(FileHandlingError::from)?;

    Ok(node)
}

// ── Filesystem operations ──

/// Lists all visible entries in `path`, sorted directories-first then
/// alphabetically.  Hidden (dot-prefixed) entries are skipped.
///
/// No file contents are read: each entry's [`FileEntry::looks_like_vault`] is a
/// name-only hint. Opening every file just to sniff its header hydrates cloud
/// placeholders (and can raise an OS consent dialog), so browsing must not.
pub fn list_dir(path: impl AsRef<Path>) -> Result<Vec<FileEntry>, FileHandlingError> {
    list_dir_impl(path.as_ref(), false)
}

/// Lists all entries in `path`, including hidden (dot-prefixed) entries,
/// sorted directories-first then alphabetically.
///
/// No file contents are read (see [`list_dir`]).
pub fn list_dir_including_hidden(
    path: impl AsRef<Path>,
) -> Result<Vec<FileEntry>, FileHandlingError> {
    list_dir_impl(path.as_ref(), true)
}

fn list_dir_impl(path: &Path, include_hidden: bool) -> Result<Vec<FileEntry>, FileHandlingError> {
    let mut entries: Vec<FileEntry> = Vec::new();

    let read_dir = fs::read_dir(path)?;

    for entry in read_dir {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }

        let path = entry.path();
        // Only `file_type` is consulted (a metadata read the OS serves from
        // local cache for a cloud placeholder); the file is never opened.
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);

        entries.push(FileEntry {
            looks_like_vault: looks_like_vault(&path),
            name,
            path,
            is_dir,
        });
    }

    // Directories first (false sorts before true), then case-insensitively by
    // name, computing each lowercased key once.
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));

    Ok(entries)
}

/// Returns `true` when `path`'s file name ends with `.age`, ignoring case.
///
/// A display-only hint: it inspects the path string and never opens the file,
/// so the File Browser can mark a row without hydrating a cloud placeholder
/// (see [ADR 0024](../../docs/adr/0024-browsing-never-reads-file-contents.md)).
/// It is deliberately a hint, not proof: a `.age` file with foreign contents is
/// marked, and a vault stored without the extension is not.
pub fn looks_like_vault(path: impl AsRef<Path>) -> bool {
    path.as_ref()
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("age"))
}

/// Returns `true` if the file starts with the age-encryption magic header.
///
/// Unlike [`looks_like_vault`], this opens the file, so it hydrates a cloud
/// placeholder. It is for callers that genuinely need the content — tests that
/// must prove a written file really is age-encrypted — never for a directory
/// listing (see ADR 0007).
#[cfg(test)]
pub fn is_age_file(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    if !path.is_file() {
        return false;
    }
    scan_age_header(path)
}

#[cfg(test)]
fn scan_age_header(path: &Path) -> bool {
    let mut file = match atomic::open_for_read(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut header = [0u8; AGE_MAGIC.len()];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    &header == AGE_MAGIC
}

/// Creates `path` and any missing parents, for directories the user asked to
/// create (for example the File Browser's "New Folder").
///
/// # Errors
///
/// Returns [`FileHandlingError::Io`] when a directory cannot be created.
pub fn create_dir(path: impl AsRef<Path>) -> Result<(), FileHandlingError> {
    fs::create_dir_all(path.as_ref()).map_err(FileHandlingError::Io)
}

/// Creates `path` and any missing parents with owner-only permissions on Unix,
/// for directories that hold secrets (share bundles, the config directory).
///
/// # Errors
///
/// Returns [`FileHandlingError::Io`] when a directory cannot be created.
pub(crate) fn create_private_dir(path: impl AsRef<Path>) -> Result<(), FileHandlingError> {
    let path = path.as_ref();
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(SECRET_DIR_MODE);
    }
    builder.create(path).map_err(FileHandlingError::Io)
}

/// Deletes the file at `path`.
///
/// # Errors
///
/// Returns [`FileHandlingError::Io`] when `path` cannot be removed.
pub fn delete_file(path: impl AsRef<Path>) -> Result<(), FileHandlingError> {
    fs::remove_file(path.as_ref())?;
    Ok(())
}

/// Renames `from` to `to`, replacing `to` if it exists.
///
/// # Errors
///
/// Returns [`FileHandlingError::Io`] when the rename fails.
pub fn rename_file(from: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<(), FileHandlingError> {
    fs::rename(from.as_ref(), to.as_ref())?;
    Ok(())
}

/// Checks whether a path is writable by creating and removing an exclusive
/// temp file in its directory (never following a planted symlink).
///
/// # Errors
///
/// Returns [`FileHandlingError::PathNotWritable`] when no temp file can be
/// created beside `path`.
pub fn probe_path_writable(path: impl AsRef<Path>) -> Result<(), FileHandlingError> {
    let path = path.as_ref();
    atomic::probe_writable(path).map_err(|_| FileHandlingError::PathNotWritable(path.to_path_buf()))
}

/// Returns `true` when `path` is a directory with no entries at all, including
/// hidden ones (dot-prefixed).
///
/// # Errors
///
/// Returns [`FileHandlingError::Io`] when the directory cannot be read.
pub fn is_dir_empty(path: impl AsRef<Path>) -> Result<bool, FileHandlingError> {
    let mut entries = fs::read_dir(path.as_ref())?;
    Ok(entries.next().is_none())
}

// ── Tests ──

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::FileHandlingError;
    use super::*;
    use crate::crypt::CryptError;
    use crate::tree::node::{ExtraField, FieldType};

    // ── JSON roundtrip tests (original) ──

    #[test]
    fn test_json_roundtrip() {
        let mut node = Node::with_children("Root", vec![Node::new("Child1"), Node::new("Child2")]);
        node.extra_fields = vec![ExtraField::description("description")];
        let json = node_to_json(&node).unwrap();
        let decoded: Node = json_to_node(&json).unwrap();
        assert_eq!(node.id, decoded.id);
        assert_eq!(node.name, decoded.name);
        assert_eq!(node.extra_fields.len(), decoded.extra_fields.len());
        assert_eq!(node.extra_fields[0].value, decoded.extra_fields[0].value);
        assert_eq!(node.children.len(), decoded.children.len());
    }

    #[test]
    fn test_json_roundtrip_empty() {
        let node = Node::new("");
        let json = node_to_json(&node).unwrap();
        let decoded: Node = json_to_node(&json).unwrap();
        assert_eq!(node.id, decoded.id);
        assert_eq!(node.name, decoded.name);
        assert!(decoded.children.is_empty());
        assert!(decoded.extra_fields.is_empty());
    }

    #[test]
    fn test_json_roundtrip_migrates_legacy_description() {
        // A vault written before the description became an extra field.
        let json = r#"{"id":"00000000-0000-0000-0000-000000000000",
            "name":"Legacy","description":"old desc","extra_fields":[],"children":[]}"#;
        let decoded: Node = json_to_node(json).unwrap();
        assert_eq!(decoded.extra_fields.len(), 1);
        assert_eq!(decoded.extra_fields[0].value, "old desc");
        // Saving again drops the legacy key entirely.
        let reencoded = node_to_json(&decoded).unwrap();
        assert!(!reencoded.contains("\"description\""));
    }

    #[test]
    fn test_json_roundtrip_with_extra() {
        let mut node = Node::new("Entry");
        node.extra_fields = vec![
            ExtraField::description("Login credentials"),
            ExtraField {
                field_type: FieldType::Login,
                value: "admin".to_string(),
            },
            ExtraField {
                field_type: FieldType::Password,
                value: "secret123".to_string(),
            },
            ExtraField {
                field_type: FieldType::Custom("Note".to_string()),
                value: "important".to_string(),
            },
        ];
        let json = node_to_json(&node).unwrap();
        let decoded: Node = json_to_node(&json).unwrap();
        assert_eq!(node.extra_fields.len(), decoded.extra_fields.len());
        for (a, b) in node.extra_fields.iter().zip(decoded.extra_fields.iter()) {
            assert_eq!(a.value, b.value);
            match (&a.field_type, &b.field_type) {
                (FieldType::Login, FieldType::Login) => {}
                (FieldType::Password, FieldType::Password) => {}
                (FieldType::Custom(an), FieldType::Custom(bn)) => assert_eq!(an, bn),
                _ => panic!("field type mismatch"),
            }
        }
    }

    #[test]
    fn test_json_roundtrip_nested() {
        let node = Node::with_children(
            "Root",
            vec![
                Node::with_children("Category", vec![Node::new("Item1"), Node::new("Item2")]),
                Node::new("Sibling"),
            ],
        );
        let json = node_to_json(&node).unwrap();
        let decoded: Node = json_to_node(&json).unwrap();
        assert_eq!(node.id, decoded.id);
        assert_eq!(node.children.len(), decoded.children.len());
        let cat = &decoded.children[0];
        assert_eq!(cat.children.len(), 2);
    }

    #[test]
    fn test_invalid_json() {
        let result = json_to_node("this is not valid json");
        assert!(result.is_err());

        let result = json_to_node(r#"{"name": "incomplete"}"#);
        assert!(result.is_err());
    }

    // ── Encrypted file tests ──

    fn create_test_encrypted_file(path: &str, passphrase: &str, node: &Node) {
        let json = node_to_json(node).unwrap();
        let encrypted = crypt::encrypt(&json, passphrase).unwrap();
        fs::write(path, &encrypted).unwrap();
    }

    /// The panic hook is process-wide, so the test that swaps it must not run
    /// beside another test whose genuine panic it would swallow.
    static PANIC_HOOK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The write chokepoint — every save, whatever the caller — must reject a
    /// duplicate-id root in debug builds, before anything is encrypted or
    /// written. This is the invariant's only backstop (ADR 0028).
    #[test]
    #[cfg(debug_assertions)]
    fn save_tree_asserts_unique_node_ids_before_writing() {
        let _hook_guard = PANIC_HOOK_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dup.age");

        let mut root = Node::new("Root");
        let mut twin = Node::new("Twin");
        twin.id = root.id;
        root.add_child(twin);

        // The assertion panics by design; silence the default hook so the
        // expected panic does not print a trace into every test run.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let outcome =
            std::panic::catch_unwind(|| save_tree_cancellable(&root, &path, "pw".into(), None));
        std::panic::set_hook(previous);

        let payload = outcome.expect_err("a duplicate-id root must trip the assertion");
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("unique node ids"),
            "unexpected panic: {message}"
        );
        assert!(
            !path.exists(),
            "the assertion must fire before anything is written"
        );
    }

    #[test]
    fn test_validate_rejects_large_file() {
        let path = format!("/tmp/test_large_{}.bin", uuid::Uuid::new_v4());
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_SIZE + 1).unwrap();
        drop(file);

        let result = validate_encrypted_file(&path);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            FileHandlingError::FileTooLarge { .. }
        ));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_validate_rejects_non_age_file() {
        let path = format!("/tmp/test_not_age_{}.txt", uuid::Uuid::new_v4());
        fs::write(&path, b"this is not an age file").unwrap();

        let result = validate_encrypted_file(&path);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            FileHandlingError::NotAnAgeFile
        ));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_validate_accepts_valid_file() {
        let path = format!("/tmp/test_valid_{}.age", uuid::Uuid::new_v4());
        let node = Node::new("Test");
        create_test_encrypted_file(&path, "test-pass", &node);

        let result = validate_encrypted_file(&path);
        assert!(result.is_ok());
        assert!(result.unwrap().starts_with(b"age-encrypt"));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_validate_rejects_too_small() {
        let path = format!("/tmp/test_tiny_{}.bin", uuid::Uuid::new_v4());
        fs::write(&path, b"tiny").unwrap();

        let result = validate_encrypted_file(&path);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            FileHandlingError::FileTooSmall
        ));

        // The read length is authoritative, so an empty file is "too small"
        // too, whatever the metadata says.
        fs::write(&path, b"").unwrap();
        assert!(matches!(
            validate_encrypted_file(&path).unwrap_err(),
            FileHandlingError::FileTooSmall
        ));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_decrypt_to_node_roundtrip() {
        let path = format!("/tmp/test_decrypt_{}.age", uuid::Uuid::new_v4());
        let original = Node::with_children("Root", vec![Node::new("Child1")]);
        create_test_encrypted_file(&path, "my-pass", &original);

        let data = fs::read(&path).unwrap();
        let decoded = decrypt_to_node(&data, "my-pass").unwrap();

        assert_eq!(original.id, decoded.id);
        assert_eq!(original.name, decoded.name);
        assert_eq!(original.children.len(), decoded.children.len());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn decrypt_loads_duplicate_ids_verbatim_and_heal_repairs_them() {
        let path = format!("/tmp/test_dup_ids_{}.age", uuid::Uuid::new_v4());
        let mut root = Node::new("Root");
        let root_id = root.id;
        let mut twin = Node::new("Twin");
        twin.id = root_id; // a duplicate identity already in the file
        root.add_child(twin);
        create_test_encrypted_file(&path, "pw", &root);

        let data = fs::read(&path).unwrap();
        let mut loaded = decrypt_to_node(&data, "pw").unwrap();
        // The gateway is pure I/O: it loads the duplicates, it does not heal.
        assert!(!loaded.ids_are_unique());

        // Healing is keep-first: the root keeps its id, the twin is reminted.
        assert_eq!(loaded.remint_duplicate_ids(), 1);
        assert!(loaded.ids_are_unique());
        assert_eq!(loaded.id, root_id);
        assert_ne!(loaded.children[0].id, root_id);
        assert_eq!(loaded.children[0].name, "Twin");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_decrypt_to_node_wrong_passphrase() {
        let path = format!("/tmp/test_bad_pass_{}.age", uuid::Uuid::new_v4());
        let node = Node::new("Test");
        create_test_encrypted_file(&path, "correct-pass", &node);

        let data = fs::read(&path).unwrap();
        let result = decrypt_to_node(&data, "wrong-pass");
        assert!(matches!(
            result,
            Err(FileHandlingError::Crypt(CryptError::WrongPassphrase))
        ));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_decrypt_to_node_with_invalid_json_payload() {
        let path = format!("/tmp/test_bad_json_{}.age", uuid::Uuid::new_v4());
        // Encrypt bytes that decrypt fine but do not parse as a Node.
        let encrypted = crypt::encrypt("not a node", "my-pass").unwrap();
        fs::write(&path, &encrypted).unwrap();

        let data = fs::read(&path).unwrap();
        let result = decrypt_to_node(&data, "my-pass");
        assert!(matches!(
            result,
            Err(FileHandlingError::Serde {
                context: SerdeContext::Load,
                ..
            })
        ));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_save_tree_writes_over_the_previous_file() {
        let path = format!("/tmp/test_save_{}.age", uuid::Uuid::new_v4());
        let passphrase = b"save-test-pass";
        let passphrase_str = "save-test-pass";

        let initial = Node::new("Initial");
        create_test_encrypted_file(&path, passphrase_str, &initial);

        let mutated = Node::with_children("Updated Root", vec![Node::new("New Child")]);
        save_tree(&mutated, &path, passphrase).unwrap();

        // The atomic save leaves no transient artifact behind.
        assert!(fs::metadata(format!("{path}.bak")).is_err());

        let data = fs::read(&path).unwrap();
        let decoded = decrypt_to_node(&data, passphrase_str).unwrap();
        assert_eq!(decoded.name, "Updated Root");
        assert_eq!(decoded.children.len(), 1);
        assert_eq!(decoded.children[0].name, "New Child");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_save_tree_with_extra_fields() {
        let path = format!("/tmp/test_save_extra_{}.age", uuid::Uuid::new_v4());
        let passphrase = b"extra-test";
        let passphrase_str = "extra-test";

        let mut node = Node::new("Entry");
        node.extra_fields = vec![
            ExtraField::description("has extra fields"),
            ExtraField {
                field_type: FieldType::Login,
                value: "admin".to_string(),
            },
            ExtraField {
                field_type: FieldType::Password,
                value: "secret".to_string(),
            },
        ];

        save_tree(&node, &path, passphrase).unwrap();

        let data = fs::read(&path).unwrap();
        let decoded = decrypt_to_node(&data, passphrase_str).unwrap();
        assert_eq!(decoded.extra_fields.len(), 3);
        assert_eq!(decoded.extra_fields[1].value, "admin");

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_save_tree_creates_a_new_file() {
        let path = format!("/tmp/test_no_backup_{}.age", uuid::Uuid::new_v4());
        let _ = fs::remove_file(&path);

        let node = Node::new("New");
        save_tree(&node, &path, b"pass").unwrap();

        assert!(fs::metadata(&path).is_ok());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_create_secret_file_ok() {
        let path = format!("/tmp/test_create_ok_{}.age", uuid::Uuid::new_v4());
        let _ = fs::remove_file(&path);

        let node = create_secret_file(&path, "test-pass").unwrap();

        assert_eq!(node.name, "Secrets");
        assert!(node.children.is_empty());

        assert!(fs::metadata(&path).is_ok());
        let data = fs::read(&path).unwrap();
        assert!(data.starts_with(b"age-encrypt"));

        let json = crypt::decrypt(&data, "test-pass").unwrap();
        let decoded: Node = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.name, "Secrets");
        assert!(decoded.children.is_empty());
        assert_eq!(node.id, decoded.id);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_create_secret_file_invalid_path() {
        let path = "/nonexistent_dir_12345/test.age".to_string();
        let result = create_secret_file(&path, "pass");
        assert!(matches!(result, Err(FileHandlingError::PathNotWritable(_))));
    }

    #[test]
    fn create_secret_file_refuses_to_overwrite_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let path = path.to_string_lossy().to_string();

        let node = create_secret_file(&path, "pw").unwrap();
        assert_eq!(node.name, "Secrets");

        let result = create_secret_file(&path, "other");

        assert!(
            matches!(result, Err(FileHandlingError::AlreadyExists { .. })),
            "a second create must refuse to clobber the first"
        );
        // The vault it refused to clobber still opens with its password.
        let data = validate_encrypted_file(&path).unwrap();
        assert!(decrypt_to_node(&data, "pw").is_ok());
    }

    #[test]
    fn create_secret_file_refuses_to_follow_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"do not touch").unwrap();
        let link = dir.path().join("vault.age");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&victim, &link).unwrap();

            let result = create_secret_file(&link, "pw");

            assert!(result.is_err(), "a planted symlink is not a free name");
            assert_eq!(fs::read(&victim).unwrap(), b"do not touch");
        }
        #[cfg(not(unix))]
        let _ = (victim, link);
    }

    #[test]
    fn save_tree_ignores_a_predictable_temp_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("vault.age");
        let target_str = target.to_string_lossy().to_string();
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"do not touch").unwrap();

        // The old code wrote to `.{name}.tmp`; a planted symlink there was
        // followed and truncated the link's target.
        #[cfg(unix)]
        {
            let old_temp = dir.path().join(".vault.age.tmp");
            std::os::unix::fs::symlink(&victim, &old_temp).unwrap();
        }

        save_tree(&Node::new("Root"), &target_str, b"pw").unwrap();

        assert_eq!(fs::read(&victim).unwrap(), b"do not touch");
        let data = validate_encrypted_file(&target_str).unwrap();
        assert!(decrypt_to_node(&data, "pw").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_created_vault_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        create_secret_file(&path, "pw").unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode,
            atomic::SECRET_FILE_MODE,
            "the vault must be owner-only"
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_tree_preserves_the_existing_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let path_str = path.to_string_lossy().to_string();

        save_tree(&Node::new("First"), &path_str, b"pw").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();

        save_tree(&Node::new("Second"), &path_str, b"pw").unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "a replacement keeps the file's mode");
    }

    #[cfg(unix)]
    #[test]
    fn a_created_private_directory_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b");
        create_private_dir(&nested).unwrap();

        let mode = fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, SECRET_DIR_MODE, "the directory must be owner-only");
    }

    #[cfg(unix)]
    #[test]
    fn save_tree_does_not_inherit_a_link_targets_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        fs::write(&victim, b"victim").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o666)).unwrap();
        let link = dir.path().join("vault.age");
        std::os::unix::fs::symlink(&victim, &link).unwrap();

        save_tree(&Node::new("Root"), &link, b"pw").unwrap();

        // The vault replaces the link, so its mode must be owner-only, never
        // the target's 0666.
        let mode = fs::metadata(&link).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, atomic::SECRET_FILE_MODE);
        assert_eq!(fs::read(&victim).unwrap(), b"victim");
    }

    #[test]
    fn validate_encrypted_file_errors_on_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.age");

        assert!(matches!(
            validate_encrypted_file(&missing),
            Err(FileHandlingError::Io(_))
        ));
    }

    // ── Filesystem operation tests ──

    #[test]
    fn is_dir_empty_is_true_for_an_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert!(is_dir_empty(dir.path()).unwrap());
    }

    #[test]
    fn is_dir_empty_counts_a_hidden_entry() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".hidden.txt"), b"hidden").unwrap();

        assert!(
            !is_dir_empty(dir.path()).unwrap(),
            "a dot-prefixed entry still makes the directory non-empty"
        );
    }

    #[test]
    fn is_dir_empty_errors_on_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");

        assert!(matches!(
            is_dir_empty(&missing),
            Err(FileHandlingError::Io(_))
        ));
    }

    #[test]
    fn test_list_dir_invalid_path() {
        let result = list_dir(Path::new("/nonexistent_dir_abc123"));
        assert!(result.is_err());
    }

    #[test]
    fn test_list_dir_non_empty() {
        let result = list_dir(Path::new("/tmp"));
        assert!(result.is_ok());
        let entries = result.unwrap();
        assert!(!entries.is_empty());
    }

    #[test]
    fn test_list_dir_dirs_first() {
        let result = list_dir(Path::new("/tmp"));
        assert!(result.is_ok());
        let entries = result.unwrap();
        let mut seen_file = false;
        for e in &entries {
            if !e.is_dir {
                seen_file = true;
            } else if seen_file {
                panic!("directory found after file — sort order broken");
            }
        }
    }

    #[test]
    fn test_list_dir_skips_hidden_by_default() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".hidden.txt"), b"hidden").unwrap();
        fs::write(dir.path().join("visible.txt"), b"visible").unwrap();
        fs::create_dir(dir.path().join(".hidden_dir")).unwrap();

        let entries = list_dir(dir.path()).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(!names.contains(&".hidden.txt"));
        assert!(!names.contains(&".hidden_dir"));
        assert!(names.contains(&"visible.txt"));
    }

    #[test]
    fn test_list_dir_including_hidden_shows_dot_entries() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".hidden.txt"), b"hidden").unwrap();
        fs::write(dir.path().join("visible.txt"), b"visible").unwrap();
        fs::create_dir(dir.path().join(".hidden_dir")).unwrap();

        let entries = list_dir_including_hidden(dir.path()).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&".hidden.txt"));
        assert!(names.contains(&".hidden_dir"));
        assert!(names.contains(&"visible.txt"));
        // Directories still sort before files.
        let first_file = entries.iter().position(|e| !e.is_dir).unwrap();
        assert!(entries[..first_file].iter().all(|e| e.is_dir));
    }

    #[test]
    fn test_list_dir_marks_a_dot_age_name_as_a_vault_hint() {
        let dir = tempfile::tempdir().unwrap();
        // Content is irrelevant to the hint: the `.age` name marks the row
        // without the file ever being opened.
        fs::write(dir.path().join(".secret.age"), b"not an age file").unwrap();
        fs::write(dir.path().join("notes.txt"), b"age-encrypt later").unwrap();

        let entries = list_dir_including_hidden(dir.path()).unwrap();
        let secret = entries.iter().find(|e| e.name == ".secret.age").unwrap();
        let notes = entries.iter().find(|e| e.name == "notes.txt").unwrap();

        assert!(secret.looks_like_vault);
        assert!(!notes.looks_like_vault);
    }

    #[test]
    fn looks_like_vault_is_a_case_insensitive_dot_age_hint() {
        assert!(looks_like_vault(Path::new("/tmp/vault.age")));
        assert!(looks_like_vault(Path::new("/tmp/vault.AGE")));
        assert!(looks_like_vault(Path::new("/tmp/vault.Age")));
        assert!(!looks_like_vault(Path::new("/tmp/vault.txt")));
        assert!(!looks_like_vault(Path::new("/tmp/vault")));
        // A backup suffix after `.age` is a different extension.
        assert!(!looks_like_vault(Path::new("/tmp/vault.age.bak")));
    }

    #[test]
    fn test_is_age_file_true() {
        let path = Path::new("/tmp/test_age_marker.age");
        let _ = fs::remove_file(path);
        let data = [AGE_MAGIC.as_slice(), &[0u8, 1, 2, 3]].concat();
        fs::write(path, &data).unwrap();
        assert!(is_age_file(path));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn test_is_age_file_false() {
        let path = Path::new("/tmp/test_not_age.txt");
        let _ = fs::remove_file(path);
        fs::write(path, b"hello world not age").unwrap();
        assert!(!is_age_file(path));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn test_is_age_file_too_small() {
        let path = Path::new("/tmp/test_tiny.txt");
        let _ = fs::remove_file(path);
        fs::write(path, b"tiny").unwrap();
        assert!(!is_age_file(path));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn test_is_age_file_nonexistent() {
        let path = Path::new("/tmp/does_not_exist_abc123.test");
        assert!(!is_age_file(path));
    }

    #[test]
    fn test_create_dir() {
        let path = Path::new("/tmp/test_create_dir_abc123");
        let _ = fs::remove_dir_all(path);
        create_dir(path).unwrap();
        assert!(path.is_dir());
        let _ = fs::remove_dir_all(path);
    }

    #[test]
    fn test_create_dir_nested() {
        let path = Path::new("/tmp/a/b/c/test_nested_dir_xyz");
        let _ = fs::remove_dir_all(Path::new("/tmp/a"));
        create_dir(path).unwrap();
        assert!(path.is_dir());
        let _ = fs::remove_dir_all(Path::new("/tmp/a"));
    }

    #[test]
    fn test_delete_file_ok() {
        let path = Path::new("/tmp/__test_delete_file__.tmp");
        let _ = fs::remove_file(path);
        fs::write(path, b"test").unwrap();
        assert!(path.exists());
        delete_file(path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn test_delete_file_nonexistent() {
        let path = Path::new("/tmp/__test_delete_nonexistent__.tmp");
        let _ = fs::remove_file(path);
        assert!(delete_file(path).is_err());
    }

    #[test]
    fn test_rename_file_ok() {
        let from = Path::new("/tmp/__test_rename_from__.tmp");
        let to = Path::new("/tmp/__test_rename_to__.tmp");
        let _ = fs::remove_file(from);
        let _ = fs::remove_file(to);
        fs::write(from, b"data").unwrap();
        rename_file(from, to).unwrap();
        assert!(!from.exists());
        assert!(to.exists());
        let _ = fs::remove_file(to);
    }

    #[test]
    fn test_rename_file_nonexistent_from() {
        let from = Path::new("/tmp/__test_rename_nonexistent__.tmp");
        let to = Path::new("/tmp/__test_rename_target__.tmp");
        let _ = fs::remove_file(from);
        let _ = fs::remove_file(to);
        assert!(rename_file(from, to).is_err());
    }

    #[test]
    fn create_secret_file_writes_an_openable_vault() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let path = path.to_string_lossy().to_string();

        let node = create_secret_file(&path, "test-passphrase").unwrap();

        assert_eq!(node.name, texts::DEFAULT_ROOT_NAME);
        let data = validate_encrypted_file(&path).unwrap();
        assert!(decrypt_to_node(&data, "test-passphrase").is_ok());
    }

    #[test]
    fn decrypt_to_node_opens_a_written_vault() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let path = path.to_string_lossy().to_string();

        create_test_encrypted_file(&path, "test-passphrase", &Node::new("Secrets"));

        let data = validate_encrypted_file(&path).expect("validation should succeed");
        let node = decrypt_to_node(&data, "test-passphrase").expect("decryption should succeed");

        assert_eq!(node.name, "Secrets");
    }

    #[test]
    fn save_tree_rejects_a_non_utf8_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let path = path.to_string_lossy().to_string();

        let result = save_tree(&Node::new("X"), &path, &[0xff, 0xfe]);

        assert!(matches!(
            result,
            Err(FileHandlingError::InvalidPassphraseEncoding)
        ));
        assert!(!Path::new(&path).exists());
    }

    #[test]
    fn a_failed_rename_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        // A directory at the target path makes `rename` fail.
        let target = dir.path().join("vault.age");
        fs::create_dir(&target).unwrap();

        let result = save_tree(&Node::new("X"), &target, b"pw");

        assert!(result.is_err());
        assert!(target.is_dir(), "the directory is untouched");
        let leftovers: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "no temp file may survive: {leftovers:?}"
        );
    }

    #[test]
    fn validate_rejects_a_file_one_byte_over_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_FILE_SIZE + 1).unwrap();
        drop(file);

        assert!(matches!(
            validate_encrypted_file(&path),
            Err(FileHandlingError::FileTooLarge { .. })
        ));
    }

    #[test]
    fn validate_accepts_a_file_exactly_at_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(AGE_MAGIC).unwrap();
        file.set_len(MAX_FILE_SIZE).unwrap();
        drop(file);

        let data = validate_encrypted_file(&path).unwrap();
        assert_eq!(data.len() as u64, MAX_FILE_SIZE);
    }

    #[test]
    fn probe_path_writable_accepts_a_writable_directory_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("vault.age");

        assert!(probe_path_writable(&target).is_ok());
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            0,
            "the probe must not leave its temp file behind"
        );
    }

    #[test]
    fn probe_path_writable_rejects_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing").join("vault.age");

        assert!(matches!(
            probe_path_writable(&missing),
            Err(FileHandlingError::PathNotWritable(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn list_dir_never_opens_file_contents() {
        use std::process::Command;
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        // A FIFO named `*.age`: opening it for reading blocks until a writer
        // appears, so a listing that scanned headers would hang the event-loop
        // thread. The name-only hint must answer `true` without opening it.
        let fifo = dir.path().join("pipe.age");
        let created = Command::new("mkfifo").arg(&fifo).status();
        if !matches!(created, Ok(status) if status.success()) {
            return; // `mkfifo` is unavailable here.
        }

        let (tx, rx) = mpsc::channel();
        let scan_dir = dir.path().to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(list_dir(&scan_dir));
        });

        let entries = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("list_dir must not open file contents")
            .unwrap();
        let entry = entries.iter().find(|e| e.name == "pipe.age").unwrap();
        assert!(
            entry.looks_like_vault,
            "the hint must come from the name, not from opening the file"
        );
    }

    #[test]
    fn read_file_and_write_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.bin");
        let path = path.to_string_lossy().to_string();

        write_file(&path, b"hello").unwrap();

        assert_eq!(read_file(&path).unwrap(), b"hello");
    }

    #[test]
    fn read_file_refuses_a_file_over_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.pwd");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_CONFIG_SIZE + 1).unwrap();
        drop(file);

        assert!(matches!(
            read_file(&path),
            Err(FileHandlingError::FileTooLarge { .. })
        ));
    }
}
