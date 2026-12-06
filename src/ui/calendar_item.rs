//! The dialog that makes an event or a task from a message (#564): a title,
//! where it goes, when, and notes, all filled in from the message first.
//!
//! An `adw::MessageDialog`, as Add to Contacts is (see `ui::dialog`).

mod time;

pub(crate) use time::local_instants;

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime};
use gtk::glib;

use crate::calendar::{Found, Item, ItemKind, Source, When};
use crate::i18n::{i18n, ni18n_f};
use crate::ui::contacts_page::book_label_factory;

/// The width of the dialog's form, in pixels.
const FORM_WIDTH: i32 = 400;

/// What the dialog opens with.
pub(crate) struct Start {
    pub(crate) kind: ItemKind,
    pub(crate) summary: String,
    pub(crate) notes: String,
    /// The date and times read from selected text (#637), each set in
    /// place of the default where it was found.
    pub(crate) found: Found,
    /// Where an item went last time, chosen again if it is still offered.
    pub(crate) last_source: String,
    /// The alarms the last event had, chosen again; a found event's own
    /// alarms instead.
    pub(crate) last_alarms: Vec<u32>,
    /// An event's start and end, filled in from a found event; `None`
    /// starts at the next whole hour.
    pub(crate) when: Option<When>,
    /// Where an event happens, filled in from a found event.
    pub(crate) location: Option<String>,
}

/// Show the dialog over `parent`, and hand it back so it can be brought
/// forward again. `done` gets the item and the UID of the calendar or task
/// list picked, or `None` with no `sources` to pick from.
#[allow(deprecated)] // adw::MessageDialog, see ui::dialog
pub(crate) fn show(
    parent: &gtk::Window,
    start: Start,
    sources: Vec<Source>,
    done: impl Fn(Item, Option<String>) + 'static,
) -> gtk::Window {
    let kind = start.kind;
    let heading = match kind {
        ItemKind::Event => i18n("New Event"),
        ItemKind::Task => i18n("New Task"),
    };
    let dialog = crate::ui::dialog::message_dialog(Some(parent), Some(&heading), None);
    dialog.add_response("cancel", &i18n("Cancel"));
    // With nothing in EDS the item goes to the calendar application, which
    // asks again; the button says where it is going.
    let confirm = if sources.is_empty() {
        i18n("Open in Calendar")
    } else {
        i18n("Add")
    };
    dialog.add_response("add", &confirm);
    dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("add"));
    dialog.set_close_response("cancel");

    let form = gtk::ListBox::new();
    form.add_css_class("boxed-list");
    form.set_selection_mode(gtk::SelectionMode::None);

    let title = adw::EntryRow::new();
    title.set_title(&i18n("Title"));
    title.set_text(start.summary.trim());
    form.append(&title);

    let source_row = (!sources.is_empty()).then(|| {
        let row = adw::ComboRow::new();
        row.set_title(&match kind {
            ItemKind::Event => i18n("Calendar"),
            ItemKind::Task => i18n("Task list"),
        });
        let labels: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();
        row.set_model(Some(&gtk::StringList::new(&labels)));
        // The stock popup cuts a calendar's name short, and two Google
        // calendars named by address differ only in the part it cuts (#685).
        row.set_factory(Some(&book_label_factory(true)));
        row.set_list_factory(Some(&book_label_factory(false)));
        if let Some(i) = sources.iter().position(|s| s.uid == start.last_source) {
            row.set_selected(i as u32);
        }
        form.append(&row);
        row
    });

    // Snapshot once: a travel-related host change must not reinterpret fields
    // already entered in an open dialog.
    let now = crate::datefmt::local_now();
    let zone = now.timezone();
    let zone_row = adw::ActionRow::new();
    zone_row.set_title(&crate::i18n::i18n_f(
        "Time zone: {zone}",
        &[("zone", zone.identifier().as_str())],
    ));
    zone_row.set_subtitle(&i18n(
        "This dialog keeps this time zone until it is closed.",
    ));
    form.append(&zone_row);
    let changed: Rc<RefCell<Option<Weak<dyn Fn()>>>> = Default::default();
    let callbacks = changed.clone();
    let notify: Rc<dyn Fn()> = Rc::new(move || {
        if let Some(f) = callbacks.borrow().as_ref().and_then(Weak::upgrade) {
            f();
        }
    });
    let when: Rc<dyn Fn() -> Result<(When, Vec<u32>), String>> = match kind {
        ItemKind::Event => event_rows(
            &form,
            &start.last_alarms,
            &now,
            start.when,
            &start.found,
            notify,
        ),
        ItemKind::Task => task_rows(&form, &now, &start.found),
    };

    let location = (kind == ItemKind::Event).then(|| {
        let row = adw::EntryRow::new();
        row.set_title(&i18n("Location"));
        row.set_text(start.location.as_deref().unwrap_or("").trim());
        form.append(&row);
        row
    });

    let notes = gtk::TextView::new();
    notes.set_wrap_mode(gtk::WrapMode::WordChar);
    notes.set_top_margin(8);
    notes.set_bottom_margin(8);
    notes.set_left_margin(10);
    notes.set_right_margin(10);
    notes.buffer().set_text(start.notes.trim());
    notes.buffer().place_cursor(&notes.buffer().start_iter());
    let scroller = gtk::ScrolledWindow::new();
    scroller.set_hscrollbar_policy(gtk::PolicyType::Never);
    scroller.set_min_content_height(140);
    scroller.set_max_content_height(140);
    scroller.add_css_class("card");
    scroller.set_overflow(gtk::Overflow::Hidden);
    scroller.set_child(Some(&notes));
    let notes_label = gtk::Label::new(Some(&i18n("Note")));
    notes_label.set_halign(gtk::Align::Start);
    notes_label.add_css_class("heading");

    let bx = gtk::Box::new(gtk::Orientation::Vertical, 12);
    // A message dialog's own width leaves a row with a date and a time too
    // little room for its title, more so in a long translation or a large
    // font (#564).
    bx.set_width_request(FORM_WIDTH);
    bx.append(&form);
    let error = gtk::Label::new(None);
    error.set_wrap(true);
    error.add_css_class("error");
    error.set_visible(false);
    bx.append(&error);
    bx.append(&notes_label);
    bx.append(&scroller);
    dialog.set_extra_child(Some(&bx));

    let (weak_dialog, weak_title, weak_error) =
        (dialog.downgrade(), title.downgrade(), error.downgrade());
    let read_when = when.clone();
    let validate: Rc<dyn Fn()> = Rc::new(move || {
        let (Some(dialog), Some(title), Some(error)) = (
            weak_dialog.upgrade(),
            weak_title.upgrade(),
            weak_error.upgrade(),
        ) else {
            return;
        };
        let result = read_when();
        dialog.set_response_enabled("add", !title.text().trim().is_empty() && result.is_ok());
        if let Err(message) = result {
            error.set_text(&message);
            error.set_visible(true);
        } else {
            error.set_visible(false);
        }
    });
    *changed.borrow_mut() = Some(Rc::downgrade(&validate));
    let validation = Rc::downgrade(&validate);
    title.connect_changed(move |_| {
        if let Some(f) = validation.upgrade() {
            f();
        }
    });
    validate();

    dialog.connect_response(None, move |_, resp| {
        let _keep_validation_alive = &validate;
        if resp != "add" {
            return;
        }
        let buffer = notes.buffer();
        let Ok((when, alarms)) = when() else { return };
        let item = Item {
            kind,
            summary: title.text().trim().to_string(),
            notes: buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string(),
            when,
            alarms,
            location: location
                .as_ref()
                .map(|row| row.text().trim().to_string())
                .filter(|text| !text.is_empty()),
        };
        let source = source_row
            .as_ref()
            .and_then(|row| sources.get(row.selected() as usize))
            .map(|s| s.uid.clone());
        done(item, source);
    });
    dialog.present();
    dialog.upcast()
}

/// All day, Starts, Ends and two alarms. Moving the start takes the end
/// along, so the event keeps its length.
fn event_rows(
    form: &gtk::ListBox,
    last_alarms: &[u32],
    now: &glib::DateTime,
    initial: Option<When>,
    found: &Found,
    notify: Rc<dyn Fn()>,
) -> Rc<dyn Fn() -> Result<(When, Vec<u32>), String>> {
    let (begin, finish) = event_span(found, now);
    let start = Moment::new(begin.clone());
    let end = Moment::new(finish);
    let all_day = adw::SwitchRow::new();
    all_day.set_title(&i18n("All day"));
    match initial {
        Some(When::Timed { start: s, end: e }) => {
            start.set(s);
            end.set(e.max(s));
        }
        Some(When::AllDay { first, last }) => {
            all_day.set_active(true);
            start.set_date_only(first);
            end.set_date_only(last.max(first));
        }
        Some(When::Due(_)) | None => {
            // A day written without a time is taken for the whole day.
            all_day.set_active(found.date.is_some() && found.start.is_none());
        }
    }
    form.append(&all_day);
    form.append(&start.row(&i18n("Starts")));
    form.append(&end.row(&i18n("Ends")));
    let alarms = [
        alarm_row(&i18n("Alarm"), last_alarms.first().copied()),
        alarm_row(&i18n("Second alarm"), last_alarms.get(1).copied()),
    ];
    for (row, _) in &alarms {
        form.append(row);
    }
    for m in [&start, &end] {
        all_day
            .bind_property("active", &m.time, "visible")
            .invert_boolean()
            .sync_create()
            .build();
    }
    let duration = Rc::new(Cell::new(end.at().unwrap_or(0) - start.at().unwrap_or(0)));
    {
        let (start_now, end_now, all_day_now) = (start.weak(), end.weak(), all_day.downgrade());
        let was_date = Cell::new(start.date.get());
        let duration = duration.clone();
        start.connect_changed(move || {
            let (Some(start), Some(end), Some(all_day)) =
                (start_now(), end_now(), all_day_now.upgrade())
            else {
                return;
            };
            let before = was_date.replace(start.date.get());
            if all_day.is_active() {
                let delta = start.date.get() - before;
                if let Some(day) = end.date.get().checked_add_signed(delta) {
                    end.set_date_only(day);
                }
            } else if let Some(after) = start.at() {
                end.set(after + duration.get());
            }
        });
    }
    {
        let (start_now, end_now, all_day_now) = (start.weak(), end.weak(), all_day.downgrade());
        let duration = duration.clone();
        end.connect_changed(move || {
            let (Some(start), Some(end), Some(all_day)) =
                (start_now(), end_now(), all_day_now.upgrade())
            else {
                return;
            };
            if !all_day.is_active() {
                if let (Some(s), Some(e)) = (start.at(), end.at()) {
                    if e > s {
                        duration.set(e - s);
                    }
                }
            }
        });
    }
    start.connect_changed({
        let notify = notify.clone();
        move || notify()
    });
    end.connect_changed({
        let notify = notify.clone();
        move || notify()
    });
    let (start_now, end_now) = (start.weak(), end.weak());
    all_day.connect_active_notify(move |row| {
        if !row.is_active() {
            if let (Some(start), Some(end)) = (start_now(), end_now()) {
                if let (Some(s), Some(e)) = (start.at(), end.at()) {
                    if e > s {
                        duration.set(e - s);
                    }
                }
            }
        }
        notify();
    });
    Rc::new(move || {
        let when = if all_day.is_active() {
            if end.date.get() < start.date.get() {
                return Err(i18n("The end date must not be before the start date."));
            }
            When::AllDay {
                first: start.date.get(),
                last: end.date.get().max(start.date.get()),
            }
        } else {
            let s = start.selected_time()?;
            let e = end.selected_time()?;
            if e <= s {
                return Err(i18n("The end time must be after the start time."));
            }
            When::Timed {
                start: s,
                end: e.max(s),
            }
        };
        let mut picked: Vec<u32> = alarms
            .iter()
            .filter_map(|(row, options)| options.get(row.selected() as usize).copied().flatten())
            .collect();
        // The same alarm twice would go off twice.
        picked.dedup();
        Ok((when, picked))
    })
}

/// The alarms offered, in minutes before the start, the ones GNOME Calendar
/// offers and one at the start itself.
const ALARMS: [Option<u32>; 10] = [
    None,
    Some(0),
    Some(5),
    Some(10),
    Some(15),
    Some(30),
    Some(60),
    Some(24 * 60),
    Some(2 * 24 * 60),
    Some(7 * 24 * 60),
];

/// When one of the event's alarms goes off, `last` picked first, with
/// the alarms it offers in order.
fn alarm_row(title: &str, last: Option<u32>) -> (adw::ComboRow, Vec<Option<u32>>) {
    let options = alarm_options(last);
    let labels: Vec<String> = options.iter().map(|a| alarm_label(*a)).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    let row = adw::ComboRow::new();
    row.set_title(title);
    row.set_model(Some(&gtk::StringList::new(&labels)));
    row.set_list_factory(Some(&book_label_factory(false)));
    if let Some(i) = options.iter().position(|a| *a == last) {
        row.set_selected(i as u32);
    }
    (row, options)
}

/// The alarms offered, with `last` among them in its place even when it is
/// none of the usual ones: a calendar's own default reminder, or an
/// all-day event's 9:00 AM the day before.
fn alarm_options(last: Option<u32>) -> Vec<Option<u32>> {
    let mut options = ALARMS.to_vec();
    if !options.contains(&last) {
        options.push(last);
        options.sort();
    }
    options
}

fn alarm_label(alarm: Option<u32>) -> String {
    const DAY: u32 = 24 * 60;
    let Some(m) = alarm else {
        return i18n("None");
    };
    let count = |n: u32| n.to_string();
    match m {
        0 => i18n("At the start"),
        m if m % (7 * DAY) == 0 => {
            let n = m / (7 * DAY);
            ni18n_f(
                "{n} week before",
                "{n} weeks before",
                n,
                &[("n", &count(n))],
            )
        }
        m if m % DAY == 0 => {
            let n = m / DAY;
            ni18n_f("{n} day before", "{n} days before", n, &[("n", &count(n))])
        }
        m if m % 60 == 0 => {
            let n = m / 60;
            ni18n_f(
                "{n} hour before",
                "{n} hours before",
                n,
                &[("n", &count(n))],
            )
        }
        n => ni18n_f(
            "{n} minute before",
            "{n} minutes before",
            n,
            &[("n", &count(n))],
        ),
    }
}

/// Due, with a switch: a task has no due day unless one is given.
fn task_rows(
    form: &gtk::ListBox,
    now: &glib::DateTime,
    found: &Found,
) -> Rc<dyn Fn() -> Result<(When, Vec<u32>), String>> {
    let due = found
        .date
        .and_then(|d| at_noon(&now.timezone(), d))
        .unwrap_or_else(|| now.clone());
    let due = Moment::new(due);
    due.time.set_visible(false);
    let on = gtk::Switch::new();
    on.set_active(found.date.is_some());
    on.set_valign(gtk::Align::Center);
    on.bind_property("active", &due.button, "sensitive")
        .sync_create()
        .build();
    let row = due.row(&i18n("Due"));
    row.add_suffix(&on);
    row.set_activatable_widget(Some(&on));
    form.append(&row);
    Rc::new(move || {
        Ok((
            When::Due(on.is_active().then(|| due.date.get())),
            Vec::new(),
        ))
    })
}

/// Where an event starts and ends: what `found` gives, the next whole hour
/// from `now` and an hour after it for the rest, all resolved in the
/// dialog's own zone. A day with no time keeps that hour, for the All day
/// switch turned off.
fn event_span(found: &Found, now: &glib::DateTime) -> (glib::DateTime, glib::DateTime) {
    let zone = now.timezone();
    let default = time::next_hour_from(now);
    let day = found.date.unwrap_or_else(|| time::date(now));
    let default_time = NaiveTime::from_hms_opt(default.hour() as u32, default.minute() as u32, 0)
        .expect("GLib clock time");
    let start = found
        .start
        .and_then(|t| instant(&zone, day.and_time(t)))
        .or_else(|| found.date.and_then(|d| instant(&zone, d.and_time(default_time))))
        .unwrap_or_else(|| default.clone());
    let last = found.last.unwrap_or_else(|| time::date(&start));
    let end = found
        .end
        .and_then(|t| {
            let end = instant(&zone, last.and_time(t))?;
            // "10pm-1am" ends the next day.
            if end.to_unix() <= start.to_unix() {
                instant(&zone, last.succ_opt()?.and_time(t))
            } else {
                Some(end)
            }
        })
        .or_else(|| {
            let at = NaiveTime::from_hms_opt(start.hour() as u32, start.minute() as u32, 0)?;
            instant(&zone, found.last?.and_time(at))?.add_hours(1).ok()
        })
        .unwrap_or_else(|| start.add_hours(1).unwrap_or_else(|_| default.clone()));
    (start, end)
}

/// Midday of `day` in `zone`, for a task due on a whole day.
fn at_noon(zone: &glib::TimeZone, day: NaiveDate) -> Option<glib::DateTime> {
    instant(zone, day.and_hms_opt(12, 0, 0)?)
}

/// The earliest instant `local` names in `zone`.
fn instant(zone: &glib::TimeZone, local: NaiveDateTime) -> Option<glib::DateTime> {
    let at = *time::local_instants(zone, local).first()?;
    glib::DateTime::from_unix_utc(at)
        .ok()?
        .to_timezone(zone)
        .ok()
}
/// A day on a button that opens a calendar, and a time on one that opens
/// an hour and a minute: side by side, they leave the row its title.
#[derive(Clone)]
struct Moment {
    date: Rc<Cell<NaiveDate>>,
    button: gtk::MenuButton,
    calendar: gtk::Calendar,
    hour: gtk::SpinButton,
    minute: gtk::SpinButton,
    /// The time's button, hidden for a whole day.
    time: gtk::MenuButton,
    zone: glib::TimeZone,
    occurrence: gtk::DropDown,
    fold_date: Rc<Cell<Option<NaiveDate>>>,
    updating: Rc<Cell<bool>>,
}

impl Moment {
    fn new(at: glib::DateTime) -> Self {
        let calendar = gtk::Calendar::new();
        crate::ui::flat_calendar::style(&calendar);
        let popover = gtk::Popover::new();
        popover.set_child(Some(&calendar));
        let button = gtk::MenuButton::new();
        button.set_popover(Some(&popover));
        button.set_valign(gtk::Align::Center);
        let spin = |max: f64, step: f64| {
            let s = gtk::SpinButton::with_range(0.0, max, step);
            s.set_wrap(true);
            s.set_numeric(true);
            s.set_orientation(gtk::Orientation::Vertical);
            s.connect_output(|s| {
                s.set_text(&format!("{:02}", s.value_as_int()));
                glib::Propagation::Stop
            });
            s
        };
        let (hour, minute) = (spin(23.0, 1.0), spin(59.0, 5.0));
        let spins = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        spins.append(&hour);
        spins.append(&gtk::Label::new(Some(":")));
        spins.append(&minute);
        let time_popover = gtk::Popover::new();
        let occurrence = gtk::DropDown::from_strings(&[
            &i18n("Choose occurrence…"),
            &i18n("First occurrence"),
            &i18n("Second occurrence"),
        ]);
        occurrence.set_visible(false);
        let time_fields = gtk::Box::new(gtk::Orientation::Vertical, 8);
        time_fields.append(&spins);
        time_fields.append(&occurrence);
        time_popover.set_child(Some(&time_fields));
        let time = gtk::MenuButton::new();
        time.set_popover(Some(&time_popover));
        time.set_valign(gtk::Align::Center);
        let m = Moment {
            date: Rc::new(Cell::new(time::date(&at))),
            button,
            calendar,
            hour,
            minute,
            time,
            zone: at.timezone(),
            occurrence,
            fold_date: Default::default(),
            updating: Default::default(),
        };
        m.set(at.to_unix());
        for spin in [&m.hour, &m.minute] {
            let me = m.weak();
            spin.connect_value_changed(move |_| {
                if let Some(m) = me() {
                    if !m.updating.get() {
                        m.show_time();
                    }
                }
            });
        }
        let me = m.weak();
        m.occurrence.connect_selected_notify(move |_| {
            if let Some(m) = me() {
                if !m.updating.get() {
                    m.show_time();
                }
            }
        });
        let me = m.weak();
        crate::ui::flat_calendar::on_date_change(&m.calendar, move |c| {
            let Some(me) = me() else { return };
            if me.updating.get() {
                return;
            }
            let d = c.date();
            if let Some(day) =
                NaiveDate::from_ymd_opt(d.year(), d.month() as u32, d.day_of_month() as u32)
            {
                me.show_date(day);
                me.show_time();
            }
        });
        let popover = popover.downgrade();
        m.calendar.connect_day_selected(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
        m
    }

    fn row(&self, title: &str) -> adw::ActionRow {
        let row = adw::ActionRow::new();
        row.set_title(title);
        // A title too long even so ends in an ellipsis rather than breaking
        // letter by letter.
        row.set_title_lines(1);
        let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        suffix.append(&self.button);
        suffix.append(&self.time);
        row.add_suffix(&suffix);
        row
    }

    /// Weak widget handles prevent signal callbacks retaining the editor.
    fn weak(&self) -> impl Fn() -> Option<Self> {
        let (button, calendar, hour, minute, time, occurrence) = (
            self.button.downgrade(),
            self.calendar.downgrade(),
            self.hour.downgrade(),
            self.minute.downgrade(),
            self.time.downgrade(),
            self.occurrence.downgrade(),
        );
        let (date, zone, fold_date, updating) = (
            self.date.clone(),
            self.zone.clone(),
            self.fold_date.clone(),
            self.updating.clone(),
        );
        move || {
            Some(Self {
                button: button.upgrade()?,
                calendar: calendar.upgrade()?,
                hour: hour.upgrade()?,
                minute: minute.upgrade()?,
                time: time.upgrade()?,
                occurrence: occurrence.upgrade()?,
                date: date.clone(),
                zone: zone.clone(),
                fold_date: fold_date.clone(),
                updating: updating.clone(),
            })
        }
    }

    fn candidates(&self) -> Vec<i64> {
        self.date
            .get()
            .and_hms_opt(
                self.hour.value_as_int() as u32,
                self.minute.value_as_int() as u32,
                0,
            )
            .map(|local| time::local_instants(&self.zone, local))
            .unwrap_or_default()
    }

    fn selected_time(&self) -> Result<i64, String> {
        let candidates = self.candidates();
        match candidates.as_slice() {
            [only]=>Ok(*only),
            []=>Err(i18n("This local time does not exist because the clocks move forward. Choose another time.")),
            _=>self.occurrence.selected().checked_sub(1).and_then(|i|candidates.get(i as usize)).copied().ok_or_else(||i18n("This time occurs twice. Open its time menu and choose the first or second occurrence.")),
        }
    }

    fn at(&self) -> Option<i64> {
        self.selected_time().ok()
    }

    fn set(&self, timestamp: i64) {
        let Some(at) = glib::DateTime::from_unix_utc(timestamp)
            .ok()
            .and_then(|d| d.to_timezone(&self.zone).ok())
        else {
            return;
        };
        self.updating.set(true);
        self.show_date(time::date(&at));
        self.hour.set_value(at.hour() as f64);
        self.minute.set_value(at.minute() as f64);
        let candidates = self.candidates();
        if candidates.len() > 1 {
            self.fold_date.set(Some(self.date.get()));
            self.occurrence.set_selected(
                candidates.iter().position(|t| *t == timestamp).unwrap_or(0) as u32 + 1,
            );
        } else {
            self.fold_date.set(None);
        }
        self.calendar.select_day(&at);
        self.show_time();
        self.updating.set(false);
    }

    fn set_date_only(&self, day: NaiveDate) {
        self.updating.set(true);
        self.show_date(day);
        if let Ok(noon) =
            glib::DateTime::from_utc(day.year(), day.month() as i32, day.day() as i32, 12, 0, 0.0)
        {
            self.calendar.select_day(&noon);
        }
        self.show_time();
        self.updating.set(false);
    }

    fn show_date(&self, day: NaiveDate) {
        self.date.set(day);
        // A date-only label must never shift to another day during travel.
        if let Ok(noon) =
            glib::DateTime::from_utc(day.year(), day.month() as i32, day.day() as i32, 12, 0, 0.0)
        {
            self.button.set_label(&crate::datefmt::calendar_date(&noon));
        }
    }

    fn show_time(&self) {
        let repeated = self.candidates().len() > 1;
        self.occurrence.set_visible(repeated);
        if repeated {
            if self.fold_date.replace(Some(self.date.get())) != Some(self.date.get()) {
                self.occurrence.set_selected(0);
            }
        } else {
            self.fold_date.set(None);
        }
        let text = self
            .at()
            .and_then(|t| glib::DateTime::from_unix_utc(t).ok())
            .and_then(|d| d.to_timezone(&self.zone).ok())
            .map(|d| {
                let text = crate::datefmt::time_at(&d);
                if repeated {
                    format!("{text} {}", d.format("%Z %:z").unwrap_or_default())
                } else {
                    text
                }
            })
            .unwrap_or_else(|| {
                format!(
                    "{:02}:{:02}",
                    self.hour.value_as_int(),
                    self.minute.value_as_int()
                )
            });
        self.time.set_label(&text);
    }

    /// Run only after user edits, not intermediate programmatic field updates.
    fn connect_changed(&self, f: impl Fn() + 'static) {
        let f = Rc::new(f);
        let g = f.clone();
        let updating = self.updating.clone();
        crate::ui::flat_calendar::on_date_change(&self.calendar, move |_| {
            if !updating.get() {
                g();
            }
        });
        let g = f.clone();
        let updating = self.updating.clone();
        self.hour.connect_value_changed(move |_| {
            if !updating.get() {
                g();
            }
        });
        let g = f.clone();
        let updating = self.updating.clone();
        self.minute.connect_value_changed(move |_| {
            if !updating.get() {
                g();
            }
        });
        let updating = self.updating.clone();
        self.occurrence.connect_selected_notify(move |_| {
            if !updating.get() {
                f();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_found_events_alarm_is_offered_in_its_place() {
        assert_eq!(alarm_options(Some(15)), ALARMS.to_vec());
        assert_eq!(alarm_options(None), ALARMS.to_vec());
        let options = alarm_options(Some(15 * 60));
        assert_eq!(options.len(), ALARMS.len() + 1);
        let i = options.iter().position(|a| *a == Some(900)).unwrap();
        assert_eq!((options[i - 1], options[i + 1]), (Some(60), Some(24 * 60)));
    }

    #[test]
    #[ignore = "needs a GTK display"]
    #[allow(deprecated)]
    fn travel_calendar_fields_keep_their_zone_and_validate_dst() {
        gtk::init().unwrap();
        adw::init().unwrap();
        let zone = |name| glib::TimeZone::from_identifier(Some(name)).unwrap();
        let tokyo = glib::DateTime::new(&zone("Asia/Tokyo"), 2026, 11, 5, 0, 30, 0.0).unwrap();
        let moment = Moment::new(tokyo.clone());
        assert_eq!(moment.zone.identifier(), "Asia/Tokyo");
        assert_eq!(moment.at(), Some(tokyo.to_unix()));
        assert_eq!(
            moment.date.get(),
            NaiveDate::from_ymd_opt(2026, 11, 5).unwrap()
        );
        let nominal = glib::DateTime::from_utc(2026, 11, 5, 12, 0, 0.0).unwrap();
        assert_eq!(
            moment.button.label().unwrap(),
            crate::datefmt::calendar_date(&nominal)
        );
        moment.hour.set_value(9.0);
        assert_eq!(
            moment.at(),
            Some(
                glib::DateTime::new(&zone("Asia/Tokyo"), 2026, 11, 5, 9, 30, 0.0)
                    .unwrap()
                    .to_unix()
            )
        );

        // A move that keeps the day of the month (1 December to 1 January)
        // sends GTK no `day-selected`; the date must follow it all the same
        // (#83: the dialog check below failed whenever the default end fell
        // on the 1st, as it does from 22:00 UTC on 30 November).
        let first = Moment::new(glib::DateTime::new(&zone("UTC"), 2026, 12, 1, 9, 0, 0.0).unwrap());
        let edits = Rc::new(Cell::new(0));
        first.connect_changed({
            let edits = edits.clone();
            move || edits.set(edits.get() + 1)
        });
        first
            .calendar
            .select_day(&glib::DateTime::from_utc(1900, 1, 1, 12, 0, 0.0).unwrap());
        assert_eq!(
            first.date.get(),
            NaiveDate::from_ymd_opt(1900, 1, 1).unwrap()
        );
        assert!(edits.get() > 0, "a same-day move is an edit");
        assert_eq!(
            first.at(),
            Some(
                glib::DateTime::from_utc(1900, 1, 1, 9, 0, 0.0)
                    .unwrap()
                    .to_unix()
            )
        );

        let new_york = zone("America/New_York");
        let gap = Moment::new(glib::DateTime::new(&new_york, 2026, 3, 8, 1, 30, 0.0).unwrap());
        gap.hour.set_value(2.0);
        assert!(gap.selected_time().is_err());
        assert_eq!(gap.time.label().unwrap(), "02:30");
        gap.hour.set_value(3.0);
        assert!(gap.selected_time().is_ok());

        let fold = Moment::new(glib::DateTime::new(&new_york, 2026, 11, 1, 0, 30, 0.0).unwrap());
        fold.hour.set_value(1.0);
        assert!(fold.occurrence.get_visible());
        assert!(
            fold.selected_time().is_err(),
            "a repeated hour needs an explicit choice"
        );
        fold.occurrence.set_selected(1);
        let first = fold.selected_time().unwrap();
        assert!(fold.time.label().unwrap().contains("-04:00"));
        fold.occurrence.set_selected(2);
        assert_eq!(fold.selected_time().unwrap() - first, 3600);
        assert!(fold.time.label().unwrap().contains("-05:00"));
        // Reading a known instant must preserve its side of the repeated hour.
        fold.set(first);
        assert_eq!(fold.at(), Some(first));

        let form = gtk::ListBox::new();
        let read = event_rows(
            &form,
            &[],
            &glib::DateTime::new(&new_york, 2026, 3, 8, 0, 30, 0.0).unwrap(),
            None,
            &Found::default(),
            Rc::new(|| {}),
        );
        let (When::Timed { start, end }, _) = read().unwrap() else {
            panic!("timed event")
        };
        assert_eq!(
            end - start,
            3600,
            "default duration crosses the DST gap as one elapsed hour"
        );
        fn descendants(widget: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
            out.push(widget.clone());
            let mut child = widget.first_child();
            while let Some(w) = child {
                child = w.next_sibling();
                descendants(&w, out);
            }
        }
        let mut widgets = Vec::new();
        descendants(form.upcast_ref(), &mut widgets);
        let hours = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk::SpinButton>().ok())
            .collect::<Vec<_>>();
        assert_eq!(hours.len(), 4);
        hours[0].set_value(2.0);
        assert!(
            read().is_err(),
            "never substitute Unix zero for a skipped time"
        );
        hours[0].set_value(3.0);
        assert!(read().is_ok());
        let all_day = widgets
            .iter()
            .find_map(|w| w.clone().downcast::<adw::SwitchRow>().ok())
            .unwrap();
        all_day.set_active(true);
        let (When::AllDay { first, last }, _) = read().unwrap() else {
            panic!("date-only event")
        };
        assert_eq!(
            (first, last),
            (
                NaiveDate::from_ymd_opt(2026, 3, 8).unwrap(),
                NaiveDate::from_ymd_opt(2026, 3, 8).unwrap()
            )
        );

        let form = gtk::ListBox::new();
        let due = task_rows(&form, &tokyo, &Found::default());
        let mut widgets = Vec::new();
        descendants(form.upcast_ref(), &mut widgets);
        let enabled = widgets
            .iter()
            .find_map(|w| w.clone().downcast::<gtk::Switch>().ok())
            .unwrap();
        enabled.set_active(true);
        assert_eq!(
            due().unwrap().0,
            When::Due(Some(NaiveDate::from_ymd_opt(2026, 11, 5).unwrap()))
        );
        let form = gtk::ListBox::new();
        let read = event_rows(
            &form,
            &[],
            &glib::DateTime::new(&new_york, 2026, 3, 7, 1, 30, 0.0).unwrap(),
            None,
            &Found::default(),
            Rc::new(|| {}),
        );
        let mut widgets = Vec::new();
        descendants(form.upcast_ref(), &mut widgets);
        let all_day = widgets
            .iter()
            .find_map(|w| w.clone().downcast::<adw::SwitchRow>().ok())
            .unwrap();
        all_day.set_active(true);
        let calendars = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk::Calendar>().ok())
            .collect::<Vec<_>>();
        calendars[0].select_day(&glib::DateTime::new(&new_york, 2026, 3, 8, 12, 0, 0.0).unwrap());
        let day = NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        assert_eq!(
            read().unwrap().0,
            When::AllDay {
                first: day,
                last: day
            },
            "all-day movement must ignore a hidden 02:00 in the DST gap"
        );

        // Exercise the real Add-button validation, not only the read closure.
        let parent = gtk::Window::new();
        parent.present();
        let added = Rc::new(Cell::new(false));
        let result = added.clone();
        show(
            &parent,
            Start {
                kind: ItemKind::Event,
                summary: "Travel meeting".into(),
                notes: String::new(),
                found: Found::default(),
                last_source: String::new(),
                last_alarms: vec![],
                when: None,
                location: None,
            },
            vec![],
            move |_, _| result.set(true),
        );
        let tops = gtk::Window::toplevels();
        #[allow(deprecated)]
        let dialog = (0..tops.n_items())
            .filter_map(|i| tops.item(i).and_downcast::<adw::MessageDialog>())
            .find(|d| d.heading().is_some_and(|s| s == "New Event"))
            .unwrap();
        assert!(dialog.is_response_enabled("add"));
        let mut widgets = Vec::new();
        descendants(dialog.upcast_ref(), &mut widgets);
        let title = widgets
            .iter()
            .find_map(|w| {
                w.clone()
                    .downcast::<adw::EntryRow>()
                    .ok()
                    .filter(|r| r.title() == "Title")
            })
            .unwrap();
        title.set_text("");
        assert!(!dialog.is_response_enabled("add"));
        title.set_text("Travel meeting");
        assert!(dialog.is_response_enabled("add"));
        let calendars = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk::Calendar>().ok())
            .collect::<Vec<_>>();
        assert_eq!(calendars.len(), 2);
        let original = calendars[1].date();
        calendars[1].select_day(&glib::DateTime::from_utc(1900, 1, 1, 12, 0, 0.0).unwrap());
        assert!(
            !dialog.is_response_enabled("add"),
            "backwards ranges must not be silently clamped"
        );
        calendars[1].select_day(&original);
        assert!(dialog.is_response_enabled("add"));
        dialog.response("cancel");
        parent.close();
        assert!(!added.get(), "cancel must not create a calendar item");
    }
}
