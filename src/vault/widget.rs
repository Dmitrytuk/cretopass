//! The Home screen: its event loop, its modal dispatch, and the module tree that
//! holds the rest of it.
//!
//! A key goes to the menu when no modal is open ([`menu`]) and to the active modal
//! otherwise; either way what it asks for is a [`HomeAction`](modal::HomeAction), performed by the
//! single [`orchestrator`]. Modals are pure input, and every screen-level effect
//! lives in the orchestrator.

use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::Backend;
use zeroize::Zeroizing;

mod chrome;
mod menu;
mod modal;
mod orchestrator;
mod render;
mod state;

pub use state::HomeState;

use crate::clipboard;
use crate::hitbox::is_left;
use crate::theming::SPINNER_TICK;
use crate::theming::Status;
use crate::theming::{KeyRoute, route_key, wheel_nav_key};

use menu::handle_home_key;
use modal::Modal;
use render::render;
use state::HomeHit;

pub fn run<B: Backend>(terminal: &mut Terminal<B>) -> io::Result<()> {
    let mut state = HomeState::new();
    loop {
        if state.quit {
            break Ok(());
        }

        terminal.draw(|f| {
            let area = f.area();
            render(f, area, &mut state);
        })?;

        // While the File Browser is waiting for a directory listing, or a
        // clipboard read is in flight, keep redrawing on the spinner tick so the
        // UI never looks frozen — but still read keys, so Esc closes the browser
        // immediately while the fs call is stuck on another thread.
        if browser_is_loading(&state) || state.paste.is_some() {
            // Apply any completed listing/paste every iteration, so a result is
            // never stuck behind a stream of keys.
            poll_browser_listing(&mut state);
            poll_paste(&mut state);
            if event::poll(SPINNER_TICK)? {
                handle_event(event::read()?, &mut state, terminal)?;
            } else {
                state.spinner.advance();
            }
            continue;
        }

        handle_event(event::read()?, &mut state, terminal)?;
    }
}

/// Handles one terminal event: a `Ctrl+V` is serviced as a clipboard paste, a
/// term-native (bracketed) paste is applied to the active input, a key press
/// goes to the menu or the active modal, and anything else is ignored.
fn handle_event<B: Backend>(
    event: Event,
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
) -> io::Result<()> {
    match event {
        Event::Key(key) if key.kind == KeyEventKind::Press => {
            match route_key(&key, state.modal.is_some()) {
                KeyRoute::Paste => paste_from_clipboard(state),
                KeyRoute::Screen => handle_home_key(key, state, terminal)?,
                KeyRoute::Modal => handle_modal_key(key, state, terminal)?,
            }
        }
        Event::Paste(text) => {
            // The event buffer can hold a secret; wipe it on drop, like the
            // `Ctrl+V` source does.
            let text = Zeroizing::new(text);
            apply_paste(&text, state);
        }
        Event::Mouse(mouse) => handle_mouse(mouse, state, terminal)?,
        _ => {}
    }
    Ok(())
}

/// Applies a mouse event.
///
/// A wheel tick moves the menu or the modal's own list; a left click is
/// hit-tested. Ignored while a dismiss overlay (About or an Alert) is open only
/// for the wheel — the wheel must never be the key that closes it, while a click
/// *does* dismiss it.
fn handle_mouse<B: Backend>(
    mouse: event::MouseEvent,
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
) -> io::Result<()> {
    match mouse.kind {
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            if dismiss_overlay_open(state) {
                return Ok(());
            }
            if let Some(key) = wheel_nav_key(&mouse) {
                match route_key(&key, state.modal.is_some()) {
                    // A wheel tick carries no modifiers, so it is never the paste chord.
                    KeyRoute::Paste => {}
                    KeyRoute::Screen => handle_home_key(key, state, terminal)?,
                    KeyRoute::Modal => handle_modal_key(key, state, terminal)?,
                }
            }
        }
        MouseEventKind::Down(button) => {
            handle_click(button, mouse.column, mouse.row, state, terminal)?;
        }
        _ => {}
    }
    Ok(())
}

/// Turns a left click into the action it stands for.
///
/// The active modal owns the screen: a click goes to it, or does nothing. With
/// no modal, a menu or recent-file row is selected and activated in one gesture,
/// matching the keyboard's `Enter`.
fn handle_click<B: Backend>(
    button: MouseButton,
    x: u16,
    y: u16,
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
) -> io::Result<()> {
    if let Some(mut modal) = state.modal.take() {
        return match modal.handle_click(button, x, y) {
            None => {
                state.modal = Some(modal);
                Ok(())
            }
            Some(action) => orchestrator::execute(state, terminal, action, Some(modal)),
        };
    }
    if !is_left(button) {
        return Ok(());
    }
    if let Some(HomeHit::MenuItem(index)) = state.hits.hit(x, y, button) {
        state.selected = index;
        handle_home_key(
            event::KeyEvent::new(event::KeyCode::Enter, event::KeyModifiers::NONE),
            state,
            terminal,
        )?;
    }
    Ok(())
}

/// Whether a modal that closes on any key is open. The wheel must not be that
/// key: About and the passive Alert dismiss on any key, and a Confirmation
/// treats every non-`y` key as a decline.
fn dismiss_overlay_open(state: &HomeState) -> bool {
    matches!(
        state.modal,
        Some(Modal::About(_) | Modal::Alert(_) | Modal::Confirmation(_))
    )
}

/// Applies pasted `text` to the active modal's focused input, if it has one.
fn apply_paste(text: &str, state: &mut HomeState) {
    if let Some(modal) = state.modal.as_mut() {
        modal.handle_paste(text);
    }
}

/// Starts a clipboard read for a `Ctrl+V`, if the active modal can accept one.
///
/// The read runs on a worker ([`clipboard::PasteJob`]) because a hung X11
/// selection owner must not freeze the event loop; [`poll_paste`] picks the
/// result up on the spinner tick. With no modal — the menu itself has no text
/// input — the read is skipped entirely. A job already in flight is left alone.
fn paste_from_clipboard(state: &mut HomeState) {
    if state.modal.is_none() || state.paste.is_some() {
        return;
    }
    state.paste = clipboard::PasteJob::spawn().ok();
}

/// Applies the result of an in-flight clipboard read, if any.
///
/// An unreadable, timed-out or empty clipboard is a silent no-op: pasting must
/// never show a false success or disturb the field.
fn poll_paste(state: &mut HomeState) {
    let Some(result) = state.paste.as_mut().and_then(clipboard::PasteJob::poll) else {
        return;
    };
    state.paste = None;
    apply_paste_result(result, state);
}

/// Applies a finished clipboard read to the active modal.
fn apply_paste_result(
    result: Result<Zeroizing<String>, clipboard::ClipboardError>,
    state: &mut HomeState,
) {
    if let Ok(text) = result {
        apply_paste(&text, state);
    }
}

/// Whether the open File Browser has a directory listing in flight.
fn browser_is_loading(state: &HomeState) -> bool {
    matches!(&state.modal, Some(Modal::FileBrowser(browser)) if browser.is_loading())
}

/// Applies a completed File Browser listing, if any.
fn poll_browser_listing(state: &mut HomeState) {
    if let Some(Modal::FileBrowser(browser)) = &mut state.modal {
        browser.poll_listing();
    }
}

// ── Blocking work with an animated title-bar status ──

/// Runs `work` on a worker thread while an animated `status` shows in the title
/// bar.
///
/// The UI thread keeps redrawing every [`SPINNER_TICK`] until the worker
/// finishes, draining any input so a stray key cannot trigger a second action
/// once the wait ends. If a draw or a poll fails mid-wait the worker keeps
/// running: the save/decrypt is *not* cancelled.
///
/// The status is cleared on return (success or error) without a final draw; the
/// caller sets the next modal and the outer loop's top-of-iteration draw renders
/// the real result, avoiding a flash of the wrong screen.
fn run_with_spinner<B, T, F>(
    terminal: &mut Terminal<B>,
    state: &mut HomeState,
    status: Status,
    work: F,
) -> io::Result<T>
where
    B: Backend,
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    state.status = Some(status);
    let outcome = run_animated(terminal, state, work);
    // Cleared here rather than inside `run_animated`, so a failed draw or a
    // failed spawn cannot leave the title bar pinned on the busy status.
    state.status = None;
    outcome
}

/// The draw/spin/join loop behind [`run_with_spinner`].
fn run_animated<B, T, F>(
    terminal: &mut Terminal<B>,
    state: &mut HomeState,
    work: F,
) -> io::Result<T>
where
    B: Backend,
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    terminal.draw(|f| render(f, f.area(), state))?;

    let handle = std::thread::Builder::new()
        .spawn(work)
        .map_err(io::Error::other)?;

    while !handle.is_finished() {
        state.spinner.advance();
        terminal.draw(|f| render(f, f.area(), state))?;
        if event::poll(SPINNER_TICK).unwrap_or(false) {
            // Drain every pending event so none is reinterpreted afterwards. An
            // unreadable input source (e.g. stdin is not a terminal) is not fatal
            // here: there is nothing to drain, and the save/decrypt in flight must
            // not be cancelled — same rule as a failed draw above.
            while event::poll(Duration::ZERO).unwrap_or(false) {
                let _ = event::read();
            }
        }
    }

    handle
        .join()
        .map_err(|_| io::Error::other("blocking worker thread panicked"))
}

// ── Modal key handling ──

/// Dispatches a key to the active modal.
///
/// The modal reads the key itself and reports a [`HomeAction`](modal::HomeAction), which
/// [`orchestrator::execute`] then performs. The File Browser is included: its
/// handler owns the browser's own key routing.
fn handle_modal_key<B: Backend>(
    key: event::KeyEvent,
    state: &mut HomeState,
    terminal: &mut Terminal<B>,
) -> io::Result<()> {
    let Some(mut modal) = state.modal.take() else {
        return Ok(());
    };

    match modal.handle_key(key) {
        // The modal consumed the key and stays open.
        None => {
            state.modal = Some(modal);
            Ok(())
        }
        Some(action) => orchestrator::execute(state, terminal, action, Some(modal)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_browser::{FileBrowserMode, FileBrowserSession, FileBrowserState};
    use crate::file_handling::{self, ExportFormat};
    use crate::hitbox::test_support::outside_point;
    use crate::theming::{Palette, texts};
    use crate::vault::active_file::ActiveVaultState;
    use crate::vault::utils::Configuration;
    use crate::vault::widget::modal::{
        About, BrowserModal, ConfigurationModal, Confirmation, ExportWizard, SharePassphrase,
        UnlockPrompt,
    };
    use crate::vault::widget::render::home_status_parts;
    use crossterm::event::KeyCode;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use std::path::PathBuf;

    // Every test below builds its `HomeState` through `with_config`, so it never
    // reads the process environment or touches the developer's real config
    // directory. The environment is only ever *read* — nothing in the test suite
    // calls `env::set_var`, which would be undefined behaviour under the default
    // parallel runner.

    /// `with_config` is the deterministic builder: it must not detect the
    /// terminal, so its busy glyph is the Braille default no matter the
    /// environment. Detection happens only in [`HomeState::new`].
    #[test]
    fn with_config_builds_the_deterministic_default_spinner() {
        let state = HomeState::with_config(Configuration::default());
        assert_eq!(
            state.spinner.glyph(),
            crate::theming::Spinner::default().glyph()
        );
        assert_eq!(crate::theming::Spinner::default().glyph(), "⣷");
    }

    /// Renders the home screen — including any modal `state` carries — into a
    /// test backend, and asserts that no cell falls through to the terminal's own
    /// background (see [ADR 0018](../../../docs/adr/0018-app-owned-background-fill.md)).
    fn assert_no_terminal_background(state: &mut HomeState) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, state);
            })
            .unwrap();

        let buffer = terminal.backend().buffer();
        for (i, cell) in buffer.content.iter().enumerate() {
            assert_ne!(
                cell.style().bg,
                Some(Color::Reset),
                "cell {i} ({:?}) fell through to the terminal background",
                cell.symbol()
            );
        }
    }

    #[test]
    fn the_home_loop_helpers_poll_a_pending_browser_listing() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::FileBrowser(Box::new(BrowserModal::new(
            FileBrowserMode::OpenFile,
            &FileBrowserSession::default(),
        ))));

        assert!(
            browser_is_loading(&state),
            "a fresh browser waits on its listing"
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while browser_is_loading(&state) && std::time::Instant::now() < deadline {
            poll_browser_listing(&mut state);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        assert!(
            !browser_is_loading(&state),
            "the loop helper must apply the completed listing"
        );
    }

    #[test]
    fn home_screen_paints_every_cell() {
        let mut state = HomeState::with_config(Configuration::default());
        assert_no_terminal_background(&mut state);
    }

    /// The File Browser is the largest `Clear` user; the base fill plus its
    /// styled blocks must keep every cell off the terminal background.
    #[test]
    fn file_browser_modal_paints_every_cell() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::OpenFile, &FileBrowserSession::default());
        let inner = browser.state_mut();
        inner.current_dir = PathBuf::from("/tmp");
        inner.entries = file_handling::list_dir(std::path::Path::new("/tmp")).unwrap();
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));

        assert_no_terminal_background(&mut state);
    }

    /// The About overlay is also a `Clear` user; the base fill plus its styled
    /// block must keep every cell off the terminal background.
    #[test]
    fn about_modal_paints_every_cell() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::About(About));

        assert_no_terminal_background(&mut state);
    }

    /// The About overlay carries its own `ABOUT` badge and dismiss hint on the
    /// shared status bar, like every other Home mode.
    #[test]
    fn about_modal_status_bar_parts() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::About(About));

        let (mode, _, hint) = home_status_parts(&state);
        assert_eq!(mode, texts::MODE_ABOUT);
        assert_eq!(hint.as_ref(), texts::HINT_HELP);
    }

    /// `Esc` in the Configuration modal reverts the live-applied colour scheme
    /// together with the config ([ADR 0019](../../../docs/adr/0019-runtime-colour-scheme-switching.md)).
    /// Guards against a cancel that reloads the config but leaves the swapped
    /// palette on screen until restart.
    #[test]
    fn config_cancel_reverts_the_live_colour_scheme() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Configuration(ConfigurationModal::new()));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        // Move to the colour-scheme row, then `Space` applies the other scheme at
        // once — through the modal, the action it reports and the orchestrator.
        for _ in 0..2 {
            handle_modal_key(
                event::KeyEvent::from(KeyCode::Char('j')),
                &mut state,
                &mut terminal,
            )
            .unwrap();
        }
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Char(' ')),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert_eq!(
            crate::theming::palette(),
            Palette::from_name(&state.config.palette_name),
            "toggling must apply the new scheme live"
        );

        // `Esc` must leave the active scheme matching the reverted config.
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Esc),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert_eq!(
            crate::theming::palette(),
            Palette::from_name(&state.config.palette_name),
            "cancelling must revert the colours along with the config"
        );
    }

    /// Reopening the dialog takes a fresh revert snapshot: a change made while
    /// the dialog is closed (a file opened in the meantime) must survive the
    /// next cancel, not roll back to the copy taken at startup.
    #[test]
    fn reopening_the_config_dialog_refreshes_the_revert_snapshot() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let enter = || event::KeyEvent::from(KeyCode::Enter);
        let esc = || event::KeyEvent::from(KeyCode::Esc);

        // Open the dialog from the menu (row 2) and cancel.
        state.selected = 2;
        handle_home_key(enter(), &mut state, &mut terminal).unwrap();
        handle_modal_key(esc(), &mut state, &mut terminal).unwrap();

        // A file opened in the meantime changes the live config.
        state.config.recent_files.push("/opened.age".to_string());

        // Reopen and cancel: the fresh snapshot must win.
        state.selected = 2;
        handle_home_key(enter(), &mut state, &mut terminal).unwrap();
        handle_modal_key(esc(), &mut state, &mut terminal).unwrap();

        assert!(
            state.config.recent_files.iter().any(|p| p == "/opened.age"),
            "a change made between dialogs must survive the next cancel"
        );
    }

    /// Minimal importable fixture: one root node with one child.
    const IMPORT_FIXTURE_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<node name="Secrets" description="My vault">
  <extra_fields>
    <field type="Note" value="top level note"/>
  </extra_fields>
  <children>
    <node name="Login" description="My email login">
      <extra_fields>
        <field type="Password" value="s3cret"/>
      </extra_fields>
    </node>
  </children>
</node>"#;

    /// Pins the `ImportFile` flow before it moves out of the file-browser handler
    /// into the orchestrator (plan task 9): selecting an importable file parses
    /// it, wraps it in a timestamped node under the open Root, saves the vault,
    /// and reports success in an alert.
    #[test]
    fn import_file_selected_wraps_and_saves_under_the_root() {
        let dir = std::env::temp_dir().join(format!("cretopass-import-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault_path = dir.join("vault.age").to_string_lossy().to_string();
        std::fs::write(dir.join("note.xml"), IMPORT_FIXTURE_XML).unwrap();

        let node = file_handling::create_secret_file(&vault_path, "pw").unwrap();
        let mut state = HomeState::with_config(Configuration::default());
        state.active_vault = Some(ActiveVaultState {
            path: Some(vault_path.clone()),
            passphrase: zeroize::Zeroizing::new(b"pw".to_vec()),
            node: Some(node),
        });

        let mut browser =
            BrowserModal::new(FileBrowserMode::ImportFile, &FileBrowserSession::default());
        {
            let inner = browser.state_mut();
            inner.current_dir = dir.clone();
            inner.entries = file_handling::list_dir(&dir).unwrap();
            inner.selected = inner
                .entries
                .iter()
                .position(|e| e.name == "note.xml")
                .expect("the fixture must be listed");
        }
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        match &state.modal {
            Some(Modal::Alert(alert)) => {
                assert_eq!(alert.message, texts::MSG_IMPORT_SUCCESS)
            }
            _ => panic!("a successful import must be reported in an alert"),
        }

        // The import was persisted: re-reading the vault shows the wrapper.
        let data = file_handling::validate_encrypted_file(&vault_path).unwrap();
        let saved = file_handling::decrypt_to_node(&data, "pw").unwrap();
        let wrapper = saved
            .children
            .iter()
            .find(|n| {
                n.name
                    .starts_with(&format!("{}note_", texts::IMPORT_NAME_PREFIX))
            })
            .expect("the imported tree must be wrapped under the open root");
        assert_eq!(wrapper.children.len(), 1);
        assert_eq!(wrapper.children[0].name, "Secrets");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression for issue #7: re-importing a JSON export of the open vault
    /// must not duplicate node ids. JSON used to carry the source ids straight
    /// into the vault, so importing an export of the same file collided with
    /// every id already there. Import now remints, keeping the vault unique.
    #[test]
    fn reimporting_a_json_export_keeps_node_ids_unique() {
        let dir = std::env::temp_dir().join(format!("cretopass-reimport-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault_path = dir.join("vault.age").to_string_lossy().to_string();

        // A vault with a child, so there is a non-root id to collide with.
        let mut node = file_handling::create_secret_file(&vault_path, "pw").unwrap();
        node.add_child(crate::tree::node::Node::new("Login"));
        file_handling::save_tree(&node, &vault_path, "pw").unwrap();

        // Export the whole vault to JSON, then import that file back in.
        let base = dir.join("export").to_string_lossy().to_string();
        let exported = file_handling::export_tree(&node, &base, ExportFormat::Json).unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        state.active_vault = Some(ActiveVaultState {
            path: Some(vault_path.clone()),
            passphrase: zeroize::Zeroizing::new(b"pw".to_vec()),
            node: Some(node),
        });
        let mut browser =
            BrowserModal::new(FileBrowserMode::ImportFile, &FileBrowserSession::default());
        {
            let inner = browser.state_mut();
            inner.current_dir = dir.clone();
            inner.entries = file_handling::list_dir(&dir).unwrap();
            inner.selected = inner
                .entries
                .iter()
                .position(|e| e.path.to_string_lossy() == exported)
                .expect("the export must be listed");
        }
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        let data = file_handling::validate_encrypted_file(&vault_path).unwrap();
        let saved = file_handling::decrypt_to_node(&data, "pw").unwrap();
        assert!(
            saved.ids_are_unique(),
            "re-importing a JSON export must not duplicate node ids"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The symmetric failure pin for the `ImportFile` flow: a malformed import
    /// is reported in an alert and changes nothing — no wrapper node, no save.
    #[test]
    fn a_malformed_import_file_is_reported_and_changes_nothing() {
        let dir =
            std::env::temp_dir().join(format!("cretopass-import-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault_path = dir.join("vault.age").to_string_lossy().to_string();
        // Well-formed XML around a `<node>` with no `name` attribute.
        std::fs::write(dir.join("bad.xml"), "<node>no name here</node>").unwrap();

        let node = file_handling::create_secret_file(&vault_path, "pw").unwrap();
        let mut state = HomeState::with_config(Configuration::default());
        state.active_vault = Some(ActiveVaultState {
            path: Some(vault_path.clone()),
            passphrase: zeroize::Zeroizing::new(b"pw".to_vec()),
            node: Some(node),
        });

        let mut browser =
            BrowserModal::new(FileBrowserMode::ImportFile, &FileBrowserSession::default());
        {
            let inner = browser.state_mut();
            inner.current_dir = dir.clone();
            inner.entries = file_handling::list_dir(&dir).unwrap();
            inner.selected = inner
                .entries
                .iter()
                .position(|e| e.name == "bad.xml")
                .expect("the fixture must be listed");
        }
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        match &state.modal {
            Some(Modal::Alert(alert)) => {
                assert!(
                    alert.message.contains(texts::MSG_FILE_ERROR),
                    "a malformed import must be reported: {}",
                    alert.message
                );
                assert_ne!(
                    alert.message,
                    texts::MSG_DAMAGED_SECRET,
                    "a bad import file does not mean the open vault is damaged"
                );
            }
            _ => panic!("a failed import must be reported in an alert"),
        }

        // Nothing was written: the vault still holds no wrapper node.
        let data = file_handling::validate_encrypted_file(&vault_path).unwrap();
        let saved = file_handling::decrypt_to_node(&data, "pw").unwrap();
        assert!(
            !saved
                .children
                .iter()
                .any(|n| n.name.starts_with(texts::IMPORT_NAME_PREFIX)),
            "a failed import must not touch the vault"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Home export flow: pick a format, name the destination in the File
    /// Browser, and the plain text lands exactly where it was named.
    #[test]
    fn export_writes_the_plain_text_where_the_browser_named_it() {
        let dir = std::env::temp_dir().join(format!("cretopass-export-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault_path = dir.join("vault.age").to_string_lossy().to_string();
        let node = file_handling::create_secret_file(&vault_path, "pw").unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        state.active_vault = Some(ActiveVaultState {
            path: Some(vault_path.clone()),
            passphrase: zeroize::Zeroizing::new(b"pw".to_vec()),
            node: Some(node),
        });
        state.modal = Some(Modal::Export(ExportWizard::new()));

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        // Confirming the format asks for the destination.
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        let Some(Modal::FileBrowser(browser)) = &mut state.modal else {
            panic!("the format step must open the File Browser");
        };
        assert_eq!(
            browser.state_mut().creating_name,
            "vault.json",
            "the suggestion comes from the open vault"
        );

        // The suggested name is accepted as it stands and written with `e`.
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Char('e')),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        assert!(
            dir.join("vault.json").exists(),
            "the export must be written where it was named"
        );
        match &state.modal {
            Some(Modal::Alert(alert)) => assert!(
                alert.message.starts_with(texts::MSG_EXPORT_SUCCESS),
                "unexpected alert: {}",
                alert.message
            ),
            _ => panic!("a successful export must be reported in an alert"),
        }
        // The vault itself is untouched.
        assert!(file_handling::is_age_file(std::path::Path::new(
            &vault_path
        )));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Home share flow: name a bundle folder in the File Browser, type the
    /// recipient's password twice, and the encrypted bundle lands where it was
    /// named.
    #[test]
    fn share_writes_an_encrypted_bundle_where_the_browser_named_it() {
        let dir = std::env::temp_dir().join(format!("cretopass-share-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault_path = dir.join("vault.age").to_string_lossy().to_string();
        let node = file_handling::create_secret_file(&vault_path, "pw").unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        state.modal = None;
        state.active_vault = Some(ActiveVaultState {
            path: Some(vault_path.clone()),
            passphrase: zeroize::Zeroizing::new(b"pw".to_vec()),
            node: Some(node),
        });

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        // Menu row 5 is "Share active file".
        state.selected = 5;
        handle_home_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        let Some(Modal::FileBrowser(browser)) = &mut state.modal else {
            panic!("the share menu item must open the File Browser");
        };
        assert_eq!(
            browser.state_mut().creating_name,
            "vault",
            "the suggestion comes from the open vault"
        );

        // `n` opens the folder input; Enter commits the suggested folder.
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Char('n')),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        // The passphrase step: "pw" twice.
        for c in "pw".chars() {
            handle_modal_key(
                event::KeyEvent::from(KeyCode::Char(c)),
                &mut state,
                &mut terminal,
            )
            .unwrap();
        }
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Tab),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        for c in "pw".chars() {
            handle_modal_key(
                event::KeyEvent::from(KeyCode::Char(c)),
                &mut state,
                &mut terminal,
            )
            .unwrap();
        }
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Enter),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        match &state.modal {
            Some(Modal::Alert(alert)) => assert!(
                alert.message.starts_with(texts::MSG_SHARE_SUCCESS),
                "unexpected alert: {}",
                alert.message
            ),
            _ => panic!("a successful share must be reported in an alert"),
        }

        let bundle = dir.join("vault");
        let file = bundle.join("vault.cretopass");
        assert!(
            file_handling::is_age_file(&file),
            "the bundle file must be encrypted"
        );
        assert!(bundle.join("HOW-TO-OPEN.txt").is_file());
        let data = std::fs::read(&file).unwrap();
        assert!(file_handling::decrypt_to_node(&data, "pw").is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Clipboard paste routing ──

    /// Both paste sources — a `Ctrl+V` read and a bracketed `Event::Paste` —
    /// funnel through [`apply_paste`], which hands the text to the open modal.
    #[test]
    fn a_paste_lands_in_the_open_unlock_prompt() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Unlock(UnlockPrompt::new(
            "/tmp/vault.age".to_string(),
            vec![1, 2, 3],
        )));

        apply_paste("pw\r\nsecret", &mut state);

        match &state.modal {
            Some(Modal::Unlock(prompt)) => assert_eq!(prompt.typed().as_str(), "pwsecret"),
            _ => panic!("the unlock prompt must stay open"),
        }
    }

    #[test]
    fn a_paste_with_no_modal_skips_the_clipboard_read() {
        let mut state = HomeState::with_config(Configuration::default());
        assert!(state.modal.is_none());

        paste_from_clipboard(&mut state);

        assert!(
            state.paste.is_none(),
            "no clipboard worker is started with no modal"
        );
    }

    #[test]
    fn a_failed_clipboard_read_leaves_the_prompt_untouched() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Unlock(UnlockPrompt::new(
            "/tmp/vault.age".to_string(),
            vec![1],
        )));

        apply_paste_result(
            Err(clipboard::ClipboardError::Read("no display".to_string())),
            &mut state,
        );

        match &state.modal {
            Some(Modal::Unlock(prompt)) => assert_eq!(prompt.typed().as_str(), ""),
            _ => panic!("the unlock prompt must stay open"),
        }
    }

    fn paste_key() -> event::KeyEvent {
        event::KeyEvent::new(KeyCode::Char('v'), event::KeyModifiers::CONTROL)
    }

    fn bare_v() -> event::KeyEvent {
        event::KeyEvent::from(KeyCode::Char('v'))
    }

    #[test]
    fn ctrl_v_classifies_as_paste_on_the_home_screen() {
        let mut with_modal = HomeState::with_config(Configuration::default());
        with_modal.modal = Some(Modal::Unlock(UnlockPrompt::new(
            "/tmp/vault.age".to_string(),
            vec![1],
        )));

        assert_eq!(
            route_key(&paste_key(), with_modal.modal.is_some()),
            KeyRoute::Paste
        );
        assert_eq!(
            route_key(&bare_v(), with_modal.modal.is_some()),
            KeyRoute::Modal
        );

        let menu = HomeState::with_config(Configuration::default());
        assert_eq!(
            route_key(&paste_key(), menu.modal.is_some()),
            KeyRoute::Paste
        );
        assert_eq!(route_key(&bare_v(), menu.modal.is_some()), KeyRoute::Screen);
    }

    // ── Mouse wheel routing ──

    /// A wheel event at the top-left; only `kind` matters to the router.
    fn scroll(kind: event::MouseEventKind) -> event::MouseEvent {
        event::MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: event::KeyModifiers::NONE,
        }
    }

    #[test]
    fn a_wheel_tick_moves_the_menu_selection() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        assert_eq!(state.selected, 0);

        handle_mouse(
            scroll(event::MouseEventKind::ScrollDown),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert_eq!(state.selected, 1, "the wheel selects the next menu item");

        handle_mouse(
            scroll(event::MouseEventKind::ScrollUp),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert_eq!(
            state.selected, 0,
            "the wheel selects the previous menu item"
        );
    }

    #[test]
    fn the_wheel_never_dismisses_about_or_an_alert() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let scroll_down = scroll(event::MouseEventKind::ScrollDown);

        let mut about = HomeState::with_config(Configuration::default());
        about.modal = Some(Modal::About(About));
        handle_mouse(scroll_down, &mut about, &mut terminal).unwrap();
        assert!(
            matches!(about.modal, Some(Modal::About(_))),
            "the wheel must not dismiss About"
        );

        let mut alert = HomeState::with_config(Configuration::default());
        alert.modal = Some(Modal::error("boom"));
        handle_mouse(scroll_down, &mut alert, &mut terminal).unwrap();
        assert!(
            matches!(alert.modal, Some(Modal::Alert(_))),
            "the wheel must not dismiss an Alert"
        );
    }

    #[test]
    fn the_wheel_never_declines_a_confirmation() {
        // A confirmation treats every non-`y` key as a decline, so a wheel tick
        // must not reach it: scrolling past the prompt would silently answer
        // "no".
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Confirmation(Confirmation::change_password()));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        handle_mouse(
            scroll(event::MouseEventKind::ScrollDown),
            &mut state,
            &mut terminal,
        )
        .unwrap();

        assert!(
            matches!(state.modal, Some(Modal::Confirmation(_))),
            "the wheel must not be read as declining"
        );
    }

    #[test]
    fn a_click_on_a_menu_row_selects_and_activates_it() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, &mut state);
            })
            .unwrap();

        // Row 2 is "Configuration", which opens a modal without any I/O.
        let (x, y) = (0..24u16)
            .flat_map(|y| (0..80u16).map(move |x| (x, y)))
            .find(|&(x, y)| {
                state.hits.hit(x, y, event::MouseButton::Left) == Some(HomeHit::MenuItem(2))
            })
            .expect("the Configuration row must be clickable");

        handle_click(event::MouseButton::Left, x, y, &mut state, &mut terminal).unwrap();

        assert_eq!(state.selected, 2, "the click moved the menu cursor");
        assert!(
            matches!(state.modal, Some(Modal::Configuration(_))),
            "a single click activates the row"
        );
    }

    #[test]
    fn a_short_home_window_records_no_hits_outside_it() {
        // A window with far more menu/recent rows than fit on a 6-row terminal:
        // the rows off the window are never drawn, and must not be clickable.
        let config = Configuration {
            recent_files: (0..20).map(|i| format!("/tmp/r{i}.age")).collect(),
            ..Configuration::default()
        };
        let mut state = HomeState::with_config(config);
        let mut terminal = Terminal::new(TestBackend::new(80, 6)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, &mut state);
            })
            .unwrap();

        for x in 0..80u16 {
            for y in 0..6u16 {
                if state.hits.hit(x, y, event::MouseButton::Left).is_some() {
                    assert!(
                        y < 5,
                        "a menu row was clickable outside the window at ({x}, {y})"
                    );
                }
            }
        }
    }

    // ── Outside-click dismissal (an outside click is the modal's Esc) ──

    /// Draws the whole Home screen and any open modal into a test backend.
    fn draw_home(state: &mut HomeState) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, area, state);
            })
            .unwrap();
    }

    /// The panel the active modal drew, when a click outside it dismisses.
    fn panel(state: &HomeState) -> Rect {
        state
            .modal
            .as_ref()
            .and_then(Modal::panel_rect)
            .expect("the active modal records a panel")
    }

    /// The File Browser's own state, so a test can assert a pending confirmation
    /// survived or was cleared.
    fn browser_of(state: &HomeState) -> &FileBrowserState {
        match &state.modal {
            Some(Modal::FileBrowser(browser)) => browser.state(),
            _ => panic!("expected the File Browser modal"),
        }
    }

    /// Drives one click through the same routing the event loop uses.
    fn click(state: &mut HomeState, button: event::MouseButton, x: u16, y: u16) {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_click(button, x, y, state, &mut terminal).unwrap();
    }

    #[test]
    fn a_click_outside_the_unlock_prompt_closes_it() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Unlock(UnlockPrompt::new(
            "/tmp/vault.age".to_string(),
            vec![1, 2, 3],
        )));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(
            state.modal.is_none(),
            "an outside click is the prompt's Esc"
        );
    }

    #[test]
    fn a_click_inside_the_unlock_prompt_off_a_field_is_a_noop() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Unlock(UnlockPrompt::new(
            "/tmp/vault.age".to_string(),
            vec![1, 2, 3],
        )));
        draw_home(&mut state);

        // The panel's top-left cell is its border: inside, but no field row.
        let rect = panel(&state);
        click(&mut state, event::MouseButton::Left, rect.x, rect.y);

        assert!(
            matches!(state.modal, Some(Modal::Unlock(_))),
            "a click inside the panel must not close it"
        );
    }

    #[test]
    fn a_click_outside_configuration_discards_the_edits() {
        let mut state = HomeState::with_config(Configuration::default());
        state.config_before_modal = state.config.clone();
        // An unsaved edit that an outside click must roll back, as `Esc` does.
        state.config.display_full_path = !state.config_before_modal.display_full_path;
        state.modal = Some(Modal::Configuration(ConfigurationModal::new()));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(state.modal.is_none(), "the dialog closes");
        assert_eq!(
            state.config.display_full_path, state.config_before_modal.display_full_path,
            "an outside click must discard the edits, like Esc"
        );
    }

    #[test]
    fn a_click_outside_a_confirmation_declines_and_never_confirms() {
        let mut state = HomeState::with_config(Configuration::default());
        let path = "/tmp/keep.age".to_string();
        state.config.recent_files.push(path.clone());
        state.modal = Some(Modal::Confirmation(Confirmation::delete_recent(
            path.clone(),
        )));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(state.modal.is_none(), "the confirmation is gone");
        assert!(
            state.config.recent_files.iter().any(|p| p == &path),
            "an outside click declines: the file must not be dropped"
        );
    }

    #[test]
    fn a_right_click_outside_the_unlock_prompt_is_ignored() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Unlock(UnlockPrompt::new(
            "/tmp/vault.age".to_string(),
            vec![1, 2, 3],
        )));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Right, x, y);

        assert!(
            matches!(state.modal, Some(Modal::Unlock(_))),
            "only the left button dismisses"
        );

        // The same cell with the left button does close, bracketing the guard.
        click(&mut state, event::MouseButton::Left, x, y);
        assert!(state.modal.is_none(), "the left button still dismisses");
    }

    #[test]
    fn a_click_outside_the_export_wizard_closes_it() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::Export(ExportWizard::new()));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(
            state.modal.is_none(),
            "an outside click is the wizard's Esc"
        );
    }

    #[test]
    fn a_click_outside_the_share_passphrase_step_closes_it() {
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::SharePassphrase(SharePassphrase::new(
            "/tmp/bundle".to_string(),
        )));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(state.modal.is_none(), "an outside click is the step's Esc");
    }

    #[test]
    fn a_click_outside_the_file_browser_closes_it() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::OpenFile, &FileBrowserSession::default());
        browser.state_mut().current_dir = PathBuf::from("/tmp");
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(
            state.modal.is_none(),
            "an outside click is the File Browser's Esc"
        );
    }

    #[test]
    fn a_click_inside_the_file_browser_panel_off_a_row_is_a_noop() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::OpenFile, &FileBrowserSession::default());
        browser.state_mut().current_dir = PathBuf::from("/tmp");
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        // The panel's top-left cell is its border: inside, but no list row.
        let rect = panel(&state);
        click(&mut state, event::MouseButton::Left, rect.x, rect.y);

        assert!(
            matches!(state.modal, Some(Modal::FileBrowser(_))),
            "a click inside the panel must not close the browser"
        );
    }

    #[test]
    fn an_outside_click_unwinds_only_the_open_file_browser_popup() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::CreateFile, &FileBrowserSession::default());
        browser.state_mut().current_dir = PathBuf::from("/tmp");
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        // `af` opens the new-file name popup over the browser.
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Char('a')),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Char('f')),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(
            matches!(state.modal, Some(Modal::FileBrowser(_))),
            "one outside click unwinds only the name popup"
        );

        // Back on the list, the next `Esc` closes the browser.
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Esc),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert!(
            state.modal.is_none(),
            "the browser was back on the list and the next Esc closed it"
        );
    }

    #[test]
    fn an_outside_click_declines_a_pending_file_browser_delete() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keep.age");
        std::fs::write(&file, b"keep").unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::OpenFile, &FileBrowserSession::default());
        let inner = browser.state_mut();
        inner.current_dir = dir.path().to_path_buf();
        inner.confirm_delete = Some(file.to_string_lossy().to_string());
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(file.exists(), "an outside click must decline the delete");
        assert!(
            matches!(state.modal, Some(Modal::FileBrowser(_))),
            "the browser stays open"
        );

        // The confirmation was cleared: the next `Esc` closes the browser.
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Esc),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert!(
            state.modal.is_none(),
            "the pending delete was declined, not confirmed"
        );
    }

    #[test]
    fn an_outside_click_declines_a_pending_file_browser_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("existing.json");
        std::fs::write(&file, b"keep").unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        let mut browser = BrowserModal::new(
            FileBrowserMode::ExportFile {
                format: ExportFormat::Json,
            },
            &FileBrowserSession::default(),
        );
        let inner = browser.state_mut();
        inner.current_dir = dir.path().to_path_buf();
        inner.confirm_overwrite = Some(file.to_string_lossy().to_string());
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"keep".to_vec(),
            "an outside click must not overwrite the file"
        );
        assert!(
            matches!(state.modal, Some(Modal::FileBrowser(_))),
            "the browser stays open"
        );

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Esc),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert!(
            state.modal.is_none(),
            "the pending overwrite was declined, not confirmed"
        );
    }

    #[test]
    fn a_click_inside_a_pending_file_browser_delete_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keep.age");
        std::fs::write(&file, b"keep").unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::OpenFile, &FileBrowserSession::default());
        let inner = browser.state_mut();
        inner.current_dir = dir.path().to_path_buf();
        inner.confirm_delete = Some(file.to_string_lossy().to_string());
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        // The confirmation's centre sits over the list rows recorded underneath;
        // the browser's early-return guard is what keeps them unreachable.
        let rect = panel(&state);
        click(
            &mut state,
            event::MouseButton::Left,
            rect.x + rect.width / 2,
            rect.y + rect.height / 2,
        );

        assert!(file.exists(), "a click inside the prompt must not delete");
        assert_eq!(
            browser_of(&state).confirm_delete.as_deref(),
            Some(file.to_string_lossy().as_ref()),
            "the confirmation is still pending"
        );
    }

    #[test]
    fn a_click_inside_a_pending_file_browser_overwrite_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("existing.json");
        std::fs::write(&file, b"keep").unwrap();

        let mut state = HomeState::with_config(Configuration::default());
        let mut browser = BrowserModal::new(
            FileBrowserMode::ExportFile {
                format: ExportFormat::Json,
            },
            &FileBrowserSession::default(),
        );
        let inner = browser.state_mut();
        inner.current_dir = dir.path().to_path_buf();
        inner.confirm_overwrite = Some(file.to_string_lossy().to_string());
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        let rect = panel(&state);
        click(
            &mut state,
            event::MouseButton::Left,
            rect.x + rect.width / 2,
            rect.y + rect.height / 2,
        );

        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"keep".to_vec(),
            "a click inside the prompt must not overwrite"
        );
        assert_eq!(
            browser_of(&state).confirm_overwrite.as_deref(),
            Some(file.to_string_lossy().as_ref()),
            "the confirmation is still pending"
        );
    }

    #[test]
    fn an_outside_click_while_the_add_prefix_waits_closes_the_browser() {
        // The `a` add prefix draws nothing and is not a popup, so the panel is
        // still the overlay: an outside click closes the browser rather than
        // consuming the invisible prefix.
        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::CreateFile, &FileBrowserSession::default());
        browser.state_mut().current_dir = PathBuf::from("/tmp");
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        handle_modal_key(
            event::KeyEvent::from(KeyCode::Char('a')),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(
            state.modal.is_none(),
            "a prefix draws no popup, so an outside click closes the browser"
        );
    }

    #[test]
    fn an_outside_click_dismisses_the_file_browser_error() {
        let mut state = HomeState::with_config(Configuration::default());
        let mut browser =
            BrowserModal::new(FileBrowserMode::OpenFile, &FileBrowserSession::default());
        let inner = browser.state_mut();
        inner.current_dir = PathBuf::from("/tmp");
        inner.error = Some("boom".to_string());
        state.modal = Some(Modal::FileBrowser(Box::new(browser)));
        draw_home(&mut state);

        let (x, y) = outside_point(panel(&state));
        click(&mut state, event::MouseButton::Left, x, y);

        assert!(
            matches!(state.modal, Some(Modal::FileBrowser(_))),
            "the error popup closes, not the browser"
        );

        // The error was cleared: the next `Esc` closes the browser.
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        handle_modal_key(
            event::KeyEvent::from(KeyCode::Esc),
            &mut state,
            &mut terminal,
        )
        .unwrap();
        assert!(
            state.modal.is_none(),
            "the error popup was dismissed one level"
        );
    }

    #[test]
    fn a_click_outside_about_still_dismisses_it() {
        // About satisfies the guard's `None` branch and keeps its existing
        // "any left click closes" behaviour.
        let mut state = HomeState::with_config(Configuration::default());
        state.modal = Some(Modal::About(About));
        draw_home(&mut state);

        click(&mut state, event::MouseButton::Left, 0, 0);

        assert!(
            state.modal.is_none(),
            "About still closes on any left click"
        );
    }
}
