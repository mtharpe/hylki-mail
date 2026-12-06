//! The one-time notice after an earlier install's data was carried across
//! (see `legacy`): what came over, that the old app is untouched, and how
//! to remove it once everything checks out.

use adw::prelude::*;

use crate::desktop::legacy::Predecessor;
use crate::i18n::{i18n, i18n_f};

#[allow(deprecated)] // adw::MessageDialog: AlertDialog would change how it looks
pub(crate) fn show(parent: &impl IsA<gtk::Window>, from: &'static Predecessor) {
    let same_name = crate::desktop::legacy::same_name(from);
    let heading = if same_name {
        // This app under its old app ID (#111): same name, new identity.
        i18n("Hylki Has a New App ID")
    } else {
        i18n_f("Welcome to Hylki, formerly {old}", &[("old", from.name)])
    };
    let mut body = if same_name {
        i18n_f(
            "Your accounts, settings and cached mail were carried over from the \
             earlier Hylki install ({id}). There is nothing to set up again, and \
             nothing in it was changed or removed. Once everything is here, you \
             can remove it.",
            &[("id", from.app_id)],
        )
    } else {
        i18n_f(
            "Your accounts, settings and cached mail were carried over from {old}. \
             There is nothing to set up again, and nothing in {old} was changed or \
             removed. Once everything is here, you can remove {old}.",
            &[("old", from.name)],
        )
    };
    if crate::desktop::legacy::default_mailer().is_some_and(|p| std::ptr::eq(p, from)) {
        body.push_str("\n\n");
        body.push_str(&if same_name {
            i18n(
                "The earlier Hylki install is still the app your desktop opens email \
                 links with. To hand that to this one, choose Hylki under Default Apps \
                 in Settings.",
            )
        } else {
            i18n_f(
                "{old} is still the app your desktop opens email links with. To hand \
                 that to Hylki, choose it under Default Apps in Settings.",
                &[("old", from.name)],
            )
        });
    }
    // The wordmark sits above the title, so the whole content is one child
    // rather than the dialog's own heading and body (which nothing can go
    // above).
    let dialog = crate::ui::dialog::message_dialog(Some(parent.as_ref()), None, None);
    dialog.set_size_request(480, -1);

    let content = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let wm_pic = crate::ui::welcome::wordmark_picture(120);
    let wm_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    wm_frame.set_size_request(120, crate::ui::welcome::wordmark_height(120.0));
    let wm = gtk::Overlay::new();
    wm.set_child(Some(&wm_frame));
    wm.add_overlay(&wm_pic);
    wm.set_clip_overlay(&wm_pic, true);
    wm.set_halign(gtk::Align::Center);
    wm.set_margin_bottom(6);
    content.append(&wm);

    let title = gtk::Label::new(Some(&heading));
    title.add_css_class("title-2");
    title.set_wrap(true);
    title.set_justify(gtk::Justification::Center);
    content.append(&title);

    let text = gtk::Label::new(Some(&body));
    text.set_wrap(true);
    text.set_justify(gtk::Justification::Center);
    content.append(&text);

    if crate::desktop::platform::is_flatpak() {
        let caption = gtk::Label::new(Some(
            if same_name {
                i18n("To remove the earlier install, run:")
            } else {
                i18n_f("To remove {old}, run:", &[("old", from.name)])
            }
            .as_str(),
        ));
        caption.set_xalign(0.0);
        caption.set_margin_top(6);
        caption.add_css_class("dim-label");
        caption.add_css_class("caption");
        content.append(&caption);
        content.append(&command_row(&format!("flatpak uninstall {}", from.app_id)));
    }
    dialog.set_extra_child(Some(&content));

    dialog.add_response("ok", &i18n("Got It"));
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("ok");
    dialog.present();
}

/// A command in a monospace field with a Copy button.
fn command_row(cmd: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let text = gtk::Label::builder()
        .label(cmd)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .selectable(true)
        .xalign(0.0)
        .hexpand(true)
        .margin_start(10)
        .margin_end(10)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    text.add_css_class("monospace");
    let frame = gtk::Frame::new(None);
    frame.add_css_class("view");
    frame.set_child(Some(&text));
    frame.set_hexpand(true);
    row.append(&frame);
    let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
    copy.set_tooltip_text(Some(i18n("Copy").as_str()));
    copy.set_valign(gtk::Align::Center);
    {
        let cmd = cmd.to_string();
        copy.connect_clicked(move |b| {
            b.clipboard().set_text(&cmd);
            b.set_icon_name("verified-checkmark-symbolic");
            let b = b.clone();
            gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(1200), move || {
                b.set_icon_name("edit-copy-symbolic");
            });
        });
    }
    row.append(&copy);
    row
}

/// Before anything is carried over (#111, review of PR #89): the earlier
/// app is running with its mail cache open, and a copy taken now could be
/// torn. Says so and waits for the user to close the notice; the app then
/// quits without having made anything, and the next start carries over.
pub(crate) fn old_app_running(from: &'static Predecessor) {
    if !crate::ui::cache_unlock::init_gtk() {
        tracing::error!("no display to say the earlier app is running; quitting");
        return;
    }
    let (heading, body) = if crate::desktop::legacy::same_name(from) {
        (
            i18n("Quit the Earlier Hylki First"),
            i18n_f(
                "The earlier Hylki install ({id}) is still running, so its mail \
                 cannot be copied safely yet. Quit it, including its icon in the \
                 top bar if it has one, then open Hylki again: your accounts, \
                 settings and mail come across then.",
                &[("id", from.app_id)],
            ),
        )
    } else {
        (
            i18n_f("Quit {old} First", &[("old", from.name)]),
            i18n_f(
                "{old} is still running, so its mail cannot be copied safely yet. \
                 Quit it, including its icon in the top bar if it has one, then \
                 open Hylki again: your accounts, settings and mail come across \
                 then.",
                &[("old", from.name)],
            ),
        )
    };
    let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
    dialog.add_response("quit", &i18n("Quit"));
    dialog.set_default_response(Some("quit"));
    dialog.set_close_response("quit");
    crate::ui::cache_unlock::choose(&dialog);
}
