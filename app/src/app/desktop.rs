//! Keeps the tray, the taskbar and the computer's power state in step with the app.

use super::*;
use crate::desktop_shell::{wakefulness, AwayChange, ShellState};
use crate::settings::NotificationLevel;

impl LanvoxApp {
    /// Closing the main window hides it in the tray instead, unless quitting for real.
    pub(super) fn keep_in_tray_on_close(&mut self, ctx: &egui::Context) {
        if !crate::desktop_shell::HAS_TRAY
            || !self.settings.close_to_tray
            || self.screenshot.is_some()
            || crate::desktop_shell::quitting()
            || !ctx
                .input(|i| i.viewport().visible().unwrap_or(true) && i.viewport().close_requested())
        {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.save_drafts();
        if !self.settings.tray_hint_shown {
            self.settings.tray_hint_shown = true;
            self.save_preferences();
            crate::notifications::notify(
                "O Lanvox continua aberto",
                "Ele fica na área de notificação. Use Sair do Lanvox no menu do ícone para encerrar.",
            );
        }
    }

    /// Unread messages in destinations allowed to alert for every message, on every host.
    pub(super) fn alert_unread(&self) -> u32 {
        let now = crate::model::now_secs();
        let active = self.view.as_ref().map_or(0, |view| {
            view.unread
                .iter()
                .filter(|(channel, _)| {
                    let preference = self.channel_notification_preference(**channel);
                    preference.level == NotificationLevel::All && preference.muted_until <= now
                })
                .fold(0u32, |sum, (_, count)| sum.saturating_add(*count))
        });
        self.host_sessions()
            .iter()
            .filter(|session| !session.active)
            .fold(active, |sum, session| sum.saturating_add(session.unread))
    }

    pub(super) fn update_desktop_shell(&mut self, frame: &eframe::Frame) {
        if self.screenshot.is_some() || self.demo {
            return;
        }
        self.shell.attach(frame);
        let in_call = self
            .view
            .as_ref()
            .is_some_and(|view| view.my_voice().channel.is_some());
        let me = self.me();
        let state = ShellState {
            connected: in_call,
            muted: self.audio_shared.muted.load(Ordering::Relaxed),
            deafened: self.audio_shared.deafened.load(Ordering::Relaxed),
            speaking: in_call
                && self
                    .view
                    .as_ref()
                    .is_some_and(|view| view.speaking.contains(&me)),
            unread: if self.notifications_paused() {
                0
            } else {
                self.alert_unread()
            },
        };
        self.shell.show(state, self.settings.taskbar_badge);
        if std::mem::take(&mut self.attention) {
            self.shell.request_attention();
        }
        let video = self.share.is_some() || self.camera.is_some() || !self.watching.is_empty();
        self.shell.keep_awake(wakefulness(in_call, video));
        self.update_auto_away();
    }

    fn update_auto_away(&mut self) {
        let Some(idle) = self.shell.idle_due() else {
            return;
        };
        let Some(profile) = self.view.as_ref().and_then(|view| {
            view.workspace
                .profiles
                .iter()
                .find(|profile| profile.user == view.me)
                .cloned()
        }) else {
            return;
        };
        let minutes = self.settings.auto_away_minutes;
        let change = self.shell.away.step(
            minutes > 0,
            Duration::from_secs(u64::from(minutes.max(1)) * 60),
            idle,
            profile.presence,
        );
        let presence = match change {
            AwayChange::None => return,
            AwayChange::GoAway => Presence::Away,
            AwayChange::Return => Presence::Online,
        };
        self.workspace(crate::model::WorkspaceCommand::UpdateProfile {
            status: profile.status,
            presence,
            avatar: profile.avatar,
        });
    }
}
