//! The tray popover, matching the Plume prototype (`prototype.plm`) pixel for pixel.
//!
//! Every block has a fixed height derived from the design, so the window can be sized
//! to its content before it is drawn (a layer surface has no "fit content" mode).
//! Text line heights mirror the prototype's `line-height: normal` for Geist, which
//! measures `round(size * 1.3)`.

use crate::github::{Finished, Job, Outcome, RunEvent};
use crate::pool::{SlotState, SlotView};
use crate::util::{ago, clock, duration, local_hhmm, now, uptime};
use crate::Model;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

pub const WIDTH: f32 = 400.0;
const MAX_HEIGHT: f32 = 1100.0;

// Palette: the prototype's variables.
fn bg() -> Hsla { rgb(0x0F1113).into() }
fn surface() -> Hsla { rgb(0x171A1D).into() }
fn surface_2() -> Hsla { rgb(0x1F2327).into() }
fn border() -> Hsla { rgb(0x2A2F34).into() }
fn text() -> Hsla { rgb(0xE9ECEE).into() }
fn muted() -> Hsla { rgb(0x8A939B).into() }
fn accent() -> Hsla { rgb(0x5EE3A1).into() }
fn accent_ink() -> Hsla { rgb(0x06281A).into() }
fn amber() -> Hsla { rgb(0xF3B54A).into() }
fn danger() -> Hsla { rgb(0xF2716B).into() }

/// `#RRGGBB` plus a CSS-style alpha byte, as the prototype writes them (`#F3B54A1F`).
fn with_alpha(c: Hsla, alpha_byte: u8) -> Hsla {
    c.opacity(alpha_byte as f32 / 255.0)
}

// Geometry from the prototype.
const HEADER_H: f32 = 62.0;
const STATUS_ROW_H: f32 = 65.0;
const SLOT_H: f32 = 28.0;
const SLOT_GAP: f32 = 6.0;
const SLOTS_PER_ROW: usize = 3;
/// Width of the slot grid: the popover minus its 16px side padding and the card's 14px.
const SLOT_ROW_W: f32 = WIDTH - 2. * 16. - 2. * 14.;
/// Fixed cell width. With `flex_1`, taffy sizes a row that mixes chips and empty fillers
/// unevenly, so the last row would not line up with the full rows above it.
const SLOT_W: f32 = (SLOT_ROW_W - (SLOTS_PER_ROW as f32 - 1.) * SLOT_GAP) / SLOTS_PER_ROW as f32;
const SECTION_HEAD_H: f32 = 24.0; // with a count chip
const SECTION_HEAD_PLAIN_H: f32 = 22.0; // without one
const JOB_H: f32 = 83.0;
const JOB_GAP: f32 = 8.0;
/// 3.3 rows: the partly visible 4th row says there is more to scroll to.
const JOB_LIST_MAX_H: f32 = 298.0;
const FADE_H: f32 = 48.0;
const QUEUED_H: f32 = 55.0;
const QUEUED_SHOWN: usize = 5;
const RECENT_ROW_H: f32 = 28.0;
const FOOTER_H: f32 = 36.0;
const EMPTY_H: f32 = 144.8; // 28 + 20 + 8 + 17 + 8 + 2 × 17.4 + 28
const BANNER_H: f32 = 44.0;

fn slot_rows(n: usize) -> usize {
    n.max(1).div_ceil(SLOTS_PER_ROW)
}

fn stack(n: usize, item: f32, gap: f32) -> f32 {
    if n == 0 { 0.0 } else { n as f32 * item + (n - 1) as f32 * gap }
}

fn control_card_h(slots: usize) -> f32 {
    let rows = slot_rows(slots);
    // padding 14 · header 36 · gap 12 · slots · gap 12 · legend 16 · padding 14
    let instances = 14.0 + 36.0 + 12.0 + stack(rows, SLOT_H, SLOT_GAP) + 12.0 + 16.0 + 14.0;
    STATUS_ROW_H + 1.0 + instances
}

fn job_list_h(jobs: usize) -> f32 {
    stack(jobs, JOB_H, JOB_GAP).min(JOB_LIST_MAX_H)
}

/// Height the popover needs for the current state.
pub fn desired_height(m: &Model) -> f32 {
    let g = &m.gh;
    let mut h = HEADER_H + control_card_h(m.pool_snap.slots.len()) + 16.0;
    if error_text(m).is_some() {
        h += BANNER_H + 16.0;
    }

    let running_head = if g.running.is_empty() { SECTION_HEAD_PLAIN_H } else { SECTION_HEAD_H };
    let running_body = if g.running.is_empty() { EMPTY_H } else { job_list_h(g.running.len()) };
    h += running_head + 8.0 + running_body + 16.0;

    if !g.queued.is_empty() {
        let n = g.queued.len().min(QUEUED_SHOWN);
        h += SECTION_HEAD_H + 8.0 + stack(n, QUEUED_H, 8.0) + 16.0;
    }

    let rows = g.recent.len().max(1);
    h += SECTION_HEAD_PLAIN_H + 4.0 + stack(rows, RECENT_ROW_H, 4.0) + 12.0;
    h += FOOTER_H;
    h.min(MAX_HEIGHT).ceil()
}

fn error_text(m: &Model) -> Option<String> {
    m.pool_snap.error.clone().or_else(|| m.gh.error.clone())
}

// ---------------------------------------------------------------------------
// Primitives

/// Text box with the prototype's size and line height.
fn txt(size: f32) -> Div {
    div().text_size(px(size)).line_height(px((size * 1.3).round()))
}

fn mono(m: &Model, size: f32) -> Div {
    txt(size).font_family(m.font_mono.clone())
}

/// GPUI has no letter-spacing, so tracked labels lay out one glyph per cell.
fn tracked(label: &str, size: f32, weight: FontWeight, color: Hsla, spacing: f32) -> Div {
    div().flex().gap(px(spacing)).children(label.chars().map(move |c| {
        txt(size).font_weight(weight).text_color(color).child(if c == ' ' { "\u{00A0}".to_string() } else { c.to_string() })
    }))
}

fn icon(name: &'static str, size: f32, color: Hsla) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_none().text_color(color)
}

fn spinner(id: impl Into<ElementId>, size: f32, color: Hsla) -> impl IntoElement {
    icon("loader-circle", size, color).with_animation(
        id,
        Animation::new(Duration::from_millis(900)).repeat(),
        |svg, delta| svg.with_transformation(Transformation::rotate(percentage(delta))),
    )
}

/// The prototype draws borders as `box-shadow: inset 0 0 0 1px`, which takes no
/// layout space. A GPUI border insets the content by 1px, so borders are overlaid
/// instead: add this as the last child of a `.relative()` element.
fn ring(radius: f32, color: Hsla) -> Div {
    div().absolute().top_0().left_0().size_full().rounded(px(radius)).border_1().border_color(color)
}

fn dot(size: f32, color: Hsla) -> Div {
    div().size(px(size)).flex_none().rounded_full().bg(color)
}

fn spacer() -> Div {
    div().flex_1().min_w_0()
}

fn open_path(path: &std::path::Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

// ---------------------------------------------------------------------------
// View

pub struct Popover {
    model: Entity<Model>,
    focus: FocusHandle,
    jobs_scroll: ScrollHandle,
    was_active: bool,
}

impl Popover {
    pub fn new(model: Entity<Model>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();

        // Close when the user clicks elsewhere. Only after the popover has had focus
        // once, since a layer surface may open unfocused.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active && std::env::var_os("RT_KEEP_OPEN").is_none() {
                this.model.update(cx, |m, cx| m.note_focus_lost(cx));
                window.remove_window();
            }
        })
        .detach();

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self { model, focus, jobs_scroll: ScrollHandle::new(), was_active: false }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| m.note_focus_lost(cx));
        window.remove_window();
    }
}

impl Render for Popover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.clone();
        let on_key = cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                this.close(window, cx);
            }
        });
        // Scrolling moves the fades; re-render so they follow.
        let on_scroll = cx.listener(|_, _: &ScrollEvent, _, cx| cx.notify());
        let jobs_scroll = self.jobs_scroll.clone();

        let m = model.read(cx);
        let want = desired_height(m);
        if (f32::from(window.viewport_size().height) - want).abs() > 0.5 {
            window.resize(size(px(WIDTH), px(want)));
        }

        let mut middle = div()
            .id("middle")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(control_card(m, &model));
        if let Some(err) = error_text(m) {
            middle = middle.child(error_banner(err));
        }
        middle = middle.child(running_section(m, jobs_scroll, on_scroll));
        if !m.gh.queued.is_empty() {
            middle = middle.child(queued_section(m));
        }
        middle = middle.child(recent_section(m));

        div()
            .track_focus(&self.focus)
            .on_key_down(on_key)
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .bg(bg())
            .rounded(px(12.))
            .overflow_hidden()
            .font_family(m.font_ui.clone())
            .text_color(text())
            .child(header(m, &model))
            .child(middle)
            .child(footer(m, &model))
            .child(ring(12., border()))
    }
}

// ---------------------------------------------------------------------------
// Header

fn header(m: &Model, model: &Entity<Model>) -> impl IntoElement {
    let version = m.pool_snap.version.clone().map(|v| format!(" · v{v}")).unwrap_or_default();
    let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "x64" };
    let model = model.clone();
    div()
        .h(px(HEADER_H))
        .flex_none()
        .pt(px(16.))
        .px(px(16.))
        .pb(px(12.))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .size(px(32.))
                .flex_none()
                .rounded(px(8.))
                .bg(surface_2())
                .flex()
                .items_center()
                .justify_center()
                .child(icon("server", 16., accent())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(txt(14.).font_weight(FontWeight::SEMIBOLD).child(m.cfg.org.clone()))
                .child(mono(m, 11.).text_color(muted()).truncate().child(format!("Org runners · linux-{arch}{version}"))),
        )
        .child(
            div()
                .flex()
                .child({
                    let model = model.clone();
                    let (name, tip) = if m.cfg.notifications {
                        ("bell", "Mute notifications")
                    } else {
                        ("bell-off", "Turn notifications on")
                    };
                    icon_button("notifications", name, tip, move |_, cx| {
                        model.update(cx, |m, cx| m.toggle_notifications(cx))
                    })
                })
                .child(icon_button("refresh", "refresh-cw", "Refresh", move |_, cx| model.read(cx).refresh()))
                .child(icon_button("settings", "settings", "Settings", |_, _| {
                    open_path(&crate::config::config_file())
                })),
        )
}

fn icon_button(
    id: &'static str,
    name: &'static str,
    tip: &'static str,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(28.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(surface_2()))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(icon(name, 15., muted()))
}

fn error_banner(err: String) -> impl IntoElement {
    div().flex_none().px(px(16.)).pb(px(16.)).child(
        div()
            .h(px(BANNER_H))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .relative()
            .rounded(px(8.))
            .bg(with_alpha(danger(), 0x14))
            .child(icon("triangle-alert", 14., danger()))
            .child(txt(12.).flex_1().min_w_0().text_color(danger()).line_clamp(2).child(err))
            .child(ring(8., with_alpha(danger(), 0x55))),
    )
}

// ---------------------------------------------------------------------------
// Pool control card

fn control_card(m: &Model, model: &Entity<Model>) -> impl IntoElement {
    let p = &m.pool_snap;
    let t = now();

    let (title, subtitle) = if p.standby() {
        let sub = p.note.clone().unwrap_or_else(|| {
            let s = if p.jobs_today == 1 { "" } else { "s" };
            format!("Starts when a job is queued · {} job{s} today", p.jobs_today)
        });
        ("Standby", sub)
    } else if p.running {
        let sub = p.note.clone().unwrap_or_else(|| {
            let s = if p.jobs_today == 1 { "" } else { "s" };
            format!("Up for {} · {} job{s} today", uptime(t - p.changed_at), p.jobs_today)
        });
        ("Running", sub)
    } else {
        ("Stopped", format!("Since {} · jobs wait on GitHub", local_hhmm(p.changed_at)))
    };

    let status_dot = if p.standby() {
        dot(8., with_alpha(accent(), 0x99))
    } else if p.running {
        dot(8., accent()).shadow(vec![BoxShadow {
            color: with_alpha(rgb(0x5FE4A0).into(), 0x66),
            offset: point(px(0.), px(0.)),
            blur_radius: px(8.),
            spread_radius: px(1.),
            inset: false,
        }])
    } else {
        dot(8., muted())
    };

    let toggle = {
        let model = model.clone();
        let base = div().id("toggle").flex().flex_none().items_center().gap(px(6.)).py(px(7.)).px(px(12.)).rounded(px(7.)).cursor_pointer();
        if p.running {
            base.relative()
                .hover(|s| s.bg(with_alpha(danger(), 0x14)))
                .child(icon("square", 12., danger()))
                .child(txt(13.).font_weight(FontWeight::MEDIUM).text_color(danger()).child("Stop"))
                .child(ring(7., with_alpha(danger(), 0x55)))
                .on_click(move |_, _, cx| model.update(cx, |m, _| m.set_running(false)))
        } else {
            base.bg(accent())
                .hover(|s| s.opacity(0.9))
                .child(icon("play", 12., accent_ink()))
                .child(txt(13.).font_weight(FontWeight::SEMIBOLD).text_color(accent_ink()).child("Start"))
                .on_click(move |_, _, cx| model.update(cx, |m, _| m.set_running(true)))
        }
    };

    let status_row = div()
        .h(px(STATUS_ROW_H))
        .flex_none()
        .p(px(14.))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(status_dot)
                        .child(txt(14.).font_weight(FontWeight::SEMIBOLD).child(title)),
                )
                .child(txt(12.).text_color(muted()).truncate().child(subtitle)),
        )
        .child(toggle);

    let target = m.cfg.instances();
    let (dec, inc) = (model.clone(), model.clone());
    let stepper = div()
        .flex()
        .flex_none()
        .items_center()
        .relative()
        .rounded(px(7.))
        .bg(bg())
        .overflow_hidden()
        .child(step_button("dec", "minus", target > 1, move |cx| {
            dec.update(cx, |m, _| m.set_instances(target - 1))
        }))
        .child(
            mono(m, 14.)
                .w(px(32.))
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_r_1()
                .border_color(border())
                .font_weight(FontWeight::SEMIBOLD)
                .child(target.to_string()),
        )
        .child(step_button("inc", "plus", target < crate::config::MAX_INSTANCES, move |cx| {
            inc.update(cx, |m, _| m.set_instances(target + 1))
        }))
        .child(ring(7., border()));

    let busy = p.busy();
    let starting = p.starting();
    let idle = p.idle();
    let offline = p.slots.len().saturating_sub(busy + starting + idle);
    let mut legend = div().h(px(16.)).flex().items_center().gap(px(14.));
    for (n, label, color) in [
        (busy, "busy", amber()),
        (idle, "idle", accent()),
        (starting, "starting", muted()),
        (offline, if p.running && p.on_demand { "standby" } else { "offline" }, muted()),
    ] {
        if n > 0 {
            legend = legend.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(dot(6., color))
                    .child(txt(12.).text_color(muted()).child(format!("{n} {label}"))),
            );
        }
    }
    let s = &m.sys;
    legend = legend.child(spacer()).child(mono(m, 11.).text_color(muted()).child(format!(
        "CPU {:.0}% · RAM {:.1} / {:.0} GB",
        s.cpu_percent, s.mem_used_gb, s.mem_total_gb
    )));

    let instances = div()
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            div()
                .h(px(36.))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(txt(13.).font_weight(FontWeight::MEDIUM).child("Instances"))
                        .child(txt(12.).text_color(muted()).child("Parallel jobs the pool can take")),
                )
                .child(stepper),
        )
        .child(slot_grid(m))
        .child(legend);

    div().flex_none().px(px(16.)).pb(px(16.)).child(
        div()
            .h(px(control_card_h(p.slots.len())))
            .flex()
            .flex_col()
            .relative()
            .rounded(px(10.))
            .bg(surface())
            .overflow_hidden()
            .child(status_row)
            .child(div().h(px(1.)).flex_none().bg(border()))
            .child(instances)
            .child(ring(10., border())),
    )
}

fn step_button(
    id: &'static str,
    name: &'static str,
    enabled: bool,
    on_click: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .w(px(30.))
        .h(px(30.))
        .flex()
        .items_center()
        .justify_center()
        .when(enabled, |d| {
            d.cursor_pointer().hover(|s| s.bg(surface_2())).on_click(move |_, _, cx| on_click(cx))
        })
        .child(icon(name, 14., if enabled { text() } else { with_alpha(muted(), 0x66) }))
}

/// Runner chips, at most three per row; the last row is padded with invisible
/// fillers so the columns stay aligned.
fn slot_grid(m: &Model) -> impl IntoElement {
    let slots = &m.pool_snap.slots;
    let rows = slots.chunks(SLOTS_PER_ROW).map(|row| {
        let fillers = SLOTS_PER_ROW - row.len();
        div()
            .flex()
            .gap(px(SLOT_GAP))
            .children(row.iter().map(|s| slot_chip(s, m).into_any_element()))
            .children((0..fillers).map(|_| div().flex_none().w(px(SLOT_W)).h(px(SLOT_H)).into_any_element()))
    });
    div().flex().flex_col().gap(px(SLOT_GAP)).children(rows)
}

fn slot_chip(s: &SlotView, m: &Model) -> impl IntoElement {
    let name = format!("runner-{}", s.index);
    let neutral = (muted(), bg(), border());
    let (fg, fill, edge) = match &s.state {
        SlotState::Busy { .. } => (amber(), with_alpha(amber(), 0x1F), with_alpha(amber(), 0x66)),
        SlotState::Idle => (accent(), bg(), with_alpha(accent(), 0x66)),
        SlotState::Failed(_) => (danger(), with_alpha(danger(), 0x14), with_alpha(danger(), 0x66)),
        _ => neutral,
    };
    let lead: AnyElement = match &s.state {
        SlotState::Busy { .. } => spinner(("slot-spin", s.index as usize), 11., amber()).into_any_element(),
        SlotState::Preparing => spinner(("slot-prep", s.index as usize), 11., muted()).into_any_element(),
        SlotState::Idle => dot(6., accent()).into_any_element(),
        SlotState::Failed(_) => icon("circle-x", 11., danger()).into_any_element(),
        SlotState::Offline => icon("circle", 11., muted()).into_any_element(),
        SlotState::Starting | SlotState::Stopping => dot(6., muted()).opacity(0.6).into_any_element(),
    };
    let tip = match &s.state {
        SlotState::Busy { job, .. } => format!("{name} · running {job}"),
        SlotState::Idle => format!("{name} · listening for jobs"),
        SlotState::Starting => format!("{name} · starting"),
        SlotState::Preparing => format!("{name} · registering with GitHub"),
        SlotState::Stopping => format!("{name} · stopping"),
        SlotState::Failed(e) => format!("{name} · {e}"),
        SlotState::Offline => format!("{name} · offline"),
    };
    let tip = if s.retiring { format!("{tip} (stops after this job)") } else { tip };

    div()
        .id(("slot", s.index as usize))
        .flex_none()
        .w(px(SLOT_W))
        .h(px(SLOT_H))
        .px(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .relative()
        .rounded(px(6.))
        .bg(fill)
        .when(s.retiring, |d| d.opacity(0.6))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(lead)
        // GPUI sets 10px Geist Mono about 1.5px higher in its line box than the browser.
        .child(mono(m, 10.).relative().top(px(1.)).text_color(fg).truncate().child(name))
        .child(ring(6., edge))
}

// ---------------------------------------------------------------------------
// Sections

fn section(m: &Model, title: &'static str, count: Option<(usize, Hsla, Hsla)>, right: Option<String>) -> Div {
    let mut head = div()
        .h(px(if count.is_some() { SECTION_HEAD_H } else { SECTION_HEAD_PLAIN_H }))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(tracked(title, 11., FontWeight::SEMIBOLD, muted(), 0.8));
    if let Some((n, chip_bg, chip_fg)) = count {
        head = head.child(
            mono(m, 11.)
                .px(px(6.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(chip_bg)
                .text_color(chip_fg)
                .font_weight(FontWeight::SEMIBOLD)
                .child(n.to_string()),
        );
    }
    if let Some(r) = right {
        head = head.child(spacer()).child(mono(m, 11.).text_color(muted()).child(r));
    }
    div().flex_none().px(px(16.)).pb(px(16.)).flex().flex_col().gap(px(8.)).child(head)
}

fn running_section(
    m: &Model,
    jobs_scroll: ScrollHandle,
    on_scroll: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let g = &m.gh;
    let p = &m.pool_snap;

    if g.running.is_empty() {
        let (icon_name, title, line1, line2) = if p.standby() {
            (
                "hourglass",
                "Standing by".to_string(),
                format!("Up to {} instances start when a job is queued.", p.target),
                {
                    let n = m.cfg.idle_minutes.max(1);
                    format!("Idle ones stop again after {n} minute{}.", if n == 1 { "" } else { "s" })
                },
            )
        } else if p.running {
            (
                "hourglass",
                "Waiting for jobs".to_string(),
                {
                    // Only the instances that are up: an on-demand pool may run fewer.
                    let n = p.idle() + p.busy();
                    let s = if n == 1 { " is" } else { "s are" };
                    format!("{n} instance{s} listening on {}.", m.cfg.org)
                },
                "New jobs show up here as soon as one is picked up.".to_string(),
            )
        } else {
            (
                "pause",
                "No runner is listening".to_string(),
                format!("Press Start to bring {} instances online.", m.cfg.instances()),
                "Queued jobs will be picked up right away.".to_string(),
            )
        };
        let line = |s: String| txt(12.).line_height(px(17.4)).text_color(muted()).text_center().child(s);
        return section(m, "RUNNING NOW", None, None).child(
            div()
                .h(px(EMPTY_H))
                .py(px(28.))
                .px(px(24.))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .relative()
                .rounded(px(8.))
                .child(icon(icon_name, 20., muted()))
                .child(txt(13.).font_weight(FontWeight::MEDIUM).child(title))
                .child(div().flex().flex_col().items_center().child(line(line1)).child(line(line2)))
                .child(ring(8., border())),
        );
    }

    let mut per_repo: Vec<(String, usize)> = Vec::new();
    for j in &g.running {
        match per_repo.iter_mut().find(|(r, _)| *r == j.repo) {
            Some((_, n)) => *n += 1,
            None => per_repo.push((j.repo.clone(), 1)),
        }
    }
    let by_repo = per_repo.iter().map(|(r, n)| format!("{r} {n}")).collect::<Vec<_>>().join(" · ");

    // Scroll fade: the content height is known, so the fades do not wait for layout.
    let content_h = stack(g.running.len(), JOB_H, JOB_GAP);
    let list_h = job_list_h(g.running.len());
    let overflow = content_h - list_h;
    let scrolled = -f32::from(jobs_scroll.offset().y);
    let fade_top = overflow > 0.0 && scrolled > 1.0;
    let fade_bottom = overflow > 0.0 && scrolled < overflow - 1.0;

    let list = div()
        .relative()
        .h(px(list_h))
        .flex_none()
        .child(
            div()
                .id("jobs")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&jobs_scroll)
                .on_scroll(on_scroll)
                .flex()
                .flex_col()
                .gap(px(JOB_GAP))
                .children(g.running.iter().enumerate().map(|(i, j)| job_row(i, j, m))),
        )
        .when(fade_top, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(FADE_H))
                    .bg(linear_gradient(180., linear_color_stop(bg(), 0.), linear_color_stop(bg().opacity(0.), 1.))),
            )
        })
        .when(fade_bottom, |d| {
            d.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(FADE_H))
                    .bg(linear_gradient(180., linear_color_stop(bg().opacity(0.), 0.), linear_color_stop(bg(), 1.))),
            )
        });

    section(
        m,
        "RUNNING NOW",
        Some((g.running.len(), with_alpha(amber(), 0x1F), amber())),
        Some(by_repo),
    )
    .child(list)
}

fn short_runner(name: &str) -> String {
    // `<prefix>-3` on GitHub is `runner-3` in the popover.
    name.rsplit_once('-').map(|(_, n)| format!("runner-{n}")).unwrap_or_else(|| name.to_string())
}

fn title_of(workflow: &str, name: &str) -> String {
    if workflow.is_empty() || workflow == name { name.to_string() } else { format!("{workflow} · {name}") }
}

fn meta_line(m: &Model, repo: &str, branch: &str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .min_w_0()
        .child(mono(m, 11.).flex_none().font_weight(FontWeight::MEDIUM).child(repo.to_string()))
        .when(!branch.is_empty(), |d| {
            d.child(icon("git-branch", 12., muted()))
                .child(mono(m, 11.).text_color(muted()).truncate().child(branch.to_string()))
        })
}

fn job_row(i: usize, j: &Job, m: &Model) -> impl IntoElement {
    let url = j.html_url.clone();
    let frac = if j.steps_total > 0 { j.steps_done as f32 / j.steps_total as f32 } else { 0.0 };
    div()
        .id(("job", i))
        .h(px(JOB_H))
        .flex_none()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(10.))
        .relative()
        .group("job")
        .rounded(px(8.))
        .bg(surface())
        .cursor_pointer()
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .child(spinner(("job-spin", i), 16., amber()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(txt(13.).font_weight(FontWeight::MEDIUM).truncate().child(title_of(&j.workflow, &j.name)))
                        .child(meta_line(m, &j.repo, &j.branch)),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(4.))
                        .child(mono(m, 12.).font_weight(FontWeight::MEDIUM).child(clock(now() - j.since)))
                        .child(
                            mono(m, 11.)
                                .text_color(muted())
                                .child(j.runner.as_deref().map(short_runner).unwrap_or_default()),
                        ),
                ),
        )
        .child(
            div()
                .pl(px(26.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    txt(11.)
                        .max_w(px(160.))
                        .flex_none()
                        .text_color(muted())
                        .truncate()
                        .child(j.step.clone().unwrap_or_else(|| "Set up job".into())),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(3.))
                        .rounded(px(2.))
                        .bg(surface_2())
                        .overflow_hidden()
                        .child(div().h_full().w(relative(frac)).rounded(px(2.)).bg(amber())),
                )
                .child(mono(m, 11.).text_color(muted()).child(format!("{}/{}", j.steps_done, j.steps_total))),
        )
        .child(ring(8., border()).group_hover("job", |s| s.border_color(with_alpha(amber(), 0x66))))
}

fn queued_section(m: &Model) -> impl IntoElement {
    let p = &m.pool_snap;
    let free = p.slots.iter().find(|s| s.state == SlotState::Idle).map(|s| format!("next: runner-{}", s.index));
    let (hint, hint_color, lead, lead_color) = if !p.running {
        ("no runner online".to_string(), amber(), "triangle-alert", amber())
    } else if let Some(next) = free {
        (next, muted(), "hourglass", muted())
    } else {
        ("all runners busy".to_string(), muted(), "hourglass", muted())
    };

    let count = Some((m.gh.queued.len(), surface_2(), text()));
    section(m, "QUEUED", count, None).children(m.gh.queued.iter().take(QUEUED_SHOWN).enumerate().map(|(i, j)| {
        let url = j.html_url.clone();
        div()
            .id(("queued", i))
            .h(px(QUEUED_H))
            .flex_none()
            .py(px(10.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(10.))
            .relative()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|s| s.bg(surface()))
            .on_click(move |_, _, cx| cx.open_url(&url))
            .child(icon(lead, 16., lead_color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(txt(13.).font_weight(FontWeight::MEDIUM).truncate().child(title_of(&j.workflow, &j.name)))
                    .child(meta_line(m, &j.repo, &j.branch)),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(px(4.))
                    .child(mono(m, 12.).font_weight(FontWeight::MEDIUM).child(clock(now() - j.since)))
                    .child(mono(m, 11.).text_color(hint_color).child(hint.clone())),
            )
            .child(ring(8., border()))
    }))
}

fn recent_section(m: &Model) -> impl IntoElement {
    let g = &m.gh;
    let stats = g.loaded.then(|| format!("Today {} passed · {} failed", g.today_passed, g.today_failed));
    let mut sec = section(m, "RECENT", None, stats).gap(px(4.)).pb(px(12.));
    if g.recent.is_empty() {
        sec = sec.child(
            txt(12.)
                .h(px(RECENT_ROW_H))
                .flex()
                .items_center()
                .text_color(muted())
                .child(if g.loaded { "No jobs finished on these runners yet" } else { "Loading…" }),
        );
    }
    sec.children(g.recent.iter().enumerate().map(|(i, f)| recent_row(i, f, m)))
}

fn recent_row(i: usize, f: &Finished, m: &Model) -> impl IntoElement {
    let (name, color) = if f.success {
        ("circle-check", accent())
    } else if f.cancelled {
        ("circle", muted())
    } else {
        ("circle-x", danger())
    };
    let url = f.html_url.clone();
    div()
        .id(("recent", i))
        .h(px(RECENT_ROW_H))
        .flex_none()
        .py(px(6.))
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(icon(name, 14., color))
        .child(mono(m, 12.).flex_none().font_weight(FontWeight::MEDIUM).child(f.repo.clone()))
        .child(txt(12.).flex_1().min_w_0().text_color(muted()).truncate().child(title_of(&f.workflow, &f.name)))
        .child(mono(m, 11.).flex_none().text_color(muted()).child(duration(f.duration)))
        .child(
            mono(m, 11.)
                .w(px(56.))
                .flex_none()
                .flex()
                .justify_end()
                .text_color(muted())
                .child(ago(now() - f.completed_at)),
        )
}

// ---------------------------------------------------------------------------
// Footer

fn footer(m: &Model, model: &Entity<Model>) -> impl IntoElement {
    let org = m.cfg.org.clone();
    let model = model.clone();
    let link = |id: &'static str, name: &'static str, label: &'static str| {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(6.))
            .cursor_pointer()
            .text_color(muted())
            .hover(|s| s.text_color(text()))
            .child(icon(name, 13., muted()))
            .child(txt(12.).child(label))
    };
    div()
        .h(px(FOOTER_H))
        .flex_none()
        .py(px(10.))
        .px(px(16.))
        .flex()
        .items_center()
        .gap(px(16.))
        .relative()
        .bg(surface())
        .child(div().absolute().top_0().left_0().right_0().h(px(1.)).bg(border()))
        .child(link("gh", "github", "Runners on GitHub").on_click(move |_, _, cx| {
            cx.open_url(&format!("https://github.com/organizations/{org}/settings/actions/runners"))
        }))
        .child(link("logs", "file-text", "Logs").on_click(|_, _, _| open_path(&crate::config::logs_dir())))
        .child(spacer())
        .child(
            txt(12.)
                .id("quit")
                .text_color(muted())
                .cursor_pointer()
                .hover(|s| s.text_color(danger()))
                .child("Quit")
                .on_click(move |_, _, cx| model.update(cx, |m, cx| m.quit(cx))),
        )
}

// ---------------------------------------------------------------------------
// Toasts: run started / finished, in their own window so they show with the
// popover closed. Styled after shadcn's Sonner.

pub const TOASTS_SHOWN: usize = 3;
const TOAST_W: f32 = 356.0;
const TOAST_H: f32 = 64.0;
const TOAST_GAP: f32 = 8.0;
pub const TOAST_WINDOW_W: f32 = TOAST_W;
/// How long a toast stays on screen (paused while hovered).
const TOAST_SHOWN_FOR: Duration = Duration::from_secs(5);
/// Exit animation: slides left to right, off the screen edge, while fading out.
pub const TOAST_EXIT: Duration = Duration::from_millis(220);
const TOAST_EXIT_SHIFT: f32 = 48.0;

pub fn toast_window_h(toasts: usize) -> f32 {
    stack(toasts.clamp(1, TOASTS_SHOWN), TOAST_H, TOAST_GAP)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ToastKind {
    Started,
    Passed,
    Failed,
    Cancelled,
}

pub struct Toast {
    pub id: u64,
    kind: ToastKind,
    title: String,
    detail: String,
    url: String,
    /// Time left on screen; paused while the pointer is over the stack.
    pub remaining: Duration,
    /// Time left of the exit animation, once it has started.
    pub leaving: Option<Duration>,
}

impl Toast {
    pub fn new(id: u64, ev: RunEvent) -> Self {
        let (note, kind, took) = match ev {
            RunEvent::Started(note) => (note, ToastKind::Started, None),
            RunEvent::Finished(note, outcome, took) => {
                let kind = match outcome {
                    Outcome::Success => ToastKind::Passed,
                    Outcome::Failure => ToastKind::Failed,
                    Outcome::Cancelled => ToastKind::Cancelled,
                };
                (note, kind, took)
            }
        };
        let verb = match kind {
            ToastKind::Started => "started",
            ToastKind::Passed => "passed",
            ToastKind::Failed => "failed",
            ToastKind::Cancelled => "was cancelled",
        };
        let mut detail = note.repo.clone();
        if !note.branch.is_empty() {
            detail = format!("{detail} · {}", note.branch);
        }
        if let Some(secs) = took {
            detail = format!("{detail} · {}", duration(secs));
        }
        Self {
            id,
            kind,
            title: format!("{} {verb}", note.workflow),
            detail,
            url: note.html_url,
            remaining: TOAST_SHOWN_FOR,
            leaving: None,
        }
    }
}

pub struct ToastStack {
    model: Entity<Model>,
}

impl ToastStack {
    pub fn new(model: Entity<Model>, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        Self { model }
    }
}

impl Render for ToastStack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.model.clone();
        let m = model.read(cx);
        let want = toast_window_h(m.toasts.len());
        if (f32::from(window.viewport_size().height) - want).abs() > 0.5 {
            window.resize(size(px(TOAST_WINDOW_W), px(want)));
        }
        let bottom = !m.cfg.anchor.starts_with("top");
        // A new window starts with the pointer assumed at (0, 0), inside the stack, so
        // GPUI reports it hovered without the pointer ever entering. Only a real move
        // over the stack pauses the timers; leaving it resumes them.
        let on_move = {
            let model = model.clone();
            move |_: &MouseMoveEvent, _: &mut Window, cx: &mut App| {
                if !model.read(cx).toast_hover {
                    model.update(cx, |m, _| m.toast_hover = true);
                }
            }
        };
        let on_hover = {
            let model = model.clone();
            move |hovered: &bool, _: &mut Window, cx: &mut App| {
                if !*hovered {
                    model.update(cx, |m, _| m.toast_hover = false);
                }
            }
        };

        div()
            .id("toasts")
            .size_full()
            .flex()
            .flex_col()
            .when(bottom, |d| d.justify_end())
            .gap(px(TOAST_GAP))
            .font_family(m.font_ui.clone())
            .text_color(text())
            .on_mouse_move(on_move)
            .on_hover(on_hover)
            .children(m.toasts.iter().map(|t| toast(t, m.toast_hover, &model)))
    }
}

/// `hovered`: the pointer really is over the stack (see `ToastStack::render`).
fn toast(t: &Toast, hovered: bool, model: &Entity<Model>) -> impl IntoElement {
    let lead: AnyElement = match t.kind {
        ToastKind::Started => spinner(("toast-spin", t.id as usize), 16., amber()).into_any_element(),
        ToastKind::Passed => icon("circle-check", 16., accent()).into_any_element(),
        ToastKind::Failed => icon("circle-x", 16., danger()).into_any_element(),
        ToastKind::Cancelled => icon("circle-x", 16., muted()).into_any_element(),
    };
    let group: SharedString = format!("toast-{}", t.id).into();
    let (id, url) = (t.id, t.url.clone());
    let open = model.clone();
    let close = model.clone();

    div()
        .id(("toast", t.id as usize))
        .group(group.clone())
        .relative()
        .flex_none()
        .w(px(TOAST_W))
        .h(px(TOAST_H))
        .px(px(16.))
        .flex()
        .items_center()
        .gap(px(12.))
        .rounded(px(10.))
        .bg(surface())
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            if !url.is_empty() {
                cx.open_url(&url);
            }
            open.update(cx, |m, cx| m.dismiss_toast(id, cx));
        })
        .child(lead)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(txt(13.).font_weight(FontWeight::MEDIUM).truncate().child(t.title.clone()))
                .child(txt(12.).text_color(muted()).truncate().child(t.detail.clone())),
        )
        .child(ring(10., border()))
        // Close button, shown on hover as in Sonner.
        .child(
            div()
                .id(("toast-close", t.id as usize))
                .absolute()
                .top(px(6.))
                .right(px(6.))
                .size(px(18.))
                .rounded(px(5.))
                .flex()
                .items_center()
                .justify_center()
                .opacity(0.)
                .when(hovered, |d| d.group_hover(group, |s| s.opacity(1.)))
                .hover(|s| s.bg(surface_2()))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    close.update(cx, |m, cx| m.dismiss_toast(id, cx));
                })
                .child(icon("x", 12., muted())),
        )
        .map(|el| {
            if t.leaving.is_some() {
                el.with_animation(
                    ("toast-out", t.id as usize),
                    Animation::new(TOAST_EXIT).with_easing(ease_in_out),
                    |el, delta| el.opacity(1. - delta).left(px(delta * TOAST_EXIT_SHIFT)),
                )
                .into_any_element()
            } else {
                el.with_animation(
                    ("toast-in", t.id as usize),
                    Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                    |el, delta| el.opacity(delta).top(px((1. - delta) * 12.)),
                )
                .into_any_element()
            }
        })
}
