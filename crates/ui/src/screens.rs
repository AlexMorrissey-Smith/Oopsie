//! The screens, one function each. Every screen asks one question or does one job, in plain
//! words (`AGENTS.md §2.3`, `docs/design.md`).

use crate::app::{App, Opening, Screen, What, default_copy_dest, verdict_words};
use crate::words::{self, count, thousands};
use eframe::egui::{self, Align, Layout, Rect, Sense, Ui, pos2, vec2};
use oopsie_recovery::model::{Chance, Drive, DriveKind, Found, Kind};
use oopsie_recovery::recover::human_size;
use oopsie_ui_kit::draw;
use oopsie_ui_kit::theme::{self, Text, Theme};
use oopsie_ui_kit::widgets::{self as w, PlaceIcon};

/// Draws the current screen.
pub fn show(app: &mut App, ui: &mut Ui) {
    let t = theme::current(ui.ctx());
    match app.screen {
        Screen::Start => start(app, ui, &t),
        Screen::Help => help(app, ui, &t),
        Screen::WhatHappened => what_happened(app, ui, &t),
        Screen::Permission => permission(app, ui, &t),
        Screen::Scanning => scanning(app, ui, &t),
        Screen::Results => results(app, ui, &t),
        Screen::Save => save(app, ui, &t),
        Screen::Done => done(app, ui, &t),
        Screen::Failing => failing(app, ui, &t),
        Screen::Copying => copying(app, ui, &t),
        Screen::ThisComputer => this_computer(app, ui, &t),
        Screen::More => more(app, ui, &t),
        Screen::LostParts => lost_parts(app, ui, &t),
    }
}

/// A page with the standard margins.
fn page(ui: &mut Ui, t: &Theme, top: f32, add: impl FnOnce(&mut Ui)) {
    let m = t.page_margin as i8;
    egui::Frame::new()
        .inner_margin(egui::Margin {
            left: m,
            right: m,
            top: top as i8,
            bottom: 30,
        })
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            add(ui);
        });
}

/// Draws into `rect` without moving the layout cursor.
fn at(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    add(&mut child);
}

fn gap(ui: &mut Ui, h: f32) {
    ui.add_space(h);
}

fn icon_for(kind: DriveKind) -> PlaceIcon {
    match kind {
        DriveKind::MemoryCard => PlaceIcon::Card,
        DriveKind::UsbDrive | DriveKind::Other => PlaceIcon::Usb,
        DriveKind::ThisComputer => PlaceIcon::Computer,
        DriveKind::DiskImage => PlaceIcon::Image,
    }
}

fn footer(ui: &mut Ui, t: &Theme, left: &str, right: Option<&str>) -> bool {
    let mut clicked = false;
    let h = 24.0;
    let bottom = ui.max_rect().bottom();
    let rect = Rect::from_min_max(
        pos2(ui.max_rect().left(), bottom - h),
        pos2(ui.max_rect().right(), bottom),
    );
    at(ui, rect, |ui| {
        ui.horizontal(|ui| {
            w::text(ui, Text::Small, left, t.text_faint, rect.width() - 160.0);
            if let Some(r) = right {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    clicked = w::faint_link(ui, Text::Small, r).clicked();
                });
            }
        });
    });
    clicked
}

// ---------------------------------------------------------------------------------------------

fn start(app: &mut App, ui: &mut Ui, t: &Theme) {
    page(ui, t, 52.0, |ui| {
        let width = ui.available_width();
        w::text(ui, Text::Headline, "Where were your files?", t.text, width);
        gap(ui, 12.0);
        w::text(
            ui,
            Text::Lead,
            "Choose the card or drive they were on. Oopsie only reads it, so nothing on it changes.",
            t.text_dim,
            560.0,
        );
        gap(ui, 40.0);
        let likely = app
            .drives
            .iter()
            .find(|d| d.kind == DriveKind::MemoryCard)
            .or_else(|| app.drives.iter().find(|d| d.kind == DriveKind::UsbDrive))
            .cloned();
        let others: Vec<Drive> = app
            .drives
            .iter()
            .filter(|d| Some(&d.path) != likely.as_ref().map(|l| &l.path))
            .filter(|d| app.show_all || d.kind != DriveKind::ThisComputer || d.is_boot)
            .cloned()
            .collect();
        ui.horizontal_top(|ui| {
            // The likely drive, drawn big.
            let pick_w = 190.0 + 32.0 + 270.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(pick_w, 260.0), Sense::click());
            let card = Rect::from_min_size(rect.min + vec2(5.0, 6.0), vec2(190.0, 248.0));
            let text_x = card.right() + 32.0;
            if let Some(d) = &likely {
                if resp.hovered() {
                    ui.painter().rect_filled(rect.expand(18.0), egui::CornerRadius::same(18), theme::hex(0x252527));
                }
                let (amount, unit) = words::size_parts(d.size);
                if d.kind == DriveKind::MemoryCard {
                    draw::card(ui.painter(), card, t, &d.name, &amount, &unit);
                } else {
                    let r = Rect::from_center_size(card.center(), vec2(120.0, 120.0));
                    draw::usb_stick(ui.painter(), Rect::from_center_size(r.center(), vec2(40.0, 40.0)), t);
                }
                let mut y = rect.top() + 6.0;
                let line = |ui: &mut Ui, y: &mut f32, style: Text, s: &str, c, gap_after: f32| {
                    let g = ui.painter().layout_job(style.job(s, c, 270.0));
                    let h = g.size().y;
                    ui.painter().galley(pos2(text_x, *y), g, c);
                    *y += h + gap_after;
                };
                line(ui, &mut y, Text::CardName, words::kind_title(d.kind), t.text, 10.0);
                let place_line = if d.kind == DriveKind::MemoryCard { "In the card reader now".to_string() } else { format!("{}, plugged in now", d.name) };
                line(ui, &mut y, Text::Body, &place_line, t.text_dim, 18.0);
                line(ui, &mut y, Text::Body, &words::chance_line(d), t.text_soft, 24.0);
                let label = if d.kind == DriveKind::MemoryCard { "Look on this card" } else { "Look on this drive" };
                let g = ui.painter().layout_job(Text::Strong.job(label, t.accent_ink, f32::INFINITY));
                let br = Rect::from_min_size(pos2(text_x, y), g.size() + vec2(44.0, 24.0));
                let fill = if resp.hovered() { t.accent_hover } else { t.accent };
                ui.painter().rect_filled(br, egui::CornerRadius::same(t.radius_button), fill);
                ui.painter().galley(br.min + vec2(22.0, 12.0), g, t.accent_ink);
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    app.choose(d.clone());
                }
            } else {
                // No card yet: the card drawn faint, and what to do.
                let faint = Theme { object: t.raised, object_detail: t.object, object_metal: t.object_detail, ..t.clone() };
                draw::card_body(ui.painter(), card, &faint, true);
                let mut y = rect.top() + 6.0;
                for (style, s, c, g) in [
                    (Text::CardName, "Put your memory card in", t.text, 10.0),
                    (Text::Body, "Use the card reader in your computer, or a USB card reader. Oopsie will see it as soon as it's in.", t.text_dim, 0.0),
                ] {
                    let gl = ui.painter().layout_job(style.job(s, c, 270.0));
                    let h = gl.size().y;
                    ui.painter().galley(pos2(text_x, y), gl, c);
                    y += h + g;
                }
            }
            ui.add_space(72.0);
            ui.vertical(|ui| {
                let list_w = ui.available_width().max(260.0);
                w::text(ui, Text::Small, "Somewhere else", t.text_faint, list_w);
                gap(ui, 6.0);
                for d in &others {
                    let title = if d.kind == DriveKind::ThisComputer { words::this_computer_title().to_string() } else { d.name.clone() };
                    let sub = words::chance_line(d);
                    if w::place(ui, icon_for(d.kind), &title, &sub, list_w).clicked() {
                        app.choose(d.clone());
                    }
                }
                if !others.iter().any(|d| d.kind == DriveKind::ThisComputer) {
                    let sub = "Low chance. Oopsie will show you better places to look.";
                    if w::place(ui, PlaceIcon::Computer, words::this_computer_title(), sub, list_w).clicked() {
                        app.chosen = None;
                        app.screen = Screen::ThisComputer;
                    }
                }
                gap(ui, 18.0);
                if w::link(ui, Text::Body, "My card isn't here").clicked() {
                    app.screen = Screen::Help;
                }
            });
        });
        if footer(
            ui,
            t,
            "Until you're done, don't put the card back in the camera or save anything to it.",
            Some("More options"),
        ) {
            app.screen = Screen::More;
        }
    });
}

fn help(app: &mut App, ui: &mut Ui, t: &Theme) {
    page(ui, t, 40.0, |ui| {
        if w::back(ui).clicked() {
            app.screen = Screen::Start;
        }
        gap(ui, 28.0);
        w::text(ui, Text::Headline, "Let's find your card", t.text, 700.0);
        gap(ui, 28.0);
        let steps = [
            (
                "Push the card all the way in",
                "Label side up. In a laptop's slot it clicks or stops firmly.",
            ),
            (
                "Try a different reader or port",
                "Card readers wear out. A USB card reader costs little and often helps.",
            ),
            (
                "If your computer offers to format the card, say no",
                "Choose Ignore or Cancel. Formatting would make recovery harder.",
            ),
            (
                "Wait a few seconds",
                "This screen checks again by itself. The card appears on the first screen as soon as it's seen.",
            ),
        ];
        for (i, (title, sub)) in steps.iter().enumerate() {
            ui.horizontal_top(|ui| {
                w::text(ui, Text::Answer, format!("{}", i + 1), t.text_faint, 32.0);
                ui.vertical(|ui| {
                    w::text(ui, Text::Answer, *title, t.text_body, 640.0);
                    w::text(ui, Text::Body, *sub, t.text_dim, 640.0);
                });
            });
            gap(ui, 20.0);
        }
        if app.drives.iter().any(|d| d.kind == DriveKind::MemoryCard) {
            gap(ui, 8.0);
            if w::primary(ui, "Your card is here now").clicked() {
                app.screen = Screen::Start;
            }
        }
    });
}

fn what_happened(app: &mut App, ui: &mut Ui, t: &Theme) {
    let kind = app
        .chosen
        .as_ref()
        .map_or(DriveKind::MemoryCard, |d| d.kind);
    let noun = words::noun(kind);
    page(ui, t, 40.0, |ui| {
        if w::back(ui).clicked() {
            app.screen = Screen::Start;
        }
        gap(ui, 28.0);
        w::text(
            ui,
            Text::Headline,
            format!("What happened to the {noun}?"),
            t.text,
            800.0,
        );
        gap(ui, 28.0);
        let width = ui.available_width().min(720.0);
        let on = if kind == DriveKind::MemoryCard {
            "on the camera or the computer"
        } else {
            "on the computer"
        };
        let answers = [
            (What::Deleted, "I deleted photos by mistake", on.to_string()),
            (
                What::Formatted,
                "I formatted it",
                if kind == DriveKind::MemoryCard {
                    "in the camera or on a computer".into()
                } else {
                    "on a computer".into()
                },
            ),
            (
                What::Missing,
                "Some photos are missing",
                format!("photos I took aren't on the {noun}"),
            ),
            (
                What::WontOpen,
                "It won't open",
                "it says it needs formatting, or shows no photos".to_string(),
            ),
            (
                What::Struggling,
                "It's very slow or keeps freezing",
                "it may be wearing out".to_string(),
            ),
        ];
        for (what, title, sub) in answers {
            if w::answer(ui, title, &sub, width).clicked() {
                app.answered(what);
            }
            gap(ui, 4.0);
        }
        gap(ui, 24.0);
        if w::link(ui, Text::Lead, "I'm not sure. Just look.").clicked() {
            app.answered(What::NotSure);
        }
    });
}

fn permission(app: &mut App, ui: &mut Ui, t: &Theme) {
    let kind = app
        .chosen
        .as_ref()
        .map_or(DriveKind::MemoryCard, |d| d.kind);
    page(ui, t, 40.0, |ui| {
        if w::back(ui).clicked() {
            app.screen = Screen::WhatHappened;
        }
        gap(ui, 28.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(520.0);
                let (title, body, how) = if cfg!(target_os = "macos") {
                    ("Your Mac will ask for your password", "To look at every part of the card, including the parts with deleted photos, Oopsie needs your permission once.", "Use Touch ID, or click Use Password and type the password you use to log in to this Mac.")
                } else if cfg!(windows) {
                    ("Oopsie needs permission to read the card", "To look at every part of the card, including the parts with deleted photos, Oopsie must run as administrator.", "If Windows asks whether to let Oopsie make changes, click Yes. Oopsie still only reads the card.")
                } else {
                    ("Your computer will ask for your password", "To look at every part of the card, including the parts with deleted photos, Oopsie needs your permission once.", "Type the password you use to log in, then confirm.")
                };
                w::text(ui, Text::Headline, title, t.text, 520.0);
                gap(ui, 16.0);
                w::text(ui, Text::Lead, body, t.text_dim, 520.0);
                gap(ui, 12.0);
                w::text(ui, Text::Lead, how, t.text_soft, 520.0);
                gap(ui, 26.0);
                w::promise(ui, "Oopsie only reads the card", 520.0);
                gap(ui, 10.0);
                w::promise(ui, &format!("Your password goes to {}, never to Oopsie", words::this_computer()), 520.0);
                gap(ui, 10.0);
                w::promise(ui, "Nothing is sent over the internet", 520.0);
            });
            if cfg!(target_os = "macos") {
                ui.add_space(64.0);
                prompt_picture(ui, t, kind);
            }
        });
        let bottom = ui.max_rect().bottom();
        let rect = Rect::from_min_max(
            pos2(ui.max_rect().left(), bottom - 60.0),
            pos2(ui.max_rect().right(), bottom),
        );
        at(ui, rect, |ui| {
            ui.horizontal(|ui| match &app.opening {
                Opening::Waiting => {
                    w::text(
                        ui,
                        Text::Lead,
                        "Waiting for your password",
                        t.text_dim,
                        400.0,
                    );
                }
                Opening::Refused(why) => {
                    let why = why.clone();
                    if w::primary(ui, "Try again").clicked() {
                        app.start_scan();
                    }
                    ui.add_space(18.0);
                    w::text(ui, Text::Body, &why, t.warning_text, 600.0);
                }
                Opening::Idle => {
                    if w::primary(ui, "Start looking").clicked() {
                        app.start_scan();
                    }
                }
            });
        });
    });
}

/// The app icon as a texture, decoded once per context.
fn app_icon(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let id = egui::Id::NULL.with("oopsie-app-icon");
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(tex);
    }
    let bytes = include_bytes!("../../../apps/oopsie/assets/icon-256.png");
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let color = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
    let tex = ctx.load_texture("oopsie-app-icon", color, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}

/// A drawing of the macOS prompt, so the real one isn't a surprise.
fn prompt_picture(ui: &mut Ui, t: &Theme, kind: DriveKind) {
    let (rect, _) = ui.allocate_exact_size(vec2(300.0, 300.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, egui::CornerRadius::same(24), theme::hex(0x2B2B2D));
    p.rect_stroke(
        rect,
        egui::CornerRadius::same(24),
        egui::Stroke::new(1.0, theme::hex(0x3C3C3E)),
        egui::StrokeKind::Inside,
    );
    let x = rect.left() + 24.0;
    let width = rect.width() - 48.0;
    let mut y = rect.top() + 24.0;
    // Oopsie's own icon, as macOS shows it in the prompt.
    let tile = Rect::from_min_size(pos2(x - 4.0, y - 4.0), vec2(56.0, 56.0));
    if let Some(icon) = app_icon(ui.ctx()) {
        p.image(
            icon.id(),
            tile,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
    y += 48.0 + 14.0;
    let title = p.layout_job(Text::Strong.job("Oopsie wants to make changes.", t.text_body, width));
    let h = title.size().y;
    p.galley(pos2(x, y), title, t.text_body);
    y += h + 6.0;
    let body = p.layout_job(Text::Small.job(
        crate::app::permission_prompt(kind, false),
        t.text_dim,
        width,
    ));
    let h = body.size().y;
    p.galley(pos2(x, y), body, t.text_dim);
    y += h + 16.0;
    let first = Rect::from_min_size(pos2(x, y), vec2(width, 30.0));
    p.rect_filled(first, egui::CornerRadius::same(15), theme::hex(0x48484A));
    p.rect_stroke(
        first.expand(2.0),
        egui::CornerRadius::same(17),
        egui::Stroke::new(2.0, theme::hex(0x3478F6)),
        egui::StrokeKind::Inside,
    );
    w::centred(p, first, "Use Password", Text::Small, t.text_body);
    let second = Rect::from_min_size(pos2(x, y + 38.0), vec2(width, 30.0));
    p.rect_filled(second, egui::CornerRadius::same(15), theme::hex(0x3A3A3C));
    w::centred(p, second, "Cancel", Text::Small, t.text_body);
    let g = p.layout_job(Text::Note.job(
        "What you'll see. The window comes from macOS.",
        t.text_faint,
        300.0,
    ));
    p.galley(pos2(rect.left(), rect.bottom() + 10.0), g, t.text_faint);
}

fn scanning(app: &mut App, ui: &mut Ui, t: &Theme) {
    let d = app.chosen.clone();
    let name = d.as_ref().map(|d| d.name.clone()).unwrap_or_default();
    let kind = d.as_ref().map_or(DriveKind::MemoryCard, |d| d.kind);
    let noun = words::noun(kind);
    let (photos, videos, other) = app.counts();
    page(ui, t, 44.0, |ui| {
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(300.0, 400.0), Sense::hover());
            let card = Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(300.0, 392.0));
            draw::card_map(ui.painter(), card, t, &name, &app.cells());
            ui.add_space(72.0);
            ui.vertical(|ui| {
                let width = ui.available_width().min(560.0);
                gap(ui, 8.0);
                let heading = if app.opening == Opening::Waiting && app.job.is_none() {
                    format!("Opening the {noun}")
                } else if app.finished {
                    "Finished looking".to_string()
                } else if app.paused() {
                    "Paused".to_string()
                } else {
                    format!("Looking through your {noun}")
                };
                w::text(ui, Text::Headline, &heading, t.text, width);
                gap(ui, 22.0);
                if app.stage == Some(oopsie_recovery::model::Stage::Names) && !app.paused() {
                    w::progress_busy(ui, width.min(460.0));
                } else {
                    w::progress(ui, app.fraction as f32, width.min(460.0));
                }
                gap(ui, 10.0);
                let pct = (app.fraction * 100.0).floor() as u32;
                let mut line = if app.stage == Some(oopsie_recovery::model::Stage::Names) {
                    format!("First, reading the list of what's on the {noun}")
                } else {
                    format!("{pct}% of the {noun} checked")
                };
                if let Some(left) = app.time_left() {
                    line.push_str(&format!(". {left}"));
                }
                w::text(ui, Text::Body, &line, t.text_dim, width);
                gap(ui, 28.0);
                ui.horizontal(|ui| {
                    big_count(ui, t, photos, "photo found", "photos found");
                    ui.add_space(44.0);
                    big_count(ui, t, videos, "video found", "videos found");
                    if other > 0 {
                        ui.add_space(44.0);
                        big_count(ui, t, other, "other file", "other files");
                    }
                });
                gap(ui, 22.0);
                let note = if let Some(p) = &app.problem {
                    p.clone()
                } else if app.finished {
                    if photos + videos + other == 0 {
                        format!("Oopsie didn't find any photos on this {noun}. If photos were taken after the ones you lost, they may have been replaced.")
                    } else {
                        format!("Oopsie looked through the whole {noun}.")
                    }
                } else {
                    format!("It's safe to wait. Nothing on the {noun} is changed, and you can look at what's found while Oopsie keeps going.")
                };
                w::text(ui, Text::Body, &note, t.text_dim, width.min(460.0));
                if app.bad_areas > 0 {
                    gap(ui, 10.0);
                    let s = format!("Some parts of the {noun} are hard to read. They're shown in red.");
                    w::text(ui, Text::Body, &s, t.warning_text, width.min(460.0));
                    if w::link(ui, Text::Body, "What should I do?").clicked() {
                        app.screen = Screen::Failing;
                    }
                }
                gap(ui, 34.0);
                ui.horizontal(|ui| {
                    let label = if app.finished { "See what's found" } else { "See what's found so far" };
                    if w::primary(ui, label).clicked() {
                        app.screen = Screen::Results;
                    }
                    ui.add_space(12.0);
                    if !app.finished {
                        if w::secondary(ui, if app.paused() { "Carry on" } else { "Pause" }).clicked() {
                            app.toggle_pause();
                        }
                        ui.add_space(4.0);
                        if w::quiet(ui, "Stop").clicked() {
                            app.stop();
                        }
                    } else if w::quiet(ui, "Start again").clicked() {
                        app.start_over();
                    }
                });
                gap(ui, 18.0);
                w::text(ui, Text::Note, format!("On the {noun}: bright squares hold photos Oopsie found. Dim squares are checked."), t.text_faint, width);
            });
        });
    });
}

fn big_count(ui: &mut Ui, t: &Theme, n: usize, one: &str, many: &str) {
    ui.vertical(|ui| {
        w::text(ui, Text::Count, thousands(n as u64), t.text, f32::INFINITY);
        w::text(
            ui,
            Text::Body,
            if n == 1 { one } else { many },
            t.text_dim,
            f32::INFINITY,
        );
    });
}

// ---------------------------------------------------------------------------------------------

fn results(app: &mut App, ui: &mut Ui, t: &Theme) {
    let noun = app.chosen.as_ref().map_or("card", |d| words::noun(d.kind));
    let (photos, videos, other) = app.counts();
    let pick = app.to_save();
    let pick_n = pick.len();
    let pick_bytes: u64 = pick.iter().map(|f| f.size).sum();
    drop(pick);
    egui::Panel::bottom("results-bar")
        .frame(egui::Frame::NONE)
        .show_separator_line(false)
        .show(ui, |ui| {
            w::bottom_bar(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        let what = if pick_n == 0 {
                            "Click the photos you want back".to_string()
                        } else {
                            format!(
                                "{} chosen, {}",
                                thousands(pick_n as u64),
                                human_size(pick_bytes)
                            )
                        };
                        w::text(ui, Text::Body, &what, t.text_body, 600.0);
                        let rest = app.good_not_picked();
                        ui.horizontal(|ui| {
                            if rest > 0 {
                                let label = if other == 0 {
                                    format!("Choose all {} that open fine", thousands(rest as u64))
                                } else {
                                    format!(
                                        "Choose all {} files that open fine",
                                        thousands(rest as u64)
                                    )
                                };
                                if w::link(ui, Text::Small, &label).clicked() {
                                    app.pick_all_good();
                                }
                                ui.add_space(16.0);
                            }
                            if pick_n > 0 && w::link(ui, Text::Small, "Clear").clicked() {
                                app.picked.clear();
                            }
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let enabled = pick_n > 0;
                        let r = ui
                            .add_enabled_ui(enabled, |ui| w::primary(ui, "Get my photos back"))
                            .inner;
                        if r.clicked() && enabled {
                            app.check_dest();
                            app.screen = Screen::Save;
                        }
                        ui.add_space(12.0);
                        if !app.finished && w::quiet(ui, "Back to the search").clicked() {
                            app.screen = Screen::Scanning;
                        }
                    });
                });
            });
        });
    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin { left: 40, right: 40, top: 28, bottom: 18 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    let head = if photos + videos == 0 && other > 0 {
                        format!("{} found", count(other, "file", "files"))
                    } else {
                        format!("{} and {} found", count(photos, "photo", "photos"), count(videos, "video", "videos"))
                    };
                    w::text(ui, Text::Title, &head, t.text, 760.0);
                    gap(ui, 6.0);
                    let sub = if app.finished {
                        format!("Oopsie looked through the whole {noun}.")
                    } else {
                        format!("Still looking, {}% checked. More may appear.", (app.fraction * 100.0).floor() as u32)
                    };
                    w::text(ui, Text::Body, &sub, t.text_dim, 760.0);
                    // Files that were never deleted are hidden by default: people come here
                    // for what they lost.
                    let on_card = app.on_card();
                    if on_card > 0 {
                        gap(ui, 4.0);
                        let link = if app.show_on_card {
                            format!("Hide the {} still on the {noun}", count(on_card, "file", "files"))
                        } else {
                            format!("Also show the {} still on the {noun}", count(on_card, "file", "files"))
                        };
                        if w::link(ui, Text::Small, &link).clicked() {
                            app.show_on_card = !app.show_on_card;
                        }
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Max), |ui| {
                    w::segmented(ui, &mut app.grouping, &["By day", &format!("As on the {noun}")]);
                });
            });
        });
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin { left: 40, right: 40, top: 0, bottom: 30 }).show(ui, |ui| {
                let groups = group(app);
                if groups.is_empty() {
                    gap(ui, 40.0);
                    let s = if app.on_card() > 0 && !app.show_on_card {
                        if app.finished { format!("No deleted photos were found. Everything Oopsie found is still on the {noun}.") } else { format!("No deleted photos yet. Everything found so far is still on the {noun}.") }
                    } else if app.finished { "Nothing was found. If the card was used after the photos were lost, newer photos may have replaced them.".to_string() } else { "Nothing yet. Photos appear here as soon as Oopsie finds them.".to_string() };
                    w::text(ui, Text::Lead, &s, t.text_dim, 600.0);
                }
                let mut hovered = None;
                for (label, ids) in groups {
                    ui.horizontal(|ui| {
                        w::text(ui, Text::Heading, &label, t.text_body, f32::INFINITY);
                        ui.add_space(12.0);
                        w::text(ui, Text::Small, thousands(ids.len() as u64), t.text_faint, f32::INFINITY);
                        ui.add_space(16.0);
                        let all = ids.iter().all(|id| app.picked.contains(id));
                        let link = if all { "Unchoose these" } else { "Choose these" };
                        if ui.push_id(&label, |ui| w::link(ui, Text::Small, link)).inner.clicked() {
                            if all {
                                for id in &ids {
                                    app.picked.remove(id);
                                }
                            } else {
                                app.picked.extend(ids.iter().copied());
                            }
                        }
                    });
                    gap(ui, 10.0);
                    hovered = grid(app, ui, t, &ids).or(hovered);
                    gap(ui, 22.0);
                }
                // Space looks closer, as in Finder: at the photo under the mouse, or else the
                // one clicked last.
                if let Some(id) = hovered.or(app.last_clicked)
                    && ui.input(|i| i.key_pressed(egui::Key::Space))
                {
                    app.look(id);
                }
            });
        });
    });
}

/// Groups found files for the results: by day taken, or by original folder. Files that might
/// not open, and files that aren't photos or videos, get their own groups at the end.
fn group(app: &App) -> Vec<(String, Vec<u64>)> {
    let (this_year, _, _) = words::today();
    let mut groups: std::collections::BTreeMap<(u8, String), Vec<u64>> = Default::default();
    for f in app.shown() {
        let key = if !f.verdict.is_good() {
            (3, "Might not open".to_string())
        } else if !f.kind.is_photo_or_video() {
            (2, "Other files".to_string())
        } else if app.grouping == 0 {
            match f.day() {
                Some(day) => (0, day),
                None => (1, "No date".to_string()),
            }
        } else {
            match &f.folder {
                Some(folder) => (0, folder.clone()),
                None => (1, "Found without names".to_string()),
            }
        };
        groups.entry(key).or_default().push(f.id);
    }
    let mut out: Vec<(String, Vec<u64>)> = Vec::new();
    // Newest day first.
    let mut keys: Vec<_> = groups.into_iter().collect();
    keys.sort_by(|a, b| {
        a.0.0.cmp(&b.0.0).then_with(|| {
            if a.0.0 == 0 && app.grouping == 0 {
                b.0.1.cmp(&a.0.1)
            } else {
                a.0.1.cmp(&b.0.1)
            }
        })
    });
    for ((rank, key), ids) in keys {
        let label = if rank == 0 && app.grouping == 0 {
            words::day_label(&key, this_year)
        } else {
            key
        };
        out.push((label, ids));
    }
    out
}

/// Draws a group's thumbnails. Returns the one under the mouse, if any.
fn grid(app: &mut App, ui: &mut Ui, t: &Theme, ids: &[u64]) -> Option<u64> {
    let width = ui.available_width();
    let gap_px = 10.0;
    let cols = ((width + gap_px) / 150.0).floor().max(2.0) as usize;
    let cell_w = (width - gap_px * (cols as f32 - 1.0)) / cols as f32;
    let thumb_h = cell_w * 2.0 / 3.0;
    let row_h = thumb_h + 5.0 + 16.0;
    let mut hovered = None;
    for chunk in ids.chunks(cols) {
        let (row, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
        if !ui.is_rect_visible(row) {
            gap(ui, gap_px);
            continue;
        }
        for (i, id) in chunk.iter().enumerate() {
            let Some(f) = app.found.get(id) else { continue };
            let x = row.left() + i as f32 * (cell_w + gap_px);
            let thumb = Rect::from_min_size(pos2(x, row.top()), vec2(cell_w, thumb_h));
            let resp = ui.interact(thumb, ui.scope_id().with(("thumb", id)), Sense::click());
            draw_thumb(ui, t, app, f, thumb);
            {
                let on = app.picked.contains(id);
                if on {
                    ui.painter().rect_stroke(
                        thumb.expand(3.0),
                        egui::CornerRadius::same(6),
                        egui::Stroke::new(2.0, t.accent),
                        egui::StrokeKind::Outside,
                    );
                }
                // A round tick in the corner: filled when chosen, an empty ring on hover.
                let c = pos2(thumb.right() - 13.0, thumb.top() + 13.0);
                if on {
                    let p = ui.painter();
                    p.circle_filled(c, 9.0, t.accent);
                    let ink = egui::Stroke::new(2.0, t.accent_ink);
                    p.line_segment([c + vec2(-4.0, 0.0), c + vec2(-1.0, 3.0)], ink);
                    p.line_segment([c + vec2(-1.0, 3.0), c + vec2(4.5, -3.0)], ink);
                } else if resp.hovered() {
                    ui.painter().circle_stroke(
                        c,
                        9.0,
                        egui::Stroke::new(1.5, egui::Color32::from_white_alpha(220)),
                    );
                }
                // Space opens a bigger view (Quick Look), as in Finder: of the photo under
                // the mouse, or else the one clicked last.
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, display_name(f))
                });
                let id_now = *id;
                if let Some(p) = app.look_progress(id_now) {
                    let bar = Rect::from_min_size(
                        pos2(thumb.left() + 8.0, thumb.bottom() - 12.0),
                        vec2(thumb.width() - 16.0, 4.0),
                    );
                    let paint = ui.painter();
                    paint.rect_filled(
                        bar,
                        egui::CornerRadius::same(2),
                        egui::Color32::from_black_alpha(160),
                    );
                    let mut fill = bar;
                    fill.set_width(bar.width() * p.max(0.03));
                    paint.rect_filled(fill, egui::CornerRadius::same(2), t.accent);
                }
                if resp.hovered() {
                    hovered = Some(id_now);
                }
                if resp.clicked() {
                    app.last_clicked = Some(id_now);
                    if on {
                        app.picked.remove(id);
                    } else {
                        app.picked.insert(*id);
                    }
                }
            }
            let resp = resp.on_hover_text(hover_text(f));
            let _ = resp;
            let name = display_name(f);
            let g = ui.painter().layout_job({
                let mut j = Text::Caption.job(name, t.text_faint, cell_w);
                j.wrap.max_rows = 1;
                j.wrap.break_anywhere = true;
                j
            });
            ui.painter()
                .galley(pos2(x, thumb.bottom() + 5.0), g, t.text_faint);
        }
        gap(ui, gap_px);
    }
    hovered
}

fn display_name(f: &Found) -> String {
    if f.name.is_empty() {
        oopsie_recovery::naming::file_name(f)
    } else {
        f.name.clone()
    }
}

fn hover_text(f: &Found) -> String {
    let mut s = format!("{}\n{}", display_name(f), human_size(f.size));
    if let Some(p) = &f.photo {
        if let Some(c) = &p.camera {
            s.push_str(&format!("\n{c}"));
        }
        if let Some(taken) = &p.taken {
            s.push_str(&format!("\nTaken {taken}"));
        }
    }
    if let Some(why) = verdict_words(&f.verdict) {
        s.push_str(&format!("\n{why}"));
    }
    s
}

fn draw_thumb(ui: &Ui, t: &Theme, app: &App, f: &Found, rect: Rect) {
    let p = ui.painter();
    p.rect_filled(rect, egui::CornerRadius::same(4), t.raised);
    if let Some(tex) = app.thumbs.get(f.id) {
        let size = tex.resolution_vec2();
        let scale = (rect.width() / size.x).min(rect.height() / size.y);
        let r = Rect::from_center_size(rect.center(), size * scale);
        p.image(
            tex.id(),
            r,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        let word = match f.kind {
            Kind::Raw => f.ext.to_ascii_uppercase(),
            Kind::Video => "Video".into(),
            Kind::Photo => f.ext.to_ascii_uppercase(),
            Kind::Audio => "Sound".into(),
            Kind::Document => "Document".into(),
            Kind::Archive => "Archive".into(),
            Kind::Other => f.ext.to_ascii_uppercase(),
        };
        w::centred(p, rect, &word, Text::Small, t.text_faint);
    }
    if matches!(f.verdict, oopsie_recovery::model::Verdict::PartlyDamaged(_)) {
        w::tag(
            p,
            pos2(rect.left() + 6.0, rect.bottom() - 6.0),
            "Partly damaged",
            t,
        );
    } else if matches!(
        f.verdict,
        oopsie_recovery::model::Verdict::ProbablyDamaged(_)
    ) {
        w::tag(
            p,
            pos2(rect.left() + 6.0, rect.bottom() - 6.0),
            "Probably damaged",
            t,
        );
    }
}

// ---------------------------------------------------------------------------------------------

fn save(app: &mut App, ui: &mut Ui, t: &Theme) {
    let files = app.to_save();
    let n = files.len();
    let bytes: u64 = files.iter().map(|f| f.size).sum();
    drop(files);
    let card_noun = app.chosen.as_ref().map_or("card", |d| words::noun(d.kind));
    let saving = app.saving.clone();
    page(ui, t, 40.0, |ui| {
        if saving.is_none() && w::back(ui).clicked() {
            app.screen = Screen::Results;
        }
        gap(ui, 28.0);
        if let Some(p) = saving {
            w::text(ui, Text::Headline, "Saving your photos", t.text, 800.0);
            gap(ui, 22.0);
            let f = if p.total == 0 {
                0.0
            } else {
                p.done as f32 / p.total as f32
            };
            w::progress(ui, f, 460.0);
            gap(ui, 10.0);
            w::text(
                ui,
                Text::Body,
                format!(
                    "Saved {} of {}, {}",
                    thousands(p.done as u64),
                    thousands(p.total as u64),
                    human_size(p.bytes)
                ),
                t.text_dim,
                600.0,
            );
            gap(ui, 28.0);
            if w::quiet(ui, "Stop saving").clicked() {
                app.stop_saving();
            }
            return;
        }
        let width = ui.available_width().min(760.0);
        w::text(
            ui,
            Text::Headline,
            "Your photos will go here",
            t.text,
            width,
        );
        gap(ui, 12.0);
        let things = if n == 1 {
            "1 file".to_string()
        } else {
            format!("{} photos and videos", thousands(n as u64))
        };
        w::text(
            ui,
            Text::Lead,
            format!(
                "{things}, {}. They're copied off the {card_noun}, so the {card_noun} stays as it is.",
                human_size(bytes)
            ),
            t.text_dim,
            width,
        );
        gap(ui, 32.0);
        // The destination.
        let (rect, _) = ui.allocate_exact_size(vec2(width, 84.0), Sense::hover());
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(t.radius_panel), t.raised);
        draw::folder(
            ui.painter(),
            Rect::from_min_size(
                pos2(rect.left() + 20.0, rect.center().y - 20.0),
                vec2(40.0, 40.0),
            ),
            t.accent,
            1.6,
        );
        let path_words = pretty_path(&app.dest);
        let g = ui
            .painter()
            .layout_job(Text::Strong.job(path_words, t.text_body, width - 300.0));
        ui.painter()
            .galley(pos2(rect.left() + 78.0, rect.top() + 18.0), g, t.text_body);
        let free = oopsie_platform::free_space(
            app.dest
                .ancestors()
                .find(|a| a.exists())
                .unwrap_or(std::path::Path::new("/")),
        );
        let free_line = match free {
            Ok(f) if f > bytes.saturating_mul(2) => {
                format!("{} free, plenty of room.", human_size(f))
            }
            Ok(f) => format!("{} free.", human_size(f)),
            Err(_) => String::new(),
        };
        let g = ui
            .painter()
            .layout_job(Text::Small.job(free_line, t.text_dim, width - 300.0));
        ui.painter()
            .galley(pos2(rect.left() + 78.0, rect.top() + 44.0), g, t.text_dim);
        let choose = Rect::from_min_size(
            pos2(rect.right() - 210.0, rect.center().y - 12.0),
            vec2(190.0, 24.0),
        );
        at(ui, choose, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if w::link(ui, Text::Body, "Choose another place").clicked()
                    && let Some(dir) = rfd::FileDialog::new()
                        .set_title("Choose where to save your photos")
                        .pick_folder()
                {
                    app.dest = dir;
                    app.check_dest();
                }
            });
        });
        gap(ui, 26.0);
        w::check(
            ui,
            &mut app.by_day,
            "Put them in folders by the day they were taken",
            Some("Photos that lost their names are named by when they were taken"),
            width,
        )
        .changed();
        gap(ui, 16.0);
        if let Some(problem) = &app.dest_problem {
            gap(ui, 22.0);
            w::text(ui, Text::Body, problem, t.warning_text, width);
        }
        let bottom = ui.max_rect().bottom();
        let rect = Rect::from_min_max(
            pos2(ui.max_rect().left(), bottom - 50.0),
            pos2(ui.max_rect().right(), bottom),
        );
        at(ui, rect, |ui| {
            ui.horizontal(|ui| {
                w::text(
                    ui,
                    Text::Small,
                    format!("Oopsie won't save onto the {card_noun} itself."),
                    t.text_faint,
                    500.0,
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::primary(ui, "Save my photos").clicked() {
                        app.save();
                    }
                });
            });
        });
    });
}

fn pretty_path(p: &std::path::Path) -> String {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    let rel = home
        .as_ref()
        .and_then(|h| p.strip_prefix(h).ok())
        .unwrap_or(p);
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" \u{203A} ")
}

fn done(app: &mut App, ui: &mut Ui, t: &Theme) {
    let Some(r) = app.receipt.clone() else {
        app.screen = Screen::Results;
        return;
    };
    let kind = app
        .chosen
        .as_ref()
        .map_or(DriveKind::MemoryCard, |d| d.kind);
    let noun = words::noun(kind);
    page(ui, t, 52.0, |ui| {
        let width = ui.available_width().min(800.0);
        let head = if r.saved.len() == 1 {
            "1 file is back".to_string()
        } else {
            format!(
                "{} photos and videos are back",
                thousands(r.saved.len() as u64)
            )
        };
        w::text(ui, Text::Headline, &head, t.text, width);
        gap(ui, 12.0);
        w::text(
            ui,
            Text::Lead,
            format!(
                "They're in {}. Each one was checked after saving.",
                pretty_path(&r.dest)
            ),
            t.text_dim,
            width,
        );
        gap(ui, 28.0);
        ui.horizontal(|ui| {
            if w::primary(ui, &format!("Show in {}", words::file_manager())).clicked() {
                reveal(&r.dest);
            }
            ui.add_space(12.0);
            if w::secondary(ui, "Recover something else").clicked() {
                app.start_over();
            }
        });
        if !r.failed.is_empty() {
            gap(ui, 40.0);
            w::text(
                ui,
                Text::Heading,
                format!("{} couldn't be saved", thousands(r.failed.len() as u64)),
                t.text_body,
                width,
            );
            gap(ui, 10.0);
            for f in r.failed.iter().take(12) {
                ui.horizontal(|ui| {
                    w::text(ui, Text::Body, &f.name, t.text_soft, 220.0);
                    ui.add_space(16.0);
                    w::text(ui, Text::Body, &f.reason, t.text_dim, width - 240.0);
                });
                gap(ui, 4.0);
            }
            if r.failed.len() > 12 {
                w::text(
                    ui,
                    Text::Small,
                    "The full list is in Oopsie receipt.txt in the same folder.",
                    t.text_faint,
                    width,
                );
            }
        }
        if matches!(kind, DriveKind::MemoryCard | DriveKind::UsbDrive) {
            let bottom = ui.max_rect().bottom();
            let rect = Rect::from_min_max(
                pos2(ui.max_rect().left(), bottom - 60.0),
                pos2(ui.max_rect().right(), bottom),
            );
            at(ui, rect, |ui| {
                w::text(
                    ui,
                    Text::Strong,
                    format!("Now it's safe to use the {noun} again."),
                    t.text_body,
                    width,
                );
                gap(ui, 4.0);
                let tip = if kind == DriveKind::MemoryCard {
                    "Format it in your camera before your next shoot. To avoid this next time, copy cards to two places before formatting."
                } else {
                    "To avoid this next time, keep a second copy of anything important."
                };
                w::text(ui, Text::Body, tip, t.text_dim, width);
            });
        }
    });
}

fn reveal(path: &std::path::Path) {
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd).arg(path).spawn();
}

// ---------------------------------------------------------------------------------------------

fn failing(app: &mut App, ui: &mut Ui, t: &Theme) {
    let d = app.chosen.clone();
    let name = d.as_ref().map(|d| d.name.clone()).unwrap_or_default();
    let size = d.as_ref().map_or(0, |d| d.size);
    let noun = d.as_ref().map_or("card", |d| words::noun(d.kind));
    page(ui, t, 44.0, |ui| {
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(300.0, 400.0), Sense::hover());
            let card = Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(300.0, 392.0));
            draw::card_map(ui.painter(), card, t, &name, &app.cells());
            ui.add_space(72.0);
            ui.vertical(|ui| {
                let width = ui.available_width().min(520.0);
                gap(ui, 8.0);
                w::text(ui, Text::Headline, format!("This {noun} is struggling"), t.text, width);
                gap(ui, 16.0);
                w::text(ui, Text::Lead, "Some parts of it are hard to read, shown in red. Every extra read wears it out a little more.", t.text_dim, width);
                gap(ui, 12.0);
                w::text(ui, Text::Lead, format!("The safest thing is to copy the whole {noun} to {} once, then look for photos in the copy.", words::this_computer()), t.text_soft, width);
                gap(ui, 14.0);
                let dest = app.copy_path.clone().unwrap_or_else(|| default_copy_dest(&name));
                let free = oopsie_platform::free_space(dest.ancestors().find(|a| a.exists()).unwrap_or(std::path::Path::new("/"))).unwrap_or(0);
                let fits = free > size.saturating_add(1_000_000_000);
                let room = if fits {
                    format!("The copy needs {}. There's {} free where it goes.", human_size(size), human_size(free))
                } else {
                    format!("The copy needs {}, and there's only {} free on {}. Plug in a drive with more room, then choose it.", human_size(size), human_size(free), words::this_computer())
                };
                w::text(ui, Text::Body, &room, if fits { t.text_dim } else { t.warning_text }, width);
                gap(ui, 34.0);
                ui.horizontal(|ui| {
                    if fits {
                        if w::primary(ui, "Make a safe copy first").clicked() {
                            app.stop();
                            app.start_copy(dest.clone());
                        }
                    } else if w::primary(ui, "Choose where to put the copy").clicked()
                        && let Some(dir) = rfd::FileDialog::new().set_title("Choose where to put the safe copy").pick_folder()
                    {
                        let file = oopsie_recovery::naming::sanitize(&name);
                        app.copy_path = Some(dir.join(format!("{file}.img")));
                    }
                    ui.add_space(12.0);
                    if w::quiet(ui, "Look anyway").clicked() {
                        if app.job.is_some() {
                            app.screen = Screen::Scanning;
                        } else {
                            app.next_after_question();
                        }
                    }
                });
                gap(ui, 28.0);
                w::text(ui, Text::Body, "If a drive is clicking, buzzing, or not showing up at all, stop here. Unplug it and take it to a data recovery lab. Trying again can make it worse.", t.text_dim, width);
            });
        });
    });
}

fn copying(app: &mut App, ui: &mut Ui, t: &Theme) {
    let name = app
        .chosen
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_default();
    let p = app.copy.clone();
    page(ui, t, 44.0, |ui| {
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(300.0, 400.0), Sense::hover());
            let card = Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(300.0, 392.0));
            draw::card_map(ui.painter(), card, t, &name, &app.copy_cells());
            ui.add_space(72.0);
            ui.vertical(|ui| {
                let width = ui.available_width().min(520.0);
                gap(ui, 8.0);
                let heading = if app.copying() { "Making a safe copy" } else { "The safe copy stopped" };
                w::text(ui, Text::Headline, heading, t.text, width);
                gap(ui, 22.0);
                let f = p.as_ref().map_or(0.0, |p| if p.total == 0 { 0.0 } else { (p.rescued_bytes + p.bad_bytes) as f32 / p.total as f32 });
                w::progress(ui, f, 460.0);
                gap(ui, 10.0);
                let line = match &p {
                    Some(p) if p.bad_bytes > 0 => format!("{} copied. {} couldn't be read yet; Oopsie tries those again at the end.", human_size(p.rescued_bytes), human_size(p.bad_bytes)),
                    Some(p) => format!("{} of {} copied.", human_size(p.rescued_bytes), human_size(p.total)),
                    None => "Starting".into(),
                };
                w::text(ui, Text::Body, &line, t.text_dim, width);
                gap(ui, 22.0);
                if let Some(path) = &app.copy_path {
                    w::text(ui, Text::Body, format!("The copy goes to {}. When it's done, Oopsie looks for photos in the copy, not the card.", pretty_path(path)), t.text_dim, width);
                }
                if let Some(problem) = &app.problem {
                    gap(ui, 12.0);
                    w::text(ui, Text::Body, problem, t.warning_text, width);
                }
                gap(ui, 34.0);
                if app.copying() {
                    if w::quiet(ui, "Stop the copy").clicked() {
                        app.stop_copy();
                    }
                } else if w::primary(ui, "Carry on copying").clicked()
                    && let Some(path) = app.copy_path.clone()
                {
                    app.problem = None;
                    app.start_copy(path);
                }
            });
        });
    });
}

fn this_computer(app: &mut App, ui: &mut Ui, t: &Theme) {
    page(ui, t, 40.0, |ui| {
        if w::back(ui).clicked() {
            app.screen = Screen::Start;
        }
        gap(ui, 28.0);
        let width = ui.available_width().min(760.0);
        w::text(
            ui,
            Text::Headline,
            format!(
                "Files deleted from {} are hard to get back",
                words::this_computer()
            ),
            t.text,
            width,
        );
        gap(ui, 12.0);
        let why = if cfg!(target_os = "macos") {
            "Macs clean up deleted files within minutes, to keep the drive fast. Oopsie can still look, but the places below are far more likely to have them."
        } else {
            "Computers with fast drives clean up deleted files within minutes. Oopsie can still look, but the places below are far more likely to have them."
        };
        w::text(ui, Text::Lead, why, t.text_dim, width);
        gap(ui, 28.0);
        let rows: Vec<(&str, String, &str)> = if cfg!(target_os = "macos") {
            vec![
                (
                    "Look in the Trash",
                    "if you haven't emptied it".into(),
                    "trash",
                ),
                (
                    "Look in Time Machine",
                    "your Mac's backup, if it's turned on".into(),
                    "tm",
                ),
                (
                    "Check Photos or iCloud",
                    "Recently Deleted keeps photos for 30 days".into(),
                    "photos",
                ),
            ]
        } else if cfg!(windows) {
            vec![
                (
                    "Look in the Recycle Bin",
                    "if you haven't emptied it".into(),
                    "trash",
                ),
                (
                    "Look in File History",
                    "your PC's backup, if it's turned on".into(),
                    "tm",
                ),
                (
                    "Check OneDrive",
                    "its recycle bin keeps files for 30 days".into(),
                    "photos",
                ),
            ]
        } else {
            vec![(
                "Look in the Trash",
                "if you haven't emptied it".into(),
                "trash",
            )]
        };
        for (title, sub, what) in rows {
            if w::answer(ui, title, &sub, width).clicked() {
                open_place(what);
            }
            gap(ui, 4.0);
        }
        gap(ui, 24.0);
        let boot = app.drives.iter().find(|d| d.is_boot).cloned();
        if let Some(d) = boot
            && w::link(
                ui,
                Text::Lead,
                &format!("Search {} anyway", words::this_computer()),
            )
            .clicked()
        {
            app.chosen = Some(Drive {
                chance: Chance::Low,
                ..d
            });
            app.screen = Screen::WhatHappened;
        }
    });
}

fn open_place(what: &str) {
    #[cfg(target_os = "macos")]
    let args: Vec<String> = match what {
        "trash" => vec![format!(
            "{}/.Trash",
            std::env::var("HOME").unwrap_or_default()
        )],
        "tm" => vec!["-a".into(), "Time Machine".into()],
        _ => vec!["-a".into(), "Photos".into()],
    };
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").args(args).spawn();
    #[cfg(windows)]
    {
        let target = match what {
            "trash" => "shell:RecycleBinFolder",
            "tm" => "ms-settings:backup",
            _ => "https://onedrive.live.com/?id=recyclebin",
        };
        let _ = std::process::Command::new("explorer").arg(target).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = what;
        let _ = std::process::Command::new("xdg-open")
            .arg("trash:///")
            .spawn();
    }
}

fn more(app: &mut App, ui: &mut Ui, t: &Theme) {
    page(ui, t, 40.0, |ui| {
        if w::back(ui).clicked() {
            app.screen = Screen::Start;
        }
        gap(ui, 28.0);
        let width = ui.available_width().min(760.0);
        w::text(ui, Text::Headline, "More options", t.text, width);
        gap(ui, 12.0);
        w::text(
            ui,
            Text::Lead,
            "For people who know their way around drives. You don't need these to get photos back.",
            t.text_dim,
            width,
        );
        gap(ui, 28.0);
        if w::answer(
            ui,
            "Open a saved copy of a drive",
            "a disk image file (.img, .dd, .dmg, .iso)",
            width,
        )
        .clicked()
            && let Some(file) = rfd::FileDialog::new()
                .set_title("Choose a disk image")
                .pick_file()
            && let Ok(d) = oopsie_recovery::drives::from_image(&file)
        {
            app.choose(d);
        }
        gap(ui, 4.0);
        let pickable: Vec<Drive> = app
            .drives
            .iter()
            .filter(|d| d.kind != DriveKind::DiskImage)
            .cloned()
            .collect();
        if w::answer(
            ui,
            "Make a safe copy of a drive",
            "copies every readable part to a file, and keeps going past bad spots",
            width,
        )
        .clicked()
            && let Some(d) = pickable
                .iter()
                .find(|d| d.kind == DriveKind::MemoryCard)
                .or(pickable.first())
                .cloned()
        {
            let dest = default_copy_dest(&d.name);
            app.chosen = Some(d);
            app.start_copy(dest);
        }
        gap(ui, 4.0);
        if w::answer(
            ui,
            "Find lost partitions",
            "for a card or drive whose partition table was wiped or damaged",
            width,
        )
        .clicked()
        {
            if app.chosen.is_none() {
                app.chosen = pickable
                    .iter()
                    .find(|d| d.kind == DriveKind::MemoryCard)
                    .or(pickable.first())
                    .cloned();
            }
            app.lost = None;
            app.screen = Screen::LostParts;
        }
        gap(ui, 4.0);
        let label = if app.show_all {
            "Hide this computer's other drives"
        } else {
            "Show this computer's other drives"
        };
        if w::answer(
            ui,
            label,
            "they're hidden on the first screen because chances there are low",
            width,
        )
        .clicked()
        {
            app.show_all = !app.show_all;
            app.screen = Screen::Start;
        }
    });
}

fn lost_parts(app: &mut App, ui: &mut Ui, t: &Theme) {
    page(ui, t, 40.0, |ui| {
        if w::back(ui).clicked() {
            app.screen = Screen::More;
        }
        gap(ui, 28.0);
        let width = ui.available_width().min(800.0);
        let name = app
            .chosen
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "No drive chosen".into());
        w::text(ui, Text::Headline, "Find lost partitions", t.text, width);
        gap(ui, 12.0);
        w::text(
            ui,
            Text::Lead,
            format!(
                "Oopsie reads {name} and lists the file systems it finds, including ones the partition table no longer points to. Nothing is changed."
            ),
            t.text_dim,
            width,
        );
        gap(ui, 24.0);
        if app.repair.is_some() {
            repair_confirm(app, ui, t, &name, width);
        } else if app.finding_lost() {
            w::text(
                ui,
                Text::Body,
                "Looking. This takes a minute or two on a large drive.",
                t.text_dim,
                width,
            );
        } else {
            match app.lost.clone() {
                None => {
                    if w::primary(ui, "Look for partitions").clicked() {
                        app.find_lost();
                    }
                }
                Some(list) if list.is_empty() => {
                    w::text(
                        ui,
                        Text::Body,
                        "No file systems were found. A deep search can still find photos by their contents.",
                        t.text_dim,
                        width,
                    );
                }
                Some(list) => {
                    for v in list {
                        let title = format!(
                            "{} at {} MB, {}",
                            v.format.name(),
                            v.offset / 1_000_000,
                            human_size(v.size)
                        );
                        let mut sub = v.label.clone().unwrap_or_else(|| "No label".into());
                        if !v.listed {
                            sub.push_str(". Not in the partition table");
                        }
                        if !v.structure_ok {
                            sub.push_str(". Its structure doesn't fully check out");
                        }
                        w::answer(ui, &title, &sub, width);
                        if !v.listed
                            && v.offset > 0
                            && app.can_repair()
                            && w::link(
                                ui,
                                Text::Small,
                                "Repair the partition table to list this one",
                            )
                            .clicked()
                        {
                            app.begin_repair(v.clone());
                        }
                        gap(ui, 8.0);
                    }
                    gap(ui, 16.0);
                    w::text(
                        ui,
                        Text::Small,
                        "Oopsie's search reads inside these on its own; you don't need to repair the drive to get files back.",
                        t.text_faint,
                        width,
                    );
                    if !app.can_repair() {
                        gap(ui, 6.0);
                        w::text(
                            ui,
                            Text::Small,
                            "Repair works on a safe copy, never on the drive itself. Make a safe copy first, open it here, then repair the copy.",
                            t.text_faint,
                            width,
                        );
                    }
                }
            }
        }
        if let Some(p) = &app.problem {
            gap(ui, 16.0);
            w::text(ui, Text::Body, p, t.warning_text, width);
        }
    });
}

/// The typed confirmation for a partition table repair, and its result.
fn repair_confirm(app: &mut App, ui: &mut Ui, t: &Theme, name: &str, width: f32) {
    let Some(r) = app.repair.clone() else { return };
    let v = &r.volume;
    w::text(
        ui,
        Text::Heading,
        format!("Repair {name}"),
        t.text_body,
        width,
    );
    gap(ui, 8.0);
    let what = format!(
        "Oopsie writes a new partition table to the first sector of this disk image, listing the {} volume at {} MB. Nothing else changes. The current first sector is saved first to {}.",
        v.format.name(),
        v.offset / 1_000_000,
        pretty_path(&r.backup)
    );
    w::text(ui, Text::Body, &what, t.text_dim, width);
    gap(ui, 16.0);
    match &r.result {
        Some(Ok(())) => {
            w::text(
                ui,
                Text::Strong,
                "Repaired. The volume is listed now.",
                t.text_body,
                width,
            );
            gap(ui, 6.0);
            w::text(
                ui,
                Text::Body,
                format!(
                    "To undo it, write the saved sector in {} back to the start of the image.",
                    pretty_path(&r.backup)
                ),
                t.text_dim,
                width,
            );
            gap(ui, 16.0);
            if w::secondary(ui, "Done").clicked() {
                app.repair = None;
                app.find_lost();
            }
        }
        Some(Err(e)) => {
            w::text(
                ui,
                Text::Body,
                format!("Nothing was changed: {e}."),
                t.warning_text,
                width,
            );
            gap(ui, 16.0);
            if w::secondary(ui, "Back to the list").clicked() {
                app.repair = None;
            }
        }
        None => {
            w::text(
                ui,
                Text::Body,
                format!("Type {name} to confirm."),
                t.text_soft,
                width,
            );
            gap(ui, 8.0);
            if let Some(rr) = app.repair.as_mut() {
                ui.add(
                    egui::TextEdit::singleline(&mut rr.typed)
                        .desired_width(width.min(420.0))
                        .hint_text(name),
                );
            }
            gap(ui, 16.0);
            let ready = app
                .repair
                .as_ref()
                .is_some_and(|rr| rr.typed.trim() == name);
            ui.horizontal(|ui| {
                let clicked = ui
                    .add_enabled_ui(ready, |ui| w::primary(ui, "Repair the partition table"))
                    .inner
                    .clicked();
                if clicked && ready {
                    app.apply_repair();
                }
                ui.add_space(12.0);
                if w::quiet(ui, "Cancel").clicked() {
                    app.repair = None;
                }
            });
        }
    }
}
