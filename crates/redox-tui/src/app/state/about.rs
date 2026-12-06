use redox_core::{BufferId, Pos};

use super::{EditorMode, EditorState};

const ABOUT_MESSAGE: &str = "Thank you for using Redox.\nAn editor made by Jack Derksen.";
const ABOUT_LINKS: [AboutLink; 3] = [
    AboutLink {
        label: "GitHub",
        text: "github.com/JackDerksen/redox",
        url: "https://github.com/JackDerksen/redox",
    },
    AboutLink {
        label: "Crates.io",
        text: "crates.io/crates/redox-editor",
        url: "https://crates.io/crates/redox-editor",
    },
    AboutLink {
        label: "More of my work",
        text: "viis.dev/projects",
        url: "https://viis.dev/projects",
    },
];

/// A link on the about page: what it is, how it reads, and where it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AboutLink {
    pub label: &'static str,
    pub text: &'static str,
    pub url: &'static str,
}

#[derive(Debug, Clone)]
pub struct AboutPopup {
    pub title: String,
    pub version: String,
    pub message: String,
    pub links: [AboutLink; 3],
}

#[derive(Debug, Clone)]
pub(super) struct AboutState {
    pub(super) buffer_id: BufferId,
    pub(super) return_to_buffer_id: BufferId,
}

impl EditorState {
    pub fn about_popup(&self) -> Option<AboutPopup> {
        let about = self.about.as_ref()?;
        if about.buffer_id != self.session.active_id() {
            return None;
        }

        Some(AboutPopup {
            title: "About".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            message: ABOUT_MESSAGE.to_string(),
            links: ABOUT_LINKS,
        })
    }

    /// Opens an about page link in the default browser.
    pub(crate) fn open_about_link(&mut self, url: &str) {
        let Some(link) = about_link(url) else {
            return;
        };
        match open_in_browser(link.url) {
            Ok(()) => self.set_status(format!("opening {}", link.text)),
            Err(error) => self.set_status_error(format!("could not open {}: {error}", link.text)),
        }
    }

    /// Copies an about page link to the system clipboard.
    pub(crate) fn copy_about_link(&mut self, url: &str) {
        let Some(link) = about_link(url) else {
            return;
        };
        self.copy_to_system_clipboard(link.url.to_string(), format!("copied {}", link.text));
    }

    pub fn about_background_buffer_id(&self) -> Option<BufferId> {
        let about = self.about.as_ref()?;
        if about.buffer_id != self.session.active_id() {
            return None;
        }
        self.session
            .buffer(about.return_to_buffer_id)
            .map(|_| about.return_to_buffer_id)
    }

    pub(super) fn about_is_active(&self) -> bool {
        self.about
            .as_ref()
            .is_some_and(|about| about.buffer_id == self.session.active_id())
    }

    pub(crate) fn command_open_about(&mut self) {
        if self.about_is_active() {
            let _ = self.close_active_surface_buffer();
            self.mode = EditorMode::Normal;
            self.clear_status();
            return;
        }

        if self.active_buffer_is_surface() {
            let _ = self.close_active_surface_buffer();
        }

        self.open_about_buffer();
        self.mode = EditorMode::Normal;
        self.clear_status();
    }

    fn open_about_buffer(&mut self) {
        let return_to = self.session.active_id();
        let about_text = format!(
            "Redox {}\n{}\n{}\n{}",
            env!("CARGO_PKG_VERSION"),
            ABOUT_MESSAGE,
            ABOUT_LINKS[0].text,
            ABOUT_LINKS[1].text
        );
        let about_id = self.session.open_ui_buffer("about", &about_text);
        self.session.mark_active_clean();

        let view = self.views.entry(about_id).or_default();
        view.cursor.cursor = Pos::zero();
        view.cursor.follow.top_margin_rows = 0;
        view.cursor.follow.bottom_margin_rows = 0;
        view.invalidate_render_caches();

        self.about = Some(AboutState {
            buffer_id: about_id,
            return_to_buffer_id: return_to,
        });
    }
}

fn about_link(url: &str) -> Option<AboutLink> {
    ABOUT_LINKS.into_iter().find(|link| link.url == url)
}

/// Hands `url` to the platform's opener without waiting for the browser.
#[cfg(not(test))]
fn open_in_browser(url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", ""]);
        command
    } else {
        Command::new("xdg-open")
    };
    let mut child = command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Reap the opener once it has handed the link over.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
thread_local! {
    static OPENED_LINKS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Tests record links instead of opening a browser.
#[cfg(test)]
fn open_in_browser(url: &str) -> std::io::Result<()> {
    OPENED_LINKS.with(|links| links.borrow_mut().push(url.to_string()));
    Ok(())
}

#[cfg(test)]
pub(crate) fn take_opened_links() -> Vec<String> {
    OPENED_LINKS.with(|links| links.take())
}
