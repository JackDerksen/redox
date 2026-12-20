//! Background updates and deadlines, independent of drawing.

use std::time::{Duration, Instant};

use super::EditorState;
use crate::ANIMATION_FRAME_INTERVAL;

// MinUI waits on terminal input. Poll only while a background producer may reply.
pub(super) const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_millis(50);
const TERMINAL_POLL_INTERVAL: Duration = Duration::from_millis(8);
pub(super) const LOADING_TOAST_DELAY: Duration = Duration::from_millis(300);
const PERF_REFRESH_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(super) struct RuntimeState {
    redraw_requested: bool,
    next_animation_frame: Instant,
    next_rain_frame: Instant,
    next_perf_refresh: Instant,
    which_key_visible: bool,
    loading_toast: Option<String>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            redraw_requested: true,
            next_animation_frame: Instant::now(),
            next_rain_frame: Instant::now(),
            next_perf_refresh: Instant::now(),
            which_key_visible: false,
            loading_toast: None,
        }
    }
}

impl EditorState {
    pub(super) fn reset_animation_deadlines(&mut self) {
        let now = Instant::now();
        self.runtime.next_animation_frame = now;
        self.runtime.next_rain_frame = now;
    }

    fn has_transient_animation(&self, now: Instant) -> bool {
        self.one_shot_highlight.is_some()
            || self.assist_fading()
            || self.save_confirmation.is_some()
            || self.pane_focus_transition.is_some()
            || self
                .status_message_fade_start()
                .is_some_and(|start| now >= start)
            || self
                .dashboard
                .as_ref()
                .is_some_and(|dashboard| dashboard.logo_started_at.is_some())
    }

    pub(crate) fn active_loading_toast(&self, now: Instant) -> Option<String> {
        self.active_lsp_loading_toast(now)
            .or_else(|| self.active_update_check_toast(now))
    }

    pub(crate) fn request_redraw(&mut self) {
        self.runtime.redraw_requested = true;
    }

    pub(crate) fn take_redraw_request(&mut self) -> bool {
        std::mem::take(&mut self.runtime.redraw_requested)
    }

    pub(crate) fn update_background(&mut self, now: Instant) -> Duration {
        if self.terminal.poll() {
            self.request_redraw();
        }
        self.maintain_logging(now);
        self.poll_analysis_results();
        self.poll_lsp();
        self.update_assist(now);
        self.poll_finder_results();
        self.poll_todo_scan();
        self.poll_external_file_changes(now);
        self.expire_status_message(now);
        if self
            .save_confirmation
            .is_some_and(|confirmation| now >= confirmation.expires_at)
        {
            self.save_confirmation = None;
            self.request_redraw();
        }
        self.poll_update_check();
        let load_start = Instant::now();
        self.pump_active_loading(self.viewport_height_rows.saturating_sub(1));
        let load_time = load_start.elapsed();
        self.poll_search_preview(now);
        self.poll_substitute_preview();
        self.refresh_substitute_preview();

        self.git.remove_closed_buffers(&self.session);
        for buffer_id in self.views.keys().copied() {
            self.git.refresh_for_buffer(&self.session, buffer_id);
        }
        if let Some(explorer) = &self.explorer {
            self.git
                .refresh_repo_status_for_dir(&explorer.dir_path, now);
        }
        if let Some(root) = self.sidebar_root() {
            let root = root.to_path_buf();
            self.git.refresh_repo_status_for_dir(&root, now);
        }
        if self.git.take_changed() {
            self.request_redraw();
        }

        self.sync_focus(now);
        if let Some(dashboard) = &mut self.dashboard
            && dashboard.logo_started_at.is_some_and(|started_at| {
                now.saturating_duration_since(started_at)
                    >= self.animations.duration(self.animations.dashboard_logo_ms)
            })
        {
            dashboard.logo_started_at = None;
            self.request_redraw();
        }
        if self
            .pane_focus_transition
            .as_ref()
            .is_some_and(|transition| {
                now.saturating_duration_since(transition.started_at) >= transition.duration
            })
        {
            self.pane_focus_transition = None;
            self.request_redraw();
        }
        if self.has_transient_animation(now) && now >= self.runtime.next_animation_frame {
            self.advance_one_shot_highlight(now);
            self.runtime.next_animation_frame = now + ANIMATION_FRAME_INTERVAL;
            self.request_redraw();
        }
        if self.rain_is_active() && now >= self.runtime.next_rain_frame {
            self.advance_rain_animation();
            self.runtime.next_rain_frame = now
                + Duration::from_nanos(1_000_000_000 / u64::from(self.animations.rain_fps.max(1)));
            self.request_redraw();
        }
        let which_key_visible = self.which_key_popup(now).is_some();
        let loading_toast = self.active_loading_toast(now);
        if which_key_visible != self.runtime.which_key_visible
            || loading_toast != self.runtime.loading_toast
        {
            self.runtime.which_key_visible = which_key_visible;
            self.runtime.loading_toast = loading_toast;
            self.request_redraw();
        }
        if self.perf_visible && now >= self.runtime.next_perf_refresh {
            self.runtime.next_perf_refresh = now + PERF_REFRESH_INTERVAL;
            self.request_redraw();
        }
        load_time
    }

    pub(crate) fn next_wake_deadline(&self, now: Instant) -> Option<Instant> {
        if self.runtime.redraw_requested {
            return Some(now);
        }
        let has_file = self.views.keys().any(|id| {
            self.session
                .meta(*id)
                .is_some_and(|meta| meta.path.is_some())
        });
        let loading = self.views.keys().any(|id| {
            self.session
                .buffer_load_status(*id)
                .is_some_and(|status| status.phase == redox_core::BufferLoadPhase::Loading)
        });
        let background_pending = loading
            || self.update_check_can_notify()
            || self.analysis_worker.is_pending()
            || self.finder_index_worker.is_some()
            || self.git.has_pending_work();
        let which_key = self
            .which_key_enabled
            .then(|| self.input.which_key_deadline(self.which_key_delay))
            .flatten()
            .filter(|deadline| {
                !self.runtime.which_key_visible && self.which_key_popup(*deadline).is_some()
            });

        [
            self.event_log.as_ref().map(|log| log.next_maintenance),
            has_file.then_some(self.next_external_file_check_at),
            self.explorer
                .as_ref()
                .and_then(|explorer| self.git.repo_discovery_deadline(&explorer.dir_path)),
            self.sidebar_root()
                .and_then(|root| self.git.repo_discovery_deadline(root)),
            self.explorer
                .as_ref()
                .and_then(|explorer| self.git.repo_change_deadline(&explorer.dir_path)),
            self.sidebar_root()
                .and_then(|root| self.git.repo_change_deadline(root)),
            background_pending.then_some(now + BACKGROUND_POLL_INTERVAL),
            self.terminal.needs_polling().then_some(
                now + if self.terminal.is_visible() {
                    TERMINAL_POLL_INTERVAL
                } else {
                    BACKGROUND_POLL_INTERVAL
                },
            ),
            self.substitute_preview_pending()
                .then_some(now + ANIMATION_FRAME_INTERVAL),
            self.lsp_poll_deadline(now),
            self.assist_wake_deadline(now),
            self.status_msg_expires_at,
            self.status_message_fade_start()
                .filter(|start| *start > now),
            self.search_preview_due,
            which_key,
            self.has_transient_animation(now)
                .then_some(self.runtime.next_animation_frame),
            self.rain_is_active()
                .then_some(self.runtime.next_rain_frame),
            self.perf_visible.then_some(self.runtime.next_perf_refresh),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{InputAction, map_event_with_state};
    use crate::mode::EditorMode;
    use minui::Event;
    use redox_core::EditorSession;

    fn settle(state: &mut EditorState) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            state.update_background(Instant::now());
            if !state.analysis_worker.is_pending()
                && !state.git.has_pending_work()
                && state.pane_focus_transition.is_none()
            {
                state.take_redraw_request();
                return;
            }
            assert!(Instant::now() < deadline, "background work did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn startup_sleeps_until_input_and_timers_redraw_once() {
        let _guard = super::super::global_test_state_lock().lock().unwrap();
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        state.command_open_about();
        settle(&mut state);
        let now = Instant::now();
        state.update_background(now);
        assert!(!state.take_redraw_request());
        assert_eq!(state.next_wake_deadline(now), None);

        state.set_status("temporary");
        assert!(state.take_redraw_request());
        let expiry = state.status_msg_expires_at.unwrap();
        let fade_start = expiry - Duration::from_millis(state.animations.toast_fade_ms);
        assert_eq!(state.next_wake_deadline(now), Some(fade_start));
        assert_eq!(state.status_message_opacity(now), 1.0);
        state.update_background(fade_start);
        assert!(state.take_redraw_request());
        assert_eq!(
            state.next_wake_deadline(fade_start),
            Some(fade_start + ANIMATION_FRAME_INTERVAL)
        );
        let halfway = expiry - Duration::from_millis(75);
        state.update_background(halfway);
        assert!(state.take_redraw_request());
        assert_eq!(state.status_message_opacity(halfway), 0.5);
        assert_eq!(state.status_message_opacity(expiry), 0.0);

        for animations in ["enabled = false", "toast_fade_ms = 0"] {
            state.configure_animations(toml::from_str(animations).unwrap());
            state.take_redraw_request();
            assert_eq!(state.status_message_opacity(halfway), 1.0);
            assert_eq!(state.next_wake_deadline(halfway), Some(expiry));
        }
        state.configure_animations(crate::config::AnimationConfig::default());
        state.animations.toast_fade_ms = u64::MAX;
        assert_eq!(
            state.status_message_fade_start(),
            expiry.checked_sub(super::super::STATUS_MESSAGE_TIMEOUT)
        );
        state.animations.toast_fade_ms = 150;
        state.update_background(expiry);
        assert!(state.take_redraw_request());
        assert!(state.status_msg.is_none());
        assert_eq!(state.next_wake_deadline(expiry), None);

        state.set_status_sticky_lines(vec![(
            "sticky".into(),
            super::super::StatusMessageStyle::Normal,
        )]);
        state.take_redraw_request();
        assert_eq!(state.status_message_fade_start(), None);
        assert_eq!(state.status_message_opacity(expiry), 1.0);
        assert_eq!(state.next_wake_deadline(expiry), None);
        state.clear_status();

        state.command_open_about();
        settle(&mut state);
        map_event_with_state(&mut state.input, EditorMode::Normal, &Event::Character(' '));
        let hint_due = state
            .input
            .which_key_deadline(state.which_key_delay)
            .unwrap();
        assert_eq!(state.next_wake_deadline(now), Some(hint_due));
        // Even if the deadline passes between updating and waiting, it must be serviced.
        assert_eq!(state.next_wake_deadline(hint_due), Some(hint_due));
        state.update_background(hint_due);
        assert!(state.take_redraw_request());
        assert!(state.which_key_popup(hint_due).is_some());
        assert_eq!(
            state.next_wake_deadline(hint_due),
            Some(hint_due + ANIMATION_FRAME_INTERVAL)
        );
        let fade_end = hint_due + Duration::from_millis(state.animations.focus_fade_ms);
        state.update_background(fade_end);
        assert!(state.take_redraw_request());
        assert_eq!(state.next_wake_deadline(fade_end), None);
        state.input.reset_prefixes();
        state.update_background(fade_end);
        assert!(state.take_redraw_request());

        state.animations.yank_highlight_ms = 240;
        state.apply_input(InputAction::YankCurrentLinePrivate { count: 1 }, 80, 24);
        let frame = state
            .one_shot_highlight
            .unwrap()
            .started_at
            .max(state.runtime.next_animation_frame);
        state.one_shot_highlight.as_mut().unwrap().started_at = frame;
        state.update_background(frame + Duration::from_millis(120));
        assert_eq!(state.one_shot_highlight().unwrap().progress(), 0.5);
        state.take_redraw_request();
        state.update_background(frame + Duration::from_millis(240));
        assert!(state.one_shot_highlight().is_none());
        assert!(
            state.take_redraw_request(),
            "the final frame must erase the highlight"
        );

        for source in ["enabled = false", "yank_highlight_ms = 0"] {
            state.configure_animations(toml::from_str(source).unwrap());
            state.apply_input(InputAction::YankCurrentLinePrivate { count: 1 }, 80, 24);
            assert!(state.one_shot_highlight().is_none());
            assert!(!state.has_transient_animation(Instant::now()));
            assert_eq!(state.status_msg.as_deref(), Some("yanked line"));
        }
    }

    #[test]
    fn idle_explorer_discovers_externally_created_repository() {
        let _guard = super::super::global_test_state_lock().lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let nested = root.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let path = nested.join("existing.txt");
        std::fs::write(&path, "unchanged\n").unwrap();
        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        state.open_explorer_at_path(nested.clone()).unwrap();
        settle(&mut state);
        state.clear_status();
        state.take_redraw_request();
        let now = Instant::now();
        state.update_background(now);
        assert!(!state.take_redraw_request());
        let check = state.git.repo_discovery_deadline(&nested).unwrap();
        assert_eq!(state.next_wake_deadline(now), Some(check));
        state.update_background(check);
        assert!(
            !state.git.has_pending_work(),
            "missing metadata needs no Git job"
        );
        assert!(!state.take_redraw_request());
        let next_check = state.git.repo_discovery_deadline(&nested).unwrap();
        assert!(next_check > check);

        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        state.update_background(check);
        assert!(
            !state.git.has_pending_work(),
            "discovery checks are throttled"
        );
        state.update_background(next_check);
        assert!(state.git.has_pending_work());
        settle(&mut state);
        assert_eq!(
            state.git.status_for_path(&path),
            Some(super::super::git::GitFileStatusKind::Added)
        );
        assert_eq!(state.git.repo_discovery_deadline(&nested), None);
    }

    #[test]
    fn sidebar_git_statuses_follow_commits_and_focus_from_outside() {
        use super::super::git::GitFileStatusKind;
        let _guard = super::super::global_test_state_lock().lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args([
                    "-c",
                    "user.name=Redox",
                    "-c",
                    "user.email=redox@example.invalid",
                ])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        let path = root.join("notes.txt");
        std::fs::write(&path, "one\n").unwrap();
        git(&["add", "notes.txt"]);
        git(&["commit", "-q", "-m", "first"]);
        std::fs::write(&path, "two\n").unwrap();

        let mut state = EditorState::new(EditorSession::open_initial_unnamed().unwrap());
        state.set_sidebar_root_for_test(root.clone());
        state.open_sidebar(false);
        settle(&mut state);
        assert_eq!(
            state.git.status_for_path(&path),
            Some(GitFileStatusKind::Modified)
        );

        // An unchanged repository is checked without asking Git again.
        let check = state.git.repo_change_deadline(&root).unwrap();
        assert!(
            state
                .next_wake_deadline(Instant::now())
                .is_some_and(|deadline| deadline <= check)
        );
        state.update_background(check);
        assert!(!state.git.has_pending_work());

        // A commit made elsewhere shows at the next check.
        git(&["commit", "-q", "-am", "second"]);
        state.update_background(check);
        assert!(!state.git.has_pending_work(), "checks are throttled");
        let check = state.git.repo_change_deadline(&root).unwrap();
        state.update_background(check);
        assert!(state.git.has_pending_work());
        settle(&mut state);
        assert_eq!(state.git.status_for_path(&path), None);

        // Edits made elsewhere show when the terminal regains focus.
        std::fs::write(root.join("new.txt"), "new\n").unwrap();
        crate::event_loop::decode_editor_input(
            &mut state,
            &minui::input::KeyboardHandler::new(),
            crossterm::event::Event::FocusGained,
        );
        settle(&mut state);
        assert_eq!(
            state.git.status_for_path(&root.join("new.txt")),
            Some(GitFileStatusKind::Added)
        );
    }

    #[test]
    fn external_reloads_refresh_analysis_for_every_changed_buffer() {
        let _guard = super::super::global_test_state_lock().lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let rust_path = directory.path().join("background.rs");
        let c_path = directory.path().join("active.c");
        std::fs::write(&rust_path, "fn main() {}\n").unwrap();
        std::fs::write(&c_path, "int main(void) { return 0; }\n").unwrap();
        let mut session = EditorSession::open_initial_file(&rust_path).unwrap();
        let rust_id = session.active_id();
        let c_id = session.open_file(&c_path).unwrap();
        let mut state = EditorState::new(session);
        settle(&mut state);
        state.ensure_buffer_analysis(rust_id);
        settle(&mut state);

        let rust_text = "fn main() { let answer = 42; }\n";
        let c_text = "int main(void) { return 42; }\n";
        std::fs::write(&rust_path, rust_text).unwrap();
        std::fs::write(&c_path, c_text).unwrap();
        state.update_background(state.next_external_file_check_at);
        assert_eq!(state.session.active_id(), c_id);
        assert_eq!(
            state.session.buffer(rust_id).unwrap().to_string(),
            rust_text
        );
        assert_eq!(state.session.buffer(c_id).unwrap().to_string(), c_text);
        settle(&mut state);

        for (buffer_id, language) in [
            (c_id, crate::ui::syntax::SyntaxLanguage::C),
            (rust_id, crate::ui::syntax::SyntaxLanguage::Rust),
        ] {
            let view = &state.views[&buffer_id];
            assert!(
                view.syntax_highlighter.has_cache_for(language),
                "reloaded {language:?} buffer lost its syntax analysis"
            );
            assert!(view.delimiter_pair_cache.has_fresh_analysis());
        }
    }

    #[test]
    fn file_checks_and_background_results_do_not_require_rendering() {
        let _guard = super::super::global_test_state_lock().lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("idle.txt");
        std::fs::write(&path, "before\n").unwrap();
        let mut state = EditorState::new(EditorSession::open_initial_file(&path).unwrap());
        settle(&mut state);
        let check = state.next_external_file_check_at;
        assert_eq!(state.next_wake_deadline(Instant::now()), Some(check));
        state.update_background(check);
        assert!(
            !state.take_redraw_request(),
            "unchanged file checks must not redraw"
        );
        std::fs::write(&path, "changed on disk\n").unwrap();
        state.update_background(state.next_external_file_check_at);
        assert!(state.take_redraw_request());
        assert_eq!(
            state.session.active_buffer().to_string(),
            "changed on disk\n"
        );
        assert!(state.next_wake_deadline(Instant::now()).is_some());
        settle(&mut state);
        let active_id = state.session.active_id();
        let version = state.views[&active_id].analysis_version();
        state.request_analysis(active_id, version);
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.analysis_worker.is_pending() {
            state.poll_analysis_results();
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(
            state.take_redraw_request(),
            "analysis results must request a frame"
        );
    }
}
