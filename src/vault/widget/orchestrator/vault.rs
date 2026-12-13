//! Acting on the secret file: unlocking it, creating it, re-keying it, and
//! handing it to the Tree.
//!
//! Everything here works on the vault that is open (or about to be) and is reached
//! from [`super::execute`].

use std::io;

use ratatui::Terminal;
use ratatui::backend::Backend;
use zeroize::Zeroizing;

use crate::file_handling;
use crate::theming::Status;
use crate::theming::texts;
use crate::tree::app_tree::SaveTarget;
use crate::tree::node::Node;
use crate::vault::active_file::ActiveVaultState;
use crate::vault::utils;

use super::super::modal::{CreateSecretPrompt, UnlockPrompt};
use super::super::{HomeState, Modal, run_with_spinner};
use super::errors;
/// Re-encrypts the open secret file with the typed replacement master password.
///
/// Validation lives here, not in the prompt: the "current password" field is
/// checked against the open vault, which only this module holds. The order of the
/// three checks is the one users are used to — current password, then emptiness,
/// then a mismatched pair.
pub(super) fn change_master_password<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
    modal: Option<Modal>,
) -> io::Result<()> {
    let Some(Modal::ChangePassword(mut prompt)) = modal else {
        return Ok(());
    };

    let current_matches = prompt.current().as_bytes()
        == state
            .active_vault
            .as_ref()
            .map(|active| active.passphrase.as_slice())
            .unwrap_or(&[]);

    let error = if !current_matches {
        Some(texts::MSG_CURRENT_PW_INCORRECT.to_string())
    } else if prompt.new_password().is_empty() || prompt.confirmation().is_empty() {
        Some(texts::MSG_PW_EMPTY.to_string())
    } else if prompt.new_password() != prompt.confirmation() {
        Some(texts::MSG_PW_MISMATCH.to_string())
    } else {
        None
    };

    if let Some(message) = error {
        prompt.reject(message);
        state.modal = Some(Modal::ChangePassword(prompt));
        return Ok(());
    }

    let Some((path, node)) = state
        .active_vault
        .as_ref()
        .and_then(|active| Some((active.path.clone()?, active.node.clone()?)))
    else {
        return Ok(());
    };

    let new_password = Zeroizing::new(prompt.new_password().as_bytes().to_vec());
    let save_node = node.clone();
    let save_path = path.clone();
    let (outcome, new_password) = run_with_spinner(terminal, state, Status::Saving, move || {
        let outcome = file_handling::save_tree(&save_node, &save_path, &new_password);
        (outcome, new_password)
    })?;

    match outcome {
        Err(e) => {
            prompt.reject_and_clear(errors::message(&e));
            state.modal = Some(Modal::ChangePassword(prompt));
            Ok(())
        }
        Ok(()) => {
            state.active_vault.as_mut().unwrap().passphrase = new_password.clone();
            open_tree(state, terminal, node, Some(path), new_password)
        }
    }
}

/// The user picked where a new secret file should go: ask for its master password,
/// or report why it cannot be created there.
pub(super) fn choose_file_to_create(state: &mut HomeState, file_path: String) {
    if std::path::Path::new(&file_path).exists() {
        state.modal = Some(Modal::error(texts::MSG_FILE_EXISTS.to_string()));
    } else if file_handling::probe_path_writable(&file_path).is_ok() {
        state.modal = Some(Modal::CreateSecret(CreateSecretPrompt::new(file_path)));
    } else {
        state.modal = Some(Modal::error(texts::MSG_CANNOT_WRITE.to_string()));
    }
}

/// The user picked a file to open: ask for its master password, or report why it
/// is not a secret file.
pub(super) fn choose_file_to_open(state: &mut HomeState, file_path: String) {
    state.modal = Some(match file_handling::validate_encrypted_file(&file_path) {
        Ok(data) => Modal::Unlock(UnlockPrompt::new(file_path, data)),
        Err(e) => Modal::error(errors::message(&e)),
    });
}

/// Creates the file the create dialog was opened for and opens it in the Tree.
///
/// A failed write re-shows the dialog with the error, keeping the typed pair.
pub(super) fn create_secret<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
    modal: Option<Modal>,
) -> io::Result<()> {
    let Some(Modal::CreateSecret(mut prompt)) = modal else {
        return Ok(());
    };

    let file_path = prompt.file_path().to_string();
    let passphrase = prompt.typed();
    let (outcome, file_path, passphrase) =
        run_with_spinner(terminal, state, Status::Saving, move || {
            let outcome = file_handling::create_secret_file(&file_path, &passphrase);
            (outcome, file_path, passphrase)
        })?;

    match outcome {
        Err(e) => {
            prompt.reject(errors::message(&e));
            state.modal = Some(Modal::CreateSecret(prompt));
            Ok(())
        }
        Ok(node) => {
            let passphrase = Zeroizing::new(passphrase.as_bytes().to_vec());
            state.active_vault = Some(ActiveVaultState {
                path: Some(file_path.clone()),
                passphrase: passphrase.clone(),
                node: Some(node.clone()),
            });
            let _ = utils::push_recent_secret_file(&mut state.config, &file_path);
            open_tree(state, terminal, node, Some(file_path), passphrase)
        }
    }
}

/// Creates `file_path` with an empty master password and opens it in the Tree.
pub(super) fn create_without_password<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
    file_path: String,
) -> io::Result<()> {
    let (outcome, file_path) = run_with_spinner(terminal, state, Status::Saving, move || {
        let outcome = file_handling::create_secret_file(&file_path, "");
        (outcome, file_path)
    })?;

    match outcome {
        Err(e) => {
            state.modal = Some(Modal::error(errors::message(&e)));
            Ok(())
        }
        Ok(node) => {
            let passphrase = Zeroizing::new(Vec::new());
            state.active_vault = Some(ActiveVaultState {
                path: Some(file_path.clone()),
                passphrase: passphrase.clone(),
                node: Some(node.clone()),
            });
            let _ = utils::push_recent_secret_file(&mut state.config, &file_path);
            open_tree(state, terminal, node, Some(file_path), passphrase)
        }
    }
}

/// Reopens the already-decrypted vault in the Tree, if there is one.
pub(super) fn launch_tree<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
) -> io::Result<()> {
    let Some((node, path, passphrase)) = state.active_vault.as_ref().and_then(|active| {
        Some((
            active.node.clone()?,
            active.path.clone(),
            active.passphrase.clone(),
        ))
    }) else {
        return Ok(());
    };

    open_tree(state, terminal, node, path, passphrase)
}

/// Opens `node` in the Tree screen, autosaving it back to `path` when it has one.
///
/// Every Home flow that ends up in the Tree goes through here, so the tree is
/// always seeded from the same place. This is also the single seam that heals a
/// vault already containing duplicate node identities (a legacy or hand-crafted
/// file): the first occurrence of each id is kept, only the duplicates are
/// reminted, the repair is marked modified so autosave persists it, and the user
/// is told once on entry. See ADR 0028.
pub fn open_tree<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
    node: Node,
    path: Option<String>,
    passphrase: Zeroizing<Vec<u8>>,
) -> io::Result<()> {
    let target = path.map(|path| SaveTarget { path, passphrase });
    let mut tree_state = heal_into_tree(node, target.is_some());
    tree_state.spinner = crate::theming::Spinner::detected();
    tree_state.display_full_path = state.config.display_full_path;
    tree_state.generator = state.generator;
    tree_state.browser_session = state.browser_session.clone();
    run_tree(state, terminal, tree_state, target)
}

/// Builds the Tree state from `node`, healing any duplicate node identities: the
/// first occurrence of each id is kept, only the duplicates are reminted, and the
/// repair is reported as a committed change (see [`note_healed`]). A clean node
/// yields an unmodified, alert-free state. `saved` says whether the tree has a
/// write target, which decides whether the notice may promise a save. Pure over
/// its input, so it is testable without a terminal (ADR 0028).
fn heal_into_tree(node: Node, saved: bool) -> crate::tree::widget::TreeState {
    let (mut tree_state, healed) = crate::tree::widget::TreeState::open(node);
    note_healed(&mut tree_state, healed, saved);
    tree_state
}

/// Tells the user once that `healed` duplicate node identities were repaired.
/// A no-op when nothing was healed. Ids stay internal — the notice speaks of
/// "conflicting identities" — and it only promises a save when `saved` is true
/// (a read-only open heals in memory only).
fn note_healed(tree_state: &mut crate::tree::widget::TreeState, healed: usize, saved: bool) {
    if healed == 0 {
        return;
    }
    tree_state.modal = Some(crate::tree::widget::Modal::success(texts::heal_notice(
        healed, saved,
    )));
}

/// Runs the Tree screen and merges what it leaves behind back into Home.
///
/// On a normal exit the autosave worker may have written a newer root to disk than
/// the one Home originally decrypted; keeping the in-memory copy in sync stops
/// later home operations (change password, import) from overwriting those edits
/// with stale data. A force-quit ([`ExitStatus::Unsaved`](crate::tree::app_tree::ExitStatus::Unsaved)) instead drops the active
/// vault, so no later home action can persist the discarded tree.
pub(super) fn run_tree<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
    mut tree_state: crate::tree::widget::TreeState,
    target: Option<SaveTarget>,
) -> io::Result<()> {
    use crate::tree::app_tree::ExitStatus;

    if let Some(target) = &target {
        tree_state.active_vault_path = Some(target.path.clone());
    }
    let result = crate::tree::app_tree::run_app(terminal, &mut tree_state, target);

    // Generator settings are per app run: copy them back even when the tree
    // exits with an error or the user discards changes.
    state.generator = tree_state.generator;
    // Same for the File Browser's memory: an export named from inside the tree
    // leaves Home starting where the user last browsed.
    state.browser_session = tree_state.browser_session;
    let return_to_menu = tree_state.return_to_menu;
    match result {
        Ok(ExitStatus::Saved) => {
            if let Some(active) = state.active_vault.as_mut() {
                active.node = Some(tree_state.root);
            }
            if !return_to_menu {
                state.quit = true;
            }
            Ok(())
        }
        Ok(ExitStatus::Unsaved) => {
            state.active_vault = None;
            if !return_to_menu {
                state.quit = true;
            }
            Ok(())
        }
        // Sync even on error: a later retry from Home must not start from a
        // stale copy that could overwrite edits already written by the worker.
        Err(error) => {
            if let Some(active) = state.active_vault.as_mut() {
                active.node = Some(tree_state.root);
            }
            Err(error)
        }
    }
}

/// Decrypts the file the unlock prompt was opened for and opens it in the Tree.
///
/// A wrong master password re-shows the prompt with the error, keeping what was
/// typed so the user can correct it.
pub(super) fn unlock<B: Backend>(
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
    modal: Option<Modal>,
) -> io::Result<()> {
    let Some(Modal::Unlock(mut prompt)) = modal else {
        return Ok(());
    };

    let passphrase = prompt.typed();
    let file_data = prompt.file_data().to_vec();
    let (outcome, passphrase) = run_with_spinner(terminal, state, Status::Loading, move || {
        let outcome = file_handling::decrypt_to_node(&file_data, &passphrase);
        (outcome, passphrase)
    })?;

    match outcome {
        Err(e) => {
            prompt.reject(errors::message(&e));
            state.modal = Some(Modal::Unlock(prompt));
            Ok(())
        }
        Ok(node) => {
            let file_path = prompt.file_path().to_string();
            let passphrase = Zeroizing::new(passphrase.as_bytes().to_vec());
            state.active_vault = Some(ActiveVaultState {
                path: Some(file_path.clone()),
                passphrase: passphrase.clone(),
                node: Some(node.clone()),
            });
            let _ = utils::push_recent_secret_file(&mut state.config, &file_path);
            open_tree(state, terminal, node, Some(file_path), passphrase)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::node::Node;
    use crate::tree::widget::{Modal, TreeState};

    #[test]
    fn note_healed_reports_the_count_and_the_save_promise() {
        let mut state = TreeState::new(Node::new("Root"));
        note_healed(&mut state, 2, true);
        match &state.modal {
            Some(Modal::Alert(alert)) => {
                assert!(alert.message.contains("Repaired 2 entries"));
                assert!(alert.message.contains("saving is automatic"));
                assert!(!alert.message.contains('{'), "placeholders must be filled");
            }
            other => panic!("expected an alert, got {other:?}"),
        }
    }

    #[test]
    fn note_healed_uses_the_singular_for_one() {
        let mut state = TreeState::new(Node::new("Root"));
        note_healed(&mut state, 1, true);
        match &state.modal {
            Some(Modal::Alert(alert)) => assert!(alert.message.contains("Repaired 1 entry with")),
            other => panic!("expected an alert, got {other:?}"),
        }
    }

    /// A read-only open has nowhere to write the repair, so the notice must not
    /// promise a save.
    #[test]
    fn note_healed_drops_the_save_promise_without_a_target() {
        let mut state = TreeState::new(Node::new("Root"));
        note_healed(&mut state, 2, false);
        match &state.modal {
            Some(Modal::Alert(alert)) => {
                assert!(!alert.message.contains("saving"));
                assert!(alert.message.contains("Your data is unchanged"));
            }
            other => panic!("expected an alert, got {other:?}"),
        }
    }

    #[test]
    fn note_healed_is_a_noop_when_nothing_was_healed() {
        let mut state = TreeState::new(Node::new("Root"));
        note_healed(&mut state, 0, true);
        assert!(!state.modified);
        assert!(state.modal.is_none());
    }

    #[test]
    fn heal_into_tree_repairs_duplicates_marks_modified_and_alerts() {
        let mut root = Node::new("Root");
        let root_id = root.id;
        let mut twin = Node::new("Twin");
        twin.id = root_id;
        root.add_child(twin);

        let state = heal_into_tree(root, true);

        assert!(state.root.ids_are_unique());
        assert_eq!(state.root.id, root_id); // keep-first
        assert_ne!(state.root.children[0].id, root_id);
        assert!(state.modified, "the repair must persist via autosave");
        assert!(matches!(state.modal, Some(Modal::Alert(_))));
    }

    #[test]
    fn heal_into_tree_leaves_a_clean_tree_untouched() {
        let root = Node::with_children("Root", vec![Node::new("A")]);
        let id = root.id;

        let state = heal_into_tree(root, true);

        assert!(state.root.ids_are_unique());
        assert_eq!(state.root.id, id);
        assert!(!state.modified);
        assert!(state.modal.is_none());
    }

    /// The repair must survive a round trip: once the healed root is written
    /// (what the autosave worker does on the next submit, because the repair
    /// marked the tree modified), the file is clean and a second open finds
    /// nothing to repair — so the notice fires only once.
    #[test]
    fn a_healed_root_is_clean_after_writing_and_reloading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.age");
        let passphrase = "pw";

        let mut root = Node::new("Root");
        let mut twin = Node::new("Twin");
        twin.id = root.id;
        root.add_child(twin);

        let state = heal_into_tree(root, true);
        assert!(state.modified, "the repair must be committed for autosave");

        crate::file_handling::save_tree(&state.root, &path, passphrase).unwrap();

        let data = std::fs::read(&path).unwrap();
        let reloaded = crate::file_handling::decrypt_to_node(&data, passphrase).unwrap();
        assert!(reloaded.ids_are_unique(), "the repair must reach the file");

        let (second, healed_again) = TreeState::open(reloaded);
        assert_eq!(healed_again, 0, "a healed vault must not heal twice");
        assert!(!second.modified);
        assert!(second.modal.is_none(), "the notice must fire only once");
    }
}
